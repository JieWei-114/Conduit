//! Tickets for the streams a panel opens with `EventSource`, which can only send a GET: the
//! settings (a broker's password, a token, an OAuth secret) are POSTed first and kept here under a
//! random id, and the GET names only the id. A URL with secrets in its query would be written to
//! the browser's history, its devtools and any log of the requests.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use once_cell::sync::Lazy;
use serde_json::{json, Value};

/// How long a ticket waits for its stream to be opened: the page opens it at once.
const TTL: Duration = Duration::from_secs(60);
/// At most this many waiting at once: a page that never opens its streams cannot fill memory.
const MAX: usize = 256;

static TICKETS: Lazy<Mutex<HashMap<String, (Instant, Value)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Keep `params` for one stream; the id to open it with.
pub fn put(params: Value) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut all = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    all.retain(|_, (at, _)| now.duration_since(*at) < TTL);
    if all.len() >= MAX {
        // the oldest goes: its page gave up on it long ago
        if let Some(k) = all
            .iter()
            .min_by_key(|(_, (at, _))| *at)
            .map(|(k, _)| k.clone())
        {
            all.remove(&k);
        }
    }
    all.insert(id.clone(), (now, params));
    id
}

/// The params kept under `id`, once: a ticket opens one stream.
pub fn take(id: &str) -> Option<Value> {
    let mut all = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let (at, v) = all.remove(id)?;
    (at.elapsed() < TTL).then_some(v)
}

/// The handler a panel POSTs its stream's settings to: `{ ok, id }`.
pub async fn open(Json(params): Json<Value>) -> Json<Value> {
    if !params.is_object() {
        return Json(
            json!({ "ok": false, "error": "the stream's settings must be a JSON object" }),
        );
    }
    Json(json!({ "ok": true, "id": put(params) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_opens_one_stream_only() {
        let id = put(json!({ "saslPass": "s3cret" }));
        assert_eq!(take(&id).unwrap()["saslPass"], "s3cret");
        assert!(take(&id).is_none(), "a ticket was used twice");
        assert!(take("nope").is_none());
    }
}
