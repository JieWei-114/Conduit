//! The user's files, kept and read by Conduit: the originals in `conduit-files/` in the data
//! folder, each once whatever it is called, with what every page says in `files.db` beside them.
//! Ask answers from them as from the notes, and names the page. Reading one is slow for a scan
//! (seconds a page), so it goes on in the background, one file at a time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    extract::{Path as At, Query},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing, Json, Router,
};
use futures_util::StreamExt;
use once_cell::sync::Lazy;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::changed;
use crate::server::ai::files::{self, web};
use crate::server::answer;

/// The largest file taken; of a sheet or text, which is searched whole, less.
const MOST: u64 = 500 * 1024 * 1024;
const MOST_TEXT: u64 = 50 * 1024 * 1024;
/// All the files given to chats together, those the user put into their knowledge not counted.
const MOST_CHATS: i64 = 5 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub id: i64,
    /// its short number, F3
    #[serde(rename = "ref")]
    pub short: String,
    pub name: String,
    pub kind: String,
    pub size: i64,
    pub added_at: String,
    /// `reading`, `ready` or `error`
    pub state: String,
    pub error: String,
    /// how many pages it has, how many were read, how many of those from a picture
    pub pages: i64,
    pub read: i64,
    pub seen: i64,
    /// the user's alone: Ask never reads it
    pub hidden: bool,
    /// a web page's address
    pub url: String,
    /// in the user's knowledge; else given to a chat (in Henchmen) and only that chat's
    pub shared: bool,
}

/// A page as a search finds it.
#[derive(Debug, Clone)]
pub struct Leaf {
    pub file: i64,
    pub n: i64,
    pub name: String,
    pub label: String,
    pub text: String,
    pub seen: bool,
    /// rows of a sheet: mostly numbers, found by their words more than by a meaning
    pub rows: bool,
}
impl Leaf {
    /// What an answer names it by: `F3P16`.
    pub fn short(&self) -> String {
        format!("F{}P{}", self.file, self.n)
    }
}

// ---------- the store ----------

static KEPT: Lazy<Mutex<Option<(PathBuf, Connection)>>> = Lazy::new(|| Mutex::new(None));

pub fn folder() -> PathBuf {
    super::db::beside("conduit-files")
}

fn with<T>(f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
    let dir = folder();
    let mut k = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if k.as_ref().is_none_or(|k| k.0 != dir) {
        let c = open(&dir).map_err(|e| format!("{} could not be opened ({e})", dir.display()))?;
        *k = Some((dir, c));
    }
    f(&k.as_ref().expect("opened above").1).map_err(|e| e.to_string())
}

fn open(dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        // the folder is the user's alone, and so is all that is in it
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    let c = Connection::open(dir.join("files.db")).map_err(|e| e.to_string())?;
    c.execute_batch(
        "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
         CREATE TABLE IF NOT EXISTS files (
             id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, kind TEXT NOT NULL, size INTEGER NOT NULL,
             sha256 TEXT NOT NULL UNIQUE, added_at TEXT NOT NULL, state TEXT NOT NULL, error TEXT NOT NULL DEFAULT '',
             pages INTEGER NOT NULL DEFAULT 0, hidden INTEGER NOT NULL DEFAULT 0,
             url TEXT NOT NULL DEFAULT '', most INTEGER NOT NULL DEFAULT 1, shared INTEGER NOT NULL DEFAULT 1, tries INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS uses (
             file INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE, chat TEXT NOT NULL, PRIMARY KEY (file, chat));
         CREATE TABLE IF NOT EXISTS pages (
             file INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE, n INTEGER NOT NULL, label TEXT NOT NULL,
             text TEXT NOT NULL, seen INTEGER NOT NULL, PRIMARY KEY (file, n));",
    )
    .map_err(|e| e.to_string())?;
    Ok(c)
}

const COLUMNS: &str = "f.id, f.name, f.kind, f.size, f.added_at, f.state, f.error, f.pages, f.hidden,
    (SELECT count(*) FROM pages p WHERE p.file = f.id), (SELECT coalesce(sum(p.seen), 0) FROM pages p WHERE p.file = f.id), f.url, f.shared";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Source> {
    let id = r.get(0)?;
    Ok(Source {
        id,
        short: format!("F{id}"),
        name: r.get(1)?,
        kind: r.get(2)?,
        size: r.get(3)?,
        added_at: r.get(4)?,
        state: r.get(5)?,
        error: r.get(6)?,
        pages: r.get(7)?,
        hidden: r.get(8)?,
        read: r.get(9)?,
        seen: r.get(10)?,
        url: r.get(11)?,
        shared: r.get(12)?,
    })
}

pub fn list() -> Result<Vec<Source>, String> {
    with(|c| c.prepare(&format!("SELECT {COLUMNS} FROM files f ORDER BY f.id DESC"))?.query_map([], row)?.collect())
}

fn get(id: i64) -> Result<Source, String> {
    with(|c| c.query_row(&format!("SELECT {COLUMNS} FROM files f WHERE f.id = ?1"), [id], row).optional())?.ok_or_else(|| format!("there is no file F{id}: it was deleted"))
}

