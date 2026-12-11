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

/// Something to tell the window once, with the first read: secrets left in the file at start.
static START_NOTICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Something else for the window to show with its first read (added to any notice already
/// waiting).
pub fn notice_at_start(text: String) {
    let mut notice = START_NOTICE.lock().unwrap_or_else(|e| e.into_inner());
    let earlier = notice.take().map(|n| format!("{n} ")).unwrap_or_default();
    *notice = Some(format!("{earlier}{text}"));
}

/// Move the secrets an older Conduit left in the data file into the keychain, once at start. One
/// the keychain will not take stays where it is, and the window is told.
pub fn move_secrets_out() {
    let f = file();
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let Ok((all, moved_aside)) = load(&f) else {
        return;
    };
    // a file moved aside here is told about with the window's first read, as when it reads it
    if let Some(note) = moved_aside {
        *START_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(note);
    }
    let before = all.clone();
    let taken = match super::keychain::take_out(all, true) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("settings: secrets not moved to the keychain ({e})");
            return;
        }
    };
    if taken.data != before {
        let written = serde_json::to_string_pretty(&taken.data)
            .map_err(|e| e.to_string())
            .and_then(|s| write_atomic(&f, s.as_bytes()).map_err(|e| e.to_string()));
        if let Err(e) = written {
            eprintln!(
                "settings: secrets moved to the keychain, but {} could not be rewritten ({e})",
                f.display()
            );
            return;
        }
    }
    if let Some(why) = taken.left.first() {
        let n = taken.left.len();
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
pub const WARNING_HEADER: &str = "x-conduit-store-warning";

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

async fn read() -> Response {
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
}

async fn write(Query(params): Query<WriteParams>, Json(body): Json<Value>) -> Json<Value> {
    save(params, body)
}

/// The same save as PUT, for `navigator.sendBeacon` on pagehide: a POST whose JSON body may be
/// labelled `text/plain` (a beacon cannot set `application/json` without a CORS preflight).
async fn beacon(Query(params): Query<WriteParams>, body: axum::body::Bytes) -> Json<Value> {
    match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => save(params, v),
        Ok(_) => Json(json!({ "ok": false, "error": "the body is JSON but not an object" })),
        Err(e) => Json(json!({ "ok": false, "error": format!("the body is not JSON: {e}") })),
    }
}

fn save(params: WriteParams, body: Value) -> Json<Value> {
    let f = file();
    // Never half written: `read` would answer a torn file as empty settings.
    let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(why) = kept_unreadable(&f) {
        return Json(json!({ "ok": false, "error": why }));
    }
    // the secrets go to the keychain; a secret the keychain refuses fails the save, so it is never
    // written to the file
    let body = match super::keychain::take_out(body, false) {
        Ok(t) => t.data,
        Err(e) => return Json(json!({ "ok": false, "error": e })),
    };
    let before = std::fs::read_to_string(&f).unwrap_or_default();
    let res = serde_json::to_string_pretty(&body)
        .map_err(|e| e.to_string())
        .and_then(|s| {
            write_atomic(&f, s.as_bytes())
                .map_err(|e| e.to_string())
                .map(|_| s)
        });
    if let Ok(after) = &res {
        super::keychain::forget_unused(&before, after);
    }
    // Only a save that landed counts as the flush the desktop shell waits for before closing.
    if let (Some(id), Ok(_)) = (params.flush, &res) {
        LAST_FLUSH.fetch_max(id, Ordering::SeqCst);
    }
    match res {
        Ok(_) => Json(json!({ "ok": true, "file": f.to_string_lossy() })),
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
