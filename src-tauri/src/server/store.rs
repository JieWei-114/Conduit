use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::{
    extract::{DefaultBodyLimit, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

const BODY_LIMIT: usize = 16 * 1024 * 1024;

static LAST_FLUSH: AtomicU64 = AtomicU64::new(0);

/// Files written by this process so far: what the assistant's masker checks to see whether the
/// saved secrets may have changed, since a file's time and size can stay the same.
pub(crate) static WRITES: AtomicU64 = AtomicU64::new(0);

/// Whether the saved data could not be read at the last load: until it can, nothing replaces or
/// removes it, whoever asks (the window stops saving too, but the file must not depend on that).
static UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Why the saved data may not be replaced now: it could not be read, and still cannot.
fn kept_unreadable(f: &std::path::Path) -> Option<String> {
    if !UNREADABLE.load(Ordering::SeqCst) {
        return None;
    }
    match load(f) {
        Ok(_) => {
            UNREADABLE.store(false, Ordering::SeqCst);
            None
        }
        Err(e) => Some(format!(
            "{e}; nothing is saved over it until it can be read (check its permissions, then reopen Conduit)"
        )),
    }
}

/// Saves one at a time: the UI's PUT and its page-hide beacon can overlap.
static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Write `bytes` to `path` so it is never seen half written: into a new file beside it, flushed to
/// disk, then moved over it. The new file keeps the old one's permissions (the settings hold
/// passwords, and a user may have narrowed them), or is owner-only when there was none.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        options.mode(mode);
    }
    let written = options.open(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    let moved = written.and_then(|_| std::fs::rename(&tmp, path));
    if moved.is_err() {
        let _ = std::fs::remove_file(&tmp);
    } else {
        WRITES.fetch_add(1, Ordering::SeqCst);
    }
    moved
}

pub fn last_flush() -> u64 {
    LAST_FLUSH.load(Ordering::SeqCst)
}

pub(crate) fn file() -> PathBuf {
    super::settings::data_dir().join("conduit-data.json")
}

/// The saved data as the window has it, secrets filled in from the keychain: for the server's
/// own readers (the assistant's connections and masking). `None` when it cannot be read.
pub(crate) fn saved_now() -> Option<Value> {
    let text = std::fs::read_to_string(file()).ok()?;
    let all: Value = serde_json::from_str(&text).ok()?;
    Some(super::keychain::fill(all).0)
}

/// The saved data as the file keeps it, each secret still its keychain marker: for a reader that
/// needs no secret (what is saved, and whether the assistant may read it), so it asks the keychain
/// nothing. `None` when it cannot be read.
pub(crate) fn saved_as_kept() -> Option<Value> {
    let text = std::fs::read_to_string(file()).ok()?;
    serde_json::from_str(&text).ok()
}

/// Something to tell the window once, with the first read: secrets left in the file at start.
static START_NOTICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Something else for the window to show with its first read (added to any notice already
/// waiting).
pub fn notice_at_start(text: String) {
    let mut notice = START_NOTICE.lock().unwrap_or_else(|e| e.into_inner());
    let earlier = notice.take().map(|n| format!("{n} ")).unwrap_or_default();
    *notice = Some(format!("{earlier}{text}"));
}

/// Bring the data file in line with what is a secret now, once at start: the secrets an older
/// Conduit left in it go into the keychain (a request body it broke made JSON again first), and what an older Conduit moved into the keychain that
/// is no secret by today's rules (a variable called `author`, a database query) comes back into
/// the file, its keychain entry forgotten. A secret the keychain will not take, or will not give,
/// stays where it is, and the window is told.
pub fn move_secrets_out() {
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    move_secrets_out_of(&file());
}

/// Where the data file `f` is copied, owner-only, while a body in it is mended: the file as it
/// was, so a mend that does not hold is undone. The copy holds the very secrets the mend moves, in
/// plain text, so it lives only for the mend: deleted once the mended file reads back whole and
/// every moved secret reads back from the keychain (or once the file is put back as it was), and
/// one a crash left is found at the next start, which finishes or redoes the mend from it.
fn mending_copy(f: &std::path::Path) -> PathBuf {
    f.with_extension("json.mending")
}

/// Write the copy of the file as it was, owner-only, flushed to disk before the file changes.
fn keep_before_mending(copy: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let written = o.open(copy).and_then(|mut out| {
        std::io::Write::write_all(&mut out, bytes)?;
        out.sync_all()
    });
    if written.is_err() {
        let _ = std::fs::remove_file(copy);
    }
    written
}

/// Whether the data file `f` holds as mended from `original`: it reads as saved data, and every
/// secret it refers to that `original` did not reads back from the keychain.
fn mend_holds(f: &std::path::Path, original: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(f).map_err(|e| e.to_string())?;
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => {}
        _ => return Err("it does not read as saved data".to_owned()),
    }
    let had: std::collections::HashSet<String> =
        super::keychain::marker_ids(original).into_iter().collect();
    for id in super::keychain::marker_ids(&text) {
        if !had.contains(&id) {
            super::keychain::read_back(&id)
                .map_err(|e| format!("a secret it moved does not read back ({e})"))?;
        }
    }
    Ok(())
}

fn remove_copy(copy: &std::path::Path) {
    match std::fs::remove_file(copy) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!(
            "settings: {} holds secrets in plain text and could not be deleted ({e}); delete it",
            copy.display()
        ),
    }
}