/// Where the original is: in a folder of its own, under its own name, so it opens as itself.
fn original(id: i64) -> Result<PathBuf, String> {
    let (sha, name): (String, String) = with(|c| c.query_row("SELECT sha256, name FROM files WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional())?.ok_or_else(|| format!("there is no file F{id}: it was deleted"))?;
    Ok(folder().join(sha).join(name))
}

const LEAF: &str = "SELECT p.file, p.n, f.name, p.label, p.text, p.seen, f.kind = 'sheet' FROM pages p JOIN files f ON f.id = p.file";
fn leaf(r: &rusqlite::Row) -> rusqlite::Result<Leaf> {
    Ok(Leaf { file: r.get(0)?, n: r.get(1)?, name: r.get(2)?, label: r.get(3)?, text: r.get(4)?, seen: r.get(5)?, rows: r.get(6)? })
}

/// Every page there is; `for_assistant`: those of the user's knowledge, without the hidden files
/// and those not read to their end.
pub fn leaves(for_assistant: bool) -> Result<Vec<Leaf>, String> {
    with(|c| c.prepare(&format!("{LEAF} WHERE NOT ?1 OR (f.shared AND NOT f.hidden AND f.state = 'ready') ORDER BY p.file, p.n"))?.query_map([for_assistant], leaf)?.collect())
}

/// The pages of one file.
fn leaves_of(id: i64) -> Result<Vec<Leaf>, String> {
    with(|c| c.prepare(&format!("{LEAF} WHERE p.file = ?1 ORDER BY p.n"))?.query_map([id], leaf)?.collect())
}

/// A file an assistant asks for by its number: one of the user's knowledge, or given to its chat.
fn allowed(id: i64, chat: &str) -> Result<Source, String> {
    let f = get(id)?;
    if f.hidden {
        return Err(format!("the user keeps F{id} from assistants (Conduit, Sources)"));
    }
    let its = with(|c| c.query_row("SELECT count(*) FROM uses WHERE file = ?1 AND chat = ?2", params![id, chat], |r| r.get::<_, i64>(0)))? > 0;
    if !f.shared && !its {
        return Err(format!("F{id} was given to another chat, not to the user's knowledge"));
    }
    match f.state.as_str() {
        "reading" => Err(format!("F{id} is still being read: {} of {} pages", f.read, f.pages)),
        "error" => Err(format!("F{id} could not be read: {}", f.error)),
        _ => Ok(f),
    }
}

/// A page's text without its secrets: its whole file is masked as one, since what a value is may
/// stand on another page. The last few files' stay, as one answer takes several pages of each.
pub fn for_ai(l: &Leaf) -> String {
    use crate::server::ai::mask::{mask_parts_for_ai, mask_text_for_ai, masker, Masker};
    // a file by its number and content, by what it was masked, and its pages by theirs
    type Kept = (i64, String, Arc<Masker>, Arc<HashMap<i64, String>>);
    static MASKED: Lazy<Mutex<Vec<Kept>>> = Lazy::new(|| Mutex::new(vec![]));
    let lock = || MASKED.lock().unwrap_or_else(|e| e.into_inner());
    // a secret saved since makes another masker
    let by = masker();
    // one still being read has more pages to come: what is made of it now is not kept
    let ready = |c: &Connection| c.query_row("SELECT sha256 FROM files WHERE id = ?1 AND state = 'ready'", [l.file], |r| r.get::<_, String>(0)).optional();
    let sha = with(ready).ok().flatten();
    let had = lock().iter().find(|k| k.0 == l.file && Some(&k.1) == sha.as_ref() && Arc::ptr_eq(&k.2, &by)).map(|k| k.3.clone());
    let all = had.unwrap_or_else(|| {
        // both at once: it may be read again at any moment
        let read = with(|c| Ok((ready(c)?, c.prepare(&format!("{LEAF} WHERE p.file = ?1 ORDER BY p.n"))?.query_map([l.file], leaf)?.collect::<rusqlite::Result<Vec<_>>>()?)));
        let (sha, pages) = read.unwrap_or_default();
        let parts: Vec<(&str, bool)> = pages.iter().map(|p| (p.text.as_str(), files::office::goes_on(&p.label))).collect();
        let masked = Arc::new(pages.iter().map(|p| p.n).zip(mask_parts_for_ai(&parts)).collect::<HashMap<_, _>>());
        if let Some(sha) = sha {
            let mut kept = lock();
            kept.retain(|k| k.0 != l.file);
            kept.truncate(7);
            kept.insert(0, (l.file, sha, by, masked.clone()));
        }
        masked
    });
    // deleted meanwhile: the page alone
    all.get(&l.n).cloned().unwrap_or_else(|| mask_text_for_ai(&l.text))
}

/// Pages as an assistant reads them, at most `room` characters: which came, the text, and
/// whether the last of them was cut short.
fn told(f: &Source, pages: &[Leaf], room: usize) -> (Vec<i64>, String, bool) {
    let (mut out, mut which, mut cut) = (String::new(), vec![], false);
    for l in pages {
        let seen = if l.seen { " (read from a picture: numbers may be misread)" } else { "" };
        let head = format!("[{} {}{seen}]\n", f.short, crate::server::ai::mask::mask_text_for_ai(&l.label));
        let left = room.saturating_sub(out.chars().count() + head.len());
        let text = for_ai(l);
        let long = text.chars().count() > left;
        // a page cut short is worth its beginning only when nothing else came
        if long && !which.is_empty() {
            break;
        }
        out.push_str(&head);
        out.push_str(&if long { super::clip(&text, left) } else { text });
        out.push('\n');
        which.push(l.n);
        if long {
            cut = true;
            break;
        }
    }
    (which, out, cut)
}

/// `3-5, 9` as those pages.
fn numbers(pages: &str, of: i64) -> Result<Vec<i64>, String> {
    let mut out = vec![];
    for part in pages.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let n = |x: &str| x.trim().parse::<i64>().map_err(|_| format!("`{part}` is not a page: give 3, or 3-5, or 2, 7-9"));
        let (a, b) = (n(a)?, n(b)?);
        if a < 1 || a > b || a > of {
            return Err(format!("there is no page {part}: it has {of}"));
        }
        out.extend(a..=b.min(of));
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// How much of a file one answer holds.
const ROOM: usize = 20_000;

/// `source_read`: named pages, or those that bear on `q`, or the file from its beginning.
pub fn for_assistant(short: &str, pages: &str, q: &str, chat: &str) -> Result<Value, String> {
    // a page as it is cited, F3P2, is that page of the file
    let (short, cited) = short.trim().split_once(['P', 'p']).unwrap_or((short.trim(), ""));
    let pages = if pages.trim().is_empty() && q.trim().is_empty() { cited } else { pages };
    let id = short.trim_start_matches(['F', 'f']).parse::<i64>().map_err(|_| format!("`{short}` is no file: give its number, F3 (source_list)"))?;
    let f = allowed(id, chat)?;
    let all = leaves_of(id)?;
    let some = if !pages.trim().is_empty() {
        let n = numbers(pages, all.len() as i64)?;
        all.into_iter().filter(|l| n.contains(&l.n)).collect()
    } else if !q.trim().is_empty() {
        super::meaning::pages_among(all, &[q.to_string()], 8)?
    } else {
        all
    };
    let (which, text, cut) = told(&f, &some, ROOM);
    let more: Vec<i64> = some.iter().map(|l| l.n).filter(|n| !which.contains(n)).collect();
    let not_given = match (cut, more.first()) {
        (false, None) => None,
        (false, Some(n)) => Some(format!("{} more did not fit, from page {n}", more.len())),
        (true, n) => Some(format!("the rest of page {}, which is too long for one answer: the user can open it{}", which[0], n.map(|n| format!("; and {} more, from page {n}", more.len())).unwrap_or_default())),
    };
    Ok(json!({ "file": f.short, "name": f.name, "pages": f.pages, "given": which, "notGiven": not_given, "text": text }))
}

/// `source_list`: the files of the user's knowledge; with `q`, those of that name, and the pages
/// of any that bear on it.
pub fn list_for_assistant(q: &str, limit: usize) -> Result<Value, String> {
    let asked = q.trim();
    let near = if asked.is_empty() { vec![] } else { super::meaning::pages(&[asked.to_string()], 6)? };
    let pages: Vec<Value> = near.iter().map(|l| json!({ "file": format!("F{}", l.file), "name": l.name, "page": l.n, "label": l.label, "begins": super::clip(for_ai(l).trim(), 200) })).collect();
    let q = asked.to_lowercase();
    let all: Vec<Source> = list()?.into_iter().filter(|f| f.shared && !f.hidden && f.name.to_lowercase().contains(&q)).collect();
    let files: Vec<Value> = all.iter().take(limit).map(|f| json!({ "file": f.short, "name": f.name, "kind": f.kind, "pages": f.pages, "added": f.added_at.get(..10), "state": (f.state != "ready").then_some(&f.state), "url": Some(&f.url).filter(|u| !u.is_empty()) })).collect();
    Ok(json!({ "files": files, "pages": pages, "more": all.len().saturating_sub(limit) }))
}

// ---------- reading ----------

static READING: AtomicBool = AtomicBool::new(false);

/// Read every file still to be read, one after the other, in the background. Also at start: one
/// that Conduit was closed in the middle of is read from its beginning.
pub fn read_on() {
    if READING.swap(true, Ordering::SeqCst) {
        return;
    }
    static LEFT: std::sync::Once = std::sync::Once::new();
    LEFT.call_once(leave_no_part);
    std::thread::spawn(|| {
        loop {
            match with(|c| c.query_row("SELECT id FROM files WHERE state = 'reading' ORDER BY id LIMIT 1", [], |r| r.get::<_, i64>(0)).optional()) {
                Ok(Some(id)) => {
                    if let Err(e) = read_one(id) {
                        // the disk is full, say: looked up again it would be read again, without end
                        eprintln!("sources: how F{id} went could not be written down, so reading stops here ({e})");
                        READING.store(false, Ordering::SeqCst);
                        return;
                    }
                }
                Ok(None) => {
                    READING.store(false, Ordering::SeqCst);
                    // one added between the look and the line above
                    let more = with(|c| c.query_row("SELECT count(*) FROM files WHERE state = 'reading'", [], |r| r.get::<_, i64>(0)));
                    if more.is_ok_and(|n| n > 0) && !READING.swap(true, Ordering::SeqCst) {
                        continue;
                    }
                    return;
                }
                Err(e) => {
                    eprintln!("sources: the files to read could not be looked up ({e})");
                    READING.store(false, Ordering::SeqCst);
                    return;
                }
            }
        }
    });
}

/// An error only when how it went could not be kept: the file is still among those to read.
fn read_one(id: i64) -> Result<(), String> {
    let began = std::time::Instant::now();
    let mut told = began;
    let mut n = 0i64;
    let mut put = |p: files::Page, of: usize| -> Result<bool, String> {
        n += 1;
        let still = with(|c| {
            // deleted while it is read: nothing to write, stop
            if c.execute("UPDATE files SET pages = ?1 WHERE id = ?2", params![of as i64, id])? == 0 {
                return Ok(false);
            }
            c.execute("INSERT INTO pages (file, n, label, text, seen) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, n, p.label, p.text, p.seen])?;
            Ok(true)
        })?;
        if told.elapsed().as_millis() > 500 {
            told = std::time::Instant::now();
            changed("sources");
        }
        Ok(still)
    };
    let mut failed = None;
    // one that ended Conduit itself twice (too large for the memory) is not begun a third time
    let tries = with(|c| c.query_row("UPDATE files SET tries = tries + 1 WHERE id = ?1 RETURNING tries", [id], |r| r.get::<_, i64>(0)).optional())?.unwrap_or(0);
    let done = with(|c| c.execute("DELETE FROM pages WHERE file = ?1", [id])).and_then(|_| {
        if tries > 2 {
            return Err("Conduit closed twice while reading it: it may be too large. Add the part you need as its own file".into());
        }
        let path = original(id)?;
        let bytes = std::fs::read(&path).map_err(|e| format!("the original could not be read ({e})"))?;
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        // a damaged file may break a parser: it is that file's error, not Conduit's end
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            files::read(&name, &bytes, &mut |p, of| match put(p, of) {
                Ok(go) => go,
                Err(e) => {
                    failed = Some(e);
                    false
                }
            })
        }))
        .unwrap_or_else(|_| Err("the file is damaged: it could not be read".into()))
    });
    let error = done.err().or(failed);
    if let Some(e) = &error {
        eprintln!("sources: F{id} was not read ({e})");
    } else {
        eprintln!("sources: F{id} read, {n} pages in {:.1} s", began.elapsed().as_secs_f32());
    }
    let state = if error.is_some() { "error" } else { "ready" };
    let kept = with(|c| c.execute("UPDATE files SET state = ?1, error = ?2, tries = 0 WHERE id = ?3", params![state, error.unwrap_or_default(), id]));
    changed("sources");
    kept.map(|_| ())
}

// ---------- the window ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route).post(add_route))
        .route("/web", routing::post(web_route))
        .route("/:id", routing::get(get_route).patch(change_route).delete(delete_route))
        .route("/:id/again", routing::post(again_route))
        .route("/:id/open", routing::post(open_route))
        .route("/:id/pages/:n", routing::get(page_route))
        .route("/:id/pages/:n/picture", routing::get(picture_route))
}

