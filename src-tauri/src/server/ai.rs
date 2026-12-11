//! What an AI assistant does through Conduit beyond the AI panel: requests it prepares in a
//! panel for the user to send, the results of those requests once sent, and the saved
//! connections it may read through. The window listens on `/api/ai/events` for what to open
//! and for the activity it shows; it reports each result back on `/api/ai/result`, with its
//! secret values already masked (only the window knows which values are secret).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use axum::{
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::Stream;
use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

/// Entries the activity list keeps; older ones drop off.
const ACTIVITY_MAX: usize = 100;
/// Results kept for the assistant to read; the oldest go first.
const RESULTS_MAX: usize = 50;
/// The most of a result body the assistant is sent.
pub const RESULT_BODY_MAX: usize = 64 * 1024;

/// `v` made to fit in `max` bytes of JSON, still JSON and as useful as it can be: the part that
/// takes the most room is shortened first (a list or an object loses its last entries, a text its
/// end) until it fits. `truncated` says so and `shortened` says what is left of each part by its path
/// (`"rows": "40 of 900 items"`), so the assistant can ask for less or for the rest.
pub fn fit_json(v: Value, max: usize) -> Value {
    if json_len(&v) <= max {
        return v;
    }
    // room for what is said about the cut
    let room = max.saturating_sub(2048).max(max / 2);
    let mut v = v;
    // by path: what is left and what there was, in items or bytes
    let mut kept: Vec<(String, usize, usize, &'static str)> = Vec::new();
    for _ in 0..256 {
        let total = json_len(&v);
        if total <= room {
            break;
        }
        let Some((path, left, was, unit)) = shorten(&mut v, String::new(), total - room) else {
            break;
        };
        match kept.iter_mut().find(|k| k.0 == path) {
            Some(k) => k.1 = left,
            None => kept.push((path, left, was, unit)),
        }
    }
    let said: serde_json::Map<String, Value> = kept
        .iter()
        .take(20)
        .map(|(p, left, was, unit)| {
            let p = if p.is_empty() {
                "(all)".to_owned()
            } else {
                p.clone()
            };
            (p, json!(format!("{left} of {was} {unit}")))
        })
        .collect();
    let note = format!(
        "the result is larger than {} KB, so the parts under `shortened` were cut; ask for less",
        max / 1024
    );
    let mut out = match v {
        Value::Object(mut o) => {
            o.insert("truncated".into(), json!(true));
            let note = match o.get("note").and_then(Value::as_str) {
                Some(n) => format!("{n}; {note}"),
                None => note,
            };
            o.insert("note".into(), json!(note));
            o.insert("shortened".into(), Value::Object(said));
            Value::Object(o)
        }
        other => json!({ "value": other, "truncated": true, "note": note, "shortened": said }),
    };
    if json_len(&out) > max {
        // what cannot be shortened by parts (a list of numbers too long to cut further): its
        // start, as text
        let text = out.to_string();
        let mut end = room;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        out = json!({ "truncated": true, "note": "the result is too large to send in parts; its start is under `preview`; ask for less", "preview": &text[..end] });
    }
    out
}

fn json_len(v: &Value) -> usize {
    serde_json::to_vec(v).map_or(0, |b| b.len())
}

/// Shorten the part of `v` that takes the most room by about `excess` bytes: into a list's or an
/// object's biggest entry while it holds most of it, else this list or object loses its last
/// entries; a text loses its end. Gives the shortened part's path, what is left and what there was.
fn shorten(
    v: &mut Value,
    path: String,
    excess: usize,
) -> Option<(String, usize, usize, &'static str)> {
    /// a text shorter than this is not worth cutting: its list or object loses it instead
    const TEXT_MIN: usize = 64;
    let size = json_len(v);
    match v {
        Value::String(s) => {
            if s.len() <= TEXT_MIN {
                return None;
            }
            let was = s.len();
            let mut end = was.saturating_sub(excess + 3).max(TEXT_MIN);
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            s.truncate(end);
            s.push('…');
            Some((path, end, was, "bytes"))
        }
        Value::Array(a) if !a.is_empty() => {
            let sizes: Vec<usize> = a.iter().map(json_len).collect();
            let (big, &largest) = sizes.iter().enumerate().max_by_key(|(_, n)| **n)?;
            if a.len() == 1 || largest * 2 > size {
                let into = format!("{path}[{big}]");
                if let Some(done) = shorten(&mut a[big], into, excess) {
                    return Some(done);
                }
            }
            if a.len() == 1 {
                return None;
            }
            let was = a.len();
            let (mut keep, mut freed) = (was, 0);
            while keep > 1 && freed < excess {
                keep -= 1;
                freed += sizes[keep] + 1;
            }
            a.truncate(keep);
            Some((path, keep, was, "items"))
        }
        Value::Object(o) if !o.is_empty() => {
            let sizes: Vec<usize> = o.iter().map(|(k, v)| k.len() + 4 + json_len(v)).collect();
            let (big, &largest) = sizes.iter().enumerate().max_by_key(|(_, n)| **n)?;
            if o.len() == 1 || largest * 2 > size {
                let (k, child) = o.iter_mut().nth(big)?;
                let into = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if let Some(done) = shorten(child, into, excess) {
                    return Some(done);
                }
            }
            if o.len() == 1 {
                return None;
            }
            let was = o.len();
            let (mut keep, mut freed) = (was, 0);
            while keep > 1 && freed < excess {
                keep -= 1;
                freed += sizes[keep];
            }
            // last first, so each removed is the last and the order of the rest stays
            let gone: Vec<String> = o.keys().skip(keep).rev().cloned().collect();
            for k in gone {
                o.remove(&k);
            }
            Some((path, keep, was, "fields"))
        }
        _ => None,
    }
}

static EVENTS: Lazy<broadcast::Sender<Value>> = Lazy::new(|| broadcast::channel(64).0);
/// Open event streams: zero means no window is there to show anything.
static WINDOWS: AtomicUsize = AtomicUsize::new(0);
static ACTIVITY: Lazy<Mutex<VecDeque<Value>>> = Lazy::new(|| Mutex::new(VecDeque::new()));
static RESULTS: Lazy<Mutex<Results>> = Lazy::new(|| Mutex::new(Results::default()));
static RESULT_IN: Lazy<Notify> = Lazy::new(Notify::new);
/// What the assistant prepared that no window has taken yet: sent again to a window that
/// connects, so one a dropped stream missed is not lost, and opened only by the window that takes
/// it first, so two windows never both carry it out.
static UNTAKEN: Lazy<Mutex<VecDeque<(std::time::Instant, Value)>>> =
    Lazy::new(|| Mutex::new(VecDeque::new()));
/// How long a prepared item waits to be taken, and how many wait at most.
const UNTAKEN_FOR: Duration = Duration::from_secs(10 * 60);
const UNTAKEN_MAX: usize = 50;

#[derive(Default)]
struct Results {
    by_id: HashMap<String, Value>,
    order: VecDeque<String>,
    /// answered once and for all (not a live state): no live report replaces them
    settled: std::collections::HashSet<String>,
}

pub fn routes() -> Router {
    Router::new()
        .route("/events", get(events))
        .route("/result", post(result))
        .route("/take", post(take_route))
        .route("/activity", get(activity))
}

/// Add an entry to what the assistant did, shown in the window. `what` names the tool, `summary`
/// says what it did in a line, `detail` holds what was sent (a query, a request) for the window
/// to open again.
pub fn record(what: &str, summary: &str, ok: bool, detail: Value) {
    super::aipanel::summarize(summary);
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let entry = json!({
        "id": SEQ.fetch_add(1, Ordering::Relaxed),
        "at": chrono::Utc::now().to_rfc3339(),
        "what": what,
        "summary": summary,
        "ok": ok,
        "detail": detail,
    });
    {
        let mut a = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        a.push_front(entry.clone());
        a.truncate(ACTIVITY_MAX);
    }
    let _ = EVENTS.send(json!({ "type": "activity", "entry": entry }));
}

/// Ask the window to open `data` in the `target` panel, as a new tab marked as the assistant's.
/// Returns the id its result will be reported under. Fails when no window is open to show it.
pub fn prepare(target: &str, data: Value) -> Result<String, String> {
    if WINDOWS.load(Ordering::SeqCst) == 0 {
        return Err("Conduit's window is not open, so there is nowhere to prepare this. Ask the user to open Conduit.".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let event = json!({ "type": "prepare", "target": target, "id": id, "data": data });
    {
        let mut u = UNTAKEN.lock().unwrap_or_else(|e| e.into_inner());
        u.retain(|(at, _)| at.elapsed() < UNTAKEN_FOR);
        if u.len() >= UNTAKEN_MAX {
            u.pop_front();
        }
        u.push_back((std::time::Instant::now(), event.clone()));
    }
    let _ = EVENTS.send(event);
    Ok(id)
}

/// Whether this is the first window to take the prepared item `id` (and so the one to open it).
fn take(id: &str) -> bool {
    let mut u = UNTAKEN.lock().unwrap_or_else(|e| e.into_inner());
    u.retain(|(at, _)| at.elapsed() < UNTAKEN_FOR);
    match u.iter().position(|(_, e)| e["id"] == id) {
        Some(i) => {
            u.remove(i);
            true
        }
        None => false,
    }
}

#[derive(Deserialize)]
struct TakeIn {
    id: String,
}

async fn take_route(Json(b): Json<TakeIn>) -> Json<Value> {
    Json(json!({ "ok": true, "first": take(&b.id) }))
}

/// Ask the window to mark fields of `panel` (a panel's name, as its tab reads) for the user to
/// fill, each with a note; with `clear`, to take the assistant's marks off that panel first. The
/// window reports, under the id returned, which fields it found. Fails when no window is open.
pub fn flag(panel: &str, fields: Value, clear: bool) -> Result<String, String> {
    if WINDOWS.load(Ordering::SeqCst) == 0 {
        return Err("Conduit's window is not open, so there is nothing to mark. Ask the user to open Conduit.".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let _ = EVENTS.send(
        json!({ "type": "flag", "id": id, "panel": panel, "fields": fields, "clear": clear }),
    );
    Ok(id)
}

/// The result reported for `id`, waiting up to `wait` for the user to send it.
pub async fn result_of(id: &str, wait: Duration) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        // registered before the check, so a result that lands in between still wakes this
        let notified = RESULT_IN.notified();
        if let Some(v) = RESULTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_id
            .get(id)
            .cloned()
        {
            return Some(v);
        }
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return None;
        }
    }
}

/// Counts an open event stream while it lives.
struct Window;
impl Window {
    fn open() -> Self {
        WINDOWS.fetch_add(1, Ordering::SeqCst);
        Window
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        WINDOWS.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn events() -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let window = Window::open();
    // subscribed before the untaken items are read, so one prepared in between comes at least
    // once (the window takes each id once)
    let live = BroadcastStream::new(EVENTS.subscribe());
    let untaken: Vec<Value> = {
        let u = UNTAKEN.lock().unwrap_or_else(|e| e.into_inner());
        u.iter()
            .filter(|(at, _)| at.elapsed() < UNTAKEN_FOR)
            .map(|(_, e)| e.clone())
            .collect()
    };
    // the stream holds `window`, so the count drops when the window goes
    let stream = tokio_stream::iter(untaken.into_iter().map(Ok))
        .chain(live)
        .filter_map(move |m| {
            let _alive = &window;
            m.ok().map(|v| Ok(Event::default().data(v.to_string())))
        });
    Sse::new(stream).keep_alive(super::keep_alive())
}

async fn activity() -> Json<Value> {
    let a = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
    Json(json!({ "ok": true, "entries": a.iter().collect::<Vec<_>>() }))
}

#[derive(Deserialize)]
struct ResultIn {
    id: String,
    result: Value,
    /// A stream's state (a WebSocket the user connected): replaced by each newer one, not settled
    /// by the first.
    #[serde(default)]
    live: bool,
}

async fn result(Json(mut b): Json<ResultIn>) -> Json<Value> {
    if b.id.is_empty() {
        return Json(json!({ "ok": false, "error": "missing id" }));
    }
    // masked before it is cut: a secret cut in half is no longer recognised as one
    b.result = mask_for_ai(b.result);
    // the window cuts the body already; this holds the limit whatever it sends
    b.result = fit_json(b.result, 2 * RESULT_BODY_MAX);
    if b.live {
        update(&b.id, b.result);
        RESULT_IN.notify_waiters();
        return Json(json!({ "ok": true }));
    }
    if !claim(&b.id, b.result) {
        // another window answered first: this one's answer is not the one that counts
        return Json(json!({ "ok": false, "error": "already answered", "resolved": true }));
    }
    RESULT_IN.notify_waiters();
    // every window drops what it still shows for this id (a second window's confirmation)
    let _ = EVENTS.send(json!({ "type": "resolved", "id": b.id }));
    Json(json!({ "ok": true }))
}

/// Keep `result` as the latest state of `id`, over any before it (a stream's).
pub fn update(id: &str, result: Value) {
    let mut r = RESULTS.lock().unwrap_or_else(|e| e.into_inner());
    if r.settled.contains(id) {
        return;
    }
    if r.by_id.insert(id.to_string(), result).is_none() {
        r.order.push_back(id.to_string());
        while r.order.len() > RESULTS_MAX {
            if let Some(old) = r.order.pop_front() {
                r.by_id.remove(&old);
                r.settled.remove(&old);
            }
        }
    }
}

/// Keep `result` as the answer to `id` unless one is kept already: the first answer wins, so
/// two windows showing the same prepared change cannot both carry it out and report.
pub fn claim(id: &str, result: Value) -> bool {
    let mut r = RESULTS.lock().unwrap_or_else(|e| e.into_inner());
    // a live state before it (why a send could not go out yet) is replaced; an answer is not
    if r.settled.contains(id) {
        return false;
    }
    let fresh = r.by_id.insert(id.to_string(), result).is_none();
    r.settled.insert(id.to_string());
    if fresh {
        r.order.push_back(id.to_string());
    }
    while r.order.len() > RESULTS_MAX {
        if let Some(old) = r.order.pop_front() {
            r.by_id.remove(&old);
            r.settled.remove(&old);
        }
    }
    true
}

// ---------- saved connections ----------

/// The value the window saved under `key` (each is JSON text), parsed.
fn saved(key: &str) -> Option<Value> {
    let all = super::store::saved_now()?;
    serde_json::from_str(all.get(key)?.as_str()?).ok()
}

/// The saved connections under `key` (a list of objects, each with a `name`).
fn saved_list(key: &str) -> Vec<Value> {
    match saved(key) {
        Some(Value::Array(a)) => a.into_iter().filter(|c| c["name"].is_string()).collect(),
        _ => Vec::new(),
    }
}

/// Where each data panel keeps its saved connections.
pub const DB_CONNS: &str = "conduit.db.conns.v1";
pub const REDIS_CONNS: &str = "conduit.redis.conns.v3";
pub const KAFKA_CONNS: &str = "conduit.kafka.conns.v1";
pub const PULSAR_CONNS: &str = "conduit.pulsar.conns.v1";
/// Where the Commands panel keeps the registered commands.
pub const COMMANDS: &str = "conduit.commands.v1";
/// Where the Logs panel keeps its saved sources.
pub const LOG_SOURCES: &str = "conduit.logs.sources.v1";
/// Where the Config panel keeps its saved sources.
pub const CONFIG_SOURCES: &str = "conduit.config.sources.v1";
/// Where the Metrics panel keeps its saved sources, and the Deploy panel its targets and CI sources.
pub const METRICS_SOURCES: &str = "conduit.metrics.sources.v1";
pub const DEPLOY_TARGETS: &str = "conduit.deploy.targets.v1";
pub const CI_SOURCES: &str = "conduit.deploy.ci.v1";

/// The saved entry named `name` under `key`, with whether the assistant may read through it.
pub fn saved_entry(key: &str, name: &str) -> Option<(String, bool)> {
    let c = named(saved_list(key), name)?;
    Some((c["name"].as_str()?.to_string(), c["aiRead"] == true))
}

/// The saved connection or source the assistant names: by its exact name, or else the one whose
/// name differs only in case or spaces around. Two that differ only so are told apart by the exact
/// name alone: a guess between them could pick the wrong one.
fn named(all: Vec<Value>, name: &str) -> Option<Value> {
    if let Some(i) = all.iter().position(|c| c["name"] == name) {
        return all.into_iter().nth(i);
    }
    let mut loose = all.into_iter().filter(|c| {
        c["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(name.trim()))
    });
    let one = loose.next()?;
    loose.next().is_none().then_some(one)
}

/// The names of what is saved under `key`.
pub fn saved_names(key: &str) -> Vec<String> {
    saved_list(key)
        .iter()
        .filter_map(|c| c["name"].as_str().map(str::to_string))
        .collect()
}

/// Utils, Recipe: the recipes saved by name.
pub const RECIPES: &str = "conduit.ops.recipes.v1";

/// A saved recipe the user marked AI can run, with its secret values (they never reach the
/// assistant: only the output does, masked).
pub fn runnable_recipe(name: &str) -> Result<Value, String> {
    let r = saved_list(RECIPES)
        .into_iter()
        // run with the user's keys: only by the exact name
        .find(|r| r["name"] == name)
        .ok_or_else(|| format!("there is no saved recipe named {name} (connections lists them)"))?;
    if r["aiRun"] != true {
        return Err(format!(
            "the recipe {name} is not marked AI can run (Utils, Recipe): ask the user to allow it"
        ));
    }
    Ok(r)
}

/// Whether the assistant may run a registered command: the user ticked "AI can run", it is not
/// marked as changing things, it runs once (a streamed command has no end to report), and it does
/// not look like it changes things (`kubectl delete`, `git push`) unless the user said it only
/// reads: a box left unticked by mistake does not let it through.
fn ai_can_run(c: &Value) -> bool {
    let command = c["command"].as_str().unwrap_or_default();
    c["aiRun"] == true
        && c["changes"] != true
        && c["mode"].as_str().unwrap_or("once") == "once"
        && !super::commands::evaluates(command)
        && (c["readsOnly"] == true || super::commands::writes(command).is_none())
}

/// The registered command named `name`, when the assistant may run it; otherwise why not.
pub fn runnable(name: &str) -> Result<Value, String> {
    // run with the user's rights: only by the exact name
    let Some(c) = saved_list(COMMANDS).into_iter().find(|c| c["name"] == name) else {
        return Err(format!(
            "there is no registered command named \"{name}\"; list them with `connections`"
        ));
    };
    if !ai_can_run(&c) {
        return Err(format!(
            "the user has not let the assistant run \"{name}\" (or it changes things or looks like it does, streams, or can run a value as code). \
             Tell the user which command to run and with what, or ask them to tick \"AI can run\" on it."
        ));
    }
    Ok(c)
}
const ENVS: &str = "conduit.envs.v1";
/// Whether the assistant may read the webhook receiver's captures, set in the Webhook panel.
const WEBHOOK_READ: &str = "conduit.webhook.aiRead.v1";

/// Whether the user lets the assistant read the webhook captures; why not otherwise.
pub fn webhook_readable() -> Result<(), String> {
    if saved(WEBHOOK_READ) == Some(Value::Bool(true)) {
        Ok(())
    } else {
        Err("the user has not let the assistant read webhook captures. Ask them to tick \"AI can read\" in the Webhook panel.".into())
    }
}

/// The saved connection named `name` under `key`, when the user let the assistant read through
/// it; otherwise why not, in words the assistant can pass on.
pub fn readable(key: &str, what: &str, name: &str) -> Result<Value, String> {
    let Some(c) = named(saved_list(key), name) else {
        return Err(format!(
            "there is no saved {what} connection named \"{name}\"; list them with `connections`"
        ));
    };
    if c["aiRead"] != true {
        // where the user can run it instead, the assistant prepares it there
        let instead = match key {
            DB_CONNS => "Prepare the query for the user to run (db_prepare), or ",
            REDIS_CONNS => "Prepare the command for the user to run (redis_prepare), or ",
            _ => "",
        };
        let ask = if instead.is_empty() { "Ask" } else { "ask" };
        return Err(format!(
            "the user has not let the assistant read through the {what} connection \"{name}\". \
             {instead}{ask} them to tick \"AI can read\" on it."
        ));
    }
    Ok(c)
}

/// A variable's value as the assistant may see it: none for a secret, for a name that looks like
/// a credential (one the user forgot to mark) or for a value that is an Authorization header's;
/// otherwise the value with what looks like a credential in it masked (see [`scrub_shown`]).
fn shown_value(v: &Value, secrets: &Masker) -> Option<Value> {
    let value = v["value"].as_str().unwrap_or_default();
    if v["secret"] == true
        || credential_variable(v["name"].as_str().unwrap_or_default())
        || ["bearer ", "basic ", "token ", "digest "]
            .iter()
            .any(|w| value.trim_start().to_ascii_lowercase().starts_with(w))
    {
        return None;
    }
    Some(json!(scrub_shown(value, secrets)))
}

/// The mask put where a secret was.
pub const MASK: &str = "•••";

/// Whether a variable's name says it holds a credential the user may have forgotten to mark: a
/// credential field's name, one ending in `key` (`STRIPE_KEY`), or one that mixes ASCII letters
/// with others (`Pаssword` with a Cyrillic а reads as a password to a person; `环境` does not mix).
/// The same rule hides a variable from `connections` and masks its value everywhere else.
fn credential_variable(name: &str) -> bool {
    let mixed = name.chars().any(|c| c.is_ascii_alphabetic())
        && name.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
    credential_field(name) || name_parts(name).last().is_some_and(|p| p == "key") || mixed
}

/// Whether a setting looks like a secret: its key's last part is a credential's name, the value
/// is a secret Conduit keeps, or it is shaped like one (a URL's password, an Authorization value,
/// a long token, a JWT).
pub(crate) fn looks_secret(key: &str, value: &str) -> bool {
    // any part of the path: `vault kv get`'s `data.data.db`, `password.current`, `passwords[0]`;
    // unless the last part only labels it (`auth.type`, `password.policy`)
    let parts: Vec<&str> = key
        .split(['.', '/', '[', ']', '"'])
        .filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()))
        .collect();
    let last_label = parts
        .last()
        .is_some_and(|l| name_parts(l).last().is_some_and(|w| is_label(w)));
    if !last_label
        && parts
            .iter()
            .any(|p| credential_field(p) || credential_variable(p))
    {
        return true;
    }
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    static JWT: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"^eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}$")
            .expect("compiles")
    });
    JWT.is_match(v)
        || !credential_parts(v).is_empty()
        || masker().raw.iter().any(|s| s == v)
        || hex_key(&parts, v)
}

