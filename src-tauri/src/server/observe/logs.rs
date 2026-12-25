//! The Logs panel's sources: a file on this machine, followed as it grows (`/api/logs/file`), a
//! Kubernetes Deployment's pods or one pod (`/api/logs/pod`), or a registered command's output
//! (the Commands stream, tagged with the source's name). What each
//! source printed lately is kept here too, for the assistant to read through a source the user
//! marked "AI can read" (`logs_read`, `watch`).

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::get,
    Router,
};
use futures_util::Stream;
use once_cell::sync::Lazy;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::server::ai::mask::{lines_for_ai, LINES_BEFORE};

/// What a command source printed lately, kept for the assistant (the panel keeps its own): at
/// most this many lines and bytes per source, this many sources, and this many bytes in all (the
/// oldest lines of the source quiet the longest go first).
const KEPT_LINES: usize = 20_000;
const KEPT_BYTES: usize = 4 * 1024 * 1024;
const KEPT_SOURCES: usize = 64;
const KEPT_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// The most of a followed file read at one look; more waits for the next, right away.
const READ_CHUNK: u64 = 4 * 1024 * 1024;
/// The first bytes of a followed file, compared at each look: a file emptied and written again
/// between two looks (logrotate's copytruncate) starts differently.
const HEAD: usize = 64;
/// The longest line, in bytes; a longer one comes in pieces.
const LINE_MAX: usize = 64 * 1024;
/// How far back a file is read for its last lines, at most.
const BACK_BYTES: u64 = 4 * 1024 * 1024;
/// How often a followed file is looked at for new lines.
const POLL: Duration = Duration::from_millis(250);
/// Looks at a followed file that fail in a row before the tab says it cannot be read (2 s).
const FAILING_AFTER: u32 = 8;
/// How often a Deployment's pods are listed again, so a pod a rollout starts joins its log.
const PODS_EVERY: Duration = Duration::from_secs(5);

/// One line a source printed: when it arrived (ms since the epoch) and its text.
#[derive(Clone, Debug)]
struct LogLine {
    pub at: i64,
    pub text: String,
}

struct Kept {
    lines: VecDeque<LogLine>,
    bytes: usize,
    tx: broadcast::Sender<LogLine>,
}

static KEPT: Lazy<Mutex<HashMap<String, Kept>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Keep a line `source` printed, and tell whoever waits on it.
pub fn keep(source: &str, text: &str) {
    let line = LogLine {
        at: now_ms(),
        text: text.to_owned(),
    };
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if !all.contains_key(source) && all.len() >= KEPT_SOURCES {
        // a new source past the limit: the one quiet the longest goes
        let quietest = all
            .iter()
            .min_by_key(|(_, k)| k.lines.back().map_or(0, |l| l.at))
            .map(|(k, _)| k.clone());
        if let Some(k) = quietest {
            all.remove(&k);
        }
    }
    let kept = all.entry(source.to_owned()).or_insert_with(|| Kept {
        lines: VecDeque::new(),
        bytes: 0,
        tx: broadcast::channel(1024).0,
    });
    kept.bytes += line.text.len();
    kept.lines.push_back(line.clone());
    while kept.lines.len() > KEPT_LINES || kept.bytes > KEPT_BYTES {
        match kept.lines.pop_front() {
            Some(old) => kept.bytes -= old.text.len(),
            None => break,
        }
    }
    let _ = kept.tx.send(line);
    within_budget(&mut all, KEPT_TOTAL_BYTES);
}

/// Every source's kept lines together held to `budget` bytes: the oldest lines of the source
/// quiet the longest go first.
fn within_budget(all: &mut HashMap<String, Kept>, budget: usize) {
    let mut total: usize = all.values().map(|k| k.bytes).sum();
    while total > budget {
        let Some(quietest) = all
            .iter()
            .filter(|(_, k)| !k.lines.is_empty())
            .min_by_key(|(_, k)| k.lines.back().map_or(0, |l| l.at))
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        let k = all.get_mut(&quietest).expect("just found");
        // a tenth of it at a time, at least one line
        let drop = (k.lines.len() / 10).max(1);
        for _ in 0..drop {
            if let Some(old) = k.lines.pop_front() {
                k.bytes -= old.text.len();
                total -= old.text.len();
            }
        }
    }
}

/// What `source` printed lately, oldest first, without starting to keep it: a read must not make
/// a source look open.
fn kept_lines(source: &str) -> Vec<LogLine> {
    KEPT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(source)
        .map(|k| k.lines.iter().cloned().collect())
        .unwrap_or_default()
}

/// Pod log streams open in the window, by the source they are: the assistant reads a source the
/// window follows from what it kept, and any other from the cluster (kept lines outlive the tab
/// that printed them, so they do not say the source is open).
static LIVE_PODS: Lazy<Mutex<HashMap<String, usize>>> = Lazy::new(|| Mutex::new(HashMap::new()));

/// Counts an open pod stream of a source while it lives.
struct LivePod(String);
impl LivePod {
    fn open(source: &str) -> Self {
        *LIVE_PODS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(source.to_owned())
            .or_insert(0) += 1;
        LivePod(source.to_owned())
    }
}
impl Drop for LivePod {
    fn drop(&mut self) {
        let mut all = LIVE_PODS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = all.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                all.remove(&self.0);
            }
        }
    }
}

fn pod_open(source: &str) -> bool {
    LIVE_PODS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(source)
}

/// What following a Deployment's pods gives: a line (its pod, then the line as the pod wrote it),
/// a notice, that the pods were listed (how many), or that they could not be listed at all.
enum Followed {
    Line(String, String),
    Notice(String),
    Ready(usize),
    Failed(String),
}

