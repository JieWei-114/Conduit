//! What waits for the user in another app on this Mac (an agent that asks before it changes a
//! file, say), so the Overview shows it beside what waits here. Any app with a token the user
//! made may say so: `POST /api/ai/waits` gives all that waits there now, in place of what it said
//! before. Nothing is answered here: pressing one brings that app forward. It is kept in memory
//! only, and gone when the app has not said it again for a while (it was closed).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{routing, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::server::answer;

/// An app says it again at least this often, or it is taken to be closed.
const HOLDS: Duration = Duration::from_secs(90);
const MOST_APPS: usize = 10;
const MOST_ITEMS: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// The app's own id for it.
    pub id: String,
    pub title: String,
    /// What it is about: which agent, which folder.
    #[serde(default)]
    pub about: String,
    /// Since when, in milliseconds.
    #[serde(default)]
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Said {
    /// The app's bundle id, by which macOS brings it forward (`com.example.app`).
    pub app: String,
    /// Its name, as the user knows it.
    pub name: String,
    pub items: Vec<Item>,
}

static SAID: Mutex<BTreeMap<String, (Instant, Said)>> = Mutex::new(BTreeMap::new());

fn checked(mut said: Said) -> Result<Said, String> {
    // handed to `open -b`: a bundle id and nothing else
    let ok = (3..=100).contains(&said.app.len())
        && said.app.contains('.')
        && !said.app.starts_with(['-', '.'])
        && said.app.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b));
    if !ok {
        return Err("app is a bundle id, such as com.example.app".into());
    }
    let cut = |s: &str, n: usize| super::clip(&s.replace(char::is_control, " "), n);
    said.name = cut(&said.name, 40);
    if said.name.is_empty() {
        return Err("name says which app this is".into());
    }
    said.items.truncate(MOST_ITEMS);
    for i in &mut said.items {
        i.id = cut(&i.id, 100);
        i.title = cut(&i.title, 200);
        i.about = cut(&i.about, 200);
    }
    Ok(said)
}

/// Those closed since are let go; the window is told when one had something on it.
fn swept(all: &mut BTreeMap<String, (Instant, Said)>, at: Instant) {
    let mut gone = false;
    all.retain(|_, (then, said)| {
        let stays = at.saturating_duration_since(*then) < HOLDS;
        gone |= !stays && !said.items.is_empty();
        stays
    });
    if gone {
        super::changed("waits");
    }
}

/// Keep what an app says now. The window reads it again only when something changed.
fn keep(said: Said, at: Instant) -> Result<(), String> {
    let said = checked(said)?;
    let mut all = SAID.lock().unwrap_or_else(|e| e.into_inner());
    swept(&mut all, at);
    if !all.contains_key(&said.app) && all.len() >= MOST_APPS {
        return Err("too many apps say what waits".into());
    }
    let before = all.insert(said.app.clone(), (at, said.clone()));
    let same = before.map_or(said.items.is_empty(), |(_, b)| b == said);
    drop(all);
    if !same {
        super::changed("waits");
    }
    Ok(())
}

fn held(at: Instant) -> Vec<Said> {
    let all = SAID.lock().unwrap_or_else(|e| e.into_inner());
    all.values()
        .filter(|(then, s)| at.duration_since(*then) < HOLDS && !s.items.is_empty())
        .map(|(_, s)| s.clone())
        .collect()
}

/// What waits in other apps now.
pub fn now() -> Value {
    json!(held(Instant::now()))
}

/// For the app's own token (see `mcp::hook::wait_routes`).
pub fn said_routes() -> Router {
    Router::new().route(
        "/",
        routing::post(|Json(said): Json<Said>| async move {
            tokio::spawn(async {
                tokio::time::sleep(HOLDS + Duration::from_secs(1)).await;
                swept(&mut SAID.lock().unwrap_or_else(|e| e.into_inner()), Instant::now());
            });
            answer(keep(said, Instant::now()))
        }),
    )
}

#[derive(Deserialize)]
struct Which {
    app: String,
}

/// For the window: bring the app forward that something waits in.
pub fn routes() -> Router {
    Router::new().route("/open", routing::post(open))
}

async fn open(Json(w): Json<Which>) -> Json<Value> {
    // only one that says something waits: this is no way to start any app
    if !held(Instant::now()).iter().any(|s| s.app == w.app) {
        return answer::<()>(Err("nothing waits there any more".into()));
    }
    if cfg!(test) || std::env::var_os("CONDUIT_NO_OPEN").is_some() {
        return answer(Ok(()));
    }
    let out = tokio::process::Command::new("/usr/bin/open")
        .args(["-b", &w.app])
        .output()
        .await;
    answer(match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(app: &str, titles: &[&str]) -> Said {
        let item = |t: &&str| Item { id: (*t).into(), title: (*t).into(), about: String::new(), at: 0 };
        Said { app: app.into(), name: "Other".into(), items: titles.iter().map(item).collect() }
    }

    #[test]
    fn what_waits_is_replaced_each_time_and_gone_with_its_app() {
        let begin = Instant::now();
        let of = |at| held(at).into_iter().find(|s| s.app == "com.example.waits").map(|s| s.items.len());

        keep(said("com.example.waits", &["a", "b"]), begin).unwrap();
        assert_eq!(of(begin), Some(2));
        keep(said("com.example.waits", &["b"]), begin).unwrap();
        assert_eq!(of(begin), Some(1), "all that waits now, not more and more");
        assert_eq!(of(begin + HOLDS), None, "the app was closed");
    }

    #[test]
    fn only_a_bundle_id_reaches_open() {
        for app in ["", "app", "-b.x", "../x.app", "com.example app", "https://a.b/c", ".a.b"] {
            assert!(checked(said(app, &[])).is_err(), "{app}");
        }
        assert!(checked(said("dev.example.app-2", &[])).is_ok());
    }
}