/// Whether `v` is a long hex string under a name that does not call it an id or a digest:
/// an HMAC key, a salt or an encryption key written in hex (`SIGNING=4f3c…`) looks exactly like
/// one, while a commit, a trace id or an image digest says what it is in its name.
fn hex_key(parts: &[&str], v: &str) -> bool {
    const IDS: [&str; 26] = [
        "id",
        "ids",
        "uuid",
        "guid",
        "oid",
        "sha",
        "sha1",
        "sha256",
        "sha512",
        "md5",
        "hash",
        "hashes",
        "digest",
        "checksum",
        "sum",
        "commit",
        "rev",
        "revision",
        "trace",
        "span",
        "etag",
        "fingerprint",
        "build",
        "version",
        "ref",
        "image",
    ];
    v.len() >= 32
        && v.chars().all(|c| c.is_ascii_hexdigit())
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && v.chars().any(|c| c.is_ascii_digit())
        && !parts
            .iter()
            .any(|p| name_parts(p).iter().any(|w| IDS.contains(&w.as_str())))
}

/// What looks like a credential inside a plain value: an Authorization header's credential, a
/// URL's password (with or without a scheme), a query value with a credential name, and a long
/// token (20 or more letters and digits with both in it, as in a webhook's path).
pub(crate) fn credential_parts(value: &str) -> Vec<String> {
    let v = value.trim();
    let mut out = Vec::new();
    let lower = v.to_ascii_lowercase();
    if let Some(w) = ["bearer ", "basic ", "token ", "digest "]
        .iter()
        .find(|w| lower.starts_with(*w))
    {
        // one word after the scheme: `token validation failed` is a sentence
        let rest = v[w.len()..].trim();
        if rest.len() >= 8 && !rest.contains(char::is_whitespace) {
            out.push(rest.to_owned());
        }
    }
    if let Some(pw) = userinfo_password(v, false) {
        out.push(pw);
    }
    if let Some((_, query)) = v.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, val)) = pair.split_once('=') {
                if credential_field(k) && !val.is_empty() {
                    out.push(val.to_owned());
                }
            }
        }
    }
    for run in v.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=')))
    {
        // hex alone is an id (a git SHA, a trace id, a digest, a UUID), not a token
        let hex = run.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        if run.chars().count() >= 20
            && !hex
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic())
        {
            out.push(run.to_owned());
        }
    }
    out
}