/// Every pod of a Deployment followed the way `stern` does: listed again every [`PODS_EVERY`]
/// so a pod a rollout starts joins; each pod's last `back` lines (a pod that joins later: up to
/// `joining_back`, since all of it is new), or with `since` its lines of that many seconds, then
/// its new lines. Every task it starts ends when
/// this is dropped, whether or not its pod prints again.
struct PodFollow {
    rx: tokio::sync::mpsc::Receiver<Followed>,
    tasks: std::sync::Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Drop for PodFollow {
    fn drop(&mut self) {
        for t in self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            t.abort();
        }
    }
}

fn follow_pods(
    t: crate::server::operate::kube::Target,
    container: Option<String>,
    back: i64,
    joining_back: i64,
    since: Option<i64>,
) -> PodFollow {
    let (tx, rx) = tokio::sync::mpsc::channel::<Followed>(4096);
    let tasks: std::sync::Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Default::default();
    let kept = tasks.clone();
    let lister = tokio::spawn(async move {
        let mut followed: std::collections::HashSet<String> = Default::default();
        let mut first = true;
        let mut every = tokio::time::interval(PODS_EVERY);
        loop {
            every.tick().await;
            let pods = match crate::server::operate::kube::pods_of(&t, container.as_deref()).await {
                Ok(p) => p,
                Err(e) if first => {
                    let _ = tx.send(Followed::Failed(e)).await;
                    return;
                }
                Err(e) => {
                    if tx
                        .send(Followed::Notice(format!(
                            "could not list the pods again: {e}"
                        )))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    continue;
                }
            };
            if first && tx.send(Followed::Ready(pods.len())).await.is_err() {
                return;
            }
            for (name, from) in pods {
                if !followed.insert(name.clone()) {
                    continue;
                }
                let tail = if first { back } else { joining_back };
                // a pod that joins later is all new: `since` is for the pods there at the start
                let since = if first { since } else { None };
                let (t, tx) = (t.clone(), tx.clone());
                let task = tokio::spawn(async move {
                    let lines = match crate::server::operate::kube::pod_log(
                        &t,
                        &name,
                        Some(&from),
                        tail,
                        since,
                        false,
                        true,
                    )
                    .await
                    {
                        Ok((_, l)) => l,
                        Err(e) => {
                            let _ = tx.send(Followed::Notice(format!("{name}: {e}"))).await;
                            return;
                        }
                    };
                    futures_util::pin_mut!(lines);
                    while let Some(line) = futures_util::StreamExt::next(&mut lines).await {
                        let sent = match line {
                            Ok(l) => tx.send(Followed::Line(name.clone(), l)).await,
                            Err(e) => {
                                tx.send(Followed::Notice(format!("{name}: the log stopped ({e})")))
                                    .await
                            }
                        };
                        if sent.is_err() {
                            return;
                        }
                    }
                    let _ = tx
                        .send(Followed::Notice(format!(
                            "{name}: its log ended (the pod stopped or went away)"
                        )))
                        .await;
                });
                kept.lock().unwrap_or_else(|e| e.into_inner()).push(task);
            }
            first = false;
            // the ended ones need not be kept
            kept.lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|t| !t.is_finished());
        }
    });
    tasks.lock().unwrap_or_else(|e| e.into_inner()).push(lister);
    PodFollow { rx, tasks }
}

/// The lines `source` printed lately, oldest first, and a feed of the next ones.
fn kept(source: &str) -> (Vec<LogLine>, broadcast::Receiver<LogLine>) {
    let mut all = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = all.entry(source.to_owned()).or_insert_with(|| Kept {
        lines: VecDeque::new(),
        bytes: 0,
        tx: broadcast::channel(1024).0,
    });
    (kept.lines.iter().cloned().collect(), kept.tx.subscribe())
}

pub fn routes() -> Router {
    Router::new()
        .route("/file", get(file))
        .route("/pod", get(pod))
        .route("/sls", get(sls_follow))
}

/// A notice event: something about the source, said with when it happened.
fn notice_event(text: &str) -> Event {
    Event::default()
        .event("notice")
        .data(json!({ "notice": text, "at": now_ms() }).to_string())
}

/// Follow an SLS query: its newest lines of the window it looks back over, then every
/// [`super::sls::POLL`] those written since, each once (a look goes back [`super::sls::LATE`]
/// seconds for lines indexed late). A window that ends in the past is read once. After each look
/// a `look` event says when and how many lines were new.
async fn sls_follow(
    Query(q): Query<HashMap<String, String>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = async_stream::stream! {
        let v = Value::Object(q.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect());
        let query = match super::sls::Query::of(&v) {
            Ok(x) => x,
            Err(e) => { yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string())); return; }
        };
        let now = super::sls::now();
        let (from, to) = match super::sls::window(&query, None, None, now) {
            Ok(w) => w,
            Err(e) => { yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string())); return; }
        };
        let closed = query.to.is_some() && to < now;
        let (lines, more) = match super::sls::run(&query, from, to, query.lines, None).await {
            Ok(x) => x,
            Err(e) => { yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string())); return; }
        };
        let span = match (&query.from, closed) {
            (Some(f), true) => format!("{f} to {}", query.to.as_deref().unwrap_or_default()),
            (Some(f), false) => format!("since {f}"),
            _ => format!("last {} min", query.minutes),
        };
        yield Ok(Event::default().event("ready").data(format!("{}/{} ({span})", query.project, query.logstore)));
        if more {
            yield Ok(notice_event(&format!("the window holds more than {} lines: the newest {} are shown; narrow the query or the window for the rest", query.lines, query.lines)));
        }
        let mut cursor = super::sls::Cursor::new(from);
        let shown = cursor.take(lines, to);
        for l in &shown {
            yield Ok(line_event(&l.text));
        }
        if closed {
            yield Ok(Event::default().event("end").data(json!({ "notice": "the window has ended: nothing more to follow" }).to_string()));
            return;
        }
        yield Ok(Event::default().event("look").data(json!({ "at": now_ms(), "new": shown.len(), "everySeconds": super::sls::POLL.as_secs() }).to_string()));
        loop {
            tokio::time::sleep(super::sls::POLL).await;
            let to = super::sls::now();
            match super::sls::run(&query, cursor.from(), to, super::sls::PAGED_MAX, None).await {
                Ok((lines, more)) => {
                    if more {
                        yield Ok(notice_event(&format!("more than {} lines since the last look: the older ones were skipped; narrow the query", super::sls::PAGED_MAX)));
                    }
                    let new = cursor.take(lines, to);
                    for l in &new {
                        yield Ok(line_event(&l.text));
                    }
                    yield Ok(Event::default().event("look").data(json!({ "at": now_ms(), "new": new.len(), "everySeconds": super::sls::POLL.as_secs() }).to_string()));
                }
                Err(e) => yield Ok(notice_event(&format!("the last look failed, trying again: {e}"))),
            }
        }
    };
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

