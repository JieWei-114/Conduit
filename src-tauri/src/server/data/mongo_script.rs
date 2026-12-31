//! A mongosh script in the DB panel. The JavaScript runs in QuickJS on a thread of its own, with
//! the language alone: no files, network or processes. What it calls (`mongo_script.js`) comes
//! here as MongoDB commands. One that only reads runs at once; any other waits until the user
//! allows it, shown as the exact command that would be sent.
//!
//! The window starts a script with `/api/db/script`, which answers when the script ends or when it
//! has something to ask (`{ask}`); `/api/db/script/answer` carries the answer and answers the same
//! way in turn. Only the window reaches these routes: the assistant can prepare a script, not run it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::Json;
use futures_util::stream::StreamExt;
use mongodb::bson::{Bson, Document};
use once_cell::sync::Lazy;
use rquickjs::context::EvalOptions;
use rquickjs::{CatchResultExt, CaughtError, Context, Function, Object, Promise, Runtime};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};

use super::db::{self, DbErr};
use crate::server::attempt::{Attempt, Reply};

/// How long a script waits for the user before it stops with the write not done.
const ANSWER_WAIT: Duration = Duration::from_secs(600);
/// How long an ended script's result waits to be asked for.
const KEEP_ENDED_MS: u128 = 3_600_000;
/// How long counting what a write matches may take: it only adds to the question.
const COUNT_LIMIT: Duration = Duration::from_secs(3);
/// Counting stops here: past it the question says "more than".
const COUNT_MAX: i64 = 10_000;
const MEMORY_MAX: usize = 256 * 1024 * 1024;
const STACK_MAX: usize = 4 * 1024 * 1024;
const THREAD_STACK: usize = 16 * 1024 * 1024;
/// Documents handed to the script at a time.
const BATCH: usize = 200;
/// What the result keeps of a long script: its steps, and its printed text in bytes.
const STEPS_MAX: usize = 500;
const OUTPUT_MAX: usize = 1024 * 1024;

const PRELUDE: &str = include_str!("mongo_script.js");

#[derive(Default)]
struct Cancel {
    on: AtomicBool,
    wake: Notify,
}

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    /// this write
    Once,
    /// this one, and every later one of the same kind on the same collection
    Every,
    Stop,
}

/// Why a script ended before its last line, other than by an error of its own.
#[derive(Clone, Debug, PartialEq)]
enum Stop {
    Cancelled,
    TimedOut,
    /// the user said no to a write, named here
    Refused(String),
    NoAnswer(String),
}

enum Event {
    Ask(Value),
    Done(Box<Finish>),
}

enum End {
    Finished,
    Stopped(Stop),
    /// the script's own error, or a syntax error
    Script(String),
    /// a command failed and the script did not catch it
    Command(DbErr, Option<u32>),
}

struct Finish {
    end: End,
    steps: Vec<Value>,
    /// steps past [`STEPS_MAX`], counted only
    more_steps: usize,
    output: Vec<String>,
    output_cut: bool,
    rows: Vec<Value>,
    more_rows: bool,
    reads: usize,
    writes: usize,
    failed_writes: usize,
}

/// A script on its way: the window's side of it.
struct Run {
    cancel: Arc<Cancel>,
    answers: mpsc::UnboundedSender<(u64, Answer)>,
    /// taken by the request that waits for what comes next
    events: Option<mpsc::UnboundedReceiver<Event>>,
    attempt: Arc<Attempt>,
    url: String,
    limit: Duration,
    note: Option<String>,
}

static RUNS: Lazy<Mutex<HashMap<String, Run>>> = Lazy::new(Default::default);

fn runs() -> MutexGuard<'static, HashMap<String, Run>> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stop the script the window started with `id`; false when there is none.
pub(super) fn cancel(id: &str) -> bool {
    let found = runs().get(id).map(|r| r.cancel.clone());
    if let Some(c) = &found {
        c.on.store(true, Ordering::SeqCst);
        c.wake.notify_one();
    }
    found.is_some()
}

#[derive(Deserialize)]
pub(super) struct StartReq {
    id: String,
    url: Option<String>,
    query: Option<String>,
    #[serde(rename = "timeoutS")]
    timeout_s: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct AnswerReq {
    id: String,
    /// the question answered, so a late click never answers the next one
    ask: u64,
    answer: Answer,
}

pub(super) async fn start(Json(req): Json<StartReq>) -> Json<Value> {
    let url = db::clean_url(&req.url.unwrap_or_default());
    let script = req.query.unwrap_or_default();
    let limit = db::query_limit(req.timeout_s);
    let attempt = Arc::new(Attempt::start(
        "SCRIPT (mongodb)",
        &db::shown_url(&url),
        HashMap::new(),
        Value::from(script.clone()),
        script.len(),
    ));
    let refused = if req.id.is_empty() || runs().contains_key(&req.id) {
        Some("this run has no id of its own")
    } else if url.is_empty() {
        Some("missing connection url")
    } else if script.trim().is_empty() {
        Some("empty query")
    } else {
        None
    };
    if let Some(why) = refused {
        return db::fail(&attempt, "mongodb", &url, DbErr::input(why)).await;
    }
    // resolving a +srv name is the only part of this that waits
    let (database, note) = match tokio::time::timeout(limit, db::mongo_db(&url)).await {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => return db::fail(&attempt, "mongodb", &url, e).await,
        Err(_) => {
            let e = DbErr::timeout("connect", limit);
            return db::fail(&attempt, "mongodb", &url, e).await;
        }
    };
    // one that ended with nobody asking how it went (its window closed at a question)
    runs().retain(|_, r| !r.answers.is_closed() || r.attempt.elapsed_ms() < KEEP_ENDED_MS);
    let cancel = Arc::new(Cancel::default());
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let (answer_tx, answer_rx) = mpsc::unbounded_channel();
    runs().insert(
        req.id.clone(),
        Run {
            cancel: cancel.clone(),
            answers: answer_tx,
            events: Some(event_rx),
            attempt: attempt.clone(),
            url: url.clone(),
            limit,
            note,
        },
    );
    let engine = Setup {
        handle: tokio::runtime::Handle::current(),
        database,
        url: url.clone(),
        limit,
        cancel,
        events: event_tx,
        answers: RefCell::new(answer_rx),
    };
    let spawned = std::thread::Builder::new()
        .name("mongo-script".into())
        .stack_size(THREAD_STACK)
        .spawn(move || engine.run(&script));
    if let Err(e) = spawned {
        runs().remove(&req.id);
        let e = DbErr::input(format!("the script could not be started: {e}"));
        return db::fail(&attempt, "mongodb", &url, e).await;
    }
    next(&req.id).await
}

pub(super) async fn answer(Json(req): Json<AnswerReq>) -> Json<Value> {
    if let Some(r) = runs().get(&req.id) {
        // refused when the script gave up waiting: `next` then says so
        let _ = r.answers.send((req.ask, req.answer));
    }
    next(&req.id).await
}

fn gone() -> Json<Value> {
    Json(json!({
        "ok": false,
        "error": "This script is no longer running. What it had written stays written: check the data before you run it again.",
    }))
}

/// Cancels the script when the request waiting on it goes away (the window closed or reloaded):
/// nobody is left to answer it.
struct Waiting<'a> {
    id: &'a str,
    armed: bool,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.armed {
            cancel(self.id);
            runs().remove(self.id);
        }
    }
}