/// The words of a name: split at anything but letters and digits and at camelCase, lower case.
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
        cur.extend(ch.to_lowercase());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Whether a name's last word says what kind of thing it describes rather than holding it:
/// `auth_type`, `password_policy`, `token_url`, `password_file`, `session_count`.
fn is_label(word: &str) -> bool {
    const LABELS: [&str; 36] = [
        "id",
        "ids",
        "count",
        "at",
        "time",
        "timeout",
        "ttl",
        "type",
        "mode",
        "kind",
        "method",
        "url",
        "uri",
        "enabled",
        "name",
        "length",
        "len",
        "expiry",
        "expires",
        "version",
        "prefix",
        "header",
        "policy",
        "store",
        "strength",
        "required",
        "hint",
        "file",
        "path",
        "rotation",
        "expiration",
        "algorithm",
        "format",
        "provider",
        "source",
        "location",
    ];
    LABELS.contains(&word)
}

/// Whether a field name in saved data or in what the assistant reads holds a credential, judged
/// by its words: `password`, `api_key`, `accessToken`, `X-Auth-Token` do; `credit`, `passenger`,
/// `author_id`, a Kafka record's `key`, `session_count` or `authType` do not.
pub(crate) fn credential_field(name: &str) -> bool {
    let parts = name_parts(name);
    let Some(last) = parts.last() else {
        return false;
    };
    if is_label(last) {
        return false;
    }
    // short words that hold a credential only as the name's last word: `REDIS_PW`, `user_pin`,
    // `SENTRY_DSN` do, `dsn_host` or `salt_rounds` (a setting about it) do not
    const LAST: [&str; 6] = [
        "pw", "pin",
        // what a hash is keyed or seasoned with is as secret as a password
        "salt", "pepper", "hmac",
        // a Sentry or database DSN carries its key or password inside
        "dsn",
    ];
    if LAST.contains(&last.as_str()) {
        return true;
    }
    const WORDS: [&str; 23] = [
        "pass",
        "password",
        "passwords",
        "passwd",
        "passphrase",
        "pwd",
        "secret",
        "secrets",
        "token",
        "tokens",
        "cookie",
        "cookies",
        "bearer",
        "signature",
        "sig",
        "credential",
        "credentials",
        "creds",
        "auth",
        "authorization",
        "session",
        "jwt",
        "otp",
    ];
    let has = |w: &str| parts.iter().any(|p| p == w);
    let joined: String = parts.concat();
    WORDS.iter().any(|w| has(w))
        || (has("key")
            && ["api", "access", "private", "secret", "signing", "client", "master", "encryption", "hmac"]
                .iter()
                .any(|w| has(w)))
        // run together, as JSON keys often are (`accesstoken`, `apikey`)
        || ["password", "passwords", "passwd", "token", "secret", "apikey", "accesskey", "privatekey", "credential"]
            .iter()
            .any(|w| joined.ends_with(w))
}