async fn off<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()))
}

async fn list_route() -> Json<Value> {
    answer(off(list).await)
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

/// The last part of what a file is called, fit to be a file's name.
fn plain_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let s: String = last.chars().filter(|c| !c.is_control() && *c != ':').collect();
    let s = s.trim().trim_start_matches('.');
    // 255 bytes is all a name may have; its ending says what it is, so the front is cut
    let over = s.len().saturating_sub(200);
    let from = (over..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(0);
    s[from..].to_string()
}

/// A file taken in: its bytes are the body. One Conduit already has comes back as it is (`had`).
async fn add_route(Query(q): Query<Named>, body: Body) -> Json<Value> {
    answer(add(&q.name, body, None).await)
}

/// `chat`: given to that chat alone; else it is of the user's knowledge.
async fn add(name: &str, body: Body, chat: Option<String>) -> Result<Value, String> {
    use tokio::io::AsyncWriteExt;
    let name = plain_name(name);
    let kind = files::kind(&name)?;
    let most = if matches!(kind, files::Kind::Sheet | files::Kind::Text) { MOST_TEXT } else { MOST };
    let kind = kind.word();
    // the folder is made with the store
    let held: i64 = with(|c| c.query_row("SELECT coalesce(sum(size), 0) FROM files WHERE NOT shared", [], |r| r.get(0)))?;
    if chat.is_some() && held > MOST_CHATS {
        return Err("the files given to chats take over 5 GB: delete old chats, or files in Conduit (Sources)".into());
    }
    let part = Part(folder().join(format!("{}.part", uuid::Uuid::new_v4())));
    let kept = |e: std::io::Error| format!("the file could not be kept ({e})");
    let mut to = tokio::fs::File::create(&part.0).await.map_err(kept)?;
    let (mut sha, mut size) = (Sha256::new(), 0u64);
    let mut from = body.into_data_stream();
    while let Some(b) = from.next().await {
        let b = b.map_err(|e| format!("the file did not arrive whole ({e})"))?;
        size += b.len() as u64;
        if size > most {
            return Err(format!("the file is over {} MB", most / 1024 / 1024));
        }
        sha.update(&b);
        to.write_all(&b).await.map_err(kept)?;
    }
    if size == 0 {
        return Err("the file is empty".into());
    }
    to.sync_all().await.map_err(kept)?;
    drop(to);
    let sha = hex::encode(sha.finalize());
    let v = off(move || {
        let v = keep(&name, kind, size as i64, &sha, &part.0)?;
        let id = v["file"]["id"].as_i64().unwrap_or_default();
        with(|c| match &chat {
            Some(chat) => {
                if v["had"] == false {
                    c.execute("UPDATE files SET shared = 0 WHERE id = ?1", [id])?;
                }
                c.execute("INSERT OR IGNORE INTO uses (file, chat) VALUES (?1, ?2)", params![id, chat])
            }
            None => c.execute("UPDATE files SET shared = 1 WHERE id = ?1", [id]),
        })?;
        Ok(json!({ "had": v["had"], "file": get(id)? }))
    })
    .await?;
    changed("sources");
    read_on();
    Ok(v)
}

/// What arrived in part when Conduit was closed: no one waits for the rest.
fn leave_no_part() {
    for f in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        let old = f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() > 3600));
        if old && f.path().extension().is_some_and(|e| e == "part") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// A file still arriving: gone unless it was kept.
