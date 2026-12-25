//! The search engines the user brings: Tavily and Serper (Google's results) with a key of the
//! user's own, SearXNG at the address where they run it. A key is kept in the Keychain, goes to its
//! own service only, and is never shown again.

use std::time::Duration;

use serde_json::{json, Value};
use url::Url;

use super::super::panel::{changed, clip, rules};
use super::search::Hit;
use crate::server::keychain;

const PATIENCE: Duration = Duration::from_secs(20);
const RESULTS: usize = 10;

fn base(engine: &str) -> String {
    #[cfg(feature = "devserve")]
    if let Ok(u) = std::env::var("CONDUIT_TEST_SEARCH") {
        assert!(u.starts_with("http://127.0.0.1:"), "a stand-in on this Mac only");
        return format!("{u}/{engine}");
    }
    if engine == "tavily" { "https://api.tavily.com" } else { "https://google.serper.dev" }.into()
}

fn key_id(engine: &str) -> Result<&'static str, String> {
    match engine {
        "tavily" => Ok("search-tavily"),
        "serper" => Ok("search-serper"),
        _ => Err("only tavily and serper take a key".into()),
    }
}

fn key(engine: &str) -> Result<String, String> {
    keychain::get(key_id(engine)?).map_err(|e| if e.contains(keychain::NOT_FOUND) { "it needs your key".into() } else { format!("its key could not be read from the Keychain ({e})") })
}

/// Where the user runs SearXNG.
fn searxng() -> Option<Url> {
    Url::parse(rules::value(rules::SEARXNG).as_str()?).ok()
}

/// Whether it can be asked: the others need nothing.
pub fn ready(engine: &str) -> bool {
    match engine {
        "tavily" | "serper" => key(engine).is_ok(),
        "searxng" => searxng().is_some(),
        _ => true,
    }
}

/// Sends a request and gives its JSON; no redirects, which would carry the key on.
async fn sent(make: impl FnOnce(&reqwest::Client) -> reqwest::RequestBuilder, key: &str) -> Result<Value, String> {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(PATIENCE).build().map_err(|e| e.to_string())?;
    let r = make(&http).header("accept", "application/json").send().await.map_err(|e| if e.is_connect() { "it cannot be reached".to_string() } else { e.without_url().to_string() })?;
    let status = r.status().as_u16();
    let said = r.text().await.map_err(|e| e.without_url().to_string())?;
    let v: Option<Value> = serde_json::from_str(&said).ok();
    if (200..300).contains(&status) {
        return v.ok_or_else(|| "it answered in a form Conduit does not know".into());
    }
    let v = v.unwrap_or_default();
    let why = v["message"].as_str().or(v["detail"]["error"].as_str()).unwrap_or_default();
    let why = if key.is_empty() { why.to_string() } else { why.replace(key, "…") };
    Err(match (status, key.is_empty()) {
        (401 | 403, false) => "it does not take the key".into(),
        (403, true) => "it does not give results to programs: add json to search.formats in its settings.yml".into(),
        // Tavily says 432 and 433 when the plan or the user's own limit is used up
        (402 | 429 | 432 | 433, _) => "its searches are used up for now".into(),
        _ if why.is_empty() => format!("it answered {status}"),
        _ => format!("it answered {status}: {}", clip(&why, 160)),
    })
}

fn post(http: &reqwest::Client, engine: &str, path: &str, key: &str, ask: &Value) -> reqwest::RequestBuilder {
    signed(http.post(format!("{}{path}", base(engine))), engine, key).header("content-type", "application/json").body(ask.to_string())
}

fn signed(r: reqwest::RequestBuilder, engine: &str, key: &str) -> reqwest::RequestBuilder {
    if engine == "tavily" { r.bearer_auth(key) } else { r.header("X-API-KEY", key) }
}