/// `path` as a file to follow: `~` is the home folder; it must be a full path to a file.
fn file_path(path: &str) -> Result<PathBuf, String> {
    let path = path.trim();
    let p = match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("no home folder to read ~ from")?
            .join(rest),
        None => PathBuf::from(path),
    };
    if !p.is_absolute() {
        return Err(format!(
            "{path} is not a full path; write it from / (or ~/)"
        ));
    }
    match std::fs::metadata(&p) {
        Ok(m) if m.is_file() => Ok(p),
        Ok(_) => Err(format!("{} is not a file", p.display())),
        Err(e) => Err(format!("{} cannot be read ({e})", p.display())),
    }
}

/// The text of `bytes` as lines: split at `\n`, a `\r` before it dropped, a line longer than
/// [`LINE_MAX`] in pieces, and not UTF-8 shown as well as it can be.
fn split_lines(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == b'\n')
        .flat_map(|l| {
            l.chunks(LINE_MAX.max(1))
                .map(|c| c.to_vec())
                .collect::<Vec<_>>()
        })
        .map(|l| {
            let t = String::from_utf8_lossy(&l).into_owned();
            t.strip_suffix('\r').map(str::to_owned).unwrap_or(t)
        })
        .collect()
}

/// The last `n` lines of the file at `path`, read from at most [`BACK_BYTES`] before its end, and
/// the offset just after them (where following goes on).
pub fn last_lines(path: &Path, n: usize) -> std::io::Result<(Vec<String>, u64)> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let from = len.saturating_sub(BACK_BYTES);
    f.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    f.take(len - from).read_to_end(&mut buf)?;
    // a partial first line (the read started inside it) and the empty one after a final newline
    // are not lines
    let mut body: &[u8] = &buf;
    if from > 0 {
        if let Some(i) = body.iter().position(|&b| b == b'\n') {
            body = &body[i + 1..];
        }
    }
    if body.last() == Some(&b'\n') {
        body = &body[..body.len() - 1];
    }
    let lines = if body.is_empty() {
        Vec::new()
    } else {
        split_lines(body)
    };
    let skip = lines.len().saturating_sub(n);
    Ok((lines.into_iter().skip(skip).collect(), len))
}

/// A file followed from `offset`: the next complete lines whenever it grows, starting again from
/// the top when it is cut short (truncated) or replaced (rotated).
struct Follow {
    path: PathBuf,
    file: std::fs::File,
    offset: u64,
    partial: Vec<u8>,
    head: Vec<u8>,
    #[cfg(unix)]
    inode: u64,
}

/// `path` opened for reading only when it is a plain file, and without waiting: a name that now
/// points at a FIFO or a device would otherwise hold the reader (and its thread) forever.
fn open_file(path: &Path) -> std::io::Result<std::fs::File> {
    if !std::fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other(format!(
            "{} is no longer a plain file",
            path.display()
        )));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

/// The first [`HEAD`] bytes of `file`.
fn head_of(file: &std::fs::File) -> Vec<u8> {
    let mut buf = vec![0; HEAD];
    let mut f = file;
    let n = f
        .seek(SeekFrom::Start(0))
        .and_then(|_| f.read(&mut buf))
        .unwrap_or(0);
    buf.truncate(n);
    buf
}

/// What a look at a followed file found.
enum Found {
    Lines(Vec<String>),
    StartedOver(&'static str),
}

impl Follow {
    fn open(path: &Path, offset: u64) -> std::io::Result<Self> {
        let file = open_file(path)?;
        let head = head_of(&file);
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            file.metadata()?.ino()
        };
        Ok(Follow {
            path: path.to_owned(),
            file,
            offset,
            partial: Vec::new(),
            head,
            #[cfg(unix)]
            inode,
        })
    }

    /// Whether more is written than read: the next look comes at once.
    fn behind(&self) -> bool {
        self.file.metadata().is_ok_and(|m| m.len() > self.offset)
    }