struct Part(PathBuf);
impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn keep(name: &str, kind: &str, size: i64, sha: &str, part: &Path) -> Result<Value, String> {
    // two of the same bytes at once: the second finds the first's row, not only its folder
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let had = |c: &Connection| c.query_row("SELECT id FROM files WHERE sha256 = ?1", [sha], |r| r.get::<_, i64>(0)).optional();
    if let Some(id) = with(had)? {
        return Ok(json!({ "had": true, "file": get(id)? }));
    }
    put(name, sha, part)?;
    let id = with(|c| {
        c.execute("INSERT INTO files (name, kind, size, sha256, added_at, state) VALUES (?1, ?2, ?3, ?4, ?5, 'reading')", params![name, kind, size, sha, chrono::Utc::now().to_rfc3339()])?;
        Ok(c.last_insert_rowid())
    })?;
    Ok(json!({ "had": false, "file": get(id)? }))
}

/// The bytes that arrived, put where the original of `sha` belongs.
fn put(name: &str, sha: &str, part: &Path) -> Result<(), String> {
    let dir = folder().join(sha);
    let put = || -> std::io::Result<()> {
        // left by one that was cut short: the same bytes, maybe under another name
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir)?;
        std::fs::rename(part, dir.join(name))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // read only: opened in another program, it stays what was read
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o400))?;
        }
        Ok(())
    };
    put().map_err(|e| format!("the file could not be kept ({e})"))
}

#[derive(Deserialize)]
struct Web {
    url: String,
    /// more than 1: the pages under it too, at most this many
    #[serde(default)]
    pages: usize,
}
/// A page from the web, kept as it is now. The same address again is got again: `had` when
/// nothing on it changed.
async fn web_route(Json(w): Json<Web>) -> Json<Value> {
    from_web(w.url, w.pages, None).await
}