/// What comes next of a script: a question, or its end.
async fn next(id: &str) -> Json<Value> {
    let Some(mut events) = runs().get_mut(id).and_then(|r| r.events.take()) else {
        return gone();
    };
    let mut waiting = Waiting { id, armed: true };
    let event = events.recv().await;
    waiting.armed = false;
    if let Some(Event::Ask(ask)) = event {
        if let Some(r) = runs().get_mut(id) {
            r.events = Some(events);
        }
        return Json(json!({ "ok": true, "ask": ask }));
    }
    let Some(run) = runs().remove(id) else {
        return gone();
    };
    match event {
        Some(Event::Done(f)) => finished(&run, *f).await,
        // the thread ended without a word: it panicked
        _ => gone(),
    }
}

async fn finished(run: &Run, f: Finish) -> Json<Value> {
    let script = json!({
        "steps": f.steps,
        "moreSteps": f.more_steps,
        "output": f.output,
        "outputCut": f.output_cut,
        "writes": f.writes,
    });
    let said = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let mut reply = match f.end {
        End::Finished => {
            let columns = db::doc_columns(&f.rows);
            let mut text = format!(
                "Script finished: {}, {}",
                said(f.reads, "read"),
                said(f.writes, "write")
            );
            if f.failed_writes > 0 {
                text.push_str(&format!(", {} failed", said(f.failed_writes, "write")));
            }
            let log = run.attempt.succeeded(Reply {
                status: 0,
                headers: &HashMap::new(),
                trailers: None,
                body: json!({ "result": text, "rowCount": f.rows.len() }),
                bytes: 0,
            });
            json!({
                "ok": true,
                "columns": columns,
                "rowCount": f.rows.len(),
                "rows": f.rows,
                "truncated": f.more_rows,
                "wrote": text,
                "note": run.note,
                "durationMs": run.attempt.elapsed_ms(),
                "log": log,
            })
        }
        End::Stopped(Stop::TimedOut) => {
            let mut e = DbErr::timeout("query", run.limit);
            e.hints.push(format!(
                "Stopped after {} s of work (waiting for you does not count). Raise the Timeout beside Run for a longer script.",
                run.limit.as_secs()
            ));
            db::fail(&run.attempt, "mongodb", &run.url, e).await.0
        }
        End::Stopped(stop) => {
            let text = match stop {
                Stop::Refused(what) => format!("Stopped at {what}, which was not run."),
                Stop::NoAnswer(what) => format!(
                    "Stopped: no answer within {} minutes. {what} was not run.",
                    ANSWER_WAIT.as_secs() / 60
                ),
                _ => "Cancelled.".to_string(),
            };
            json!({ "ok": false, "cancelled": true, "stage": "query", "error": text, "durationMs": run.attempt.elapsed_ms() })
        }
        End::Script(message) => {
            let (detail, log) = run
                .attempt
                .server_refused("script", vec![message.clone()], "script");
            json!({
                "ok": false,
                "stage": "script",
                "error": message,
                "detail": detail,
                "durationMs": run.attempt.elapsed_ms(),
                "log": log,
            })
        }
        End::Command(mut e, line) => {
            if let Some(n) = line {
                e.hints.insert(0, format!("Line {n} of the script."));
            }
            db::fail(&run.attempt, "mongodb", &run.url, e).await.0
        }
    };
    if reply["log"].is_object() {
        reply["log"]["script"] = script.clone();
    }
    reply["script"] = script;
    Json(reply)
}

/// All a script's thread starts with.
struct Setup {
    handle: tokio::runtime::Handle,
    database: mongodb::Database,
    url: String,
    limit: Duration,
    cancel: Arc<Cancel>,
    events: mpsc::UnboundedSender<Event>,
    answers: RefCell<mpsc::UnboundedReceiver<(u64, Answer)>>,
}

impl Setup {
    fn run(self, script: &str) {
        let events = self.events.clone();
        // timers, and a cursor closing itself as it is dropped, need the runtime at hand
        let handle = self.handle.clone();
        let _runtime = handle.enter();
        let engine = Rc::new(Engine {
            deadline: Cell::new(Instant::now() + self.limit),
            setup: self,
            waiting: Cell::new(false),
            stopped: RefCell::new(None),
            asks: Cell::new(0),
            allowed: RefCell::default(),
            cursors: RefCell::default(),
            cursor_seq: Cell::new(0),
            steps: RefCell::default(),
            more_steps: Cell::new(0),
            reads: Cell::new(0),
            writes: Cell::new(0),
            failed_writes: Cell::new(0),
            unhandled: RefCell::default(),
            output: RefCell::default(),
            output_len: Cell::new(0),
            output_cut: Cell::new(false),
            rows: RefCell::default(),
            more_rows: Cell::new(false),
            failed: RefCell::new(None),
        });
        let end = match evaluate(&engine, script) {
            _ if engine.stopped.borrow().is_some() => {
                End::Stopped(engine.stopped.take().unwrap_or(Stop::Cancelled))
            }
            Ok(()) => End::Finished,
            Err(e) => e,
        };
        let finish = Finish {
            end,
            steps: engine.steps.take(),
            more_steps: engine.more_steps.get(),
            output: engine.output.take(),
            output_cut: engine.output_cut.get(),
            rows: engine.rows.take(),
            more_rows: engine.more_rows.get(),
            reads: engine.reads.get(),
            writes: engine.writes.get(),
            failed_writes: engine.failed_writes.get(),
        };
        let _ = events.send(Event::Done(Box::new(finish)));
    }
}

/// mongosh's own lines, which are not JavaScript, as calls: `use db`, `show collections`. The
/// lines keep their numbers.
fn shell_lines(script: &str) -> String {
    static LINE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*(use|show)[ \t]+([\w.-]+)[ \t]*;?[ \t]*(\r?)$")
            .expect("a valid pattern")
    });
    LINE.replace_all(script, "$1(\"$2\");$3").into_owned()
}