/// Every value saved anywhere in Conduit that the assistant must not see (see
/// [`collect_secrets`]).
fn known_secrets() -> Vec<String> {
    let Some(Value::Object(all)) = super::store::saved_now() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in all.values() {
        let parsed = v
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        collect_secrets(parsed.as_ref().unwrap_or(v), &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// The shortest value a credential-shaped name makes a secret when the user did not mark it:
/// shorter ones (`true`, `3600`, `user`) are settings, and masking them would garble the text.
const GUESSED_SECRET_MIN: usize = 8;
/// The shortest value the user's secret mark makes a secret, as in the window.
const MARKED_SECRET_MIN: usize = 4;

/// The secrets in saved data `v`: variables marked secret, variables and fields whose name is a
/// credential's (an Auth box's token, a connection's password), and the password inside any URL.
fn collect_secrets(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            // a variable: { name, value, secret }
            if let (Some(name), Some(value)) = (
                o.get("name").and_then(Value::as_str),
                o.get("value").and_then(Value::as_str),
            ) {
                if o.get("secret") == Some(&Value::Bool(true)) {
                    push_secret(value, MARKED_SECRET_MIN, out);
                } else if credential_variable(name) {
                    push_secret(value, GUESSED_SECRET_MIN, out);
                    // and the credential inside it on its own (a DSN's password is written
                    // without the rest of the DSN as often as with it)
                    for part in credential_parts(value) {
                        push_secret(&part, MARKED_SECRET_MIN, out);
                    }
                } else {
                    // what `connections` masks in a plain value is masked everywhere too
                    for part in credential_parts(value) {
                        push_secret(&part, MARKED_SECRET_MIN, out);
                    }
                }
            }
            for (k, v) in o {
                if let Some(s) = v.as_str() {
                    if credential_field(k) {
                        push_secret(s, GUESSED_SECRET_MIN, out);
                    }
                }
                collect_secrets(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_secrets(v, out)),
        Value::String(s) => {
            for word in s.split_whitespace() {
                if let Some(pw) = userinfo_password(word, true) {
                    push_secret(&pw, MARKED_SECRET_MIN, out);
                }
            }
        }
        _ => {}
    }
}

fn push_secret(value: &str, min: usize, out: &mut Vec<String>) {
    let v = value.trim();
    if v.chars().count() >= min {
        out.push(v.to_owned());
        // a header value's credential without its scheme word (`Bearer abc` → `abc`)
        if let Some((_, rest)) = v.split_once(char::is_whitespace) {
            if rest.trim().chars().count() >= min {
                out.push(rest.trim().to_owned());
            }
        }
    }
}

/// The password in `user:password@host` in `s`. With `scheme`, only after `scheme://`; without,
/// also with none (`u:p@h:5432/db`), but never in `mailto:` or an image's `@sha256:` digest. Only
/// in the authority: an `@` in the path or the query (`?email=me@x.com`) is not one.
pub(crate) fn userinfo_password(s: &str, scheme: bool) -> Option<String> {
    let start = match s.find("://") {
        Some(i) => i + 3,
        None if scheme => return None,
        None => 0,
    };
    if s[..start].to_ascii_lowercase().starts_with("mailto:")
        || s.to_ascii_lowercase().starts_with("mailto:")
    {
        return None;
    }
    let rest = &s[start..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let at = authority.rfind('@')?;
    if authority[at + 1..].starts_with("sha") {
        return None;
    }
    let (_, pw) = authority[..at].split_once(':')?;
    (!pw.is_empty()).then(|| pw.to_owned())
}

/// The forms a secret is commonly carried in besides as written: URL-encoded, and base64 (and
/// base64url) at each of the three alignments, so `Basic base64(user:pass)` hides `pass` too.
fn encoded_forms(secret: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    use base64::Engine;
    let bytes = secret.as_bytes();
    let json = serde_json::to_string(secret).unwrap_or_default();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut out: Vec<String> = vec![
        url::form_urlencoded::byte_serialize(bytes).collect(),
        STANDARD.encode(bytes),
        // as written inside a JSON string (`p\"ss`), and as hex
        json[1..json.len() - 1].to_owned(),
        hex.to_ascii_uppercase(),
        hex,
    ];
    for engine in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
        for k in 0..3usize {
            // `k` bytes before the secret: the characters that depend on the secret alone
            let mut padded = vec![0u8; k];
            padded.extend_from_slice(bytes);
            let enc = engine.encode(&padded);
            let skip = [0, 2, 3][k];
            let drop_last = usize::from(padded.len() % 3 != 0);
            if enc.len() > skip + drop_last {
                out.push(enc[skip..enc.len() - drop_last].to_owned());
            }
            if k == 0 {
                out.push(enc);
            }
        }
    }
    out
}

/// Masks every secret it was built with, in a single pass over a text.
pub(crate) struct Masker {
    /// the secrets as written, for what has to be decoded before it can be searched
    raw: Vec<String>,
    finder: Option<aho_corasick::AhoCorasick>,
    /// for each pattern: a short secret, masked only as a whole word (`user` not in `username`)
    whole_word: Vec<bool>,
}

impl Masker {
    fn new(secrets: &[String]) -> Self {
        let mut patterns: Vec<(String, bool)> = Vec::new();
        for s in secrets {
            let len = s.chars().count();
            if len < MARKED_SECRET_MIN {
                continue;
            }
            patterns.push((s.clone(), len < GUESSED_SECRET_MIN));
            for f in encoded_forms(s) {
                if f.len() >= 6 && f != *s {
                    patterns.push((f, false));
                }
            }
        }
        patterns.sort();
        patterns.dedup_by(|a, b| a.0 == b.0);
        let finder = (!patterns.is_empty()).then(|| {
            aho_corasick::AhoCorasick::builder()
                .match_kind(aho_corasick::MatchKind::LeftmostLongest)
                .build(patterns.iter().map(|p| &p.0))
                .expect("plain strings build")
        });
        Masker {
            raw: secrets
                .iter()
                .filter(|s| s.chars().count() >= MARKED_SECRET_MIN)
                .cloned()
                .collect(),
            finder,
            whole_word: patterns.iter().map(|p| p.1).collect(),
        }
    }

    fn mask(&self, text: &str) -> String {
        let text = &self.mask_basic(text);
        let Some(f) = &self.finder else {
            return text.to_owned();
        };
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for m in f.find_iter(text) {
            if self.whole_word[m.pattern().as_usize()]
                && (word(text[..m.start()].chars().next_back())
                    || word(text[m.end()..].chars().next()))
            {
                continue;
            }
            out.push_str(&text[last..m.start()]);
            out.push_str(MASK);
            last = m.end();
        }
        out.push_str(&text[last..]);
        out
    }
}

impl Masker {
    /// `text` with each `Basic <base64>` credential masked whole when it decodes to text holding a
    /// secret: a short password's base64 pieces are too short to search for on their own.
    fn mask_basic(&self, text: &str) -> String {
        use base64::Engine;
        static BASIC: Lazy<regex::Regex> = Lazy::new(|| {
            regex::Regex::new(r"(?i)\bbasic\s+([A-Za-z0-9+/]{4,}={0,2})").expect("compiles")
        });
        if self.raw.is_empty() {
            return text.to_owned();
        }
        BASIC
            .replace_all(text, |c: &regex::Captures| {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(&c[1])
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                if self.raw.iter().any(|s| decoded.contains(s.as_str())) {
                    format!("{}{MASK}", &c[0][..c[0].len() - c[1].len()])
                } else {
                    c[0].to_owned()
                }
            })
            .into_owned()
    }
}

/// The masker for what is saved now: built again only when the store file changes, so a wait
/// that checks every message on a busy topic does not read and parse the store each time.
fn masker() -> std::sync::Arc<Masker> {
    use std::sync::Arc;
    /// the store file's modified time and length, and the masker built from it
    type Built = (u64, Option<std::time::SystemTime>, u64, Arc<Masker>);
    static CACHE: Lazy<Mutex<Option<Built>>> = Lazy::new(|| Mutex::new(None));
    let meta = std::fs::metadata(super::store::file()).ok();
    // this process's writes, and the file's time and size for an edit made elsewhere
    let stamp = (
        super::store::WRITES.load(std::sync::atomic::Ordering::SeqCst),
        meta.as_ref().and_then(|m| m.modified().ok()),
        meta.as_ref().map_or(0, |m| m.len()),
    );
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((w, t, len, m)) = cache.as_ref() {
        if (*w, *t, *len) == stamp {
            return m.clone();
        }
    }
    let m = Arc::new(Masker::new(&known_secrets()));
    *cache = Some((stamp.0, stamp.1, stamp.2, m.clone()));
    m
}

/// `v` as the assistant may read it: every saved secret masked wherever it appears (keys too),
/// fields with credential names blanked, and, inside text that is itself JSON (a body, a payload,
/// a value), those fields' values masked too. The text is masked as written, never parsed and
/// written back, so numbers keep every digit.
pub fn mask_for_ai(v: Value) -> Value {
    mask_with(v, &masker(), false)
}

/// `text` as the assistant may read it (see [`mask_for_ai`]).
pub fn mask_text_for_ai(text: &str) -> String {
    mask_string(text, &masker(), false)
}

/// Notes the user and the assistant wrote (tasks, memory, summaries, the inbox) as the assistant
/// reads them: every saved secret, a token after `Bearer`, a JWT and a URL's password masked as
/// anywhere, but after a credential's name (`token:`, `secret =`) only a value shaped like a
/// secret. A note names settings and talks about tokens (`token: REQUEST_SIGNING.verify.requesters`,
/// `access token: rotated daily`); masked like data, it would stop making sense.
pub fn mask_notes_for_ai(v: Value) -> Value {
    mask_with(v, &masker(), true)
}

/// `text` as [`mask_notes_for_ai`] reads it.
pub fn mask_notes_text_for_ai(text: &str) -> String {
    mask_string(text, &masker(), true)
}

/// The first part of a note that would be masked, and why: what the user sees when memory turns
/// text down as a secret.
pub fn secret_in_note(text: &str) -> Option<String> {
    let masked = mask_string(text, &masker(), true);
    if masked == text {
        return None;
    }
    // the stretch that differs, widened to whole words, with a few words of what came before
    let start = text
        .bytes()
        .zip(masked.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let tail = text
        .bytes()
        .rev()
        .zip(masked.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let end = text.len().saturating_sub(tail).max(start);
    let mut from = text[..start]
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    from = text[..from]
        .trim_end()
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    let mut to = end;
    while to < text.len() && !text.is_char_boundary(to) {
        to += 1;
    }
    let around = &text[from..to];
    let shown: String = around.chars().take(60).collect();
    // the secret itself is not repeated: only its name and its first characters
    let hidden = mask_string(&shown, &masker(), true);
    Some(hidden)
}

/// Whether an item of a flat list reads as a field's name holding a credential (`password` in a
/// Redis hash), not a line of text that happens to end in such a word (a log line).
fn field_name_like(item: &str) -> bool {
    item.len() <= 64 && !item.contains(char::is_whitespace) && credential_field(item)
}

/// Whether a value after a credential's name is shaped like a secret, rather than a word, a
/// setting's name or a placeholder: long, or letters and digits mixed, or base64 or hex.
fn secret_shaped(v: &str) -> bool {
    let v = v.trim();
    let placeholder = (v.starts_with("{{") && v.ends_with("}}"))
        || (v.starts_with('<') && v.ends_with('>'))
        || v.starts_with("${")
        || v.chars().all(|c| "*•x.X-_".contains(c));
    if placeholder {
        return false;
    }
    // a setting's or a constant's name: words joined by `.`, `_`, `-` or `/`, no digits
    let name_like = v
        .chars()
        .all(|c| c.is_ascii_alphabetic() || "._-/".contains(c));
    if name_like {
        return v.len() >= 32 && !v.contains(['.', '_', '/', '-']);
    }
    let letters = v.chars().any(|c| c.is_ascii_alphabetic());
    let digits = v.chars().any(|c| c.is_ascii_digit());
    let b64 = v.len() >= 16
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c));
    (v.len() >= 6 && letters && digits) || v.len() >= 24 || b64
}

fn mask_with(v: Value, m: &Masker, notes: bool) -> Value {
    let blanks = |v: &Value| match v {
        Value::String(s) => !notes || secret_shaped(s),
        Value::Number(_) => !notes,
        _ => false,
    };
    match v {
        Value::String(s) => Value::String(mask_string(&s, m, notes)),
        Value::Array(a) => {
            // a flat list of fields and values (a Redis hash as HGETALL gives it): a value after a
            // credential's name, field and value taken in pairs, is blanked as in an object
            let blank: Vec<bool> = (0..a.len())
                .map(|i| {
                    i % 2 == 1 && a[i - 1].as_str().is_some_and(field_name_like) && blanks(&a[i])
                })
                .collect();
            Value::Array(
                a.into_iter()
                    .zip(blank)
                    .map(|(v, b)| {
                        if b {
                            json!(MASK)
                        } else {
                            mask_with(v, m, notes)
                        }
                    })
                    .collect(),
            )
        }
        Value::Object(o) => {
            // a Kubernetes Secret read as JSON: its data's keys are the user's own names
            let secret = o.get("kind").and_then(Value::as_str) == Some("Secret");
            let mut out = serde_json::Map::new();
            for (k, v) in o {
                if secret && (k == "data" || k == "stringData") && v.is_object() {
                    let data = v.as_object().into_iter().flatten();
                    let masked = data.map(|(k, _)| (m.mask(k), json!(MASK))).collect();
                    out.insert(k, Value::Object(masked));
                    continue;
                }
                let blank = credential_field(&k) && blanks(&v);
                let v = if blank {
                    json!(MASK)
                } else {
                    mask_with(v, m, notes)
                };
                // a key can be a value too (results by URL: `https://h/health?token=…`), so what
                // is shaped like a credential in it is masked as in any text; two keys masked
                // alike stay two
                let base = m.mask(&k);
                // a field name is short and plain: only what could hold a value is looked at
                let base = if base.len() >= 20 || base.contains([':', '=', '@', '/', ' ']) {
                    credentials_in(&base, notes)
                } else {
                    base
                };
                let mut key = base.clone();
                let mut n = 2;
                while out.contains_key(&key) {
                    key = format!("{base} ({n})");
                    n += 1;
                }
                out.insert(key, v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn mask_string(s: &str, m: &Masker, notes: bool) -> String {
    let mut fields = Vec::new();
    embedded_json_fields(s, &mut fields);
    if notes {
        fields.retain(|f| secret_shaped(f));
    }
    let masked = if fields.is_empty() {
        m.mask(s)
    } else {
        m.mask(&Masker::new(&fields).mask(s))
    };
    credentials_in(&masked, notes)
}

#[cfg(test)]
fn credentials_in_text(text: &str) -> String {
    credentials_in(text, false)
}

/// `text` with the values under `data:` and `stringData:` masked when it is a Kubernetes Secret
/// as YAML (`kubectl get secret -o yaml`): its keys are the user's own names, so the credential
/// names the rest goes by do not catch them. Other text is given back as it is.
fn secret_data_in_yaml(text: &str) -> std::borrow::Cow<'_, str> {
    static KIND: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r"(?m)^\s*kind:\s*Secret\s*$").expect("compiles"));
    if !KIND.is_match(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut out = Vec::new();
    // the indentation of the `data:` line whose block is being read
    let mut block: Option<usize> = None;
    for line in text.split('\n') {
        let body = line.trim();
        if let Some(at) = block {
            if body.is_empty() || indent(line) > at {
                // `key: value` keeps its key; a line of a multi-line value goes whole
                let masked = match body.split_once(':') {
                    Some((k, v))
                        if !k.contains(' ')
                            && !v.trim().is_empty()
                            && !matches!(v.trim(), "|" | ">" | "|-" | ">-") =>
                    {
                        format!("{}{k}: {MASK}", &line[..indent(line)])
                    }
                    Some((k, _)) if !k.contains(' ') => line.to_owned(),
                    _ if body.is_empty() => line.to_owned(),
                    _ => format!("{}{MASK}", &line[..indent(line)]),
                };
                out.push(masked);
                continue;
            }
            block = None;
        }
        let key = body.trim_start_matches("- ");
        if matches!(key, "data:" | "stringData:") {
            block = Some(indent(line) + (body.len() - key.len()));
        }
        out.push(line.to_owned());
    }
    std::borrow::Cow::Owned(out.join("\n"))
}

/// `text` with what is shaped like a credential masked, whether or not Conduit knows it: the
/// token after `Bearer`/`Basic`/`Token`, a JWT, the value after a credential-named key
/// (`password=…`, `api_key: …`, `"secret": "…"`), a URL's password, a cookie's values. For text
/// from elsewhere (a log line, a command's output) that holds secrets Conduit never saved. With
/// `notes`, a value after a credential's name only when shaped like one ([`secret_shaped`]).
fn credentials_in(text: &str, notes: bool) -> String {
    static SCHEME: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)\b(bearer|basic|digest|token)(\s+)([A-Za-z0-9._~+/=-]{8,})")
            .expect("compiles")
    });
    static JWT: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}")
            .expect("compiles")
    });
    static KEY_VALUE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(
            r#"([A-Za-z0-9_.-]{2,40})(["']?[ \t]*[:=][ \t]*)(?:"([^"]*)"|'([^']*)'|([^\s;&"'{}]+))"#,
        )
        .expect("compiles")
    });
    static USERINFO: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r"(://[^\s/:@]+:)[^\s/@]+@").expect("compiles"));
    static COOKIE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)\b((?:set-)?cookie\s*:\s*)((?:[^=;\s]+=[^;\s]*;?\s*)+)")
            .expect("compiles")
    });
    // a private key block, its BEGIN and END lines kept (to its end, when the text is cut there)
    static PEM: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(
            r"(-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----)(?s:.*?)(-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
        )
        .expect("compiles")
    });
    // tokens that say what they are by their prefix, wherever they stand: AWS access key ids,
    // GitHub, GitLab, Slack, OpenAI and Anthropic, Stripe, Google API, npm and SendGrid keys, a
    // Slack webhook's path
    static PREFIXED: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(concat!(
            r"\b(?:A3T[A-Z0-9]|AKIA|ASIA|AGPA|AIDA|AROA|ANPA|ANVA|AIPA)[A-Z0-9]{16}\b",
            r"|\bgh[pousr]_[A-Za-z0-9]{30,}\b|\bgithub_pat_[A-Za-z0-9_]{30,}",
            r"|\bgl(?:pat|dt|rt|ptt|cbt|ft|oas)-[A-Za-z0-9_-]{20,}",
            r"|\bxox[abposre]-[A-Za-z0-9-]{10,}|\bxapp-[A-Za-z0-9-]{10,}",
            r"|\bsk-(?:proj-|ant-[a-z0-9]+-|svcacct-)?[A-Za-z0-9_-]{20,}",
            r"|\b[rsp]k_(?:live|test)_[A-Za-z0-9]{16,}|\bwhsec_[A-Za-z0-9]{20,}",
            r"|\bAIza[0-9A-Za-z_-]{35}|\bnpm_[A-Za-z0-9]{36}\b",
            r"|\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}",
            r"|hooks\.slack\.com/services/[A-Za-z0-9/_-]+",
        ))
        .expect("compiles")
    });
    let t = PEM.replace_all(text, |c: &regex::Captures| {
        format!("{}\n{MASK}\n{}", &c[1], c.get(2).map_or("", |m| m.as_str()))
    });
    let t = PREFIXED.replace_all(&t, MASK);
    let t = secret_data_in_yaml(&t);
    // a token after the scheme, not a word: `basic authentication is off` stays
    let t = SCHEME.replace_all(&t, |c: &regex::Captures| {
        let tok = &c[3];
        if tok
            .chars()
            .any(|ch| ch.is_ascii_digit() || "._~+/=-".contains(ch))
            || tok.len() >= 20
        {
            format!("{}{}{MASK}", &c[1], &c[2])
        } else {
            c[0].to_owned()
        }
    });
    let t = JWT.replace_all(&t, MASK);
    let t = USERINFO.replace_all(&t, format!("${{1}}{MASK}@"));
    // each cookie's value, its name and attributes kept
    let t = COOKIE.replace_all(&t, |c: &regex::Captures| {
        let pairs = c[2]
            .split_inclusive(';')
            .map(|p| match p.split_once('=') {
                Some((name, rest)) => {
                    let tail = &rest[rest.trim_end_matches([';', ' ']).len()..];
                    format!("{name}={MASK}{tail}")
                }
                None => p.to_owned(),
            })
            .collect::<String>();
        format!("{}{pairs}", &c[1])
    });
    KEY_VALUE
        .replace_all(&t, |c: &regex::Captures| {
            // quoted: to the closing quote; plain: to the next space, `;` or `&`
            let (value, shown) = match (c.get(3), c.get(4), c.get(5)) {
                (Some(v), _, _) => (v.as_str(), format!("\"{MASK}\"")),
                (_, Some(v), _) => (v.as_str(), format!("'{MASK}'")),
                (_, _, Some(v)) => (v.as_str(), MASK.to_owned()),
                _ => return c[0].to_owned(),
            };
            if credential_field(&c[1])
                && value != MASK
                && !value.is_empty()
                && (!notes || secret_shaped(value))
            {
                format!("{}{}{shown}", &c[1], &c[2])
            } else {
                // not a credential's name, but its value may hold one (`msg: password=…`); the
                // value is shorter than the match, so this ends
                let inner = credentials_in(value, notes);
                if inner == value {
                    c[0].to_owned()
                } else {
                    let at = value.as_ptr() as usize - c[0].as_ptr() as usize;
                    format!("{}{inner}{}", &c[0][..at], &c[0][at + value.len()..])
                }
            }
        })
        .into_owned()
}

