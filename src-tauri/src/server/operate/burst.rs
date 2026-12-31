//! One request sent many times at the same moment, to see whether what should happen once can
//! happen twice: a reward claimed, a balance spent.
//!
//! Each copy goes through the very route Send uses, up to the point where it would go out; there
//! it waits until every copy has got as far, and they all go together. It is held to the load
//! test's rule: only an address shown to be the user's (see `load.rs`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{routing, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::load;
use crate::server::{answer, protocols};

/// The most copies: enough to show a race, too few to weigh on a service.
const MOST: usize = 200;
/// How much of each answer goes to the window.
const BODY_MAX: usize = 64 * 1024;

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Http,
    Grpc,
    Reflect,
}

#[derive(Deserialize)]
struct Ask {
    kind: Kind,
    /// What the kind's own route takes.
    request: Value,
    times: usize,
}

/// One copy's place at the start. Dropped without going, it holds nobody up.
struct Ticket {
    left: Arc<watch::Sender<usize>>,
    /// when this copy went out
    went: Arc<std::sync::OnceLock<Instant>>,
    counted: std::sync::atomic::AtomicBool,
}

impl Ticket {
    fn count(&self) {
        if !self.counted.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.left.send_modify(|n| *n -= 1);
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.count();
    }
}

tokio::task_local! {
    static TICKET: Ticket;
}

/// Called by each kind right before its request goes out: a copy of a burst waits here for the
/// others, any other request goes straight on.
pub(crate) async fn ready() {
    let Ok(mut left) = TICKET.try_with(|t| {
        t.count();
        t.left.subscribe()
    }) else {
        return;
    };
    let _ = left.wait_for(|n| *n == 0).await;
    let _ = TICKET.try_with(|t| t.went.set(Instant::now()));
}

/// Whether this request is a copy of a burst: it then follows no redirect, which could lead to
/// somebody else's site.
pub(crate) fn copy() -> bool {
    TICKET.try_with(|_| ()).is_ok()
}

/// The address the request goes to.
fn address(kind: Kind, r: &Value) -> String {
    let text = |k: &str| r[k].as_str().unwrap_or_default().trim().to_string();
    let direct = matches!(kind, Kind::Reflect) || (matches!(kind, Kind::Grpc) && r["transport"] == "direct");
    if !direct {
        return text("url");
    }
    let target = text("target");
    if target.contains("://") {
        return target;
    }
    format!("{}://{target}", if r["plaintext"] == false { "https" } else { "http" })
}

/// How many of the `(from, to)` spans were open at the same moment, at most.
fn together(spans: &[(Instant, Instant)]) -> usize {
    spans.iter().map(|(at, _)| spans.iter().filter(|(from, to)| from <= at && at < to).count()).max().unwrap_or(0)
}

/// What the window needs of one answer.
fn slim(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        for k in ["log", "detail", "reqHeaders", "bodyBase64", "redirects"] {
            o.remove(k);
        }
        for k in ["bodyText", "decoded"] {
            if let Some(Value::String(s)) = o.get_mut(k) {
                if s.len() > BODY_MAX {
                    s.truncate(s.floor_char_boundary(BODY_MAX));
                    o.insert("truncated".into(), json!(true));
                }
            }
        }
    }
    v
}

async fn burst(ask: Ask) -> Result<Value, String> {
    if !(2..=MOST).contains(&ask.times) {
        return Err(format!("2 to {MOST} at once"));
    }
    if let Some(need) = load::needs(&address(ask.kind, &ask.request)).await? {
        return Ok(need);
    }
    let mut request = ask.request;
    // a redirect could lead to somebody else's site
    request["followRedirects"] = json!(false);
    request["stream"] = json!(false);
    let left = Arc::new(watch::channel(ask.times).0);
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..ask.times {
        let went: Arc<std::sync::OnceLock<Instant>> = Arc::default();
        let ticket = Ticket { left: left.clone(), went: went.clone(), counted: false.into() };
        let (kind, request) = (ask.kind, request.clone());
        // dropped with the set when the window stops waiting
        all.spawn(async move {
            let out = TICKET
                .scope(ticket, async move {
                    match kind {
                        Kind::Http => protocols::http::one(request).await,
                        Kind::Grpc => protocols::grpc::one(request).await,
                        Kind::Reflect => protocols::grpc::reflect::one(request).await,
                    }
                })
                .await;
            (went.get().copied(), Instant::now(), out)
        });
    }
    let mut spans = vec![];
    let mut replies = vec![];
    while let Some(r) = all.join_next().await {
        let (went, ended, out) = r.map_err(|e| format!("a copy of the request stopped: {e}"))?;
        let mut v = slim(out);
        if let Some(from) = went {
            spans.push((from, ended));
            v["ms"] = json!((ended - from).as_secs_f64() * 1000.0);
        }
        replies.push(v);
    }
    let first = spans.iter().map(|s| s.0).min();
    let spread = spans.iter().map(|s| s.0).max().zip(first).map_or(Duration::ZERO, |(l, f)| l - f);
    Ok(json!({ "replies": replies, "sent": spans.len(), "together": together(&spans), "spreadMs": spread.as_secs_f64() * 1000.0 }))
}

pub fn routes() -> Router {
    Router::new().route("/", routing::post(|Json(a): Json<Ask>| async move { answer(burst(a).await) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_copy_that_never_gets_ready_holds_nobody_up() {
        let left = Arc::new(watch::channel(3usize).0);
        let ticket = || Ticket { left: left.clone(), went: Arc::default(), counted: false.into() };
        drop(ticket());
        let (a, b) = (TICKET.scope(ticket(), ready()), TICKET.scope(ticket(), ready()));
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(a, b) }).await.expect("both go");
        // and a request that is no copy waits for nobody
        ready().await;
    }

    #[test]
    fn those_open_at_the_same_moment_are_counted() {
        let t = Instant::now();
        let at = |a: u64, b: u64| (t + Duration::from_millis(a), t + Duration::from_millis(b));
        assert_eq!(together(&[at(0, 10), at(1, 5), at(6, 9), at(10, 12)]), 2);
        assert_eq!(together(&[]), 0);
    }

    #[test]
    fn the_address_checked_is_the_one_called() {
        assert_eq!(address(Kind::Http, &json!({ "url": " http://a/b " })), "http://a/b");
        assert_eq!(address(Kind::Grpc, &json!({ "url": "http://gw", "target": "x:1" })), "http://gw");
        assert_eq!(address(Kind::Grpc, &json!({ "url": "http://gw", "transport": "direct", "target": "x:1", "plaintext": false })), "https://x:1");
        assert_eq!(address(Kind::Reflect, &json!({ "target": "x:1" })), "http://x:1");
    }
}