fn evaluate(engine: &Rc<Engine>, script: &str) -> Result<(), End> {
    let broken = |e: rquickjs::Error| End::Script(format!("the script engine did not start: {e}"));
    let rt = Runtime::new().map_err(broken)?;
    rt.set_memory_limit(MEMORY_MAX);
    rt.set_max_stack_size(STACK_MAX);
    let e = engine.clone();
    rt.set_interrupt_handler(Some(Box::new(move || e.interrupted())));
    let e = engine.clone();
    rt.set_host_promise_rejection_tracker(Some(Box::new(move |_, promise, reason, handled| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        promise.hash(&mut h);
        let id = h.finish();
        let mut list = e.unhandled.borrow_mut();
        if handled {
            if let Some(at) = list.iter().rposition(|(p, _)| *p == id) {
                list.remove(at);
            }
        } else {
            let caught = match reason.clone().try_into_exception() {
                Ok(x) => CaughtError::Exception(x),
                Err(_) => CaughtError::Value(reason),
            };
            list.push((id, CaughtText::of(&caught).text()));
        }
    })));
    let ctx = Context::full(&rt).map_err(broken)?;
    ctx.with(|ctx| {
        let e = engine.clone();
        let native = Function::new(ctx.clone(), move |kind: String, arg: String| {
            e.call(&kind, &arg)
        })
        .map_err(broken)?;
        let setup: Function = ctx
            .eval_with_options(PRELUDE, options("conduit", false))
            .map_err(broken)?;
        let show: Function = setup.call((native,)).map_err(broken)?;

        let run = |text: &str| -> Result<(), (CaughtText, bool)> {
            let done = || -> rquickjs::Result<()> {
                let p: Promise = ctx.eval_with_options(text, options("script", true))?;
                let last: Object = p.finish()?;
                let mut value: rquickjs::Value = last.get("value")?;
                // `main()` as the last line, of an async function: its work and its error count
                if let Some(p) = value.as_promise() {
                    value = p.finish()?;
                }
                // async work the script started and did not wait for (`forEach(async …)`)
                drain(&ctx)?;
                show.call::<_, ()>((value, db::ROWS_MAX))?;
                drain(&ctx)
            };
            done().catch(&ctx).map_err(|e| {
                let text = CaughtText::of(&e);
                let syntax = text.name == "SyntaxError";
                (text, syntax)
            })
        };
        let plain = shell_lines(script);
        // `use db` is never JavaScript, so a script holding it fails before it does anything; read
        // again with those lines as calls. A script without them runs as it is, whatever its
        // strings hold.
        let r = match run(script) {
            Err((_, true)) if plain != script && engine.untouched() => run(&plain),
            other => other,
        };
        // a promise that failed with nothing to catch it is the script's error too
        if r.is_ok() {
            if let Some((_, text)) = engine.unhandled.borrow().first() {
                return Err(End::Script(text.clone()));
            }
        }
        r.map_err(|(e, _)| {
            let failed = engine.failed.take();
            match failed {
                Some((step, err)) if e.step == Some(step) => End::Command(err, e.line),
                _ => End::Script(e.text()),
            }
        })
    })
}

/// Run the jobs left until there are none; Cancel and the time limit stop them as they stop the
/// script.
fn drain(ctx: &rquickjs::Ctx) -> rquickjs::Result<()> {
    // waiting for a promise nothing resolves runs every job there is, then says it would block
    let (never, _resolve, _reject) = Promise::new(ctx)?;
    match never.finish::<()>() {
        Err(rquickjs::Error::WouldBlock) => Ok(()),
        other => other,
    }
}

fn options(filename: &str, promise: bool) -> EvalOptions {
    let mut o = EvalOptions::default();
    o.global = true;
    o.strict = false;
    o.promise = promise;
    o.filename = Some(filename.to_string());
    o
}

/// An uncaught error of a script, taken out of the engine.
struct CaughtText {
    name: String,
    message: String,
    line: Option<u32>,
    step: Option<u32>,
}

impl CaughtText {
    fn of(e: &CaughtError) -> Self {
        static AT: Lazy<regex::Regex> =
            Lazy::new(|| regex::Regex::new(r"\bscript:(\d+)").expect("a valid pattern"));
        match e {
            CaughtError::Exception(x) => {
                let o = x.as_object();
                Self {
                    name: o.get("name").unwrap_or_default(),
                    message: x.message().unwrap_or_default(),
                    line: x
                        .stack()
                        .and_then(|s| AT.captures(&s).and_then(|c| c[1].parse().ok())),
                    step: o.get("conduitStep").ok(),
                }
            }
            CaughtError::Value(v) => Self {
                name: String::new(),
                message: v
                    .as_string()
                    .and_then(|s| s.to_string().ok())
                    .unwrap_or_else(|| format!("the script threw {v:?}")),
                line: None,
                step: None,
            },
            CaughtError::Error(rquickjs::Error::WouldBlock) => Self {
                name: String::new(),
                message: "the script waits for something that never comes (an await that nothing resolves)".into(),
                line: None,
                step: None,
            },
            CaughtError::Error(e) => Self {
                name: String::new(),
                message: e.to_string(),
                line: None,
                step: None,
            },
        }
    }

    fn text(&self) -> String {
        let mut out = match self.name.as_str() {
            "" | "Error" => self.message.clone(),
            name => format!("{name}: {}", self.message),
        };
        if self.message.contains("out of memory") {
            out = format!(
                "the script used more than {} MB: read fewer documents at a time, or let the database do the work (aggregate)",
                MEMORY_MAX / 1024 / 1024
            );
        }
        if let Some(n) = self.line {
            out.push_str(&format!(" (line {n})"));
        }
        out
    }
}

struct OpenCursor {
    cursor: mongodb::Cursor<Document>,
    step: usize,
    seen: usize,
    ready: VecDeque<Document>,
}

struct Engine {
    setup: Setup,
    /// when the script's working time is up; moved on while it waits for the user
    deadline: Cell<Instant>,
    waiting: Cell<bool>,
    stopped: RefCell<Option<Stop>>,
    asks: Cell<u64>,
    /// the kinds of write the user allowed for the rest of the script
    allowed: RefCell<HashSet<String>>,
    cursors: RefCell<HashMap<u32, OpenCursor>>,
    cursor_seq: Cell<u32>,
    steps: RefCell<Vec<Value>>,
    more_steps: Cell<usize>,
    reads: Cell<usize>,
    /// writes done, or that may be
    writes: Cell<usize>,
    failed_writes: Cell<usize>,
    /// promises rejected with nobody to catch it, by a number of their own
    unhandled: RefCell<Vec<(u64, String)>>,
    output: RefCell<Vec<String>>,
    output_len: Cell<usize>,
    output_cut: Cell<bool>,
    rows: RefCell<Vec<Value>>,
    more_rows: Cell<bool>,
    /// the last command that failed, by its step
    failed: RefCell<Option<(u32, DbErr)>>,
}

/// What a native call may fail with: an error the script may catch.
struct Failure {
    message: String,
    code: Option<i32>,
    code_name: Option<String>,
    step: Option<u32>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
            code_name: None,
            step: None,
        }
    }
}

impl From<DbErr> for Failure {
    fn from(e: DbErr) -> Self {
        e.chain.join(": ").into()
    }
}