/// The values of credential-named fields in every JSON object or array inside `s`: the whole
/// text, one per line (NDJSON, a log), or one inside a line (`body={"password":…}`). Looks at the
/// first megabyte, and tries at most a thousand starts, so a large text stays quick.
fn embedded_json_fields(s: &str, out: &mut Vec<String>) {
    let limit = s.len().min(1 << 20);
    let mut tries = 0;
    let mut i = 0;
    while i < limit && tries < 1000 {
        let Some(off) = s[i..limit].find(['{', '[']) else {
            break;
        };
        let start = i + off;
        tries += 1;
        let mut stream = serde_json::Deserializer::from_str(&s[start..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(v)) => {
                fields_to_mask(&v, out);
                i = start + stream.byte_offset().max(1);
            }
            _ => i = start + 1,
        }
    }
}

/// The values of credential-named fields in `v`, at any depth, as written and as written inside
/// JSON text.
fn fields_to_mask(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            // a Kubernetes Secret (`kubectl get secret -o json`): every value of its data, whatever
            // the keys are called
            if o.get("kind").and_then(Value::as_str) == Some("Secret") {
                for data in ["data", "stringData"] {
                    for v in o
                        .get(data)
                        .and_then(Value::as_object)
                        .into_iter()
                        .flat_map(|d| d.values())
                    {
                        if let Some(s) = v.as_str().filter(|s| !s.trim().is_empty()) {
                            out.push(s.to_owned());
                            out.push(json_escaped(s));
                        }
                    }
                }
            }
            for (k, v) in o {
                match v {
                    Value::String(s) if credential_field(k) && !s.trim().is_empty() => {
                        out.push(s.clone());
                        out.push(json_escaped(s));
                    }
                    Value::Number(n) if credential_field(k) => out.push(n.to_string()),
                    // JSON kept as a string inside JSON (a Secret's `last-applied-configuration`
                    // annotation under `-o json`): its fields are written escaped once more
                    Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
                        if let Ok(inner) = serde_json::from_str::<Value>(s) {
                            let mut found = Vec::new();
                            fields_to_mask(&inner, &mut found);
                            for f in found {
                                out.push(json_escaped(&f));
                                out.push(f);
                            }
                        }
                    }
                    _ => fields_to_mask(v, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| fields_to_mask(v, out)),
        _ => {}
    }
}

/// `s` as it stands inside a JSON string, without the quotes.
fn json_escaped(s: &str) -> String {
    let escaped = serde_json::to_string(s).unwrap_or_default();
    escaped[1..escaped.len() - 1].to_owned()
}

/// Whether any text in `v` contains `needle`: how a wait matches what it waits for, on what the
/// assistant would read, so a guess cannot find out a masked value one character at a time.
pub fn has_text(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Array(a) => a.iter().any(|v| has_text(v, needle)),
        Value::Object(o) => o
            .iter()
            .any(|(k, v)| k.contains(needle) || has_text(v, needle)),
        Value::Number(n) => n.to_string().contains(needle),
        _ => false,
    }
}

/// A value the user saved as plain, as the assistant may see it in `connections`: secrets it
/// carries masked, along with what looks like a credential in it (a URL's user and password, a
/// query value with a credential name, a long token in a path such as a webhook's).
fn scrub_shown(value: &str, m: &Masker) -> String {
    let mut out = m.mask(value);
    // a URL's user and password taken out; one the parser does not read (`jdbc:…`, no scheme)
    // keeps its user with the password masked
    if let Ok(mut u) = url::Url::parse(&out) {
        if u.has_host() && (!u.username().is_empty() || u.password().is_some()) {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            out = u.to_string();
        }
    }
    if let Some(pw) = userinfo_password(&out, false) {
        out = out.replacen(&format!(":{pw}@"), &format!(":{MASK}@"), 1);
    }
    if let Some((head, query)) = out.split_once('?') {
        let masked: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, _)) if credential_field(k) => format!("{k}={MASK}"),
                _ => pair.to_owned(),
            })
            .collect();
        out = format!("{head}?{}", masked.join("&"));
    }
    // a run of 20 or more letters and digits with both in it reads as a token
    let mut shown = String::with_capacity(out.len());
    let mut run = String::new();
    let flush = |run: &mut String, shown: &mut String| {
        let token = run.chars().count() >= 20
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic());
        shown.push_str(if token { MASK } else { run.as_str() });
        run.clear();
    };
    for c in out.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=') {
            run.push(c);
        } else {
            flush(&mut run, &mut shown);
            shown.push(c);
        }
    }
    flush(&mut run, &mut shown);
    shown
}