/// `of`: the source it is got again for. It keeps its own address, wherever that leads now.
async fn from_web(url: String, pages: usize, of: Option<i64>) -> Json<Value> {
    let most = pages.clamp(1, web::MOST);
    let got = async {
        let first = url.clone();
        let mut most = most.max(off(move || with_most(&first, of)).await?);
        loop {
            match web::bring(&url, most).await? {
                web::Came::File { name, bytes } => return add(&name, Body::from(bytes), None).await,
                web::Came::Pages(all, missed) => {
                    // the address led to one that is kept with more pages: those are not lost
                    let at = all.first().map(|p| p.url.clone()).unwrap_or_default();
                    let had = off(move || with_most(&at, of)).await?;
                    if had <= most {
                        return off(move || keep_web(all, &missed, most, of)).await;
                    }
                    most = had;
                }
            }
        }
    };
    let r = got.await;
    changed("sources");
    read_on();
    answer(r)
}

/// Up to how many pages it is kept with; 0: it is not there.
fn with_most(url: &str, of: Option<i64>) -> Result<usize, String> {
    with(|c| c.query_row("SELECT most FROM files WHERE CASE WHEN ?1 IS NULL THEN url = ?2 ELSE id = ?1 END", params![of, url], |r| r.get::<_, i64>(0)).optional()).map(|n| n.unwrap_or(0).max(0) as usize)
}

/// When some did not come this time, the pages kept before stay, but for those that are gone.
fn keep_web(mut all: Vec<web::Got>, missed: &web::Missed, most: usize, of: Option<i64>) -> Result<Value, String> {
    let was: Option<(i64, String, String)> = with(|c| c.query_row("SELECT id, sha256, name FROM files WHERE CASE WHEN ?1 IS NULL THEN url = ?2 ELSE id = ?1 END", params![of, all.first().map(|p| p.url.as_str())], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional())?;
    match &was {
        None if of.is_some() => return Err("this source was deleted meanwhile".into()),
        Some((id, ..)) if missed.some => {
            let old: Vec<web::Got> = original(*id).ok().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let stay: Vec<web::Got> = old.into_iter().filter(|g| !missed.gone.contains(&g.url) && all.iter().all(|a| a.url != g.url)).collect();
            all.extend(stay);
        }
        _ => {}
    }
    let first = all.first().ok_or("there was no page")?;
    let title = web::read(first).0;
    let name = plain_name(&super::clip(&title.replace(['/', '\\'], " "), 80));
    let host = url::Url::parse(&first.url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let name = format!("{}.webpage", if name.is_empty() { &host } else { &name });
    let bytes = serde_json::to_vec(&all).map_err(|e| e.to_string())?;
    let sha = hex::encode(Sha256::digest(&bytes));
    let part = Part(folder().join(format!("{}.part", uuid::Uuid::new_v4())));
    if let Some((id, had, _)) = &was {
        if *had == sha {
            return Ok(json!({ "had": true, "file": get(*id)? }));
        }
    }
    std::fs::write(&part.0, &bytes).map_err(|e| format!("the page could not be kept ({e})"))?;
    let Some((id, old, _)) = was else {
        let v = keep(&name, "web", bytes.len() as i64, &sha, &part.0)?;
        with(|c| c.execute("UPDATE files SET url = ?1, most = ?2 WHERE id = ?3", params![first.url, most as i64, v["file"]["id"].as_i64()]))?;
        return Ok(json!({ "had": false, "file": get(v["file"]["id"].as_i64().unwrap_or_default())? }));
    };
    if let Some(other) = with(|c| c.query_row("SELECT id FROM files WHERE sha256 = ?1 AND id <> ?2", params![sha, id], |r| r.get::<_, i64>(0)).optional())? {
        return Err(format!("it leads to the same page as F{other} now: one of the two can be deleted"));
    }
    // changed since: the new one in its place, under the number it had
    put(&name, &sha, &part.0)?;
    with(|c| c.execute("UPDATE files SET name = ?1, size = ?2, sha256 = ?3, added_at = ?4, most = ?5, state = 'reading', error = '' WHERE id = ?6", params![name, bytes.len() as i64, sha, chrono::Utc::now().to_rfc3339(), most as i64, id]))?;
    let _ = std::fs::remove_dir_all(folder().join(old));
    Ok(json!({ "had": false, "file": get(id)? }))
}

/// A file with its pages: each one's label and how it begins.
async fn get_route(At(id): At<i64>) -> Json<Value> {
    answer(
        off(move || {
            let of = with(|c| {
                c.prepare("SELECT n, label, substr(text, 1, 160), seen FROM pages WHERE file = ?1 ORDER BY n")?
                    .query_map([id], |r| Ok(json!({ "n": r.get::<_, i64>(0)?, "label": r.get::<_, String>(1)?, "begins": r.get::<_, String>(2)?, "seen": r.get::<_, bool>(3)? })))?
                    .collect::<rusqlite::Result<Vec<Value>>>()
            })?;
            Ok(json!({ "file": get(id)?, "pages": of }))
        })
        .await,
    )
}

async fn page_route(At((id, n)): At<(i64, i64)>) -> Json<Value> {
    answer(
        off(move || {
            with(|c| c.query_row("SELECT label, text, seen FROM pages WHERE file = ?1 AND n = ?2", [id, n], |r| Ok(json!({ "n": n, "label": r.get::<_, String>(0)?, "text": r.get::<_, String>(1)?, "seen": r.get::<_, bool>(2)? }))).optional())?
                .ok_or_else(|| "this page is not there: the file was deleted, or is read again".into())
        })
        .await,
    )
}

/// The page as it looks, to hold what was read against.
async fn picture_route(At((id, n)): At<(i64, i64)>) -> Response {
    let made = off(move || {
        let path = original(id)?;
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        files::picture(&path.to_string_lossy(), &bytes, (n - 1).max(0) as usize)
    });
    match made.await {
        Ok(jpeg) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=3600")], jpeg).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, e).into_response(),
    }
}

#[derive(Deserialize)]
struct Change {
    hidden: Option<bool>,
    /// into the user's knowledge; it is not taken out of it again but by deleting it
    shared: Option<bool>,
}
async fn change_route(At(id): At<i64>, Json(ch): Json<Change>) -> Json<Value> {
    let r = off(move || {
        with(|c| c.execute("UPDATE files SET hidden = coalesce(?1, hidden), shared = max(shared, coalesce(?2, 0)) WHERE id = ?3", params![ch.hidden, ch.shared, id]))?;
        get(id)
    });
    let r = r.await;
    changed("sources");
    answer(r)
}

/// Gone at once, the copy Conduit kept and what was read of it. The user's own is where it was.
async fn delete_route(At(id): At<i64>) -> Json<Value> {
    let r = off(move || remove(id)).await;
    changed("sources");
    answer(r)
}
fn remove(id: i64) -> Result<(), String> {
    let dir = original(id)?.parent().map(Path::to_path_buf).ok_or("the file has no folder")?;
    with(|c| c.execute("DELETE FROM files WHERE id = ?1", [id]))?;
    std::fs::remove_dir_all(&dir).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }).map_err(|e| format!("it is off the list, but its copy in {} could not be deleted ({e})", dir.display()))
}