impl Engine {
    /// Asked by the engine every so often, so a loop that calls nothing stops too.
    fn interrupted(&self) -> bool {
        if self.stopped.borrow().is_some() {
            return true;
        }
        if self.setup.cancel.on.load(Ordering::SeqCst) {
            self.stop(Stop::Cancelled);
            return true;
        }
        if !self.waiting.get() && Instant::now() > self.deadline.get() {
            self.stop(Stop::TimedOut);
            return true;
        }
        false
    }

    /// Nothing was sent, printed or asked yet.
    fn untouched(&self) -> bool {
        self.steps.borrow().is_empty() && self.output.borrow().is_empty() && self.asks.get() == 0
    }

    fn stop(&self, why: Stop) -> Failure {
        let mut s = self.stopped.borrow_mut();
        if s.is_none() {
            *s = Some(why);
        }
        "the script was stopped".to_string().into()
    }

    /// `fut`, given up on Cancel or when the time is up.
    fn wait<T>(&self, fut: impl Future<Output = T>) -> Result<T, Failure> {
        if self.interrupted() {
            return Err(self.stop(Stop::Cancelled));
        }
        let deadline = tokio::time::Instant::from_std(self.deadline.get());
        let r = self.setup.handle.block_on(async {
            tokio::select! {
                biased;
                _ = self.setup.cancel.wake.notified() => Err(Stop::Cancelled),
                r = tokio::time::timeout_at(deadline, fut) => r.map_err(|_| Stop::TimedOut),
            }
        });
        r.map_err(|s| self.stop(s))
    }

    /// One call from the script: its result, or its error, as JSON. Once the script was stopped
    /// every call fails, so a script that catches errors writes nothing more.
    fn call(&self, kind: &str, arg: &str) -> String {
        let r = serde_json::from_str::<Value>(arg)
            .map_err(|e| Failure::from(e.to_string()))
            .and_then(|a| {
                if self.interrupted() {
                    return Err(self.stop(Stop::Cancelled));
                }
                self.dispatch(kind, &a)
            });
        match r {
            Ok(v) => json!({ "ok": v }),
            Err(f) => json!({ "error": {
                "message": f.message, "code": f.code, "codeName": f.code_name, "step": f.step,
            } }),
        }
        .to_string()
    }

    fn dispatch(&self, kind: &str, a: &Value) -> Result<Value, Failure> {
        match kind {
            "dbName" => Ok(self.setup.database.name().into()),
            "oid" => Ok(mongodb::bson::oid::ObjectId::new().to_hex().into()),
            "uuid" => Ok(uuid::Uuid::new_v4().to_string().into()),
            "print" => {
                self.print(a.as_str().unwrap_or_default());
                Ok(Value::Null)
            }
            "rows" => {
                let rows = a["docs"].as_array().cloned().unwrap_or_default();
                for r in &rows {
                    let d = db::json_to_doc(r)?;
                    self.rows
                        .borrow_mut()
                        .push(db::typed_json(Bson::Document(d)));
                }
                self.more_rows.set(a["more"] == true);
                Ok(Value::Null)
            }
            "sleep" => {
                let ms = a.as_f64().unwrap_or(0.0).clamp(0.0, 3_600_000.0);
                self.wait(tokio::time::sleep(Duration::from_millis(ms as u64)))?;
                Ok(Value::Null)
            }
            "cmd" => self.command(a, false),
            "open" => self.command(a, true),
            "next" => self.batch(a.as_u64().unwrap_or(0) as u32),
            "close" => {
                self.cursors
                    .borrow_mut()
                    .remove(&(a.as_u64().unwrap_or(0) as u32));
                Ok(Value::Null)
            }
            other => Err(format!("unknown call {other}").into()),
        }
    }

    fn print(&self, text: &str) {
        let left = OUTPUT_MAX.saturating_sub(self.output_len.get());
        if text.len() > left {
            self.output_cut.set(true);
        }
        if left == 0 {
            return;
        }
        let mut end = text.len().min(left);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        // an empty line counts too, so printing nothing for ever does not fill the memory
        self.output_len.set(self.output_len.get() + end + 1);
        self.output.borrow_mut().push(text[..end].to_string());
    }

    /// Add a step; its number. Past the most kept it is only counted, unless it goes wrong (see
    /// [`Engine::mark`]).
    fn step(&self, op: &Op, state: &str) -> usize {
        if !op.write {
            self.reads.set(self.reads.get() + 1);
        }
        let mut steps = self.steps.borrow_mut();
        if steps.len() >= STEPS_MAX && !op.write || steps.len() >= STEPS_MAX * 4 {
            self.more_steps.set(self.more_steps.get() + 1);
            return usize::MAX;
        }
        steps.push(op.step(state));
        steps.len() - 1
    }

    fn mark(&self, op: &Op, mut step: usize, state: &str, detail: &str, since: Option<Instant>) {
        if op.write {
            match state {
                "done" | "unsure" => self.writes.set(self.writes.get() + 1),
                "failed" => self.failed_writes.set(self.failed_writes.get() + 1),
                _ => {}
            }
        }
        let mut steps = self.steps.borrow_mut();
        // a write that did not go as asked is told, however many steps came before it
        if op.write && state != "done" && step == usize::MAX && steps.len() < STEPS_MAX * 5 {
            steps.push(op.step(state));
            step = steps.len() - 1;
            self.more_steps
                .set(self.more_steps.get().saturating_sub(1));
        }
        if let Some(s) = steps.get_mut(step) {
            s["state"] = state.into();
            s["detail"] = detail.into();
            if let Some(t) = since {
                s["ms"] = (t.elapsed().as_millis() as u64).into();
            }
        }
    }