/// What it found, best first: each a title, an address, its words and maybe a day.
pub async fn ask(engine: &str, q: &str, recent: &str, news: bool) -> Result<Vec<Hit>, String> {
    let list = |v: &Value, [title, url, about, date]: [&str; 4]| -> Vec<Hit> {
        let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let one = |r: &Value| Hit { title: s(&r[title]), url: s(&r[url]), about: s(&r[about]), date: clip(&s(&r[date]), 16), ..Hit::default() };
        v.as_array().into_iter().flatten().map(one).filter(|h| h.url.starts_with("http")).take(RESULTS).collect()
    };
    match engine {
        "tavily" => {
            let key = key(engine)?;
            let mut ask = json!({ "query": q, "max_results": RESULTS, "topic": if news { "news" } else { "general" } });
            if !recent.is_empty() {
                ask["time_range"] = json!(recent);
            }
            let v = sent(|h| post(h, engine, "/search", &key, &ask), &key).await?;
            Ok(list(&v["results"], ["title", "url", "content", "published_date"]))
        }
        "serper" => {
            let key = key(engine)?;
            let mut ask = json!({ "q": q, "num": RESULTS });
            if let Some(first) = recent.chars().next() {
                ask["tbs"] = json!(format!("qdr:{first}"));
            }
            let (path, of) = if news { ("/news", "news") } else { ("/search", "organic") };
            let v = sent(|h| post(h, engine, path, &key, &ask), &key).await?;
            Ok(list(&v[of], ["title", "link", "snippet", "date"]))
        }
        _ => {
            let mut at = searxng().ok_or("it needs the address where you run it")?;
            at.set_path(&format!("{}/search", at.path().trim_end_matches('/')));
            at.query_pairs_mut().append_pair("q", q).append_pair("format", "json").append_pair("categories", if news { "news" } else { "general" });
            if !recent.is_empty() {
                at.query_pairs_mut().append_pair("time_range", recent);
            }
            let v = sent(|h| h.get(at), "").await?;
            Ok(list(&v["results"], ["title", "url", "content", "publishedDate"]))
        }
    }
}

/// How many searches are left, as the service counts them. Asking is free.
async fn left(engine: &str, key: &str) -> Result<Option<i64>, String> {
    let path = if engine == "tavily" { "/usage" } else { "/account" };
    let v = sent(|h| signed(h.get(format!("{}{path}", base(engine))), engine, key), key).await?;
    if engine == "serper" {
        return Ok(v["balance"].as_i64());
    }
    let of = |v: &Value, used: &str, most: &str| Some(v[most].as_i64()? - v[used].as_i64()?);
    let all = [of(&v["account"], "plan_usage", "plan_limit"), of(&v["key"], "usage", "limit")];
    Ok(all.into_iter().flatten().min().map(|n| n.max(0)))
}

/// Each engine the user can bring, and how it stands.
pub async fn all() -> Value {
    let one = |engine: &'static str| async move {
        let left = match key(engine) {
            Ok(key) => left(engine, &key).await.map(|n| json!(n)).unwrap_or_else(|e| json!(e)),
            Err(_) => Value::Null,
        };
        json!({ "id": engine, "ready": ready(engine), "left": left })
    };
    let (tavily, serper) = tokio::join!(one("tavily"), one("serper"));
    json!([tavily, serper, { "id": "searxng", "ready": ready("searxng"), "at": rules::value(rules::SEARXNG) }])
}

/// Turns an engine on, last in line, or off.
fn use_it(engine: &str, on: bool) -> Result<(), String> {
    let now = rules::value(rules::ENGINES);
    let mut list: Vec<&str> = now.as_array().into_iter().flatten().filter_map(Value::as_str).filter(|e| *e != engine).collect();
    if on {
        list.push(engine);
    }
    rules::set(json!({ rules::ENGINES: list }).as_object().expect("an object")).map(|_| ())
}

/// Keeps a key once its service takes it.
pub async fn set_key(engine: &str, typed: &str) -> Result<(), String> {
    let (id, key) = (key_id(engine)?, typed.trim());
    if key.len() < 10 || key.len() > 400 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("that is not a key: it is one long word of letters and digits".into());
    }
    left(engine, key).await.map_err(|e| format!("the key was not kept: {e}"))?;
    let had = ready(engine);
    keychain::set(id, key)?;
    super::search::wake(engine);
    changed("rules");
    if had { Ok(()) } else { use_it(engine, true) }
}

pub fn forget_key(engine: &str) -> Result<(), String> {
    keychain::forget(&[key_id(engine)?.to_string()]);
    use_it(engine, false)
}

/// Keeps the address of the user's SearXNG once it answers a search; empty takes it away.
pub async fn set_address(typed: &str) -> Result<(), String> {
    let (typed, before) = (typed.trim(), rules::value(rules::SEARXNG));
    let keep = |at: &str| rules::set(json!({ rules::SEARXNG: at }).as_object().expect("an object"));
    keep(typed)?;
    if typed.is_empty() {
        return use_it("searxng", false);
    }
    if let Err(e) = ask("searxng", "test", "", false).await {
        keep(before.as_str().unwrap_or_default())?;
        return Err(format!("the address was not kept: {e}"));
    }
    super::search::wake("searxng");
    if before == "" { use_it("searxng", true) } else { Ok(()) }
}