    fn look(&mut self) -> std::io::Result<Found> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // rotated: the name now points at another file
            if let Ok(m) = std::fs::metadata(&self.path) {
                if m.ino() != self.inode && m.is_file() {
                    *self = Follow::open(&self.path.clone(), 0)?;
                    return Ok(Found::StartedOver(
                        "the file was replaced (rotated); following the new one from its start",
                    ));
                }
            }
        }
        let len = self.file.metadata()?.len();
        // cut short, or emptied and written again since the last look
        let head = head_of(&self.file);
        let rewritten = !self.head.is_empty()
            && !head.starts_with(&self.head[..self.head.len().min(head.len())]);
        if self.head.len() < HEAD && !rewritten {
            self.head = head.clone();
        }
        if len < self.offset || rewritten {
            self.offset = 0;
            self.partial.clear();
            self.head = head;
            return Ok(Found::StartedOver(
                "the file was cut short (truncated); following it from its start",
            ));
        }
        if len == self.offset {
            return Ok(Found::Lines(Vec::new()));
        }
        self.file.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        (&self.file)
            .take((len - self.offset).min(READ_CHUNK))
            .read_to_end(&mut buf)?;
        self.offset += buf.len() as u64;
        self.partial.extend_from_slice(&buf);
        // complete lines only; the rest waits for its newline, unless it is already too long
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            if self.partial.len() >= LINE_MAX {
                let line = std::mem::take(&mut self.partial);
                return Ok(Found::Lines(split_lines(&line)));
            }
            return Ok(Found::Lines(Vec::new()));
        };
        let rest = self.partial.split_off(end + 1);
        let complete = std::mem::replace(&mut self.partial, rest);
        Ok(Found::Lines(split_lines(&complete[..complete.len() - 1])))
    }
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    /// The last lines to start with; default 200, at most 50 000.
    back: Option<usize>,
}

fn line_event(text: &str) -> Event {
    Event::default()
        .event("line")
        .data(line_data(text, None).to_string())
}

/// A `line` event's data: the line as its source wrote it and when it came; a line of one of a
/// Deployment's pods names that pod apart, so the page reads the line's own JSON, level and time
/// rather than the pod's name in front of them.
fn line_data(text: &str, pod: Option<&str>) -> Value {
    let mut d = json!({ "text": text, "at": now_ms() });
    if let Some(p) = pod {
        d["pod"] = json!(p);
    }
    d
}

/// One line followed from pod `pod`; what the assistant reads keeps it marked `pod | line`.
fn pod_line_event(source: &str, pod: &str, text: &str) -> Event {
    if !source.is_empty() {
        keep(source, &format!("{pod} | {text}"));
    }
    Event::default()
        .event("line")
        .data(line_data(text, Some(pod)).to_string())
}

/// Follow a file: its last lines, then each new one as it is written, until the page goes away.
async fn file(Query(q): Query<FileQuery>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = async_stream::stream! {
        let path = match file_path(&q.path) {
            Ok(p) => p,
            Err(e) => {
                yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string()));
                return;
            }
        };
        let back = q.back.unwrap_or(200).min(50_000);
        let (lines, offset) = match last_lines(&path, back) {
            Ok(x) => x,
            Err(e) => {
                yield Ok(Event::default().event("error").data(json!({ "error": format!("{} cannot be read ({e})", path.display()) }).to_string()));
                return;
            }
        };
        yield Ok(Event::default().event("ready").data(path.display().to_string()));
        for l in &lines {
            yield Ok(line_event(l));
        }
        let mut follow = match Follow::open(&path, offset) {
            Ok(f) => f,
            Err(e) => {
                yield Ok(Event::default().event("error").data(json!({ "error": e.to_string() }).to_string()));
                return;
            }
        };
        // a look that fails is mostly a rotation in progress: looked at again. Failing for
        // [`FAILING_AFTER`] looks in a row (deleted for good, its permission taken) is said once,
        // and that it reads again once it does.
        let mut failing = 0u32;
        loop {
            if !follow.behind() {
                tokio::time::sleep(POLL).await;
            }
            match follow.look() {
                Ok(found) => {
                    if failing >= FAILING_AFTER {
                        yield Ok(notice_event(&format!("{} can be read again", path.display())));
                    }
                    failing = 0;
                    match found {
                        Found::Lines(lines) => {
                            for l in &lines {
                                yield Ok(line_event(l));
                            }
                        }
                        Found::StartedOver(why) => yield Ok(notice_event(why)),
                    }
                }
                Err(e) => {
                    failing += 1;
                    if failing == FAILING_AFTER {
                        yield Ok(notice_event(&format!("{} cannot be read ({e}); still trying", path.display())));
                    }
                }
            }
        }
    };
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

#[derive(Deserialize)]
struct PodQuery {
    #[serde(default)]
    kubeconfig: String,
    context: String,
    namespace: String,
    #[serde(default)]
    deployment: String,
    /// One pod; empty: every pod of the Deployment, each line marked with its pod.
    #[serde(default)]
    pod: String,
    /// Empty: each pod's default container.
    #[serde(default)]
    container: String,
    back: Option<i64>,
    /// Every line of the last this many seconds instead of the last `back` lines.
    since: Option<i64>,
    /// The run before the last restart (why it crashed), read once.
    #[serde(default)]
    previous: bool,
    /// The Logs source this is, so the assistant can read what it printed.
    #[serde(default)]
    source: String,
}