    fn command(&self, a: &Value, cursor: bool) -> Result<Value, Failure> {
        let name = a["db"].as_str().unwrap_or_default();
        let mut cmd = db::json_to_doc(&a["cmd"])?;
        let op = Op::of(name, &cmd, &self.setup.database);
        let database = self.setup.database.client().database(name);
        if op.write {
            // a command sent as it is does not take the URL's write concern by itself; added
            // before the question, which shows what is sent
            if let (true, false, Some(w)) = (
                op.known_write,
                cmd.contains_key("writeConcern"),
                self.setup.database.write_concern(),
            ) {
                if let Ok(w) = mongodb::bson::to_bson(w) {
                    cmd.insert("writeConcern", w);
                }
            }
        } else if op.limited && !cmd.contains_key("maxTimeMS") {
            // the server gives up when the script would
            let left = self.deadline.get().saturating_duration_since(Instant::now());
            cmd.insert("maxTimeMS", left.as_millis().max(1) as i64);
        }
        if op.write && !self.allowed.borrow().contains(&op.kind()) {
            self.ask(&op, &cmd, &database)?;
        }
        let step = self.step(&op, "running");
        let since = Instant::now();
        if cursor {
            let opened = self.wait(async { database.run_cursor_command(cmd).await });
            let cursor = self.settle(opened, &op, step, since)?;
            let id = self.cursor_seq.get() + 1;
            self.cursor_seq.set(id);
            self.cursors.borrow_mut().insert(
                id,
                OpenCursor {
                    cursor,
                    step,
                    seen: 0,
                    ready: VecDeque::new(),
                },
            );
            self.mark(&op, step, "done", "", Some(since));
            return self.batch(id);
        }
        let reply = self.wait(async { database.run_command(cmd).await });
        let reply = self.settle(reply, &op, step, since)?;
        // a write's own errors come inside a reply that says ok
        let refused = reply
            .get_array("writeErrors")
            .ok()
            .and_then(|e| e.first())
            .and_then(Bson::as_document);
        let unsure = reply.get_document("writeConcernError").ok();
        if let Some(e) = refused.or(unsure) {
            let message = e.get_str("errmsg").unwrap_or("the write failed");
            let code = e.get_i32("code").ok();
            let done = reply.get_i32("n").unwrap_or(0);
            let (state, detail) = if refused.is_none() {
                (
                    "unsure",
                    format!("written, but not confirmed by the other members: {message}"),
                )
            } else if done > 0 {
                ("failed", format!("{message} ({done} written before it)"))
            } else {
                ("failed", message.to_string())
            };
            self.mark(&op, step, state, &detail, Some(since));
            if refused.is_some() && done > 0 {
                self.writes.set(self.writes.get() + 1);
            }
            return Err(Failure {
                message: detail,
                code,
                code_name: e.get_str("codeName").ok().map(str::to_string),
                step: None,
            });
        }
        self.mark(&op, step, "done", &op.outcome(&reply), Some(since));
        Ok(Bson::Document(reply).into_canonical_extjson())
    }

    /// A command's answer, its failure kept on its step. A write the script stopped waiting for
    /// may have reached the server.
    fn settle<T>(
        &self,
        r: Result<mongodb::error::Result<T>, Failure>,
        op: &Op,
        step: usize,
        since: Instant,
    ) -> Result<T, Failure> {
        const MAYBE: &str = "no answer: it may have been written, so check the data";
        match r {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => {
                use mongodb::error::ErrorKind;
                let (code, code_name) = match e.kind.as_ref() {
                    ErrorKind::Command(c) => (Some(c.code), Some(c.code_name.clone())),
                    _ => (None, None),
                };
                // refused by the server, or never sent, is certain; a connection lost is not
                let certain = matches!(
                    e.kind.as_ref(),
                    ErrorKind::Command(_)
                        | ErrorKind::ServerSelection { .. }
                        | ErrorKind::Authentication { .. }
                        | ErrorKind::InvalidArgument { .. }
                        | ErrorKind::DnsResolve { .. }
                );
                let err = db::mongo_err("query", &e, &self.setup.url);
                let message = err.chain.join(": ");
                if op.write && !certain {
                    self.mark(op, step, "unsure", &format!("{message}; {MAYBE}"), Some(since));
                } else {
                    self.mark(op, step, "failed", &message, Some(since));
                }
                let id = step.min(u32::MAX as usize) as u32;
                *self.failed.borrow_mut() = Some((id, err));
                Err(Failure {
                    message,
                    code,
                    code_name,
                    step: Some(id),
                })
            }
            Err(stopped) => {
                if op.write {
                    self.mark(op, step, "unsure", MAYBE, Some(since));
                } else {
                    self.mark(op, step, "stopped", "", Some(since));
                }
                Err(stopped)
            }
        }
    }

    /// The next documents of a cursor, `done` when there are no more.
    fn batch(&self, id: u32) -> Result<Value, Failure> {
        let Some(mut c) = self.cursors.borrow_mut().remove(&id) else {
            return Ok(json!({ "id": id, "docs": [], "done": true }));
        };
        let since = Instant::now();
        let mut done = false;
        let read = self.wait(async {
            while c.ready.len() < BATCH {
                match c.cursor.next().await {
                    Some(d) => c.ready.push_back(d?),
                    None => {
                        done = true;
                        break;
                    }
                }
            }
            Ok(())
        });
        let op = Op::read("find", "");
        self.settle(read, &op, c.step, since)?;
        let docs: Vec<Value> = c
            .ready
            .drain(..)
            .map(|d| Bson::Document(d).into_canonical_extjson())
            .collect();
        c.seen += docs.len();
        if let Some(s) = self.steps.borrow_mut().get_mut(c.step) {
            let n = c.seen;
            let plus = if done { "" } else { "+" };
            s["detail"] = if s["write"] == true {
                String::new()
            } else {
                format!("{n}{plus} document{}", if n == 1 { "" } else { "s" })
            }
            .into();
        }
        if !done {
            self.cursors.borrow_mut().insert(id, c);
        }
        Ok(json!({ "id": id, "docs": docs, "done": done }))
    }

    /// Show the user the write and wait for their word; `Ok` when they allow it.
    fn ask(&self, op: &Op, cmd: &Document, database: &mongodb::Database) -> Result<(), Failure> {
        let (matches, note) = match &op.target {
            Some(t) => {
                let n = self.matching(op, t, database)?;
                (n, t.how.says(n))
            }
            None => (None, String::new()),
        };
        let id = self.asks.get() + 1;
        self.asks.set(id);
        let ask = json!({
            "ask": id,
            "what": op.what,
            "on": op.on,
            "db": op.db,
            "count": op.count,
            "matches": matches,
            "note": note,
            "every": op.repeatable,
            "command": db::typed_json(Bson::Document(cmd.clone())),
            "writes": self.writes.get(),
        });
        let step = self.step(op, "asking");
        self.waiting.set(true);
        let since = Instant::now();
        let _ = self.setup.events.send(Event::Ask(ask));
        let mut held = self.setup.answers.borrow_mut();
        let answers = &mut *held;
        let r = self.setup.handle.block_on(async {
            let answered = async {
                while let Some((n, a)) = answers.recv().await {
                    if n == id {
                        return Some(a);
                    }
                }
                None
            };
            tokio::select! {
                biased;
                _ = self.setup.cancel.wake.notified() => Err(Stop::Cancelled),
                a = tokio::time::timeout(ANSWER_WAIT, answered) => match a {
                    Ok(Some(a)) => Ok(a),
                    Ok(None) => Err(Stop::Cancelled),
                    Err(_) => Err(Stop::NoAnswer(op.title())),
                },
            }
        });
        self.waiting.set(false);
        // the time spent waiting is given back, no more
        self.deadline.set(self.deadline.get() + since.elapsed());
        match r {
            Ok(Answer::Stop) => {
                self.mark(op, step, "refused", "you stopped here: not run", None);
                Err(self.stop(Stop::Refused(op.title())))
            }
            Err(s) => {
                self.mark(op, step, "refused", "not run", None);
                Err(self.stop(s))
            }
            Ok(a) => {
                if a == Answer::Every && op.repeatable {
                    self.allowed.borrow_mut().insert(op.kind());
                }
                // it is listed again as it runs
                if step != usize::MAX {
                    self.steps.borrow_mut().truncate(step);
                }
                Ok(())
            }
        }
    }