fn move_secrets_out_of(f: &std::path::Path) {
    let copy = mending_copy(f);
    // a mend a crash cut short: kept if it holds, else the file is put back as it was; either
    // way the copy stays until this mend is done
    let original = match std::fs::read(&copy) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            match mend_holds(f, &text) {
                Ok(()) => {
                    eprintln!("settings: a mend cut short at the last start holds; finishing it")
                }
                Err(why) => {
                    if let Err(e) = write_atomic(f, &bytes) {
                        eprintln!("settings: a mend cut short at the last start does not hold ({why}), and {} could not be put back from {} ({e})", f.display(), copy.display());
                        return;
                    }
                    eprintln!("settings: a mend cut short at the last start does not hold ({why}); the file is back as it was, and mended again");
                }
            }
            Some(text)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!(
                "settings: {} could not be read ({e}); nothing is moved this start",
                copy.display()
            );
            return;
        }
    };
    let Ok((all, moved_aside)) = load(f) else {
        return;
    };
    // a file moved aside here is told about with the window's first read, as when it reads it
    if let Some(note) = moved_aside {
        *START_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(note);
    }
    let before = all.clone();
    let before_text = before.to_string();
    // what the file referred to before this start's changes: what it no longer refers to is
    // forgotten in the keychain at the end
    let original = original.unwrap_or_else(|| before_text.clone());
    // a request body an older build broke when it put a secret back (and a later save then kept
    // in the file as written) is JSON again, so its secret is found and moved below; the file as
    // it was is copied first, and without that copy nothing is mended
    let (mended_all, mended) = super::keychain::mend_bodies(all.clone());
    let all = if mended == 0 {
        all
    } else if copy.exists() {
        mended_all
    } else {
        match std::fs::read(f).and_then(|bytes| keep_before_mending(&copy, &bytes)) {
            Ok(()) => {
                eprintln!("settings: {mended} request bod(ies) were not JSON (an older Conduit put a secret back unescaped) and are JSON again, their secrets moved to the keychain");
                mended_all
            }
            Err(e) => {
                eprintln!("settings: {mended} request bod(ies) an older Conduit broke are left as they are: {} could not be copied first ({e})", f.display());
                all
            }
        }
    };
    // every marker filled (one the keychain will not give stays a marker), then judged again: a
    // secret still is one and keeps its id, what is not goes back into the file as written
    let all = if before_text.contains("@@conduit-keychain:") {
        super::keychain::fill(all).0
    } else {
        all
    };
    let (after_text, left) = match super::keychain::take_out(all, true) {
        Err(e) => {
            eprintln!("settings: secrets not moved to the keychain ({e})");
            (before_text, Vec::new())
        }
        Ok(taken) if taken.data == before => (before_text, taken.left),
        Ok(taken) => {
            let written = serde_json::to_string_pretty(&taken.data)
                .map_err(|e| e.to_string())
                .and_then(|s| write_atomic(f, s.as_bytes()).map_err(|e| e.to_string()));
            let held = match written {
                Err(e) => Err(format!("{} could not be rewritten ({e})", f.display())),
                // the mended file, checked against the copy before the copy goes
                Ok(()) if copy.exists() => mend_holds(f, &original).map_err(|why| {
                    format!("the mended file does not hold ({why}), so it is put back as it was")
                }),
                Ok(()) => Ok(()),
            };
            match held {
                Ok(()) => (taken.data.to_string(), taken.left),
                Err(why) => {
                    eprintln!("settings: secrets not moved to the keychain: {why}");
                    if copy.exists() {
                        if let Err(e) = std::fs::read(&copy).and_then(|b| write_atomic(f, &b)) {
                            // the copy stays: the next start puts it back
                            eprintln!(
                                "settings: {} could not be put back from {} ({e})",
                                f.display(),
                                copy.display()
                            );
                            return;
                        }
                    }
                    // the file refers to what it did: only the secrets just added are forgotten
                    super::keychain::forget(&taken.added);
                    notice_at_start(format!("Secrets an older Conduit left in the data file in plain text are still there: {why}. Reopen Conduit to try again."));
                    (
                        std::fs::read_to_string(f).unwrap_or(before_text),
                        Vec::new(),
                    )
                }
            }
        }
    };
    remove_copy(&copy);
    let back = super::keychain::forget_unused(&original, &after_text);
    if back > 0 {
        eprintln!("settings: {back} value(s) an older Conduit kept in the keychain are no secret, and are back in the data file");
    }
    if let Some(why) = left.first() {
        let n = left.len();
        eprintln!("settings: {n} secret(s) left in the data file ({why})");
        let mut notice = START_NOTICE.lock().unwrap_or_else(|e| e.into_inner());
        let earlier = notice.take().map(|n| format!("{n} ")).unwrap_or_default();
        *notice = Some(format!(
            "{earlier}{n} secret(s) are still in the data file in plain text: the Keychain would not take them ({why}). Allow Conduit in the Keychain prompt, then reopen Conduit to move them."
        ));
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/", get(read).put(write).post(beacon).delete(wipe))
        .route("/flushed", axum::routing::post(flushed))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// Header that carries a note about the settings file to the UI, alongside the settings.
const WARNING_HEADER: &str = "x-conduit-store-warning";

/// The settings in `path`, and anything the user should know about the file. A file that is not
/// a settings object is moved aside, never overwritten, and the settings start empty; a file that
/// cannot be read at all is an error, and the UI then saves nothing this launch, so the file is
/// left as it is.
fn load(path: &std::path::Path) -> Result<(Value, Option<String>), String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((json!({}), None)),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) if v.is_object() => Ok((v, None)),
        parsed => {
            let why = match parsed {
                Ok(_) => "is not Conduit's saved data".to_owned(),
                Err(e) => format!("is not valid JSON ({e})"),
            };
            let aside = path.with_extension(format!(
                "json.unreadable-{}",
                chrono::Utc::now().timestamp_millis()
            ));
            std::fs::rename(path, &aside).map_err(|e| {
                format!(
                    "{} {why}, and could not be moved aside ({e})",
                    path.display()
                )
            })?;
            Ok((
                json!({}),
                Some(format!(
                    "{} {why}; it was moved to {}, and the data this window still remembers will be saved in its place",
                    path.display(),
                    aside.display()
                )),
            ))
        }
    }
}