/// Follow a pod's log, or every pod of a Deployment the way `stern` does: each pod's last lines,
/// then each new line marked with its pod; a pod a rollout starts joins within a few seconds,
/// and one that goes away says so.
async fn pod(Query(q): Query<PodQuery>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = async_stream::stream! {
        // counted open while the page reads it: the assistant then reads what it kept
        let _live = (!q.source.is_empty()).then(|| LivePod::open(&q.source));
        let t = crate::server::operate::kube::Target { kubeconfig: q.kubeconfig.clone(), context: q.context.clone(), namespace: q.namespace.clone(), deployment: q.deployment.clone() };
        let back = q.back.unwrap_or(200).clamp(0, 50_000);
        let since = q.since.filter(|s| *s > 0);
        let container = (!q.container.is_empty()).then_some(q.container.clone());
        let emit = |text: String| {
            if !q.source.is_empty() {
                keep(&q.source, &text);
            }
            line_event(&text)
        };
        if !q.pod.is_empty() {
            match crate::server::operate::kube::pod_log(&t, &q.pod, container.as_deref(), back, since, q.previous, true).await {
                Err(e) => yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string())),
                Ok((from, lines)) => {
                    yield Ok(Event::default().event("ready").data(format!("{}/{} ({from})", q.namespace, q.pod)));
                    futures_util::pin_mut!(lines);
                    while let Some(line) = futures_util::StreamExt::next(&mut lines).await {
                        match line {
                            Ok(l) => yield Ok(emit(l)),
                            Err(e) => { yield Ok(notice_event(&format!("the log stopped: {e}"))); break; }
                        }
                    }
                    // the end on purpose, said as such: the page stops without calling it an error
                    let why = if q.previous { "that is the whole of the run before its last restart" } else { "the pod's log ended (the pod stopped or went away)" };
                    yield Ok(Event::default().event("end").data(json!({ "notice": why }).to_string()));
                }
            }
            return;
        }
        // every pod of the Deployment; dropping the page's stream drops `pods`, which ends its tasks
        let mut pods = follow_pods(t, container, back, back, since);
        while let Some(got) = pods.rx.recv().await {
            match got {
                Followed::Line(pod, text) => yield Ok(pod_line_event(&q.source, &pod, &text)),
                Followed::Notice(n) => yield Ok(notice_event(&n)),
                Followed::Ready(n) => yield Ok(Event::default().event("ready").data(format!("{}/{} ({n} pods)", q.namespace, q.deployment))),
                Followed::Failed(e) => { yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string())); return; }
            }
        }
    };
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

// ---------- the assistant ----------

/// For an SLS source, a query of the assistant's own (on the source's project and logstore,
/// read only) and the window to run it over; each left out: the source's saved one.
#[derive(Debug, Default)]
pub struct SlsAsk {
    pub query: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// A line the assistant reads, and when it was printed or arrived (RFC 3339) where that is known
/// apart from the line itself: a command's and an open pod's (when Conduit got it), a pod's read
/// from the cluster (when the cluster got it). A file's and an SLS line's carry their own.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadLine {
    pub at: Option<String>,
    pub text: String,
}

fn plain(text: String) -> ReadLine {
    ReadLine { at: None, text }
}

fn rfc3339_ms(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// Of a source's `lines`, the last `n` containing `contains`, masked: what each says is judged by
/// the lines around it, and matched as the assistant reads it ([`lines_for_ai`]).
fn shown(mut lines: Vec<ReadLine>, n: usize, contains: Option<&str>) -> Vec<ReadLine> {
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    let picked = lines_for_ai(&texts, n, |l| contains.is_none_or(|c| l.contains(c)));
    let mut at = |i: usize| lines[i].at.take();
    picked
        .into_iter()
        .map(|(i, text)| ReadLine { at: at(i), text })
        .collect()
}

/// The last `n` lines of a saved source, masked, newest last, those containing `contains` only: a file is
/// read from disk; a command's from what it printed while open in the window; a pod source the
/// window follows from what it kept, any other from the cluster; an SLS query run again for its
/// window (`contains` is SLS's own full-text match there: whole words, any case).
pub async fn read_any(
    source: &Value,
    n: usize,
    contains: Option<&str>,
    sls: &SlsAsk,
) -> Result<Vec<ReadLine>, String> {
    let name = source["name"].as_str().unwrap_or_default();
    // an SLS query runs again, for its window, whether or not the window has it open
    if source["kind"] == "sls" {
        let mut q = super::sls::Query::of(source)?;
        if let Some(own) = sls
            .query
            .as_deref()
            .map(str::trim)
            .filter(|x| !x.is_empty())
        {
            q.query = own.to_string();
        }
        let (from, to) = super::sls::window(
            &q,
            sls.from.as_deref(),
            sls.to.as_deref(),
            super::sls::now(),
        )?;
        let n = (n as u32).min(q.lines);
        let (lines, _) = super::sls::run(&q, from, to, n, contains).await?;
        let lines = lines.into_iter().map(|l| plain(l.text)).collect();
        return Ok(shown(lines, usize::MAX, None));
    }
    if sls.query.is_some() || sls.from.is_some() || sls.to.is_some() {
        return Err(format!(
            "{name} is not an SLS source: query, from and to are for SLS sources only"
        ));
    }
    if source["kind"] != "pod" || pod_open(name) {
        return read(source, n, contains);
    }
    let t: crate::server::operate::kube::Target =
        serde_json::from_value(source.clone()).map_err(|e| e.to_string())?;
    pod_lines(&t, source, n, contains)
        .await
        .map_err(|e| crate::server::operate::kube::without_kubeconfig_path(&t, &e))
}

/// A pod source's last `n` lines (those containing `contains`), read from the cluster.
async fn pod_lines(
    t: &crate::server::operate::kube::Target,
    source: &Value,
    n: usize,
    contains: Option<&str>,
) -> Result<Vec<ReadLine>, String> {
    let container = source["container"].as_str().filter(|c| !c.is_empty());
    // more than asked, so a filter still finds enough, and the masking sees what came before
    let want = if contains.is_some() { 5_000 } else { n } + LINES_BEFORE;
    let lines = crate::server::operate::kube::last_lines(
        t,
        source["pod"].as_str().unwrap_or_default(),
        container,
        want as i64,
    )
    .await?;
    let lines = lines
        .into_iter()
        .map(|(at, text)| ReadLine {
            at: Some(at).filter(|a| !a.is_empty()),
            text,
        })
        .collect();
    Ok(shown(lines, n, contains))
}

/// What a source whose lines Conduit keeps (a command, an open pod) printed, masked, or why there is
/// nothing to read.
pub fn read(source: &Value, n: usize, contains: Option<&str>) -> Result<Vec<ReadLine>, String> {
    let name = source["name"].as_str().unwrap_or_default();
    let lines: Vec<ReadLine> = match source["kind"].as_str() {
        Some("file") => {
            let path = file_path(source["path"].as_str().unwrap_or_default())?;
            // more than asked, so a filter still finds enough, and the masking sees what came before
            let want = if contains.is_some() { 50_000 } else { n } + LINES_BEFORE;
            last_lines(&path, want)
                .map_err(|e| format!("{} cannot be read ({e})", path.display()))?
                .0
                .into_iter()
                .map(plain)
                .collect()
        }
        kind => {
            let kept = kept_lines(name);
            // a pod open in the window that has printed nothing yet has nothing to give: that is
            // the answer. A command not running has never been asked to print.
            if kept.is_empty() && kind != Some("pod") {
                return Err(format!(
                    "\"{name}\" runs a command, and it is not running in Conduit's window: ask the user to open it in the Logs panel"
                ));
            }
            kept.into_iter()
                .map(|l| ReadLine {
                    at: rfc3339_ms(l.at),
                    text: l.text,
                })
                .collect()
        }
    };
    Ok(shown(lines, n, contains))
}

/// How long a wait goes on taking lines once one came: they are judged together, since the line
/// that says what a block is may come after it (`kind: Secret` after its `data`).
const SETTLE: Duration = Duration::from_millis(200);

/// What `$next` (a future of `Option`, made again for each) gives until `$deadline`: the first,
/// and those that come within [`SETTLE`] of it. Empty when none came, or there are no more. (A
/// macro: a function taking an async closure is not provably `Send`, which a tool's answer must be.)
macro_rules! burst {
    ($deadline:expr, $next:expr) => {{
        let mut got = Vec::new();
        let mut until: Instant = $deadline;
        while let Ok(Some(x)) = tokio::time::timeout_at(until.into(), $next).await {
            if got.is_empty() {
                until = $deadline.min(Instant::now() + SETTLE);
            }
            got.push(x);
        }
        got
    }};
}

/// The lines a wait has seen, and the one it waits for among those that come.
struct Seen<'a> {
    contains: Option<&'a str>,
    /// the latest lines passed over: what a new one is judged by
    before: VecDeque<String>,
    bytes: usize,
    /// how many came that were not the one
    others: usize,
}