    /// How many documents a write's filter matches now, up to [`COUNT_MAX`] + 1; `None` when it
    /// could not be counted, which never stops the question.
    fn matching(
        &self,
        op: &Op,
        target: &Target,
        database: &mongodb::Database,
    ) -> Result<Option<i64>, Failure> {
        let mut cmd = mongodb::bson::doc! {
            "count": &op.coll, "query": target.filter.clone(), "limit": COUNT_MAX + 1,
            "maxTimeMS": COUNT_LIMIT.as_millis() as i64,
        };
        // "bob" may be "Bob" to the write
        if let Some(c) = &target.collation {
            cmd.insert("collation", c.clone());
        }
        let r = self.wait(async {
            tokio::time::timeout(COUNT_LIMIT, async { database.run_command(cmd).await }).await
        })?;
        Ok(r.ok().and_then(Result::ok).and_then(|d| whole(d.get("n"))))
    }
}

/// Whether a value holds, at any depth, a stage that writes or JavaScript for the server: the
/// document as it is sent is read here, never a copy of it that could fail to parse.
fn does_more(v: &Bson) -> bool {
    match v {
        Bson::Document(d) => d.iter().any(|(k, v)| {
            matches!(
                k.as_str(),
                "$out" | "$merge" | "$where" | "$function" | "$accumulator"
            ) || does_more(v)
        }),
        Bson::Array(a) => a.iter().any(does_more),
        Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => true,
        _ => false,
    }
}

/// A command's switch as the server reads it, numbers included; `None` for anything else.
fn switch(d: &Document, k: &str) -> Option<bool> {
    match d.get(k) {
        None => Some(false),
        Some(Bson::Boolean(b)) => Some(*b),
        Some(Bson::Double(n)) => Some(*n != 0.0),
        v => whole(v).map(|n| n != 0),
    }
}

/// Which documents a write is for: its filter, and the collation it compares them by.
struct Target {
    filter: Document,
    collation: Option<Bson>,
    how: How,
}

impl Target {
    fn of(d: &Document, filter: &str, how: How) -> Self {
        Self {
            filter: d.get_document(filter).cloned().unwrap_or_default(),
            collation: d.get("collation").cloned(),
            how,
        }
    }
}

fn whole(v: Option<&Bson>) -> Option<i64> {
    match v? {
        Bson::Int32(n) => Some((*n).into()),
        Bson::Int64(n) => Some(*n),
        Bson::Double(n) => Some(*n as i64),
        _ => None,
    }
}

/// What a write does with the documents its filter matches.
#[derive(Debug, PartialEq, Clone, Copy)]
enum How {
    Change { all: bool, upsert: bool },
    /// an upsert that only sets fields on insert: a match leaves everything as it is
    InsertOnly,
    Delete { all: bool },
}

impl How {
    fn says(self, n: Option<i64>) -> String {
        let docs = |n: i64| match n {
            1 => "1 document matches".to_string(),
            n if n > COUNT_MAX => format!("More than {COUNT_MAX} documents match"),
            n => format!("{n} documents match"),
        };
        match (self, n) {
            (_, None) => "Could not count what it matches.".into(),
            (How::InsertOnly | How::Change { upsert: true, .. }, Some(0)) => {
                "Nothing matches now: it inserts a new document.".into()
            }
            (_, Some(0)) => "Nothing matches now: it would change nothing.".into(),
            (How::InsertOnly, Some(n)) => {
                format!("{}: it is already there, so nothing changes.", docs(n))
            }
            (How::Change { all: true, .. }, Some(n)) => format!("{}: all are changed.", docs(n)),
            (How::Delete { all: true }, Some(n)) => format!("{}: all are deleted.", docs(n)),
            (How::Change { .. }, Some(1)) => "1 document matches: it is changed.".into(),
            (How::Delete { .. }, Some(1)) => "1 document matches: it is deleted.".into(),
            (How::Change { .. }, Some(n)) => format!("{}: one of them is changed.", docs(n)),
            (How::Delete { .. }, Some(n)) => format!("{}: one of them is deleted.", docs(n)),
        }
    }
}

/// A command in the panel's words, read from the command itself and never from what the script
/// calls it.
struct Op {
    what: String,
    /// `collection`, with the database in front when it is not the URL's
    on: String,
    db: String,
    coll: String,
    write: bool,
    /// a write that takes a write concern
    known_write: bool,
    /// a read that takes `maxTimeMS`
    limited: bool,
    /// documents it inserts
    count: Option<usize>,
    target: Option<Target>,
    /// may be allowed for the rest of the script at once
    repeatable: bool,
}

impl Op {
    fn read(what: &str, on: &str) -> Self {
        Self {
            what: what.into(),
            on: on.into(),
            db: String::new(),
            coll: String::new(),
            write: false,
            known_write: false,
            limited: false,
            count: None,
            target: None,
            repeatable: false,
        }
    }

    fn of(name: &str, cmd: &Document, own: &mongodb::Database) -> Self {
        Self::named(name, cmd, own.name())
    }