// ---------- files given to a chat in Henchmen ----------

/// What Henchmen calls, with its own key in place of the window's (see `mcp::hook`): a file given to
/// a chat there is kept here, once, and read here; the chat has only what it was given. It goes
/// with its last chat unless the user put it into their knowledge.
pub fn chat_routes() -> Router {
    Router::new()
        .route("/add", routing::post(chat_add_route))
        .route("/state", routing::get(chat_state_route))
        .route("/share", routing::post(chat_share_route))
        .route("/read", routing::post(chat_read_route))
        .route("/forget", routing::post(chat_forget_route))
}

#[derive(Deserialize)]
struct ForChat {
    chat: uuid::Uuid,
    #[serde(default)]
    name: String,
    #[serde(default)]
    id: i64,
}
async fn chat_add_route(Query(q): Query<ForChat>, body: Body) -> Json<Value> {
    answer(add(&q.name, body, Some(q.chat.to_string())).await)
}

/// One of the chat's own, whatever its state.
fn of_chat(id: i64, chat: &uuid::Uuid) -> Result<Source, String> {
    let its = with(|c| c.query_row("SELECT count(*) FROM uses WHERE file = ?1 AND chat = ?2", params![id, chat.to_string()], |r| r.get::<_, i64>(0)))?;
    if its == 0 {
        return Err(format!("F{id} is not there any more: it was deleted in Conduit"));
    }
    get(id)
}
async fn chat_state_route(Query(q): Query<ForChat>) -> Json<Value> {
    answer(off(move || of_chat(q.id, &q.chat)).await)
}
async fn chat_share_route(Query(q): Query<ForChat>) -> Json<Value> {
    let r = off(move || {
        of_chat(q.id, &q.chat)?;
        with(|c| c.execute("UPDATE files SET shared = 1 WHERE id = ?1", [q.id]))?;
        get(q.id)
    });
    let r = r.await;
    changed("sources");
    answer(r)
}

#[derive(Deserialize)]
struct Asked {
    chat: uuid::Uuid,
    files: Vec<i64>,
    /// what the user writes with them: a long file gives the pages that bear on it
    #[serde(default)]
    q: String,
    /// characters, all files together
    room: usize,
}
/// Each file whole when all fit, else the pages that bear on the question (or its beginning).
async fn chat_read_route(Json(a): Json<Asked>) -> Json<Value> {
    let r = off(move || {
        let chat = a.chat.to_string();
        let each = a.room.min(200_000) / a.files.len().max(1);
        a.files
            .iter()
            .map(|id| {
                let f = allowed(*id, &chat)?;
                let all = leaves_of(*id)?;
                // 80: the most a page's heading takes besides its label
                let whole = all.iter().map(|l| l.text.chars().count() + l.label.len() + 80).sum::<usize>() <= each;
                let (mut which, mut text, _) = told(&f, &all, each);
                if !whole && !a.q.trim().is_empty() {
                    let near = super::meaning::pages_among(all, std::slice::from_ref(&a.q), 8)?;
                    if !near.is_empty() {
                        (which, text, _) = told(&f, &near, each);
                    }
                }
                Ok(json!({ "file": f, "ref": f.short, "name": f.name, "pages": f.pages, "given": which, "whole": whole, "text": text }))
            })
            .collect::<Result<Vec<Value>, String>>()
    });
    answer(r.await)
}

#[derive(Deserialize)]
struct Gone {
    chat: uuid::Uuid,
    /// this one alone; left out: all of the chat's
    id: Option<i64>,
}
async fn chat_forget_route(Query(q): Query<Gone>) -> Json<Value> {
    let r = off(move || forget(&q.chat.to_string(), q.id)).await;
    changed("sources");
    answer(r)
}
fn forget(chat: &str, only: Option<i64>) -> Result<usize, String> {
    let alone: Vec<i64> = with(|c| {
        c.prepare("SELECT f.id FROM files f JOIN uses u ON u.file = f.id WHERE u.chat = ?1 AND f.id = coalesce(?2, f.id) AND NOT f.shared AND NOT EXISTS (SELECT 1 FROM uses o WHERE o.file = f.id AND o.chat <> ?1)")?.query_map(params![chat, only], |r| r.get(0))?.collect()
    })?;
    for id in &alone {
        remove(*id)?;
    }
    with(|c| c.execute("DELETE FROM uses WHERE chat = ?1 AND file = coalesce(?2, file)", params![chat, only]))?;
    Ok(alone.len())
}