impl<'a> Seen<'a> {
    fn new(contains: Option<&'a str>, before: impl IntoIterator<Item = String>) -> Self {
        let mut s = Seen {
            contains,
            before: VecDeque::new(),
            bytes: 0,
            others: 0,
        };
        before.into_iter().for_each(|l| s.pass(l));
        s
    }

    fn pass(&mut self, line: String) {
        self.bytes += line.len();
        self.before.push_back(line);
        while self.before.len() > LINES_BEFORE || self.bytes > 1 << 20 {
            let Some(old) = self.before.pop_front() else {
                break;
            };
            self.bytes -= old.len();
        }
    }

    /// The first of `lines` that is the one, by its place there, masked, and matched as masked.
    fn first(&mut self, lines: Vec<String>) -> Option<(usize, String)> {
        let wanted = |l: &str| self.contains.is_none_or(|c| l.contains(c));
        if lines.iter().any(|l| wanted(l)) {
            let from = self.before.len();
            let all: Vec<&str> = self
                .before
                .iter()
                .chain(&lines)
                .map(String::as_str)
                .collect();
            let hit = lines_for_ai(&all, lines.len(), wanted)
                .into_iter()
                .find(|(i, _)| *i >= from);
            if let Some((i, text)) = hit {
                self.others += i - from;
                return Some((i - from, text));
            }
        }
        self.others += lines.len();
        lines.into_iter().for_each(|l| self.pass(l));
        None
    }
}