    fn named(db_name: &str, cmd: &Document, own: &str) -> Self {
        let first = cmd.keys().next().cloned().unwrap_or_default();
        let coll = cmd.get_str(&first).unwrap_or_default().to_string();
        let on = match (db_name == own, coll.is_empty()) {
            (true, _) => coll.clone(),
            (false, true) => db_name.to_string(),
            (false, false) => format!("{db_name}.{coll}"),
        };
        let mut op = Self::read(&first, &on);
        op.coll = coll;
        op.db = db_name.to_string();
        let lower = first.to_ascii_lowercase();
        op.write = !db::MONGO_READ_COMMANDS.contains(&lower) || cmd.values().any(does_more);
        if !op.write {
            op.limited = ["find", "aggregate", "count", "distinct"].contains(&lower.as_str());
            if lower == "find" && whole(cmd.get("limit")) == Some(1) {
                op.what = "findOne".into();
            }
            return op;
        }
        let one = |list: &str| -> Option<&Document> {
            match cmd.get_array(list).ok()?.as_slice() {
                [Bson::Document(d)] => Some(d),
                _ => None,
            }
        };
        op.known_write = true;
        match lower.as_str() {
            "insert" => {
                let n = cmd.get_array("documents").map(Vec::len).unwrap_or(0);
                op.what = if n == 1 { "insertOne" } else { "insertMany" }.into();
                op.count = Some(n);
                op.repeatable = true;
            }
            "update" => {
                let read = one("updates").and_then(|u| {
                    Some((u, switch(u, "multi")?, switch(u, "upsert")?))
                });
                if let Some((u, all, upsert)) = read {
                    let change = u.get("u");
                    let whole = change
                        .and_then(Bson::as_document)
                        .is_some_and(|d| !d.keys().any(|k| k.starts_with('$')));
                    let insert_only = change
                        .and_then(Bson::as_document)
                        .is_some_and(|d| d.keys().all(|k| k == "$setOnInsert") && !d.is_empty());
                    op.what = match (all, whole) {
                        (true, _) => "updateMany",
                        (_, true) => "replaceOne",
                        _ => "updateOne",
                    }
                    .into();
                    let how = if insert_only && upsert {
                        How::InsertOnly
                    } else {
                        How::Change { all, upsert }
                    };
                    let t = Target::of(u, "q", how);
                    op.repeatable = !all || !t.filter.is_empty();
                    op.target = Some(t);
                }
            }
            "delete" => {
                if let Some(d) = one("deletes") {
                    let all = whole(d.get("limit")) != Some(1);
                    op.what = if all { "deleteMany" } else { "deleteOne" }.into();
                    // any filter may match everything, so many at once are asked about each time
                    op.repeatable = !all;
                    op.target = Some(Target::of(d, "q", How::Delete { all }));
                }
            }
            "findandmodify" => {
                let (Some(remove), Some(upsert)) = (switch(cmd, "remove"), switch(cmd, "upsert"))
                else {
                    return op;
                };
                op.what = if remove {
                    "findOneAndDelete"
                } else {
                    "findOneAndUpdate"
                }
                .into();
                let how = if remove {
                    How::Delete { all: false }
                } else {
                    How::Change { all: false, upsert }
                };
                op.target = Some(Target::of(cmd, "query", how));
                op.repeatable = true;
            }
            "createindexes" => {
                op.what = "createIndex".into();
                op.repeatable = true;
            }
            "dropindexes" => op.what = "dropIndex".into(),
            "drop" => {
                op.target = Some(Target::of(cmd, "", How::Delete { all: true }));
            }
            "dropdatabase" => op.on = db_name.to_string(),
            "create" => op.what = "createCollection".into(),
            "aggregate" => op.what = "aggregate with $out or $merge".into(),
            _ => op.known_write = false,
        }
        op
    }

    fn step(&self, state: &str) -> Value {
        json!({ "what": self.what, "on": self.on, "write": self.write, "state": state, "detail": "" })
    }

    /// The kind an "every one" covers: the same change on the same collection.
    fn kind(&self) -> String {
        json!([self.what, self.db, self.coll, self.repeatable]).to_string()
    }

    fn title(&self) -> String {
        if self.on.is_empty() {
            self.what.clone()
        } else {
            format!("{} on {}", self.what, self.on)
        }
    }