/// The store's handlers run on a blocking thread: a save can take seconds (thousands of secrets,
/// a keychain prompt waiting for the user), and the server's other routes must not wait for it.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("the store stopped before it answered ({e})"))
}

async fn read() -> Response {
    blocking(read_now).await.unwrap_or_else(|e| {
        eprintln!("settings: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response()
    })
}

fn read_now() -> Response {
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    match load(&file()) {
        Ok((settings, warning)) => {
            let (settings, locked) = super::keychain::fill(settings);
            let notes: Vec<String> = [
                warning,
                START_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take(),
                (locked > 0).then(|| format!(
                    "{locked} secret(s) could not be read from the Keychain, so they show as locked and nothing that uses them is sent. Unlock the Keychain or allow Conduit, then reopen Conduit."
                )),
            ]
            .into_iter()
            .flatten()
            .collect();
            // the secrets are in it: no cache keeps a copy
            let no_store = (axum::http::header::CACHE_CONTROL, "no-store".to_string());
            if notes.is_empty() {
                ([no_store], Json(settings)).into_response()
            } else {
                let value = notes.join(" ").replace(['\r', '\n'], " ");
                eprintln!("settings: {value}");
                (
                    [
                        no_store,
                        (axum::http::HeaderName::from_static(WARNING_HEADER), value),
                    ],
                    Json(settings),
                )
                    .into_response()
            }
        }
        Err(e) => {
            eprintln!("settings: {e}");
            UNREADABLE.store(true, Ordering::SeqCst);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    }
}

#[derive(Deserialize)]
struct WriteParams {
    flush: Option<u64>,
    /// The page that saves, and which of its saves this is, counted from 1.
    page: Option<String>,
    nth: Option<u64>,
}

/// The last save of each page that landed.
static LANDED: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// What a save carries: everything, or the keys that changed since the last save that landed
/// (null: removed).
#[derive(Clone, Copy, PartialEq)]
enum Carries {
    All,
    Changes,
}

async fn write(Query(params): Query<WriteParams>, Json(body): Json<Value>) -> Json<Value> {
    save_off_thread(params, body, Carries::All).await
}

async fn save_off_thread(params: WriteParams, body: Value, carries: Carries) -> Json<Value> {
    blocking(move || save(&file(), params, body, carries))
        .await
        .unwrap_or_else(|e| Json(json!({ "ok": false, "error": e })))
}

/// What the window had not saved when it went away, by `navigator.sendBeacon` on pagehide, which
/// takes too little for all of the data: a POST whose JSON body may be labelled `text/plain` (a
/// beacon cannot set `application/json` without a CORS preflight).
async fn beacon(Query(params): Query<WriteParams>, body: axum::body::Bytes) -> Json<Value> {
    match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => save_off_thread(params, v, Carries::Changes).await,
        Ok(_) => Json(json!({ "ok": false, "error": "the body is JSON but not an object" })),
        Err(e) => Json(json!({ "ok": false, "error": format!("the body is not JSON: {e}") })),
    }
}

fn save(f: &std::path::Path, params: WriteParams, body: Value, carries: Carries) -> Json<Value> {
    // Never half written: `read` would answer a torn file as empty settings.
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(why) = kept_unreadable(f) {
        return Json(json!({ "ok": false, "error": why }));
    }
    let saved = json!({ "ok": true, "file": f.to_string_lossy() });
    let mut landed = LANDED.lock().unwrap_or_else(|e| e.into_inner());
    let this = params.page.zip(params.nth);
    if let Some((page, nth)) = &this {
        // overtaken by a later save, which had all that this one has
        if landed.get(page).is_some_and(|last| last > nth) {
            if let Some(id) = params.flush {
                LAST_FLUSH.fetch_max(id, Ordering::SeqCst);
            }
            return Json(saved);
        }
    }
    let before = std::fs::read_to_string(f).unwrap_or_default();
    // what the file has that the changes do not touch
    let mut untouched = serde_json::Map::new();
    let body = match body {
        Value::Object(changes) if carries == Carries::Changes => {
            // no file yet: nothing was saved before
            let kept = if before.is_empty() { "{}" } else { &before };
            let Ok(Value::Object(all)) = serde_json::from_str(kept) else {
                let e = format!("{} is not Conduit's saved data", f.display());
                return Json(json!({ "ok": false, "error": e }));
            };
            untouched = all;
            untouched.retain(|k, _| !changes.contains_key(k));
            changes.into_iter().filter(|(_, v)| !v.is_null()).collect()
        }
        all => all,
    };
    // the secrets go to the keychain; a secret the keychain refuses fails the save, so it is never
    // written to the file
    let body = match super::keychain::take_out(body, false) {
        Ok(t) => t.data,
        Err(e) => return Json(json!({ "ok": false, "error": e })),
    };
    let body = match body {
        Value::Object(mut all) => {
            all.extend(untouched);
            Value::Object(all)
        }
        other => other,
    };
    let res = serde_json::to_string_pretty(&body)
        .map_err(|e| e.to_string())
        .and_then(|s| {
            write_atomic(f, s.as_bytes())
                .map_err(|e| e.to_string())
                .map(|_| s)
        });
    if let Ok(after) = &res {
        super::keychain::forget_unused(&before, after);
        if let Some((page, nth)) = this {
            landed.insert(page, nth);
        }
    }
    // Only a save that landed counts as the flush the desktop shell waits for before closing.
    if let (Some(id), Ok(_)) = (params.flush, &res) {
        LAST_FLUSH.fetch_max(id, Ordering::SeqCst);
    }
    match res {
        Ok(_) => Json(saved),
        Err(e) => Json(json!({ "ok": false, "error": format!("{}: {e}", f.display()) })),
    }
}

/// A flush that wrote nothing on purpose (saving is off this launch because the file could not
/// be loaded whole): recorded, so the desktop shell does not wait out its timeout before closing.
async fn flushed(Query(params): Query<WriteParams>) -> Json<Value> {
    if let Some(id) = params.flush {
        LAST_FLUSH.fetch_max(id, Ordering::SeqCst);
    }
    Json(json!({ "ok": true }))
}

async fn wipe() -> Json<Value> {
    blocking(wipe_now)
        .await
        .unwrap_or_else(|e| Json(json!({ "ok": false, "error": e })))
}

fn wipe_now() -> Json<Value> {
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let f = file();
    if let Some(why) = kept_unreadable(&f) {
        return Json(json!({ "ok": false, "error": why }));
    }
    // Reset data takes the secrets the file referred to out of the keychain too
    let before = std::fs::read_to_string(&f).unwrap_or_default();
    match std::fs::remove_file(&f) {
        Ok(()) => {
            super::keychain::forget_unused(&before, "");
            Json(json!({ "ok": true }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Json(json!({ "ok": true })),
        Err(e) => Json(json!({ "ok": false, "error": format!("{}: {e}", f.display()) })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_not_settings_is_moved_aside_and_one_that_cannot_be_read_is_an_error() {
        let dir = crate::server::scratch::Scratch::new("conduit-load", "");
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.json");
        assert_eq!(load(&missing).unwrap(), (json!({}), None));
        let good = dir.join("good.json");
        std::fs::write(&good, r#"{"a":"1"}"#).unwrap();
        assert_eq!(load(&good).unwrap().0, json!({"a":"1"}));
        for (name, content) in [("torn.json", "{\"a\": \"1"), ("list.json", "[1,2]")] {
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            let (settings, warning) = load(&path).unwrap();
            assert_eq!(settings, json!({}));
            assert!(warning.unwrap().contains("moved to"), "{name}");
            assert!(
                !path.exists(),
                "{name} moved, so the next save cannot destroy it"
            );
            let kept = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(&format!("{name}.unreadable"))
                })
                .count();
            assert_eq!(kept, 1, "{name} kept");
        }
        let a_dir = dir.join("dir.json");
        std::fs::create_dir(&a_dir).unwrap();
        assert!(
            load(&a_dir).is_err(),
            "unreadable: an error, and nothing moved"
        );
        assert!(a_dir.is_dir());
    }

    #[test]
    fn a_page_that_leaves_saves_only_what_changed_and_an_earlier_save_does_not_undo_it() {
        let dir = crate::server::scratch::Scratch::new("conduit-changes", "");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("conduit-data.json");
        let nth = |n| WriteParams {
            flush: None,
            page: Some("leaving".into()),
            nth: Some(n),
        };
        let url = |host: &str| json!([{ "url": format!("postgres://u:left-pw@{host}/d") }]);
        let conns = "conduit.db.conns.v1";
        let first = json!({ "a": "1", "gone": "1", "kept": "1", conns: url("one").to_string() });
        assert_eq!(save(&f, nth(1), first, Carries::All).0["ok"], true);

        let changes = json!({ "a": "3", "gone": null, conns: url("two").to_string() });
        assert_eq!(save(&f, nth(3), changes, Carries::Changes).0["ok"], true);
        let late = json!({ "a": "2", "gone": "1", "kept": "1" });
        let mut closing = nth(2);
        closing.flush = Some(last_flush() + 1);
        assert_eq!(save(&f, closing, late, Carries::All).0["ok"], true);
        assert!(last_flush() > 0, "closing the window waits for nothing");

        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("left-pw"), "a password is in the file");
        let now = crate::server::keychain::fill(serde_json::from_str(&text).unwrap()).0;
        let wanted = json!({ "a": "3", "kept": "1", conns: url("two").to_string() });
        assert_eq!(now, wanted);
    }

    #[test]
    fn what_an_older_conduit_moved_to_the_keychain_comes_back_at_start_unless_it_is_a_secret() {
        // an older build kept a variable called `author` and part of a SQL query in the keychain;
        // the password stays there, and a marker the keychain cannot give stays a marker
        use crate::server::keychain;
        keychain::set("restore-data-1", "bob").unwrap();
        keychain::set("restore-data-2", "'bob'").unwrap();
        keychain::set("restore-pw-1", "hunter2").unwrap();
        let m = |id: &str| format!("@@conduit-keychain:{id}@@");
        let envs = json!({ "envs": [{ "name": "dev", "vars": [
            { "name": "author", "value": m("restore-data-1"), "secret": false },
            { "name": "password", "value": m("restore-pw-1"), "secret": false },
            { "name": "other", "value": m("restore-gone-1"), "secret": true },
        ]}]});
        let db = json!([{ "query": format!("SELECT * FROM posts WHERE author={}", m("restore-data-2")) }]);
        let dir = crate::server::scratch::Scratch::new("conduit-restore", "");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("conduit-data.json");
        let file =
            json!({ "conduit.envs.v1": envs.to_string(), "conduit.db.tabs.v1": db.to_string() });
        std::fs::write(&f, file.to_string()).unwrap();

        move_secrets_out_of(&f);

        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains(r#"\"value\":\"bob\""#), "{text}");
        assert!(text.contains("WHERE author='bob'"), "{text}");
        let ids = keychain::marker_ids(&text);
        assert!(
            ids.contains(&"restore-pw-1".to_string()),
            "a password stays a secret: {text}"
        );
        assert!(
            ids.contains(&"restore-gone-1".to_string()),
            "one it cannot read stays: {text}"
        );
        assert_eq!(ids.len(), 2, "{text}");
        assert!(
            keychain::get("restore-data-1").is_err() && keychain::get("restore-data-2").is_err()
        );
        assert_eq!(keychain::get("restore-pw-1").unwrap(), "hunter2");
    }

    /// What an older build left in a body: each secret put back unescaped, no marker left.
    const LEAKED: [&str; 2] = [
        "p\"w-LEAK1",
        "-----BEGIN PRIVATE KEY-----\nLEAK2+/=\nLEAK3\n-----END PRIVATE KEY-----\n",
    ];

    fn broken_body() -> String {
        format!(
            "{{\"user\":\"u\",\"password\":\"{}\",\"privateKey\":\"{}\"}}",
            LEAKED[0], LEAKED[1]
        )
    }

    /// A negative test written by hand: not JSON, and nothing in it a credential.
    const NEGATIVE: &str = r#"{"name": "O"Brien", "re": "\d+"}"#;

    fn data_with(bodies: &[&str]) -> String {
        let tabs: Vec<Value> = bodies.iter().map(|b| json!({ "body": b })).collect();
        json!({ "conduit.http.tabs.v1": Value::Array(tabs).to_string() }).to_string()
    }

    /// Every way a secret could sit in the data file's text: as it is, escaped once or twice, and
    /// a PEM key's inner lines on their own.
    fn assert_no_secret_in(text: &str) {
        for secret in LEAKED {
            let once = serde_json::to_string(secret).unwrap();
            let once = once[1..once.len() - 1].to_owned();
            let twice = serde_json::to_string(&once).unwrap();
            let twice = twice[1..twice.len() - 1].to_owned();
            let mut forms = vec![secret.to_owned(), once, twice];
            forms.extend(
                secret
                    .lines()
                    .filter(|l| !l.starts_with("-----"))
                    .map(str::to_owned),
            );
            for form in forms {
                assert!(!text.contains(&form), "{form:?} is in the file: {text}");
            }
        }
        for leak in ["LEAK1", "LEAK2", "LEAK3"] {
            assert!(!text.contains(leak), "{leak} is in the file: {text}");
        }
    }

    /// The broken body as the file now keeps it: JSON, each secret a marker the keychain gives back.
    fn assert_mended(f: &std::path::Path, at: usize) {
        let text = std::fs::read_to_string(f).unwrap();
        assert_no_secret_in(&text);
        let saved: Value = serde_json::from_str(&text).unwrap();
        let tabs: Value =
            serde_json::from_str(saved["conduit.http.tabs.v1"].as_str().unwrap()).unwrap();
        let body: Value = serde_json::from_str(tabs[at]["body"].as_str().unwrap()).unwrap();
        assert_eq!(body["user"], "u");
        for (field, secret) in [("password", LEAKED[0]), ("privateKey", LEAKED[1])] {
            let ids = crate::server::keychain::marker_ids(body[field].as_str().unwrap());
            assert_eq!(ids.len(), 1, "{field}: {body}");
            assert_eq!(crate::server::keychain::read_back(&ids[0]).unwrap(), secret);
        }
    }

    fn scratch(name: &str) -> (crate::server::scratch::Scratch, PathBuf) {
        let dir = crate::server::scratch::Scratch::new(name, "");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("conduit-data.json");
        (dir, f)
    }

    fn leftovers(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "conduit-data.json")
            .collect()
    }

    #[test]
    fn at_start_a_body_an_older_build_broke_is_mended_and_no_copy_of_it_is_left() {
        // Arrange: only the negative test
        let (dir, f) = scratch("conduit-mend");
        let only_negative = data_with(&[NEGATIVE]);
        std::fs::write(&f, &only_negative).unwrap();
        // Act / Assert: no secret in it, so the file byte for byte and nothing beside it
        move_secrets_out_of(&f);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), only_negative);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        // Arrange: beside it, a body an older build broke (no marker left in it)
        let broken = broken_body();
        std::fs::write(&f, data_with(&[NEGATIVE, &broken])).unwrap();
        // Act
        move_secrets_out_of(&f);
        // Assert: the negative test as written, the broken body JSON with its secrets in the
        // keychain and none in the file, and no copy of the file as it was left behind
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let tabs: Value =
            serde_json::from_str(saved["conduit.http.tabs.v1"].as_str().unwrap()).unwrap();
        assert_eq!(tabs[0]["body"], NEGATIVE);
        assert_mended(&f, 1);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    }

    #[test]
    fn a_mend_a_crash_cut_short_is_redone_or_finished_at_the_next_start_and_its_copy_deleted() {
        let broken = broken_body();
        let original = data_with(&[NEGATIVE, &broken]);
        // Arrange: crashed after the copy, before the file was rewritten
        let (dir, f) = scratch("conduit-mend-crash");
        std::fs::write(&f, &original).unwrap();
        std::fs::write(mending_copy(&f), &original).unwrap();
        // Act
        move_secrets_out_of(&f);
        // Assert: mended from the copy, the copy gone
        assert_mended(&f, 1);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));

        // Arrange: crashed after the rewrite landed, before the copy was deleted
        let landed = std::fs::read_to_string(&f).unwrap();
        std::fs::write(mending_copy(&f), &original).unwrap();
        // Act
        move_secrets_out_of(&f);
        // Assert: the mend holds, so it is kept as it is (same ids), the copy gone
        assert_eq!(
            crate::server::keychain::marker_ids(&std::fs::read_to_string(&f).unwrap()),
            crate::server::keychain::marker_ids(&landed)
        );
        assert_mended(&f, 1);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));

        // Arrange: crashed with a file that does not hold (a moved secret the keychain lacks)
        let lost = landed.replace(
            &crate::server::keychain::marker_ids(&landed)[0],
            "mend-crash-lost-1",
        );
        std::fs::write(&f, lost).unwrap();
        std::fs::write(mending_copy(&f), &original).unwrap();
        // Act
        move_secrets_out_of(&f);
        // Assert: put back from the copy and mended again, the copy gone
        assert_mended(&f, 1);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
    }

    #[cfg(unix)]
    #[test]
    fn an_atomic_write_keeps_the_files_permissions_and_leaves_no_temporary() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::server::scratch::Scratch::new("conduit-atomic", "");
        std::fs::create_dir_all(&dir).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let fresh = dir.join("fresh.json");
        write_atomic(&fresh, b"{}").unwrap();
        assert_eq!(mode(&fresh), 0o600, "a new file is owner-only");
        let narrowed = dir.join("narrowed.json");
        std::fs::write(&narrowed, "{}").unwrap();
        std::fs::set_permissions(&narrowed, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&narrowed, b"{\"a\":1}").unwrap();
        assert_eq!(mode(&narrowed), 0o640, "an existing file keeps its mode");
        assert_eq!(std::fs::read_to_string(&narrowed).unwrap(), "{\"a\":1}");
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(left.is_empty());
    }

    #[test]
    fn overlapping_atomic_writes_each_land_whole() {
        let dir = crate::server::scratch::Scratch::new("conduit-atomic", "");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.json");
        let writers: Vec<_> = (0..8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || {
                    let body = format!("{{\"w\":\"{}\"}}", i.to_string().repeat(20_000));
                    for _ in 0..20 {
                        write_atomic(&path, body.as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            v["w"].as_str().unwrap().len(),
            20_000,
            "one writer's whole file"
        );
    }

    #[tokio::test]
    async fn accepts_bodies_above_the_default_limit_and_records_the_flush() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes()).await.unwrap() });

        let big = "x".repeat(4 * 1024 * 1024);
        let res = reqwest::Client::new()
            .put(format!("http://{addr}/?flush=7"))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&json!({ "k": big })).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let body: Value = serde_json::from_slice(&res.bytes().await.unwrap()).unwrap();
        assert_eq!(body["ok"], true);
        assert!(last_flush() >= 7);

        let beacon = reqwest::Client::new()
            .post(format!("http://{addr}/?flush=9"))
            .header("content-type", "text/plain;charset=UTF-8")
            .body(r#"{"k":"from a beacon"}"#)
            .send()
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&beacon.bytes().await.unwrap()).unwrap();
        assert_eq!(body["ok"], true, "{body}");
        assert!(last_flush() >= 9);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(file()).unwrap()).unwrap();
        assert_eq!(saved["k"], "from a beacon");
        let bad = reqwest::Client::new()
            .post(format!("http://{addr}/"))
            .body("not json")
            .send()
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bad.bytes().await.unwrap()).unwrap();
        assert_eq!(body["ok"], false);
    }
}