/// What the assistant may read, panel by panel: how many are saved, and how many of those it may
/// read (the overview says when it may read nothing at all).
pub fn readable_counts() -> Value {
    let count = |keys: &[&str]| {
        let all: Vec<Value> = keys.iter().flat_map(|k| saved_list(k)).collect();
        json!({ "saved": all.len(), "readable": all.iter().filter(|c| c["aiRead"] == true).count() })
    };
    json!({
        "db": count(&[DB_CONNS]),
        "redis": count(&[REDIS_CONNS]),
        "kafka": count(&[KAFKA_CONNS]),
        "pulsar": count(&[PULSAR_CONNS]),
        "logs": count(&[LOG_SOURCES]),
        "metrics": count(&[METRICS_SOURCES]),
        "config": count(&[CONFIG_SOURCES]),
        "deploy": count(&[DEPLOY_TARGETS, CI_SOURCES]),
    })
}

/// Everything the assistant may know about what the user saved: names, kinds, and whether it
/// may read through each; never a URL, a password or a secret value.
pub fn connections() -> Value {
    let list = |key: &str, extra: &dyn Fn(&Value) -> Value| -> Vec<Value> {
        saved_list(key)
            .iter()
            .map(|c| {
                let mut o = json!({ "name": c["name"], "aiCanRead": c["aiRead"] == true });
                if let (Value::Object(o), Value::Object(e)) = (&mut o, extra(c)) {
                    o.extend(e);
                }
                o
            })
            .collect()
    };
    let none = |_: &Value| json!({});
    let secrets = masker();
    let envs = saved(ENVS).unwrap_or(Value::Null);
    let env_list: Vec<Value> = envs["envs"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    let vars: Vec<Value> = e["vars"]
                        .as_array()
                        .map(|vs| {
                            vs.iter()
                                .filter(|v| v["name"].is_string())
                                .map(|v| match shown_value(v, &secrets) {
                                    Some(value) => json!({ "name": v["name"], "value": value }),
                                    None => json!({ "name": v["name"], "secret": true }),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({ "name": e["name"], "vars": vars })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "databases": list(DB_CONNS, &|c| json!({ "driver": c["driver"] })),
        "redis": list(REDIS_CONNS, &none),
        "kafka": list(KAFKA_CONNS, &none),
        "pulsar": list(PULSAR_CONNS, &none),
        // a source's kind only: a file's path or a command's values stay with the user
        "logs": list(LOG_SOURCES, &|c| json!({ "kind": c["kind"] })),
        "config": list(CONFIG_SOURCES, &|c| json!({ "kind": c["kind"] })),
        "metrics": list(METRICS_SOURCES, &|c| json!({ "kind": c["kind"] })),
        // where a Deployment is, only for the targets the user lets it read; the kubeconfig's
        // path stays with the user
        "deploy": list(DEPLOY_TARGETS, &|c| if c["aiRead"] == true {
            json!({ "context": c["context"], "namespace": c["namespace"], "deployment": c["deployment"] })
        } else {
            json!({})
        }),
        // a pipeline source's provider (and its project, when it may read it); never its URL or token
        "ci": list(CI_SOURCES, &|c| if c["aiRead"] == true {
            json!({ "provider": c["provider"], "project": c["project"] })
        } else {
            json!({ "provider": c["provider"] })
        }),
        // a recipe's name and the variables it takes, not its steps' keys
        "recipes": saved_list(RECIPES)
            .iter()
            .map(|r| json!({
                "name": r["name"],
                "aiCanRun": r["aiRun"] == true,
                "vars": r["draft"]["vars"].as_array().map(|vs| vs.iter().filter(|v| v["secret"] != true).filter_map(|v| v["name"].as_str()).collect::<Vec<_>>()).unwrap_or_default(),
            }))
            .collect::<Vec<_>>(),
        // never the command itself: it may carry a token
        "commands": saved_list(COMMANDS)
            .iter()
            .map(|c| {
                let mut v = json!({
                    "name": c["name"],
                    "description": scrub_shown(c["description"].as_str().unwrap_or_default(), &secrets),
                    "params": super::commands::placeholders(c["command"].as_str().unwrap_or_default()),
                    "aiCanRun": ai_can_run(c),
                });
                // the parameters the user lets it give a local path in; others refuse one
                if c["pathParams"].as_array().is_some_and(|p| !p.is_empty()) {
                    v["pathParams"] = c["pathParams"].clone();
                }
                v
            })
            .collect::<Vec<_>>(),
        "webhook": {
            "aiCanRead": webhook_readable().is_ok(),
            "captureUrl": super::receiver_port().ok().map(|p| format!("http://localhost:{p}/api/webhook/in/")),
        },
        "environments": { "active": envs["active"], "list": env_list },
    })
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn credentials_in_text(text: &str) -> String {
        super::credentials_in_text(text)
    }
    pub fn userinfo_password(s: &str) {
        let _ = super::userinfo_password(s, true);
        let _ = super::userinfo_password(s, false);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn notes_keep_setting_names_and_talk_of_tokens_and_lose_real_values() {
        let m = Masker::new(&["SAVED-s3cret".to_string()]);
        let note = |t: &str| mask_string(t, &m, true);
        // a setting's name, a placeholder, prose about tokens: kept
        for t in [
            "token: REQUEST_SIGNING.verify.requesters",
            "auth: REQUEST_SIGNING.verify.requesters must list promotion",
            "access token: rotated daily",
            "LOG_FILTER=info,promotion=debug",
            "secret: {{api_key}}",
            "password: <ask the user>",
        ] {
            assert_eq!(note(t), t, "{t}");
        }
        // values shaped like secrets, a saved secret, a JWT: masked
        for (t, gone) in [
            ("password: hunter2", "hunter2"),
            ("token=9f8e7d6c5b4a39281706", "9f8e7d6c5b4a39281706"),
            ("uses SAVED-s3cret for it", "SAVED-s3cret"),
            (
                "Authorization: Bearer abcdefghij0123456789",
                "abcdefghij0123456789",
            ),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJl",
                "eyJhbGciOiJIUzI1NiJ9",
            ),
        ] {
            assert!(!note(t).contains(gone), "{t} -> {}", note(t));
        }
        // data stays strict: a log line's `token: anything` is masked
        assert_eq!(mask_string("token: rotated", &m, false), "token: •••");
    }

    #[test]
    fn a_note_turned_down_as_a_secret_says_which_part_without_repeating_it() {
        assert_eq!(
            secret_in_note("token: REQUEST_SIGNING.verify.requesters"),
            None
        );
        let part =
            secret_in_note("Login for UAT: user admin, password: hunter2x, then open the page")
                .unwrap();
        assert!(
            part.contains("password") && !part.contains("hunter2x"),
            "{part}"
        );
    }

    #[test]
    fn a_name_in_another_case_finds_a_connection_only_when_it_is_the_only_one() {
        let list = |names: &[&str]| {
            names
                .iter()
                .map(|n| json!({ "name": n }))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            named(list(&["prod", "stage"]), "Prod ").unwrap()["name"],
            "prod"
        );
        assert_eq!(
            named(list(&["prod", "Prod"]), "Prod").unwrap()["name"],
            "Prod"
        );
        assert!(
            named(list(&["prod", "PROD"]), "Prod").is_none(),
            "two to guess between"
        );
        assert!(named(list(&["prod"]), "dev").is_none());
    }

    #[test]
    fn a_prepared_item_is_opened_by_the_first_window_that_takes_it_only() {
        WINDOWS.fetch_add(1, Ordering::SeqCst);
        let id = prepare("http", json!({})).unwrap();
        WINDOWS.fetch_sub(1, Ordering::SeqCst);
        // waiting for a window that connects later
        assert!(UNTAKEN.lock().unwrap().iter().any(|(_, e)| e["id"] == id));
        assert!(take(&id));
        assert!(!take(&id), "a second window does not open it again");
        assert!(!take("never-prepared"));
    }

    #[test]
    fn a_hash_as_a_flat_list_has_its_credential_values_blanked() {
        let v = mask_with(
            json!(["name", "ann", "password", "hunter2-not-saved", "age", "41"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v, json!(["name", "ann", "password", MASK, "age", "41"]));
        // a credential's name as a value is no field name: what follows it is a field again
        let v = mask_with(
            json!(["kind", "password", "password", "x1y2z3w4"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v, json!(["kind", "password", "password", MASK]));
        // lines of a log are no hash: a line ending in such a word leaves the next one whole
        let v = mask_with(
            json!(["12:00 rotated the access token", "12:01 listening on :8080"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v[1], "12:01 listening on :8080");
    }

    use proptest::prelude::*;

    /// `secret` as `how` writes it: as is, URL-encoded, base64 after a short prefix (as in
    /// `Basic base64(user:pass)`), base64url, inside a JSON string, or hex.
    fn encode(secret: &str, how: usize, prefix: &str) -> String {
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        use base64::Engine;
        match how {
            0 => secret.to_owned(),
            1 => url::form_urlencoded::byte_serialize(secret.as_bytes()).collect(),
            2 => STANDARD.encode(format!("{prefix}{secret}")),
            3 => URL_SAFE_NO_PAD.encode(secret),
            4 => serde_json::to_string(secret).unwrap(),
            5 => secret.bytes().map(|b| format!("{b:02x}")).collect(),
            _ => secret.bytes().map(|b| format!("{b:02X}")).collect(),
        }
    }

    /// Whether any word of `text` reads back as `secret`: as is, URL-decoded, base64 or
    /// base64url decoded, or hex decoded.
    fn reveals(text: &str, secret: &str) -> bool {
        use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
        use base64::Engine;
        if text.contains(secret) {
            return true;
        }
        text.split(|c: char| c.is_whitespace() || c == '•')
            .any(|w| {
                let w = w.trim_matches('"');
                let url: String = url::form_urlencoded::parse(format!("x={w}").as_bytes())
                    .map(|(_, v)| v.into_owned())
                    .collect();
                let b64 = |e: &base64::engine::GeneralPurpose| {
                    e.decode(w.trim_end_matches('='))
                        .map(|b| String::from_utf8_lossy(&b).contains(secret))
                        .unwrap_or(false)
                };
                let hex = (0..w.len() / 2)
                    .map(|i| {
                        w.get(2 * i..2 * i + 2)
                            .and_then(|h| u8::from_str_radix(h, 16).ok())
                    })
                    .collect::<Option<Vec<u8>>>()
                    .is_some_and(|b| String::from_utf8_lossy(&b).contains(secret));
                url.contains(secret) || b64(&STANDARD_NO_PAD) || b64(&URL_SAFE_NO_PAD) || hex
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 1500, ..ProptestConfig::default() })]

        #[test]
        fn a_secret_never_reads_back_from_what_the_assistant_gets(
            secret in "[A-Za-z0-9!#%&()*+,./:;<=>?@_~-]{8,24}",
            how in 0usize..7,
            prefix in prop::sample::select(vec!["", "u:", "ab:", "user:"]),
            before in "[a-z =:{,]{0,20}",
            after in "[a-z =:},]{0,20}",
        ) {
            let text = format!("{before} {} {after}", encode(&secret, how, prefix));
            let shown = Masker::new(std::slice::from_ref(&secret)).mask(&text);
            prop_assert!(!reveals(&shown, &secret), "{secret:?} as {how} in {text:?} became {shown:?}");
        }

        #[test]
        fn masking_never_panics(text in "\\PC{0,300}", secrets in prop::collection::vec("\\PC{0,12}", 0..4)) {
            let m = Masker::new(&secrets);
            let _ = m.mask(&text);
            let _ = mask_string(&text, &m, false);
            let _ = scrub_shown(&text, &m);
        }
    }

    use super::*;

    #[test]
    fn ordinary_names_and_short_settings_are_not_secrets() {
        for name in [
            "password",
            "api_key",
            "accessToken",
            "X-Auth-Token",
            "client_secret",
            "apikey",
            "sessionToken",
            "Authorization",
            "REDIS_PW",
            "user_pin",
            "SALT",
            "pepper",
            "hmacKey",
            "SENTRY_DSN",
        ] {
            assert!(credential_field(name), "{name}");
        }
        for name in [
            "credit",
            "credit_limit",
            "passenger",
            "author_id",
            "author",
            "key",
            "session_count",
            "authType",
            "数量",
            "keyword",
            "token_count",
            "pinned",
            "dsn_host",
            "salt_rounds",
        ] {
            assert!(!credential_field(name), "{name}");
        }
        let saved = json!({ "envs": [{ "name": "dev", "vars": [
            { "name": "author", "value": "jiewei" },
            { "name": "sessionTimeout", "value": "3600" },
            { "name": "cacheKeyPrefix", "value": "user" },
            { "name": "环境", "value": "staging" },
            { "name": "token", "value": "short" },
            { "name": "mail", "value": "mailto:alice@example.com" },
            { "name": "image", "value": "node:20-alpine@sha256:abc" },
        ]}]});
        let mut out = Vec::new();
        collect_secrets(&saved, &mut out);
        assert!(out.is_empty(), "{out:?}");
        // a short marked secret (the user's own mark, as in the window) is masked as a word,
        // never inside one
        let m = Masker::new(&["user".to_string()]);
        assert_eq!(m.mask("username user"), format!("username {MASK}"));
    }

    #[test]
    fn what_connections_hides_is_masked_everywhere() {
        let saved = json!({ "envs": [{ "name": "dev", "vars": [
            { "name": "STRIPE_KEY", "value": "sk_live_abcdefgh" },
            { "name": "Pаssword", "value": "cyrillic-pw-1" },
            { "name": "HEADER", "value": "Bearer hb-token-1" },
            { "name": "DSN", "value": "u:dsn-pw-1@h:5432/db" },
            { "name": "HOOK", "value": "https://h/services/T0/B0/abcdefghij0123456789xyz" },
            { "name": "SIGNED", "value": "https://h/x?sig=qs-sig-1&page=2" },
        ]}]});
        let mut found = Vec::new();
        collect_secrets(&saved, &mut found);
        let m = Masker::new(&found);
        let out = m.mask("sk_live_abcdefgh cyrillic-pw-1 hb-token-1 dsn-pw-1 abcdefghij0123456789xyz qs-sig-1 page=2");
        assert_eq!(out.matches(MASK).count(), 6, "{out}");
        assert!(out.ends_with("page=2"));
    }

    #[test]
    fn credential_fields_in_json_inside_text_are_masked() {
        let m = Masker::new(&["p\"ss-word".to_string()]);
        let ndjson = "{\"level\":\"info\"}\n{\"password\":\"nd-pw-1\"}\nINFO body={\"token\":\"line-tok-1\"} done";
        let shown = mask_string(ndjson, &m, false);
        assert!(
            !shown.contains("nd-pw-1") && !shown.contains("line-tok-1"),
            "{shown}"
        );
        // a marked secret as it is written inside a JSON string
        assert!(!mask_string(r#"{"echo":"p\"ss-word"}"#, &m, false).contains("ss-word"));
        // and as hex
        assert_eq!(m.mask("x 702273732d776f7264 y"), format!("x {MASK} y"));
    }

    #[test]
    fn a_short_secret_inside_basic_auth_is_masked() {
        use base64::Engine;
        let m = Masker::new(&["wxyz".to_string()]);
        let b = base64::engine::general_purpose::STANDARD.encode("user:wxyz");
        assert_eq!(
            m.mask(&format!("Authorization: Basic {b}")),
            format!("Authorization: Basic {MASK}")
        );
        let other = base64::engine::general_purpose::STANDARD.encode("user:open");
        assert!(m.mask(&format!("Basic {other}")).contains(&other));
    }

    #[test]
    fn credentials_in_text_from_elsewhere_are_masked() {
        let line = "auth=Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl password=hunter2pw postgres://u:dbpw-99@h/db set-cookie: sid=abc123; Path=/ api_key: \"k-123456\" level=info token_count=5";
        let shown = credentials_in_text(line);
        for leak in ["eyJhbGci", "hunter2pw", "dbpw-99", "abc123", "k-123456"] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            shown.contains("level=info") && shown.contains("token_count=5"),
            "{shown}"
        );
    }

    #[test]
    fn well_known_tokens_private_keys_and_secret_data_are_masked() {
        // what a command or a log prints: tokens known by their prefix, under no credential name
        let leaks = [
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "glpat-abcdefghij0123456789",
            "xoxb-1234567890-abcdefghij",
            "sk-proj-abcdefghijklmnopqrstuvwx",
        ];
        let text = format!(
            "found {} and {}\nalso {} / {} {} {}",
            leaks[0], leaks[1], leaks[2], leaks[3], leaks[4], leaks[5]
        );
        let shown = credentials_in_text(&text);
        for leak in leaks {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(shown.starts_with("found "), "{shown}");

        let pem = "key:\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\nQyNTUxOQAAACB\n-----END OPENSSH PRIVATE KEY-----\ndone";
        let shown = credentials_in_text(pem);
        assert!(
            !shown.contains("b3BlbnNzaC1rZXktdjEAAAA") && !shown.contains("QyNTUxOQAAACB"),
            "{shown}"
        );
        assert!(
            shown.contains("-----END OPENSSH PRIVATE KEY-----") && shown.ends_with("done"),
            "{shown}"
        );
        // cut before its end: masked to the end
        let cut = credentials_in_text("-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA");
        assert!(!cut.contains("MIIEpAIBAAKCAQEA"), "{cut}");

        let yaml = "apiVersion: v1\ndata:\n  db-url: cG9zdGdyZXM6Ly91OnBAaC9k\n  plain: aGVsbG8=\nkind: Secret\nmetadata:\n  name: app\nstringData:\n  cert: |\n    MIIBszCCAVmgAwIBAgIU\n";
        let shown = credentials_in_text(yaml);
        for leak in [
            "cG9zdGdyZXM6Ly91OnBAaC9k",
            "aGVsbG8=",
            "MIIBszCCAVmgAwIBAgIU",
        ] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            shown.contains("  db-url: ") && shown.contains("  name: app"),
            "{shown}"
        );
        // a ConfigMap keeps its data
        let cm = "data:\n  mode: fast\nkind: ConfigMap\n";
        assert_eq!(credentials_in_text(cm), cm);

        let json = r#"{"kind":"Secret","data":{"db-url":"cG9zdGdyZXM6Ly91OnBAaC9k"}}"#;
        let m = Masker::new(&[]);
        assert!(!mask_string(json, &m, false).contains("cG9zdGdyZXM6Ly91OnBAaC9k"));
    }

    #[test]
    fn a_secrets_last_applied_annotation_is_masked_too() {
        // `kubectl get secret app -o yaml` for a Secret made with `kubectl apply`: the annotation
        // repeats the data (or the stringData in clear) as one line of JSON
        let yaml = "apiVersion: v1\ndata:\n  db-url: cG9zdGdyZXM6Ly91OnBAaC9kYg==\nkind: Secret\nmetadata:\n  annotations:\n    kubectl.kubernetes.io/last-applied-configuration: |\n      {\"apiVersion\":\"v1\",\"data\":{\"db-url\":\"cG9zdGdyZXM6Ly91OnBAaC9kYg==\"},\"kind\":\"Secret\",\"metadata\":{\"annotations\":{},\"name\":\"app\",\"namespace\":\"default\"},\"stringData\":{\"api-host\":\"zq-plain-value-77\"},\"type\":\"Opaque\"}\n  creationTimestamp: \"2026-12-01T10:00:00Z\"\n  name: app\n  namespace: default\ntype: Opaque\n";
        // the same Secret as `-o json` writes it: the annotation is an escaped JSON string
        let json = r#"{"apiVersion":"v1","data":{"db-url":"cG9zdGdyZXM6Ly91OnBAaC9kYg=="},"kind":"Secret","metadata":{"annotations":{"kubectl.kubernetes.io/last-applied-configuration":"{\"apiVersion\":\"v1\",\"data\":{\"db-url\":\"cG9zdGdyZXM6Ly91OnBAaC9kYg==\"},\"kind\":\"Secret\",\"stringData\":{\"api-host\":\"zq-plain-value-77\"}}\n"},"name":"app"},"type":"Opaque"}"#;
        let m = Masker::new(&[]);
        for text in [yaml, json] {
            for shown in [
                mask_string(text, &m, false),
                mask_with(json!({ "stdout": text }), &m, false)["stdout"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            ] {
                for leak in ["cG9zdGdyZXM6Ly91OnBAaC9kYg==", "zq-plain-value-77"] {
                    assert!(!shown.contains(leak), "{leak} in {shown}");
                }
                assert!(
                    shown.contains("\"name\"") || shown.contains("name:"),
                    "{shown}"
                );
            }
        }
        // read as JSON, not text
        let parsed = mask_with(serde_json::from_str(json).unwrap(), &m, false).to_string();
        for leak in ["cG9zdGdyZXM6Ly91OnBAaC9kYg==", "zq-plain-value-77"] {
            assert!(!parsed.contains(leak), "{leak} in {parsed}");
        }
    }

    #[test]
    fn a_result_too_large_is_shortened_by_parts_and_stays_json() {
        let max = RESULT_BODY_MAX;
        let fits = |v: &Value| v.to_string().len() <= max;
        // rows: the first ones kept, the rest of the answer whole
        let rows: Vec<Value> = (0..5000)
            .map(|i| json!({ "id": i, "name": format!("row {i}") }))
            .collect();
        let v = fit_json(
            json!({ "ok": true, "columns": ["id", "name"], "rows": rows }),
            max,
        );
        assert!(fits(&v), "{}", v.to_string().len());
        let left = v["rows"].as_array().unwrap();
        assert!(left.len() > 100 && left[0]["id"] == 0, "{}", left.len());
        assert_eq!(
            v["shortened"]["rows"],
            format!("{} of 5000 items", left.len())
        );
        assert_eq!(
            (v["ok"].clone(), v["truncated"].clone()),
            (json!(true), json!(true))
        );
        assert_eq!(v["columns"], json!(["id", "name"]));
        // a body: its start kept, the status beside it
        let v = fit_json(json!({ "status": 200, "body": "x".repeat(1 << 20) }), max);
        assert!(fits(&v) && v["status"] == 200, "{v}");
        assert!(v["body"].as_str().unwrap().len() > max / 2);
        assert!(
            v["shortened"]["body"]
                .as_str()
                .unwrap()
                .ends_with("of 1048576 bytes"),
            "{v}"
        );
        // deep inside: the one big message's body, by its path
        let v = fit_json(
            json!({ "messages": [{ "key": "k", "body": "é".repeat(1 << 18) }] }),
            max,
        );
        assert!(fits(&v), "{}", v.to_string().len());
        assert!(
            v["shortened"].get("messages[0].body").is_some(),
            "{}",
            v["shortened"]
        );
        assert_eq!(v["messages"][0]["key"], "k");
        // not an object: put under `value`
        let v = fit_json(json!((0..40000).collect::<Vec<_>>()), max);
        assert!(
            fits(&v) && v["value"][0] == 0 && v["truncated"] == true,
            "{}",
            v["shortened"]
        );
        // a wide object loses its last fields
        let wide: serde_json::Map<String, Value> = (0..20000)
            .map(|i| (format!("field{i}"), json!(i)))
            .collect();
        let v = fit_json(Value::Object(wide), max);
        assert!(fits(&v) && v["field0"] == 0 && v.get("field19999").is_none());
        // what fits is not touched
        let small = json!({ "ok": true, "rows": [1, 2] });
        assert_eq!(fit_json(small.clone(), max), small);
    }

    #[test]
    fn a_credential_in_a_key_is_masked() {
        // Diag's health results go to the assistant keyed by the URL checked
        let v = mask_with(
            json!({ "https://h/health?token=abc123secret": { "passed": true }, "https://u:pa55word@h/ready": {}, "plain": 1 }),
            &Masker::new(&[]),
            false,
        );
        let shown = v.to_string();
        for leak in ["abc123secret", "pa55word"] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            v.get("plain").is_some() && v.as_object().unwrap().len() == 3,
            "{shown}"
        );
    }

    #[test]
    fn two_keys_masked_alike_both_stay() {
        let m = Masker::new(&["key-one-secret".to_string(), "key-two-secret".to_string()]);
        let v = mask_with(
            json!({ "key-one-secret": 1, "key-two-secret": 2 }),
            &m,
            false,
        );
        assert_eq!(v.as_object().unwrap().len(), 2, "{v}");
    }

    #[test]
    fn a_secret_in_basic_auth_base64_is_masked_at_any_alignment() {
        use base64::Engine;
        let m = Masker::new(&["hunter2-pass".to_string()]);
        for prefix in ["", "u:", "ab:", "abc:"] {
            let b =
                base64::engine::general_purpose::STANDARD.encode(format!("{prefix}hunter2-pass"));
            let shown = m.mask(&format!("Authorization: Basic {b}"));
            assert!(shown.contains(MASK), "{prefix}: {shown}");
        }
    }

    #[test]
    fn saved_secrets_are_found_in_every_shape_they_are_saved_in() {
        let saved = json!({
            "envs": [{ "name": "dev", "vars": [
                { "name": "token", "value": "plain-but-credential-named", "secret": false },
                { "name": "x", "value": "marked-secret", "secret": true },
                { "name": "Pаssword", "value": "cyrillic-a-name", "secret": false },
                { "name": "base", "value": "http://h", "secret": false },
            ]}],
            "conns": [{ "name": "pg", "url": "jdbc:postgresql://u:JdbcPw@h/db", "authType": "bearer", "key": "order-123" }],
            "auth": { "bearer": "tab-bearer-value", "basicPass": "tab-basic-pass" },
        });
        let mut out = Vec::new();
        collect_secrets(&saved, &mut out);
        for s in [
            "plain-but-credential-named",
            "marked-secret",
            "JdbcPw",
            "tab-bearer-value",
            "tab-basic-pass",
        ] {
            assert!(out.iter().any(|o| o == s), "{s} not found in {out:?}");
        }
        for s in ["http://h", "bearer", "order-123"] {
            assert!(!out.iter().any(|o| o == s), "{s} is not a secret: {out:?}");
        }
    }

    #[test]
    fn what_the_assistant_reads_has_secrets_masked_and_numbers_kept() {
        let secrets = vec!["SV-secret".to_string()];
        let body = r#"{"x":"SV-secret","access_token":"FT-fresh","id":123456789012345678901234,"key":"k1"}"#;
        let v = mask_with(
            json!({ "rows": [{ "password": "row-pw", "api_key": 5, "note": "has U1Ytc2VjcmV0 and U1Ytc2VjcmV0 again" }], "payload": body, "key": "k1" }),
            &Masker::new(&secrets),
            false,
        );
        let text = v.to_string();
        for leak in ["SV-secret", "FT-fresh", "row-pw", "U1Yt"] {
            assert!(!text.contains(leak), "{leak} reached the assistant: {text}");
        }
        assert!(
            text.contains("123456789012345678901234"),
            "a big number lost digits: {text}"
        );
        assert_eq!(v["key"], "k1");
        assert!(has_text(&v, "k1") && !has_text(&v, "FT-"));
    }

    #[test]
    fn a_plain_value_shows_without_what_looks_like_a_credential() {
        let s = |v: &str| scrub_shown(v, &Masker::new(&["Known-Secret".to_string()]));
        assert_eq!(s("http://api.local:8080/v1"), "http://api.local:8080/v1");
        assert!(!s("jdbc:postgresql://u:JP@h/db").contains("JP"));
        assert!(!s("u:NP@h:5432/db").contains("NP"));
        assert!(!s("https://h/x?sig=QS&page=2").contains("QS"));
        assert!(s("https://h/x?sig=QS&page=2").contains("page=2"));
        assert!(!s(
            "https://hooks.example.com/services/T00000000/B00000000/XXXXXXXXXXXXXXXXXXXX1234"
        )
        .contains("XXXX"));
        assert!(!s("run with Known-Secret").contains("Known-Secret"));
        assert_eq!(
            shown_value(
                &json!({ "name": "h", "value": "Bearer HB" }),
                &Masker::new(&[])
            ),
            None
        );
        assert_eq!(
            shown_value(
                &json!({ "name": "Pаssword", "value": "x" }),
                &Masker::new(&[])
            ),
            None
        );
    }

    #[tokio::test]
    async fn a_result_reported_while_waiting_wakes_the_wait() {
        let id = uuid::Uuid::new_v4().to_string();
        let waiting = tokio::spawn({
            let id = id.clone();
            async move { result_of(&id, Duration::from_secs(5)).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = result(Json(ResultIn {
            id: id.clone(),
            result: json!({ "status": 200 }),
            live: false,
        }))
        .await;
        assert_eq!(waiting.await.unwrap(), Some(json!({ "status": 200 })));
        assert_eq!(result_of("nope", Duration::from_millis(20)).await, None);
        // a second answer does not count, a live one neither: the first answer settled it
        let again = |id: String, answer: Value, live: bool| {
            result(Json(ResultIn {
                id,
                result: answer,
                live,
            }))
        };
        assert_eq!(
            again(id.clone(), json!({ "status": 500 }), false).await.0["error"],
            "already answered"
        );
        let _ = again(id.clone(), json!({ "state": "open" }), true).await;
        assert_eq!(
            result_of(&id, Duration::from_millis(20)).await,
            Some(json!({ "status": 200 }))
        );
        // a live state (a stream, a save tried again) is replaced by each newer one
        let stream = format!("{id}-live");
        let _ = again(stream.clone(), json!({ "state": "connecting" }), true).await;
        let _ = again(stream.clone(), json!({ "state": "open" }), true).await;
        assert_eq!(
            result_of(&stream, Duration::from_millis(20)).await,
            Some(json!({ "state": "open" }))
        );
        // a send that could not go out yet (a variable not filled) is a live state: the answer
        // of the send that does go out replaces it, and settles it
        let held = format!("{id}-held");
        let _ = again(
            held.clone(),
            json!({ "sent": false, "error": "variables: x" }),
            true,
        )
        .await;
        assert_eq!(
            result_of(&held, Duration::from_millis(20)).await,
            Some(json!({ "sent": false, "error": "variables: x" }))
        );
        assert_eq!(
            again(held.clone(), json!({ "sent": true, "status": 200 }), false)
                .await
                .0["ok"],
            true
        );
        assert_eq!(
            again(held.clone(), json!({ "sent": true, "status": 500 }), false)
                .await
                .0["error"],
            "already answered"
        );
    }

    #[test]
    fn a_variable_value_is_shown_only_when_it_cannot_be_a_credential() {
        let v = |name: &str, value: &str, secret: bool| json!({ "name": name, "value": value, "secret": secret });
        assert_eq!(
            shown_value(&v("base", "http://h:1", false), &Masker::new(&[])),
            Some(json!("http://h:1"))
        );
        assert_eq!(shown_value(&v("tok", "x", true), &Masker::new(&[])), None);
        assert_eq!(
            shown_value(&v("API_KEY", "x", false), &Masker::new(&[])),
            None,
            "a credential name not marked secret"
        );
        assert_eq!(
            shown_value(&v("dbPassword", "x", false), &Masker::new(&[])),
            None
        );
        assert_eq!(
            shown_value(
                &v("DATABASE", "postgres://u:pw@db:5432/x", false),
                &Masker::new(&[])
            ),
            Some(json!("postgres://db:5432/x"))
        );
    }

    #[test]
    fn nothing_is_prepared_without_a_window() {
        assert!(prepare("http", json!({})).unwrap_err().contains("not open"));
    }
}
#[cfg(test)]
mod fuzz_found {
    use super::credentials_in_text;

    /// Found by `fuzz/secrets_text`: a name that is not a credential's took the line after it, or
    /// a `name=value` after it, as its value, and the password in it was never looked at.
    #[test]
    fn a_password_inside_another_value_or_on_the_next_line_is_masked() {
        for t in [
            "uAthorization: \npassword=Zq7Xw9Pv3Lk2\n",
            "msg: password=Zq7Xw9Pv3Lk2",
            "args=password=Zq7Xw9Pv3Lk2",
            "note=\"api_key: Zq7Xw9Pv3Lk2\"",
            "level=info\ntoken=Zq7Xw9Pv3Lk2",
        ] {
            assert!(
                !credentials_in_text(t).contains("Zq7Xw9Pv3Lk2"),
                "{t:?} -> {:?}",
                credentials_in_text(t)
            );
        }
        // a value with no credential in it is left exactly as it was
        assert_eq!(
            credentials_in_text("url=http://h:80/x?a=1 msg: done"),
            "url=http://h:80/x?a=1 msg: done"
        );
    }
}