/// Read again from the kept original; a web page is got again first.
async fn again_route(At(id): At<i64>) -> Json<Value> {
    let kept = off(move || with(|c| c.query_row("SELECT url, most FROM files WHERE id = ?1", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).optional())).await;
    if let Ok(Some((url, most))) = kept {
        if !url.is_empty() {
            return from_web(url, most as usize, Some(id)).await;
        }
    }
    let r = off(move || {
        with(|c| c.execute("UPDATE files SET state = 'reading', error = '', tries = 0 WHERE id = ?1 AND state <> 'reading'", [id]))?;
        get(id)
    });
    let r = r.await;
    changed("sources");
    read_on();
    answer(r)
}

/// Open the original in the program the Mac opens such files with.
async fn open_route(At(id): At<i64>) -> Json<Value> {
    let r = async {
        // a web page: where it is on the web (its address was checked to be one when it was added)
        let path = off(move || Some(get(id)?.url).filter(|u| !u.is_empty()).map_or_else(|| original(id), |u| Ok(PathBuf::from(u)))).await?;
        let out = tokio::process::Command::new("/usr/bin/open").arg("--").arg(&path).output().await.map_err(|e| e.to_string())?;
        out.status.success().then_some(()).ok_or_else(|| format!("the Mac could not open it: {}", String::from_utf8_lossy(&out.stderr).trim()))
    };
    answer(r.await)
}

