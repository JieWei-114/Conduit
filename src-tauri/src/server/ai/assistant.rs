//! What an AI assistant does through Conduit beyond the AI panel: requests it prepares in a
//! panel for the user to send, the results of those requests once sent, and the saved
//! connections it may read through. The window listens on `/api/ai/events` for what to open;
//! it reports each result back on `/api/ai/result`, with its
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
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

use super::mask::{credential_variable, mask_for_ai, masker, scrub_shown, Masker};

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
}

/// Say what the tool call in progress did, in a line: the call's summary in its session and in
/// Activity (`panel::summarize`).
pub fn record(summary: &str) {
    super::panel::summarize(summary);
}

/// Ask the window to open `data` in the `target` panel, as a new tab marked as the assistant's.
/// Returns the id its result will be reported under. Fails when no window is open to show it.
pub fn prepare(target: &str, data: Value) -> Result<String, String> {
    if WINDOWS.load(Ordering::SeqCst) == 0 {
        return Err("Conduit's window is not open, so there is nowhere to prepare this. Ask the user to open Conduit.".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    {
        let mut ids = ISSUED.lock().unwrap_or_else(|e| e.into_inner());
        if ids.len() >= ISSUED_MAX {
            ids.pop_front();
        }
        ids.push_back(id.clone());
    }
    keep_issued(&id);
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

/// The ids `prepare` gave since this Conduit started, newest last. Every id given is also kept
/// in the store ([`keep_issued`]), so one from before a restart is still known.
static ISSUED: Lazy<Mutex<VecDeque<String>>> = Lazy::new(|| Mutex::new(VecDeque::new()));

/// How many ids are remembered, here and in the store.
const ISSUED_MAX: usize = 2000;

/// Keep `id` in the store, the latest [`ISSUED_MAX`] only: the window (a browser tab, a panel
/// that keeps its tabs) can hold a prepared item across a restart and send it after.
fn keep_issued(id: &str) {
    let kept = super::panel::db::with(|c| {
        c.execute(
            "INSERT OR IGNORE INTO prepared (id, at, pid) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, super::panel::db::now(), std::process::id()],
        )?;
        c.execute(
            "DELETE FROM prepared WHERE rowid <= (SELECT max(rowid) FROM prepared) - ?1",
            [ISSUED_MAX as i64],
        )
    });
    if let Err(e) = kept {
        eprintln!("ai: prepared item {id} was not remembered past a restart ({e})");
    }
}

/// Whether `id` is one `prepare` gave: this run, or before a restart (as the store keeps).
pub fn issued(id: &str) -> Issued {
    if ISSUED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|x| x == id)
    {
        return Issued::ThisRun;
    }
    let found = super::panel::db::with(|c| {
        let pid: Option<Option<u32>> = c
            .query_row("SELECT pid FROM prepared WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(match pid {
            None => Issued::Never,
            Some(Some(p)) if super::panel::sessions::other_conduit_running(c, p)? => {
                Issued::Elsewhere
            }
            Some(_) => Issued::BeforeRestart,
        })
    });
    found.unwrap_or_else(|e| {
        // the store cannot say: not refused as a typo on that account, nor said to be from
        // before a restart
        eprintln!("ai: whether {id} was prepared could not be read ({e})");
        Issued::Unknown
    })
}

/// Where an id read_result is given came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Issued {
    ThisRun,
    /// before Conduit last started: the window may hold it still, or may have lost it
    BeforeRestart,
    /// by another Conduit running on the same store now (a development server beside the app):
    /// its window sends it, and only it hears the response
    Elsewhere,
    /// the store could not be read to tell
    Unknown,
    /// never given: a typo, a task's number
    Never,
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
    Sse::new(stream).keep_alive(crate::server::keep_alive())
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
pub(super) fn saved(key: &str) -> Option<Value> {
    let all = crate::server::store::saved_now()?;
    serde_json::from_str(all.get(key)?.as_str()?).ok()
}

/// The saved connections under `key` (a list of objects, each with a `name`).
fn saved_list(key: &str) -> Vec<Value> {
    crate::server::store::saved_now()
        .map(|all| list_in(&all, key))
        .unwrap_or_default()
}

/// The list of objects with a `name` that the saved data `all` holds under `key` (JSON text).
fn list_in(all: &Value, key: &str) -> Vec<Value> {
    let parsed = all
        .get(key)
        .and_then(Value::as_str)
        .and_then(|t| serde_json::from_str(t).ok());
    match parsed {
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

/// The saved entries under `key` the user ticked to be kept an eye on.
pub fn watched(key: &str) -> Result<Vec<Value>, String> {
    let unread = "the saved data cannot be read now";
    let mut all = list_in(&crate::server::store::saved_as_kept().ok_or(unread)?, key);
    all.retain(|c| c["watch"] == true);
    // the keychain is asked only when there is something to look at
    if all.is_empty() {
        return Ok(all);
    }
    all = list_in(&crate::server::store::saved_now().ok_or(unread)?, key);
    all.retain(|c| c["watch"] == true);
    Ok(all)
}

/// Their names alone, without asking the keychain for anything.
pub fn watched_names(key: &str) -> Vec<String> {
    let all = crate::server::store::saved_as_kept().map(|v| list_in(&v, key)).unwrap_or_default();
    all.iter().filter(|c| c["watch"] == true).filter_map(|c| c["name"].as_str().map(str::to_string)).collect()
}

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

/// Utils, Recipe: the recipes saved by name.
const RECIPES: &str = "conduit.ops.recipes.v1";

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
        && !crate::server::operate::commands::evaluates(command)
        && (c["readsOnly"] == true || crate::server::operate::commands::writes(command).is_none())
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

/// What the assistant may read, panel by panel: how many are saved, and how many of those it may
/// read (the overview says when it may read nothing at all).
pub fn readable_counts() -> Value {
    // the window asks for this with every status: one read of the file, and no secret is needed
    // to count (a name and the box are never one), so the keychain is not asked
    let saved = crate::server::store::saved_as_kept().unwrap_or(Value::Null);
    let count = |keys: &[&str]| {
        let all: Vec<Value> = keys.iter().flat_map(|k| list_in(&saved, k)).collect();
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
                    "params": crate::server::operate::commands::placeholders(c["command"].as_str().unwrap_or_default()),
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
            "captureUrl": crate::server::receiver_port().ok().map(|p| format!("http://localhost:{p}/api/webhook/in/")),
        },
        "environments": { "active": envs["active"], "list": env_list },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that count an open window, or need none: one at a time.
    static WINDOW_TESTS: Mutex<()> = Mutex::new(());

    #[test]
    fn saved_connections_are_counted_from_the_file_as_kept_with_their_secrets_still_markers() {
        // Arrange: the data file's form, a password a keychain marker; one entry has no name
        let conns = json!([
            { "name": "prod", "url": "redis://:@@conduit-keychain:abc@@@h", "aiRead": true },
            { "name": "dev", "aiRead": false },
            { "url": "redis://nameless" },
        ]);
        let all = json!({ REDIS_CONNS: conns.to_string(), DB_CONNS: "not json" });
        // Act
        let redis = list_in(&all, REDIS_CONNS);
        // Assert: the named ones, as saved; text that is not a list, and a key not there, are none
        assert_eq!(redis.len(), 2);
        assert_eq!(redis[0]["aiRead"], true);
        assert!(list_in(&all, DB_CONNS).is_empty());
        assert!(list_in(&all, KAFKA_CONNS).is_empty());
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

    // read_result refused a valid id at once after a restart ("there is no prepared item"),
    // though the window still held the tab and could send it
    #[test]
    fn a_prepared_id_is_still_known_after_a_restart() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        // given before this run: in the store only, as after a restart
        keep_issued("before-restart");
        assert_eq!(issued("before-restart"), Issued::BeforeRestart);
        assert_eq!(issued("T12"), Issued::Never);
        // only the latest are kept
        for i in 0..ISSUED_MAX + 5 {
            keep_issued(&format!("id-{i}"));
        }
        assert_eq!(issued("before-restart"), Issued::Never);
        assert_eq!(issued("id-4"), Issued::Never);
        assert_eq!(
            issued(&format!("id-{}", ISSUED_MAX + 4)),
            Issued::BeforeRestart
        );
        // prepared by another Conduit on the same store: one still running (its process there,
        // its sessions seen lately) is where the response goes; a pid alone, with no such
        // Conduit, is from before a restart
        let now = crate::server::ai::panel::db::now();
        crate::server::ai::panel::db::with(|c| {
            c.execute(
                "INSERT INTO prepared (id, at, pid) VALUES ('other', ?1, 1)",
                [&now],
            )
        })
        .unwrap();
        assert_eq!(issued("other"), Issued::BeforeRestart);
        crate::server::ai::panel::db::with(|c| {
            c.execute(
                "INSERT INTO sessions (id, started_at, owner_pid, owner_seen) VALUES ('dev-serve', ?1, 1, ?1)",
                [&now],
            )
        })
        .unwrap();
        assert_eq!(issued("other"), Issued::Elsewhere);
        // given this run
        let _w = WINDOW_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        WINDOWS.fetch_add(1, Ordering::SeqCst);
        let id = prepare("http", json!({})).unwrap();
        WINDOWS.fetch_sub(1, Ordering::SeqCst);
        assert_eq!(issued(&id), Issued::ThisRun);
    }

    #[test]
    fn a_prepared_item_is_opened_by_the_first_window_that_takes_it_only() {
        let _w = WINDOW_TESTS.lock().unwrap_or_else(|e| e.into_inner());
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
        let _w = WINDOW_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        assert!(prepare("http", json!({})).unwrap_err().contains("not open"));
    }
}