/// The first line of a saved source containing `contains` (any line when `None`), masked, and how many
/// others came before it, waited for up to `timeout`. With `look_back`, lines from that long ago
/// count too: a command's and an open pod's from what Conduit kept (when they arrived), a pod's
/// read from the cluster (`sinceSeconds`), an SLS query's by the time SLS gives them. A file's
/// lines carry no time Conduit can trust, so a file waits for new lines only.
pub async fn wait_line(
    source: Value,
    contains: Option<String>,
    look_back: Duration,
    timeout: Duration,
) -> Result<(Option<Value>, usize), String> {
    let name = source["name"].as_str().unwrap_or_default().to_owned();
    let shown = |t: &str, at: Option<String>| match at {
        Some(at) => json!({ "source": name, "line": t, "at": at }),
        None => json!({ "source": name, "line": t }),
    };
    let deadline = Instant::now() + timeout;
    // an SLS query, asked again every few seconds for what was written since it started looking;
    // `contains` is part of the query (SLS's own match), so every line it gives is one
    if source["kind"].as_str() == Some("sls") {
        let q = super::sls::Query::of(&source)?;
        let mut seen = Seen::new(None, []);
        let mut cursor = super::sls::Cursor::new(super::sls::now() - look_back.as_secs() as i64);
        loop {
            let to = super::sls::now();
            // a look can take up to a minute: it ends with the wait, not after it
            let look = super::sls::run(
                &q,
                cursor.from(),
                to,
                super::sls::PAGED_MAX,
                contains.as_deref(),
            );
            let (lines, _) = match tokio::time::timeout_at(deadline.into(), look).await {
                Err(_) => return Ok((None, seen.others)),
                Ok(r) => r?,
            };
            let new = cursor.take(lines, to).into_iter().map(|l| l.text).collect();
            if let Some((_, l)) = seen.first(new) {
                return Ok((Some(shown(&l, None)), seen.others));
            }
            if Instant::now() + super::sls::WAIT_POLL >= deadline {
                return Ok((None, seen.others));
            }
            tokio::time::sleep(super::sls::WAIT_POLL).await;
        }
    }
    if source["kind"].as_str() == Some("file") {
        let path = file_path(source["path"].as_str().unwrap_or_default())?;
        let (before, offset) = last_lines(&path, LINES_BEFORE).map_err(|e| e.to_string())?;
        let mut seen = Seen::new(contains.as_deref(), before);
        let mut follow = Follow::open(&path, offset).map_err(|e| e.to_string())?;
        while Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
            if let Ok(Found::Lines(lines)) = follow.look() {
                if let Some((_, l)) = seen.first(lines) {
                    return Ok((Some(shown(&l, None)), seen.others));
                }
            }
        }
        return Ok((None, seen.others));
    }
    // a pod source the window has not open: its pods followed from the cluster for the wait,
    // a pod a rollout starts joining as it starts
    if source["kind"].as_str() == Some("pod") && !pod_open(&name) {
        let t: crate::server::operate::kube::Target =
            serde_json::from_value(source.clone()).map_err(|e| e.to_string())?;
        let hide = |e: String| crate::server::operate::kube::without_kubeconfig_path(&t, &e);
        let container = source["container"]
            .as_str()
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        let since = Some(look_back.as_secs() as i64).filter(|s| *s > 0);
        let one = source["pod"].as_str().unwrap_or_default().to_string();
        let mut problems: Vec<String> = Vec::new();
        let mut seen = Seen::new(contains.as_deref(), []);
        // why no more lines come
        let mut stopped: Option<String> = None;
        if !one.is_empty() {
            let (_, lines) = crate::server::operate::kube::pod_log(
                &t,
                &one,
                container.as_deref(),
                0,
                since,
                false,
                true,
            )
            .await
            .map_err(hide)?;
            futures_util::pin_mut!(lines);
            loop {
                let got = burst!(deadline, async {
                    match futures_util::StreamExt::next(&mut lines).await {
                        Some(Ok(l)) => return Some(l),
                        Some(Err(e)) => stopped = Some(format!("the log of {one} stopped: {e}")),
                        None if stopped.is_none() => stopped = Some(format!("the log of {one} ended (the pod stopped or went away) before such a line came")),
                        None => {}
                    }
                    None
                });
                let none_came = got.is_empty();
                if let Some((_, l)) = seen.first(got) {
                    return Ok((Some(shown(&l, None)), seen.others));
                }
                if let Some(why) = stopped {
                    return Err(hide(why));
                }
                if none_came {
                    return Ok((None, seen.others));
                }
            }
        }
        // the pods there now from where they are (or `look_back` ago); one that joins, from its start
        let mut pods = follow_pods(t.clone(), container, 0, 50_000, since);
        loop {
            let got = burst!(deadline, async {
                loop {
                    match pods.rx.recv().await? {
                        Followed::Line(pod, l) => return Some(format!("{pod} | {l}")),
                        Followed::Notice(n) => problems.push(n),
                        Followed::Ready(_) => {}
                        Followed::Failed(e) => {
                            stopped = Some(e);
                            return None;
                        }
                    }
                }
            });
            let none_came = got.is_empty();
            if let Some((_, l)) = seen.first(got) {
                return Ok((Some(shown(&l, None)), seen.others));
            }
            if let Some(e) = stopped {
                return Err(hide(e));
            }
            if none_came {
                // nothing came: what kept a pod from being followed is part of the answer
                return if problems.is_empty() {
                    Ok((None, seen.others))
                } else {
                    Err(hide(format!(
                        "no such line came in {} s; and the pods' logs said: {}",
                        timeout.as_secs(),
                        problems.join("; ")
                    )))
                };
            }
        }
    }
    let (earlier, mut feed) = kept(&name);
    let since = now_ms() - look_back.as_millis() as i64;
    // nothing from before the wait unless asked for: the lines before say only what a new one is
    let asked = if look_back.is_zero() {
        earlier.len()
    } else {
        earlier
            .iter()
            .position(|l| l.at >= since)
            .unwrap_or(earlier.len())
    };
    let (before, mut got) = earlier.split_at(asked);
    let mut seen = Seen::new(contains.as_deref(), before.iter().map(|l| l.text.clone()));
    let mut new: Vec<LogLine>;
    loop {
        if let Some((i, l)) = seen.first(got.iter().map(|l| l.text.clone()).collect()) {
            return Ok((Some(shown(&l, rfc3339_ms(got[i].at))), seen.others));
        }
        let mut missed = 0;
        new = burst!(deadline, async {
            loop {
                match feed.recv().await {
                    Ok(l) => return Some(l),
                    Err(broadcast::error::RecvError::Lagged(n)) => missed += n as usize,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        });
        seen.others += missed;
        if new.is_empty() {
            return Ok((None, seen.others));
        }
        got = &new;
    }
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn split_lines(bytes: &[u8]) -> Vec<String> {
        super::split_lines(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pods_line_names_its_pod_apart_so_its_own_json_is_read() {
        // the page reads `text` for the line's JSON, level and time; a `pod | ` in front of it
        // hid all three
        let d = line_data(r#"{"level":"error","msg":"boom"}"#, Some("web-7d9f-abc"));
        assert_eq!(d["text"], r#"{"level":"error","msg":"boom"}"#);
        assert_eq!(d["pod"], "web-7d9f-abc");
        assert!(line_data("plain", None).get("pod").is_none());
    }

    fn temp_file(text: &[u8]) -> crate::server::scratch::Scratch {
        let p = crate::server::scratch::Scratch::new("conduit-logs", "");
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn the_last_lines_of_a_file_without_the_empty_one_after_its_last_newline() {
        let p = temp_file(b"one\r\ntwo\nthree\n");
        assert_eq!(last_lines(&p, 2).unwrap().0, vec!["two", "three"]);
        assert_eq!(last_lines(&p, 10).unwrap().0, vec!["one", "two", "three"]);
        assert!(last_lines(&temp_file(b""), 5).unwrap().0.is_empty());
    }

    #[test]
    fn a_followed_file_gives_complete_lines_and_starts_over_when_cut_or_replaced() {
        let p = temp_file(b"old\n");
        let mut f = Follow::open(&p, 4).unwrap();
        let append = |b: &[u8]| {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&p)
                .unwrap()
                .write_all(b)
                .unwrap();
        };
        append(b"a\nhalf");
        assert!(matches!(f.look().unwrap(), Found::Lines(l) if l == vec!["a"]));
        append(b" done\n");
        assert!(matches!(f.look().unwrap(), Found::Lines(l) if l == vec!["half done"]));
        std::fs::write(&p, b"").unwrap();
        assert!(matches!(f.look().unwrap(), Found::StartedOver(_)));
        // replaced by a new file under the same name
        let other = temp_file(b"rotated\n");
        std::fs::rename(&other, &p).unwrap();
        assert!(matches!(f.look().unwrap(), Found::StartedOver(_)));
        assert!(matches!(f.look().unwrap(), Found::Lines(l) if l == vec!["rotated"]));
    }

    #[test]
    fn a_path_must_be_a_full_one_to_a_file() {
        assert!(file_path("logs/app.log").is_err());
        assert!(file_path("/").unwrap_err().contains("not a file"));
        assert!(file_path("/no/such/file").is_err());
    }

    #[tokio::test]
    async fn the_assistant_reads_and_waits_on_what_a_command_printed() {
        let source = json!({ "name": "svc-test", "kind": "command" });
        assert!(read(&source, 10, None).unwrap_err().contains("not running"));
        keep("svc-test", "started");
        keep("svc-test", "order 1 paid");
        let got = read(&source, 10, Some("paid")).unwrap();
        assert_eq!(
            got.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["order 1 paid"]
        );
        assert!(
            got[0].at.as_deref().is_some_and(|a| a.ends_with('Z')),
            "a kept line says when it came"
        );
        let waiting = tokio::spawn(wait_line(
            source.clone(),
            Some("shipped".into()),
            Duration::ZERO,
            Duration::from_secs(5),
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        keep("svc-test", "order 1 shipped");
        let (found, others) = waiting.await.unwrap().unwrap();
        let found = found.unwrap();
        assert_eq!(found["line"], "order 1 shipped");
        assert!(found["at"].is_string());
        assert_eq!(others, 0);
    }

    #[test]
    fn an_open_pod_that_printed_nothing_has_no_lines_yet_rather_than_an_error() {
        let name = format!("pod-{}", uuid::Uuid::new_v4());
        let source = json!({ "name": name, "kind": "pod" });
        assert_eq!(read(&source, 10, None).unwrap(), vec![]);
    }

    #[test]
    fn kept_lines_stay_within_one_budget_the_quietest_source_giving_way() {
        let mk = |lines: &[(i64, &str)]| Kept {
            bytes: lines.iter().map(|(_, t)| t.len()).sum(),
            lines: lines
                .iter()
                .map(|(at, t)| LogLine {
                    at: *at,
                    text: t.to_string(),
                })
                .collect(),
            tx: broadcast::channel(1).0,
        };
        let mut all = HashMap::new();
        all.insert("old".to_string(), mk(&[(1, "aaaa"), (2, "bbbb")]));
        all.insert("busy".to_string(), mk(&[(5, "cccc"), (9, "dddd")]));
        within_budget(&mut all, 12);
        assert_eq!(
            all["old"].lines.len(),
            1,
            "the quiet source's oldest line went"
        );
        assert_eq!(all["busy"].lines.len(), 2);
        within_budget(&mut all, 4);
        assert!(all.values().map(|k| k.bytes).sum::<usize>() <= 4);
        assert_eq!(
            all["busy"].lines.back().unwrap().text,
            "dddd",
            "the newest line is kept"
        );
    }

    /// The tasks following pods end when what they feed goes, though their pods print nothing.
    #[tokio::test]
    async fn pod_tasks_end_with_their_follow() {
        struct Gone(tokio::sync::mpsc::UnboundedSender<()>);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (tx, mut ended) = tokio::sync::mpsc::unbounded_channel();
        let (_feed, rx) = tokio::sync::mpsc::channel(1);
        let follow = PodFollow {
            rx,
            tasks: Default::default(),
        };
        let gone = Gone(tx);
        // a quiet pod: a task that would wait for ever
        follow.tasks.lock().unwrap().push(tokio::spawn(async move {
            let _gone = gone;
            std::future::pending::<()>().await;
        }));
        drop(follow);
        tokio::time::timeout(Duration::from_secs(2), ended.recv())
            .await
            .expect("the task outlived its follow");
    }

    /// A source is open while its stream lives; reading what it kept does not open it.
    #[test]
    fn a_pod_source_is_open_only_while_its_stream_is() {
        let name = format!("pods-{}", uuid::Uuid::new_v4());
        assert!(kept_lines(&name).is_empty());
        assert!(
            !KEPT.lock().unwrap().contains_key(&name),
            "a read started keeping it"
        );
        let a = LivePod::open(&name);
        let b = LivePod::open(&name);
        assert!(pod_open(&name));
        drop(a);
        assert!(pod_open(&name), "two tabs, one closed");
        drop(b);
        assert!(!pod_open(&name));
        // lines kept from before do not make it open
        keep(&name, "old line");
        assert!(!pod_open(&name));
    }
}