#[cfg(test)]
pub mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    /// Take a file in and read it, as the window does, in this thread.
    pub fn put(name: &str, bytes: &[u8]) -> Source {
        with(|_| Ok(())).unwrap();
        let part = folder().join("x.part");
        std::fs::write(&part, bytes).unwrap();
        let v = keep(&plain_name(name), files::kind(name).unwrap().word(), bytes.len() as i64, &hex::encode(Sha256::digest(bytes)), &part).unwrap();
        let id = v["file"]["id"].as_i64().unwrap();
        if v["had"] == false {
            read_one(id).unwrap();
        }
        get(id).unwrap()
    }

    #[test]
    fn the_same_file_is_kept_once_whatever_it_is_called() {
        let _g = fresh();
        let a = put("wages.csv", b"job,pay\nclerk,1500\n");
        let b = put("wages copy.csv", b"job,pay\nclerk,1500\n");
        assert_eq!((a.id, b.name.as_str(), a.state.as_str()), (b.id, "wages.csv", "ready"));
        assert_eq!(leaves(true).unwrap()[0].text, "job | pay\nclerk | 1500\n");
        assert!(original(a.id).unwrap().is_file());
    }

    #[test]
    fn a_file_that_cannot_be_read_says_why_and_is_kept_to_try_again() {
        let _g = fresh();
        let s = put("cut.docx", b"PK\x03\x04 not whole");
        assert_eq!(s.state, "error");
        assert!(s.error.contains("damaged"), "{}", s.error);
    }

    #[test]
    fn pages_that_were_kept_are_not_lost_to_the_same_address_with_fewer() {
        let _g = fresh();
        let page = |url: &str, text: &str| web::Got { url: url.into(), html: format!("<title>{text}</title><p>{text}</p>"), drawn: false };
        let v = keep_web(vec![page("https://a.test/docs", "one"), page("https://a.test/docs/b", "two")], &web::Missed::default(), 30, None).unwrap();
        let id = v["file"]["id"].as_i64().unwrap();
        assert_eq!((with_most("https://a.test/docs", None).unwrap(), with_most("https://a.test/x", None).unwrap()), (30, 0));
        // got again after it moved: the same source, still under the address the user gave
        let v = keep_web(vec![page("https://a.test/moved", "three")], &web::Missed { some: true, gone: vec!["https://a.test/docs".into()] }, 30, Some(id)).unwrap();
        assert_eq!((v["file"]["id"].as_i64(), v["file"]["url"].as_str()), (Some(id), Some("https://a.test/docs")));
        assert_eq!(with(|c| c.query_row("SELECT count(*) FROM files", [], |r| r.get::<_, i64>(0))).unwrap(), 1);
        // a page that did not come this time is still there
        assert!(std::fs::read_to_string(original(id).unwrap()).unwrap().contains("two"));
        assert!(!std::fs::read_to_string(original(id).unwrap()).unwrap().contains("one"), "gone from the web");
        remove(id).unwrap();
        assert!(keep_web(vec![page("https://a.test/moved", "four")], &web::Missed::default(), 30, Some(id)).is_err(), "deleted meanwhile, it does not come back");
    }

    #[test]
    fn a_file_not_read_to_its_end_is_not_given_and_leaks_nothing() {
        let _g = fresh();
        let values: String = (0..200).map(|i| format!("  db-url-{i}: dmFsdWUtemVicmEt{i:04}\n")).collect();
        let s = put("s.yaml.txt", format!("data:\n{values}kind: Secret\n").as_bytes());
        assert!(!leaves(true).unwrap().is_empty());
        with(|c| c.execute("UPDATE files SET state = 'reading' WHERE id = ?1", [s.id])).unwrap();
        assert!(leaves(true).unwrap().is_empty());
        assert!(leaves_of(s.id).unwrap().iter().all(|l| !for_ai(l).contains("dmFsdWU")));
    }

    #[test]
    fn a_secret_cut_by_the_end_of_a_page_is_masked_on_both() {
        let _g = fresh();
        // the cut falls inside the password, at each place in turn
        for before in 2480..2500 {
            let s = put(&format!("{before}.json"), format!("{}\"password\":\"Hunter2-Zebra-91x\",\"after\":\"{}\"", "x ".repeat(before / 2), "y ".repeat(3000)).as_bytes());
            for n in 1..=2 {
                let r = for_assistant(&s.short, &n.to_string(), "", "").unwrap();
                let text = r["text"].as_str().unwrap();
                assert!(!["Hunter", "Zebra", "91x"].iter().any(|w| text.contains(w)), "{before}, page {n}: {}", &text[text.len().saturating_sub(80)..]);
            }
        }
        // a name on the second page gives away a word on the first: still only its own text
        let s = put("two.json", format!("Zebra-91x here. {}\n{}\"password\":\"Zebra-91x\"\n", "first ".repeat(400), "second ".repeat(60)).as_bytes());
        let r = for_assistant(&s.short, "2", "", "").unwrap();
        let text = r["text"].as_str().unwrap();
        assert!(s.pages == 2 && text.contains("second second") && !text.contains("91x") && text.matches("first").count() < 12, "{text}");
        let key = format!("-----BEGIN {}-----\n{}-----END {}-----\nafter\n", "PRIVATE KEY", "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQ\n".repeat(60), "PRIVATE KEY");
        let s = put("k.txt", key.as_bytes());
        for pages in [s.pages.to_string(), format!("1,{}", s.pages)] {
            let r = for_assistant(&s.short, &pages, "", "").unwrap();
            let text = r["text"].as_str().unwrap();
            assert!(s.pages > 1 && !text.contains("MIIEv") && text.contains("after"), "{text}");
            // masked again on its way out: the page after the key is still there
            assert!(crate::server::ai::mask::mask_text_for_ai(text).contains("after"), "{text}");
        }
        // what says it is a Secret stands pages after its values, or pages before
        let values: String = (0..400).map(|i| format!("  db-url-{i}: dmFsdWUtemVicmEt{i:04}\n")).collect();
        for (n, yaml) in [format!("apiVersion: v1\ndata:\n{values}kind: Secret\nend: here\n"), format!("kind: Secret\ndata:\n{values}end: here\n")].iter().enumerate() {
            let s = put(&format!("{n}.yaml.txt"), yaml.as_bytes());
            assert!(s.pages > 4);
            for l in leaves_of(s.id).unwrap() {
                let (text, names) = (for_ai(&l), |t: &str| t.lines().filter_map(|l| l.split_once(':').map(|x| x.0.to_string())).collect::<Vec<_>>());
                assert!(!text.contains("dmFsdWU"), "page {}: {text}", l.n);
                assert_eq!(names(&text), names(&l.text), "page {} is whole, and only itself", l.n);
            }
        }
    }

    #[test]
    fn a_very_long_line_can_be_read_to_its_end() {
        let _g = fresh();
        let s = put("all.json", format!("{{\"a\":\"{}\",\"end\":\"here\"}}", "é".repeat(30_000)).as_bytes());
        let r = for_assistant(&s.short, "", "", "").unwrap();
        assert!(r["notGiven"].as_str().unwrap().contains("from page"), "{r}");
        let last = for_assistant(&s.short, &s.pages.to_string(), "", "").unwrap();
        assert!(last["text"].as_str().unwrap().contains("\"end\":\"here\"") && last["notGiven"].is_null(), "{last}");
    }

    #[test]
    fn a_hidden_file_is_not_for_the_assistant() {
        let _g = fresh();
        let s = put("mine.txt", b"only for me");
        with(|c| c.execute("UPDATE files SET hidden = 1 WHERE id = ?1", [s.id])).unwrap();
        assert_eq!((leaves(true).unwrap().len(), leaves(false).unwrap().len()), (0, 1));
    }

    #[test]
    fn a_file_given_to_a_chat_is_that_chats_alone_and_goes_with_it() {
        let _g = fresh();
        let (one, two) = ("one", "two");
        let s = put("rent.txt", b"The rent is 900 ringgit.");
        let give = |chat: &str| with(|c| c.execute("INSERT INTO uses (file, chat) VALUES (?1, ?2)", params![s.id, chat])).unwrap();
        with(|c| c.execute("UPDATE files SET shared = 0", [])).unwrap();
        give(one);
        assert!(leaves(true).unwrap().is_empty(), "Ask does not find it");
        assert_eq!(list_for_assistant("", 9).unwrap()["files"], json!([]));
        assert!(for_assistant("F1", "", "", "").unwrap_err().contains("another chat"));
        assert!(for_assistant("F1", "", "", one).unwrap()["text"].as_str().unwrap().contains("900 ringgit"));
        give(two);
        assert_eq!(forget(one, None).unwrap(), 0, "another chat has it");
        let kept = original(s.id).unwrap();
        assert_eq!((forget(two, None).unwrap(), kept.exists()), (1, false));
        // one put into the knowledge stays
        let s = put("rent.txt", b"The rent is 900 ringgit.");
        with(|c| c.execute("INSERT INTO uses (file, chat) VALUES (?1, 'one')", [s.id])).unwrap();
        assert_eq!((forget(one, None).unwrap(), leaves(true).unwrap().len()), (0, 1));
    }

    #[test]
    fn pages_are_asked_for_by_number_and_a_long_one_says_what_did_not_fit() {
        assert_eq!(numbers("3-5, 1,4", 9).unwrap(), [1, 3, 4, 5]);
        assert_eq!(numbers("8-20", 9).unwrap(), [8, 9]);
        assert!(numbers("10", 9).is_err() && numbers("a", 9).is_err() && numbers("5-3", 9).is_err());
        let _g = fresh();
        let lines: String = (0..4000).map(|i| format!("line {i} of a long file\n")).collect();
        let s = put("long.txt", lines.as_bytes());
        let v = for_assistant(&s.short, "", "", "").unwrap();
        assert!(v["text"].as_str().unwrap().chars().count() <= ROOM);
        assert!(v["notGiven"].as_str().unwrap().contains("did not fit"), "{v}");
    }

    #[test]
    fn a_name_never_leads_out_of_its_folder() {
        assert_eq!(plain_name("../../etc/passwd.txt"), "passwd.txt");
        assert_eq!(plain_name("C:\\x\\..\\报价.pdf"), "报价.pdf");
        assert_eq!(plain_name("..pdf"), "pdf");
        let long = format!("{}.pdf", "价".repeat(200));
        assert!(plain_name(&long).len() <= 200 && plain_name(&long).ends_with("价.pdf"));
    }
}