    /// What a finished command says it did.
    fn outcome(&self, reply: &Document) -> String {
        let n = whole(reply.get("n")).unwrap_or(0);
        if !self.write {
            return match self.what.as_str() {
                "count" => format!("{n}"),
                "distinct" => format!(
                    "{} values",
                    reply.get_array("values").map(Vec::len).unwrap_or(0)
                ),
                _ => String::new(),
            };
        }
        match self.what.as_str() {
            "insertOne" | "insertMany" => format!("{n} inserted"),
            "deleteOne" | "deleteMany" => format!("{n} deleted"),
            "updateOne" | "updateMany" | "replaceOne" => {
                let new = reply.get_array("upserted").map(Vec::len).unwrap_or(0) as i64;
                let changed = whole(reply.get("nModified")).unwrap_or(0);
                if new > 0 {
                    "1 inserted (nothing matched)".into()
                } else {
                    format!("{n} matched, {changed} changed")
                }
            }
            "findOneAndUpdate" | "findOneAndDelete" => {
                let last = reply.get_document("lastErrorObject").ok();
                let n = last.and_then(|l| whole(l.get("n"))).unwrap_or(0);
                if last.is_some_and(|l| l.contains_key("upserted")) {
                    "1 inserted (nothing matched)".into()
                } else if self.what == "findOneAndDelete" {
                    format!("{n} deleted")
                } else {
                    format!("{n} changed")
                }
            }
            _ => "done".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(cmd: Value) -> Op {
        Op::named("app", &db::json_to_doc(&cmd).ok().unwrap(), "app")
    }

    #[test]
    fn a_command_is_named_from_what_it_does() {
        let cases = [
            (json!({"find": "c", "limit": 1}), "findOne", false, false),
            (json!({"aggregate": "c", "pipeline": [{"$match": {}}], "cursor": {}}), "aggregate", false, false),
            (json!({"aggregate": "c", "pipeline": [{"$out": "d"}], "cursor": {}}), "aggregate with $out or $merge", true, false),
            (json!({"insert": "c", "documents": [{}]}), "insertOne", true, true),
            (json!({"update": "c", "updates": [{"q": {}, "u": {"$set": {"a": 1}}}]}), "updateOne", true, true),
            (json!({"update": "c", "updates": [{"q": {}, "u": {"a": 1}}]}), "replaceOne", true, true),
            // everything in the collection: asked about each time
            (json!({"update": "c", "updates": [{"q": {}, "u": {"$set": {"a": 1}}, "multi": true}]}), "updateMany", true, false),
            (json!({"delete": "c", "deletes": [{"q": {}, "limit": 0}]}), "deleteMany", true, false),
            (json!({"delete": "c", "deletes": [{"q": {"a": 1}, "limit": 0}]}), "deleteMany", true, false),
            (json!({"delete": "c", "deletes": [{"q": {"a": 1}, "limit": 1}]}), "deleteOne", true, true),
            // a switch given as a number, as the server takes it, or as something it does not
            (json!({"findAndModify": "c", "query": {}, "remove": 1}), "findOneAndDelete", true, true),
            (json!({"findAndModify": "c", "query": {}, "remove": "x"}), "findAndModify", true, false),
            (json!({"update": "c", "updates": [{"q": {}, "u": {"$set": {"a": 1}}, "multi": 1}]}), "updateMany", true, false),
            (json!({"drop": "c"}), "drop", true, false),
            (json!({"dropDatabase": 1}), "dropDatabase", true, false),
            // unknown, or JavaScript on the server: asked about too
            (json!({"fooBar": 1}), "fooBar", true, false),
            (json!({"find": "c", "filter": {"$where": "sleep(1)"}}), "find", true, false),
            // several changes in one command are never waved through as one
            (json!({"delete": "c", "deletes": [{"q": {}, "limit": 1}, {"q": {}, "limit": 0}]}), "delete", true, false),
        ];
        for (cmd, what, write, repeatable) in cases {
            let o = op(cmd.clone());
            assert_eq!((o.what.as_str(), o.write, o.repeatable), (what, write, repeatable), "{cmd}");
        }
    }

    #[test]
    fn an_allowed_kind_covers_its_own_collection_and_database_only() {
        let ins = json!({"insert": "c", "documents": [{}]});
        let other = Op::named("other", &db::json_to_doc(&ins).ok().unwrap(), "app");
        assert_ne!(op(ins.clone()).kind(), other.kind());
        assert_ne!(op(ins).kind(), op(json!({"insert": "d", "documents": [{}]})).kind());
        // `prod.users` of the database app, and `users` of the database prod, read the same
        let dotted = op(json!({"insert": "prod.users", "documents": [{}]}));
        let far = db::json_to_doc(&json!({"insert": "users", "documents": [{}]}));
        let far = Op::named("prod", &far.ok().unwrap(), "app");
        assert_eq!(dotted.on, far.on);
        assert_ne!(dotted.kind(), far.kind());
    }

    #[test]
    fn a_write_nested_past_what_json_reads_is_still_a_write() {
        let mut deep = Bson::Int32(1);
        for _ in 0..200 {
            deep = Bson::Document(mongodb::bson::doc! { "a": deep });
        }
        let cmd = mongodb::bson::doc! { "delete": "c", "deletes": [{ "q": {}, "limit": 0 }], "comment": deep.clone() };
        assert!(Op::named("app", &cmd, "app").write);
        let mut stage = deep;
        for _ in 0..3 {
            stage = Bson::Document(mongodb::bson::doc! { "$merge": stage });
        }
        let cmd = mongodb::bson::doc! { "aggregate": "c", "pipeline": [stage] };
        assert!(Op::named("app", &cmd, "app").write);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn async_work_nobody_waited_for_still_runs_and_its_error_is_told() {
        let r = run("a1", "[1, 2].forEach(async (x) => { print('a', x); await null; await null; print('b', x) });", 10.0).await;
        assert_eq!(r["script"]["output"], json!(["a 1", "a 2", "b 1", "b 2"]), "{r}");
        let r = run("a2", "[1].forEach(async () => { await null; throw new Error('lost') });", 10.0).await;
        assert_eq!(r["error"], "lost (line 1)", "{r}");
        let r = run("a3", "async function f() { throw new Error('mine') }\nconst p = f();\ntry { await p } catch (e) { print('caught') }", 10.0).await;
        assert_eq!((&r["ok"], &r["script"]["output"][0]), (&json!(true), &json!("caught")), "{r}");
        let r = run("a4", "(async () => { while (true) await null })();", 1.0).await;
        assert_eq!(r["detail"]["kind"], "timeout", "{r}");
    }

    #[test]
    fn shell_lines_become_calls_and_keep_their_place() {
        assert_eq!(
            shell_lines("use app\n show collections;\r\nconst use = 1\nuser x"),
            "use(\"app\");\nshow(\"collections\");\r\nconst use = 1\nuser x"
        );
    }

    /// Run a script that never reaches a server.
    async fn run(id: &str, script: &str, timeout_s: f64) -> Value {
        start(Json(StartReq {
            id: id.into(),
            url: Some("mongodb://127.0.0.1:1/app?serverSelectionTimeoutMS=200".into()),
            query: Some(script.into()),
            timeout_s: Some(timeout_s),
        }))
        .await
        .0
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_runs_and_its_errors_name_the_line() {
        let r = run("t1", "const a = [1, 2].map(x => x * 2);\nprint('sum', a[0] + a[1]);\nprintjson({ id: ObjectId('65a1b2c3d4e5f60718293a4b'), n: NumberLong('9007199254740993') });\nawait 5", 10.0).await;
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["script"]["output"], json!(["sum 6", "{ id: ObjectId('65a1b2c3d4e5f60718293a4b'), n: Long('9007199254740993') }", "5"]));
        let r = run("t2", "const p = null;\nif (!p) throw new Error('no platform 50');", 10.0).await;
        assert_eq!(r["error"], "no platform 50 (line 2)", "{r}");
        assert_eq!(r["detail"]["kind"], "script");
        let r = run("t3", "print(1);\nconst = 3", 10.0).await;
        assert!(r["error"].as_str().unwrap().contains("(line 2)"), "{r}");
        assert_eq!(r["script"]["output"], json!([]), "a syntax error runs nothing");
        let r = run("t4", "db.users.findOne({ _id: undefined })", 10.0).await;
        assert!(r["error"].as_str().unwrap().contains("filter._id is undefined"), "{r}");
        let r = run("t5", "db.users.watch()", 10.0).await;
        assert!(r["error"].as_str().unwrap().contains("db.users.watch() is not supported"), "{r}");
        let r = run("t6", "db.c.updateOne({}, { a: 1 })", 10.0).await;
        assert!(r["error"].as_str().unwrap().contains("replaceOne"), "{r}");
        let r = run("t7", "use other\nprint(db.getName())", 10.0).await;
        assert_eq!(r["script"]["output"], json!(["other"]), "{r}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_has_the_language_and_nothing_else() {
        let r = run("s1", "print(typeof std, typeof os, typeof XMLHttpRequest, typeof native)", 10.0).await;
        assert_eq!(r["script"]["output"][0], "undefined undefined undefined undefined", "{r}");
        for (id, script) in [("s2", "require('fs')"), ("s3", "fetch('http://x')")] {
            let r = run(id, script, 10.0).await;
            assert!(r["error"].as_str().unwrap().contains("not supported"), "{r}");
        }
        let r = run("s5", "async function main() { await null; throw new Error('late') }\nmain()", 10.0).await;
        assert_eq!(r["error"], "late (line 1)", "{r}");
        let r = run("s4", "import('fs')", 10.0).await;
        assert_eq!(r["ok"], false, "{r}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_without_end_or_measure_is_stopped() {
        let r = run("e1", "while (true) { try { while (true); } catch (e) {} }", 1.0).await;
        assert_eq!(r["detail"]["kind"], "timeout", "{r}");
        let r = run("e2", "const a = []; while (true) a.push('x'.repeat(1e6) + a.length)", 20.0).await;
        assert!(r["error"].as_str().unwrap().contains("256 MB"), "{r}");
        let r = run("e3", "const f = () => f(); f()", 10.0).await;
        assert_eq!(r["ok"], false, "{r}");
        let r = run("e4", "let o = {}; o.o = o; db.c.insertOne(o)", 10.0).await;
        assert!(r["error"].as_str().unwrap().contains("refers to itself"), "{r}");
        let going = tokio::spawn(async { run("e5", "while (true);", 60.0).await });
        while !cancel("e5") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let r = going.await.unwrap();
        assert_eq!(r["cancelled"], true, "{r}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_out_of_reach_is_told_as_for_a_query() {
        let r = run("u1", "print('before');\ndb.c.findOne()", 10.0).await;
        assert_eq!(r["detail"]["kind"], "connect", "{r}");
        assert!(r["detail"]["hints"].to_string().contains("Line 2 of the script"), "{r}");
        assert_eq!(r["script"]["steps"][0]["state"], "failed", "{r}");
        // caught by the script, it is the script's own business
        let r = run("u2", "try { db.c.findOne() } catch (e) { print(e.name) }", 10.0).await;
        assert_eq!(r["script"]["output"], json!(["MongoServerError"]), "{r}");
    }
}
