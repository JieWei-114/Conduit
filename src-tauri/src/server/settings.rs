//! Conduit's own settings: the ports it listens on and the folder its files live in. They are
//! read once at start, so a change applies when Conduit restarts. They live in a small file of
//! their own at a fixed place, since they say where everything else goes.

use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use axum::{
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DEFAULT_PORT: u16 = 7788;

/// The lowest port Conduit takes: the ones below need administrator rights.
const MIN_PORT: u16 = 1024;

/// The files kept in the data folder, moved together when it changes (the token file and the
/// development keychain only where the development server keeps them). The AI panel's store
/// moves with its write-ahead log; a to-do list not yet imported into it moves too.
const DATA_FILES: [&str; 12] = [
    "conduit-data.json",
    "conduit-ai.db",
    "conduit-ai.db-wal",
    "conduit-ai.db-shm",
    // the user's files and what was read of them, a folder
    "conduit-files",
    // the pictures and videos made, a folder
    "conduit-media",
    "conduit-load.json",
    "conduit-safety.json",
    "conduit-todo.json",
    "conduit-todo.json.imported",
    "conduit-mcp-token",
    "conduit-keychain-dev.json",
];

/// What the user chose; a field left out takes its default.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Empty: the port after `port`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<PathBuf>,
    /// The folder the files are in until the next start moves them to `data_dir`.
    #[serde(skip_serializing_if = "Option::is_none")]
    moving_from: Option<PathBuf>,
}

/// What this process runs with, fixed at start.
#[derive(Clone, Debug)]
pub struct Running {
    pub port: u16,
    pub webhook_port: u16,
    pub data_dir: PathBuf,
    /// Where the settings are saved.
    pub file: PathBuf,
    /// The data folder when none is chosen.
    pub default_data_dir: PathBuf,
    /// Something the user should know about this start (data not moved, settings unreadable).
    pub notice: Option<String>,
    /// What the development server's command line set over the saved values.
    pub over: Overrides,
}

/// Values given on the development server's command line, over the saved ones.
#[derive(Default, Clone, Debug)]
pub struct Overrides {
    pub port: Option<u16>,
    pub data_dir: Option<PathBuf>,
}

static RUNNING: RwLock<Option<Running>> = RwLock::new(None);
type RestartHook = Box<dyn Fn() + Send + Sync>;
static RESTART: OnceLock<RestartHook> = OnceLock::new();

/// What this process runs with. Before [`start`] (unit tests) the current folder and the
/// default ports.
pub fn running() -> Running {
    if let Some(r) = RUNNING.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return r;
    }
    #[cfg(not(test))]
    let dir = std::env::current_dir().unwrap_or_default();
    // tests keep their files in one temporary folder, never in the repository
    #[cfg(test)]
    let dir = tests::shared_dir();
    Running {
        port: DEFAULT_PORT,
        webhook_port: DEFAULT_PORT + 1,
        file: dir.join("conduit-settings.json"),
        data_dir: dir.clone(),
        default_data_dir: dir,
        notice: None,
        over: Overrides::default(),
    }
}

/// The folder Conduit's files are kept in.
pub fn data_dir() -> PathBuf {
    running().data_dir
}

/// How to restart the app. Only the installed app sets it: a development run is restarted by
/// whoever started it.
pub fn set_restart(f: impl Fn() + Send + Sync + 'static) {
    let _ = RESTART.set(Box::new(f));
}

/// The settings in `text`, each field checked on its own: one that is out of range is dropped
/// with a note, the others are kept.
fn parse(text: &str) -> Result<(Settings, Vec<String>), serde_json::Error> {
    let v: serde_json::Map<String, Value> = serde_json::from_str(text)?;
    let mut notes = Vec::new();
    let mut port_of = |key: &str, what: &str| match v.get(key) {
        None | Some(Value::Null) => None,
        Some(x) => match x.as_u64().and_then(|n| u16::try_from(n).ok()) {
            Some(p) if p >= MIN_PORT => Some(p),
            _ => {
                notes.push(format!("the saved {what} ({x}) is not one Conduit can use"));
                None
            }
        },
    };
    let port = port_of("port", "port");
    let mut webhook_port = port_of("webhookPort", "webhook port");
    if webhook_port.is_some() && webhook_port == Some(port.unwrap_or(DEFAULT_PORT)) {
        notes.push("the saved webhook port is the same as the port".into());
        webhook_port = None;
    }
    let mut dir_of = |key: &str| match v.get(key).and_then(Value::as_str) {
        Some(p) if Path::new(p).is_absolute() => Some(PathBuf::from(p)),
        Some(p) => {
            notes.push(format!("the saved folder {p} is not a full path"));
            None
        }
        None => None,
    };
    let data_dir = dir_of("dataDir");
    let moving_from = dir_of("movingFrom");
    Ok((
        Settings {
            port,
            webhook_port,
            data_dir,
            moving_from,
        },
        notes,
    ))
}

/// The settings saved in `file`, and a note when some or all of it could not be used. With
/// `move_aside`, a file that is not settings at all is moved aside (never overwritten).
fn read(file: &Path, move_aside: bool) -> (Settings, Option<String>) {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Settings::default(), None),
        Err(e) => {
            return (
                Settings::default(),
                Some(format!(
                    "Conduit's settings ({}) could not be read ({e}), so the defaults are in use.",
                    file.display()
                )),
            )
        }
    };
    match parse(&text) {
        Ok((s, notes)) if notes.is_empty() => (s, None),
        Ok((s, notes)) => (
            s,
            Some(format!(
                "In Conduit's settings ({}), {}; the default is used instead.",
                file.display(),
                notes.join("; ")
            )),
        ),
        Err(e) => {
            let kept = if move_aside {
                let aside = file.with_extension(format!(
                    "json.unreadable-{}",
                    chrono::Utc::now().timestamp_millis()
                ));
                match std::fs::rename(file, &aside) {
                    Ok(()) => format!("; it was moved to {}", aside.display()),
                    Err(e) => format!("; it could not be moved aside ({e})"),
                }
            } else {
                String::new()
            };
            (
                Settings::default(),
                Some(format!(
                    "Conduit's settings ({}) were not readable ({e}), so the defaults are in use{kept}.",
                    file.display()
                )),
            )
        }
    }
}

/// The saved settings, for start: an unreadable file is moved aside.
pub fn load(file: &Path) -> (Settings, Option<String>) {
    read(file, true)
}

fn save(file: &Path, s: &Settings) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        make_dir(dir)?;
    }
    let text = serde_json::to_string_pretty(s).map_err(std::io::Error::other)?;
    super::store::write_atomic(file, text.as_bytes())
}

/// Create `dir` and the folders above it that are missing, owner-only: it holds secrets.
fn make_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// The webhook port for `port` when none is chosen.
fn webhook_after(port: u16) -> u16 {
    port.checked_add(1).unwrap_or(port - 1)
}

/// Whether `a` and `b` name the same folder, however written (`..`, a link, letter case on a
/// disk that ignores it).
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Read the settings in `file`, move the data folder when a change asked for it, and fix what
/// this process runs with. Call once, before the server starts.
pub fn start(file: PathBuf, default_data_dir: PathBuf, over: Overrides) -> Running {
    let r = resolve(file, default_data_dir, over);
    *RUNNING.write().unwrap_or_else(|e| e.into_inner()) = Some(r.clone());
    r
}

/// What [`start`] fixes, without recording it.
fn resolve(file: PathBuf, default_data_dir: PathBuf, over: Overrides) -> Running {
    let (mut s, mut notice) = load(&file);
    // A folder given on the command line is used as it is: moving the saved one's files away
    // from it would leave this run with none. The move waits for a run without one.
    if over.data_dir.is_none() {
        if let Some(from) = s.moving_from.take() {
            let to = s
                .data_dir
                .clone()
                .unwrap_or_else(|| default_data_dir.clone());
            if !same_dir(&from, &to) {
                if let Err(why) = move_data(&from, &to) {
                    eprintln!("settings: data not moved to {} ({why})", to.display());
                    notice = Some(format!(
                        "Your data could not be moved to {} ({why}), so Conduit still uses {}.",
                        to.display(),
                        from.display()
                    ));
                    s.data_dir = (!same_dir(&from, &default_data_dir)).then_some(from);
                }
            }
            if let Err(e) = save(&file, &s) {
                eprintln!("settings: could not save {} ({e})", file.display());
            }
        }
    }
    let port = over.port.or(s.port).unwrap_or(DEFAULT_PORT);
    let mut data_dir = over
        .data_dir
        .clone()
        .or(s.data_dir)
        .unwrap_or_else(|| default_data_dir.clone());
    // A chosen folder that is gone (deleted, on a disk that is not attached) is made again. One
    // that cannot be, or that another account owns or can write in (a hand-edited settings file,
    // `--data`), is not used: the default one is, for this run, and the user is told. The default
    // one is used whatever it is, with a warning, since there is nowhere else.
    if let Some(why) = unusable(&data_dir) {
        eprintln!(
            "settings: data folder {} unusable ({why})",
            data_dir.display()
        );
        if same_dir(&data_dir, &default_data_dir) {
            notice = Some(format!("Conduit's data folder is not safe: {why}."));
        } else {
            notice = Some(format!(
                "The data folder cannot be used ({why}), so this run keeps its data in {}.",
                default_data_dir.display()
            ));
            data_dir = default_data_dir.clone();
            if let Err(e) = make_dir(&data_dir) {
                eprintln!(
                    "settings: default data folder {} unusable ({e})",
                    data_dir.display()
                );
            }
        }
    }
    Running {
        port,
        webhook_port: s
            .webhook_port
            .filter(|&w| w != port)
            .unwrap_or_else(|| webhook_after(port)),
        data_dir,
        file,
        default_data_dir,
        notice,
        over,
    }
}

/// Which of Conduit's files are in `dir`. A link counts even when it points nowhere: writing
/// through it would put the file where the link points.
fn files_in(dir: &Path) -> Vec<&'static str> {
    DATA_FILES
        .into_iter()
        .filter(|f| std::fs::symlink_metadata(dir.join(f)).is_ok())
        .collect()
}

/// Move Conduit's files from `from` to `to`. A file both folders have is never overwritten:
/// nothing moves. Files only `to` has are left there, so a move cut short (a crash, a power
/// cut) finishes on the next start. A failure part way moves back the ones already moved.
fn move_data(from: &Path, to: &Path) -> Result<(), String> {
    let (here, there) = (files_in(from), files_in(to));
    let both: Vec<_> = here.iter().filter(|f| there.contains(f)).copied().collect();
    if !both.is_empty() {
        return Err(format!("both folders have {}", both.join(", ")));
    }
    make_dir(to).map_err(|e| e.to_string())?;
    let mut moved = Vec::new();
    for f in here {
        if let Err(e) = move_file(&from.join(f), &to.join(f)) {
            let mut why = format!("{f}: {e}");
            for m in moved {
                if let Err(e) = move_file(&to.join(m), &from.join(m)) {
                    why.push_str(&format!(
                        "; {m} could not be moved back ({e}) and is in the new folder"
                    ));
                }
            }
            return Err(why);
        }
        moved.push(f);
    }
    Ok(())
}

/// Rename, or copy and delete when the two are on different disks. The copy keeps the file's
/// permissions (it holds passwords); a copy that fails part way is removed, never left behind.
fn move_file(a: &Path, b: &Path) -> std::io::Result<()> {
    if std::fs::rename(a, b).is_ok() {
        return Ok(());
    }
    copy_over(a, b)
}

/// To another disk: copied, then the old one deleted.
fn copy_over(a: &Path, b: &Path) -> std::io::Result<()> {
    if a.is_dir() {
        if let Err(e) = copy_folder(a, b) {
            let _ = std::fs::remove_dir_all(b);
            return Err(e);
        }
        // the copy is whole: it is the one used from here on, whatever is left of the old one
        if let Err(e) = std::fs::remove_dir_all(a) {
            eprintln!("settings: {} was copied to its new place, but the old one could not be deleted whole ({e})", a.display());
        }
        return Ok(());
    }
    let copied = std::fs::copy(a, b)
        .and_then(|_| std::fs::File::open(b)?.sync_all())
        .and_then(|_| std::fs::remove_file(a));
    if copied.is_err() && a.exists() {
        let _ = std::fs::remove_file(b);
    }
    copied
}

/// A folder with all that is in it, each file and folder with its permissions.
fn copy_folder(a: &Path, b: &Path) -> std::io::Result<()> {
    std::fs::create_dir(b)?;
    for e in std::fs::read_dir(a)? {
        let e = e?;
        let to = b.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_folder(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
            std::fs::File::open(&to)?.sync_all()?;
        }
    }
    std::fs::set_permissions(b, std::fs::metadata(a)?.permissions())
}

/// Whether `port` can be bound on loopback, both stacks, as the server binds it.
fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
        && std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, port)).is_ok()
}

/// A port after `taken` that is free together with the one after it (the webhook receiver's).
pub fn free_port_after(taken: u16) -> Option<u16> {
    (taken.saturating_add(2)..=taken.saturating_add(200))
        .step_by(2)
        .find(|&p| p < u16::MAX && port_free(p) && port_free(p + 1))
}

/// Save `port` as the one to use from the next start, keeping the other settings. A chosen
/// webhook port equal to it is dropped, so the receiver takes the next one.
pub fn save_port(port: u16) -> std::io::Result<()> {
    save_port_in(&running().file, port)
}

fn save_port_in(file: &Path, port: u16) -> std::io::Result<()> {
    let (mut s, _) = read(file, false);
    s.port = Some(port);
    if s.webhook_port == Some(port) {
        s.webhook_port = None;
    }
    save(file, &s)
}

pub fn routes() -> Router {
    Router::new()
        .route("/", get(get_view).put(write))
        .route("/restart", post(restart))
        .route("/login", get(login_view).put(set_login))
}

// ---------- open at login ----------

/// The app this runs as (`…/conduit.app`), when it runs as one: only an app can be opened at
/// login (the development server cannot).
fn running_app() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .map(|p| p.to_path_buf())
}

/// The launch agent that opens the app at login: one per app (a test build has its own).
fn login_agent(app: &std::path::Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let name = app
        .file_stem()?
        .to_string_lossy()
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    Some(
        PathBuf::from(home)
            .join("Library/LaunchAgents")
            .join(format!("app.conduit.open-at-login.{name}.plist")),
    )
}

fn login_plist(label: &str, app: &std::path::Path) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{}</string>\n  <key>ProgramArguments</key><array><string>/usr/bin/open</string><string>-a</string><string>{}</string></array>\n  <key>RunAtLoad</key><true/>\n  <key>LimitLoadToSessionType</key><string>Aqua</string>\n</dict>\n</plist>\n",
        esc(label),
        esc(&app.to_string_lossy())
    )
}

async fn login_view() -> Json<Value> {
    let Some(app) = running_app() else {
        return Json(json!({ "available": false }));
    };
    let on = login_agent(&app).is_some_and(|p| p.exists());
    Json(json!({ "available": true, "on": on, "app": app }))
}

async fn set_login(Json(want): Json<Value>) -> Json<Value> {
    let on = want["on"] == true;
    let Some(app) = running_app() else {
        return Json(json!({ "ok": false, "error": "only the installed app opens at login" }));
    };
    let Some(file) = login_agent(&app) else {
        return Json(json!({ "ok": false, "error": "the home folder is unknown" }));
    };
    let done = if on {
        let label = file
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        file.parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::write(&file, login_plist(&label, &app)))
    } else {
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    };
    match done {
        Ok(()) => Json(json!({ "ok": true, "on": on })),
        Err(e) => Json(
            json!({ "ok": false, "error": format!("{} could not be {} ({e})", file.display(), if on { "written" } else { "removed" }) }),
        ),
    }
}

/// The page's view: what is saved, what runs, and whether a restart is needed to apply it.
/// Reading changes nothing on disk.
fn view() -> Value {
    let r = running();
    let (s, unreadable) = read(&r.file, false);
    // what the next start would run with, the command line's values included
    let port = r.over.port.or(s.port).unwrap_or(DEFAULT_PORT);
    let webhook = s
        .webhook_port
        .filter(|&w| w != port)
        .unwrap_or_else(|| webhook_after(port));
    let dir = r
        .over
        .data_dir
        .clone()
        .or(s.data_dir.clone())
        .unwrap_or_else(|| r.default_data_dir.clone());
    json!({
        "ok": true,
        "saved": {
            "port": s.port,
            "webhookPort": s.webhook_port,
            "dataDir": s.data_dir,
        },
        "running": {
            "port": r.port,
            "webhookPort": r.webhook_port,
            "dataDir": r.data_dir,
        },
        "defaults": { "port": DEFAULT_PORT, "dataDir": r.default_data_dir },
        "file": r.file,
        "restartNeeded": port != r.port || webhook != r.webhook_port || !same_dir(&dir, &r.data_dir),
        "canRestart": RESTART.get().is_some(),
        // values this run was given on its command line, which win over the saved ones
        "overridden": { "port": r.over.port.is_some(), "dataDir": r.over.data_dir.is_some() },
        "notice": r.notice.or(unreadable),
    })
}

async fn get_view() -> Json<Value> {
    Json(view())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Put {
    port: Option<Value>,
    webhook_port: Option<Value>,
    data_dir: Option<String>,
    /// Use the Conduit files already in the chosen folder instead of moving the current ones.
    #[serde(default)]
    use_existing: bool,
}

fn bad(why: impl Into<String>) -> Json<Value> {
    Json(json!({ "ok": false, "error": why.into() }))
}

/// A port from the page: empty for the default, else a whole number from 1024 to 65535 (the
/// ones below need administrator rights).
fn port_field(v: Option<&Value>, what: &str) -> Result<Option<u16>, String> {
    let n = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        Some(v) => v.as_i64(),
    };
    match n {
        Some(n) if (i64::from(MIN_PORT)..=65535).contains(&n) => Ok(Some(n as u16)),
        _ => Err(format!(
            "{what} must be a whole number from {MIN_PORT} to 65535"
        )),
    }
}

/// The home folder, for a path that starts with `~`.
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// A folder from the page: empty for the default; `~` or `~/…` is the home folder; it must be
/// a full path.
fn dir_field(v: Option<&str>) -> Result<Option<PathBuf>, String> {
    let v = v.map(str::trim).unwrap_or_default();
    if v.is_empty() {
        return Ok(None);
    }
    let p = if v == "~" || v.starts_with("~/") {
        home()
            .ok_or("the home folder is not known")?
            .join(v[1..].trim_start_matches('/'))
    } else {
        PathBuf::from(v)
    };
    if !p.is_absolute() {
        return Err("the data folder must be a full path, such as /Users/me/conduit".into());
    }
    Ok(Some(p))
}

/// Why `dir` cannot hold Conduit's files, if it cannot: not a folder, one other accounts can
/// write in (they could swap a file for a link), or one Conduit cannot write in. A missing
/// folder is created, owner-only.
fn unusable(dir: &Path) -> Option<String> {
    if dir.exists() && !dir.is_dir() {
        return Some(format!("{} is a file, not a folder", dir.display()));
    }
    if let Err(e) = make_dir(dir) {
        return Some(format!("{} cannot be created ({e})", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return Some(format!("{} cannot be read", dir.display()));
        };
        // a group can hold other accounts (on macOS every user is in `staff`)
        if meta.mode() & 0o022 != 0 {
            return Some(format!(
                "other accounts on this machine can write in {}; choose a folder of your own",
                dir.display()
            ));
        }
        // SAFETY: getuid cannot fail and touches no memory.
        if meta.uid() != unsafe { libc::getuid() } {
            return Some(format!(
                "{} belongs to another account; choose a folder of your own",
                dir.display()
            ));
        }
    }
    let probe = dir.join(format!(".conduit-write-check-{}", uuid::Uuid::new_v4()));
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe);
    match made {
        Ok(_) => {
            let _ = std::fs::remove_file(probe);
            None
        }
        Err(e) => Some(format!("Conduit cannot write in {} ({e})", dir.display())),
    }
}

async fn write(Json(b): Json<Put>) -> Json<Value> {
    let port = match port_field(b.port.as_ref(), "The port") {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let webhook = match port_field(b.webhook_port.as_ref(), "The webhook port") {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let main = port.unwrap_or(DEFAULT_PORT);
    if webhook.unwrap_or_else(|| webhook_after(main)) == main {
        return bad("The webhook port must differ from the port");
    }
    let data_dir = match dir_field(b.data_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => return bad(e),
    };
    let r = running();
    let target = data_dir
        .clone()
        .unwrap_or_else(|| r.default_data_dir.clone());
    let moving_from = if same_dir(&target, &r.data_dir) {
        None
    } else {
        let there = files_in(&target);
        if !there.is_empty() && !b.use_existing {
            return Json(json!({
                "ok": false,
                "hasFiles": true,
                "error": format!(
                    "{} already has Conduit's files ({}). Conduit does not overwrite them: use the files there instead, or choose another folder.",
                    target.display(),
                    there.join(", ")
                ),
            }));
        }
        if let Some(why) = unusable(&target) {
            return bad(why);
        }
        // with the files already there, Conduit switches to them and leaves the current ones
        there.is_empty().then(|| r.data_dir.clone())
    };
    let s = Settings {
        port,
        webhook_port: webhook,
        data_dir,
        moving_from,
    };
    if let Err(e) = save(&r.file, &s) {
        return bad(format!(
            "the settings could not be saved to {} ({e})",
            r.file.display()
        ));
    }
    Json(view())
}

async fn restart() -> Json<Value> {
    if RESTART.get().is_none() {
        return bad("This is a development run: stop it and start it again to apply the settings.");
    }
    // answer first, so the page hears back before the process goes
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        if let Some(f) = RESTART.get() {
            f();
        }
    });
    Json(json!({ "ok": true }))
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(unix)]
    #[test]
    fn a_folder_copied_whole_stays_in_its_new_place_when_the_old_one_cannot_be_deleted() {
        use std::os::unix::fs::PermissionsExt;
        // Arrange: a folder that can be read, though nothing in it deleted
        let dir = crate::server::scratch::Scratch::new("move", "");
        let (a, b) = (dir.join("old"), dir.join("new"));
        std::fs::create_dir_all(a.join("in")).unwrap();
        std::fs::write(a.join("in/kept.txt"), "everything").unwrap();
        std::fs::write(a.join("loose.txt"), "this too").unwrap();
        let lock = |p: &std::path::Path, mode| std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        lock(&a.join("in"), 0o500);
        // Act
        let moved = super::copy_over(&a, &b);
        // Assert
        assert!(moved.is_ok(), "{moved:?}");
        assert!(a.join("in/kept.txt").exists(), "the old one was to be impossible to delete");
        assert_eq!(std::fs::read_to_string(b.join("in/kept.txt")).unwrap(), "everything");
        assert_eq!(std::fs::read_to_string(b.join("loose.txt")).unwrap(), "this too");
        lock(&a.join("in"), 0o700);
        lock(&b.join("in"), 0o700);
    }

    #[test]
    fn the_login_agent_opens_the_app_it_belongs_to() {
        let app = super::PathBuf::from("/Applications/conduit.app");
        let file = super::login_agent(&app).unwrap();
        assert!(
            file.ends_with("Library/LaunchAgents/app.conduit.open-at-login.conduit.plist"),
            "{}",
            file.display()
        );
        let plist = super::login_plist("app.conduit.open-at-login.conduit", &app);
        assert!(plist.contains("<string>/usr/bin/open</string><string>-a</string><string>/Applications/conduit.app</string>"));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        // a path that reads as markup stays a path
        assert!(
            super::login_plist("x", &super::PathBuf::from("/A&B/<c>.app"))
                .contains("/A&amp;B/&lt;c&gt;.app")
        );
    }

    use super::*;

    fn temp() -> PathBuf {
        let dir = crate::server::scratch::path("conduit-settings", "");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The data folder every test in this process shares.
    pub(crate) fn shared_dir() -> PathBuf {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(temp).clone()
    }

    #[test]
    fn a_move_never_overwrites_and_finishes_one_cut_short() {
        let (from, to) = (temp(), temp().join("new"));
        std::fs::write(from.join("conduit-data.json"), "{}").unwrap();
        std::fs::write(from.join("conduit-todo.json"), "[]").unwrap();
        move_data(&from, &to).unwrap();
        assert_eq!(
            files_in(&to),
            vec!["conduit-data.json", "conduit-todo.json"]
        );
        assert!(files_in(&from).is_empty());

        // both have the same file: nothing moves
        std::fs::write(from.join("conduit-data.json"), "{\"other\":1}").unwrap();
        // the AI panel's store moves with its write-ahead log
        for f in [
            "conduit-ai.db",
            "conduit-ai.db-wal",
            "conduit-ai.db-shm",
            "conduit-todo.json.imported",
        ] {
            std::fs::write(from.join(f), "x").unwrap();
        }
        std::fs::write(from.join("conduit-mcp-token"), "t").unwrap();
        std::fs::write(from.join("conduit-keychain-dev.json"), "{}").unwrap();
        std::fs::create_dir_all(from.join("conduit-media")).unwrap();
        std::fs::write(from.join("conduit-load.json"), "{}").unwrap();
        std::fs::write(from.join("conduit-safety.json"), "{}").unwrap();
        std::fs::create_dir_all(from.join("conduit-files/ab")).unwrap();
        std::fs::write(from.join("conduit-files/ab/a.txt"), "a").unwrap();
        let err = move_data(&from, &to).unwrap_err();
        assert!(err.contains("both folders have conduit-data.json"), "{err}");
        assert_eq!(
            files_in(&from),
            vec![
                "conduit-data.json",
                "conduit-ai.db",
                "conduit-ai.db-wal",
                "conduit-ai.db-shm",
                "conduit-files",
                "conduit-media",
                "conduit-load.json",
                "conduit-safety.json",
                "conduit-todo.json.imported",
                "conduit-mcp-token",
                "conduit-keychain-dev.json"
            ]
        );
        assert_eq!(
            std::fs::read_to_string(to.join("conduit-data.json")).unwrap(),
            "{}"
        );

        // a move cut short: the rest follows
        std::fs::remove_file(from.join("conduit-data.json")).unwrap();
        move_data(&from, &to).unwrap();
        assert_eq!(files_in(&to), DATA_FILES.to_vec());
        assert!(files_in(&from).is_empty());

        // to another disk a folder is copied whole
        copy_folder(&to.join("conduit-files"), &to.join("copy")).unwrap();
        assert_eq!(std::fs::read(to.join("copy/ab/a.txt")).unwrap(), b"a");
    }

    #[test]
    fn a_failed_move_at_start_keeps_the_old_folder_and_says_why() {
        let (file_dir, from, to) = (temp(), temp(), temp());
        std::fs::write(from.join("conduit-data.json"), "{\"a\":1}").unwrap();
        std::fs::write(to.join("conduit-data.json"), "{\"b\":2}").unwrap();
        let file = file_dir.join("conduit-settings.json");
        let s = Settings {
            data_dir: Some(to.clone()),
            moving_from: Some(from.clone()),
            ..Settings::default()
        };
        save(&file, &s).unwrap();
        let r = resolve(file.clone(), file_dir.clone(), Overrides::default());
        let saved = load(&file).0;
        assert_eq!(r.data_dir, from);
        assert!(r.notice.unwrap().contains("could not be moved"));
        assert_eq!(saved.data_dir, Some(from.clone()));
        assert_eq!(saved.moving_from, None);
        assert_eq!(
            std::fs::read_to_string(to.join("conduit-data.json")).unwrap(),
            "{\"b\":2}"
        );
    }

    #[test]
    fn a_folder_given_on_the_command_line_keeps_its_files_and_the_move_waits() {
        let (file_dir, given, to) = (temp(), temp(), temp());
        std::fs::write(given.join("conduit-data.json"), "{}").unwrap();
        let file = file_dir.join("conduit-settings.json");
        let pending = Settings {
            data_dir: Some(to.clone()),
            moving_from: Some(given.clone()),
            ..Settings::default()
        };
        save(&file, &pending).unwrap();
        let over = Overrides {
            port: Some(5000),
            data_dir: Some(given.clone()),
        };
        let r = resolve(file.clone(), file_dir.clone(), over);
        assert_eq!(r.data_dir, given);
        assert_eq!(files_in(&given), vec!["conduit-data.json"]);
        assert_eq!(load(&file).0, pending, "the move is still pending");
    }

    #[cfg(unix)]
    #[test]
    fn a_data_folder_others_can_write_in_is_not_used_at_start() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp();
        let file = dir.join("conduit-settings.json");
        let shared = dir.join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o770)).unwrap();
        let own = dir.join("own");
        let over = Overrides {
            port: None,
            data_dir: Some(shared.clone()),
        };
        let r = resolve(file.clone(), own.clone(), over);
        assert_eq!(r.data_dir, own, "the shared folder was used");
        assert!(r.notice.unwrap().contains("other accounts"));
    }

    #[test]
    fn a_settings_file_with_one_bad_value_keeps_the_rest() {
        let dir = temp();
        let file = dir.join("conduit-settings.json");
        std::fs::write(
            &file,
            r#"{"port":70000,"webhookPort":9001,"dataDir":"rel/dir"}"#,
        )
        .unwrap();
        let (s, note) = load(&file);
        assert_eq!(s.port, None);
        assert_eq!(s.webhook_port, Some(9001));
        assert_eq!(s.data_dir, None);
        let note = note.unwrap();
        assert!(note.contains("70000") && note.contains("rel/dir"), "{note}");
        assert!(
            file.exists(),
            "a file that is settings is never moved aside"
        );

        std::fs::write(&file, "not json").unwrap();
        let (s, note) = read(&file, false);
        assert_eq!(s, Settings::default());
        assert!(file.exists(), "reading for the page moves nothing");
        assert!(note.is_some());
        let (_, note) = load(&file);
        assert!(note.unwrap().contains("moved to"));
        assert!(!file.exists());
    }

    #[test]
    fn a_data_folder_that_is_gone_is_made_again_or_the_default_is_used() {
        let (file_dir, gone) = (temp(), temp().join("gone"));
        let file = file_dir.join("conduit-settings.json");
        let s = Settings {
            data_dir: Some(gone.clone()),
            ..Settings::default()
        };
        save(&file, &s).unwrap();
        let r = resolve(file.clone(), file_dir.clone(), Overrides::default());
        assert_eq!(r.data_dir, gone);
        assert!(gone.is_dir());

        // a folder that cannot be made: under a file
        let blocked = file.join("sub");
        let s = Settings {
            data_dir: Some(blocked),
            ..Settings::default()
        };
        save(&file, &s).unwrap();
        let r = resolve(file.clone(), file_dir.clone(), Overrides::default());
        assert_eq!(r.data_dir, file_dir);
        assert!(r.notice.unwrap().contains("cannot be used"));
    }

    #[test]
    fn saving_a_port_keeps_the_other_settings() {
        let dir = temp();
        let file = dir.join("conduit-settings.json");
        let s = Settings {
            port: Some(7788),
            webhook_port: Some(7790),
            data_dir: Some(dir.clone()),
            moving_from: Some(temp()),
        };
        save(&file, &s).unwrap();
        save_port_in(&file, 7790).unwrap();
        let after = load(&file).0;
        assert_eq!(after.port, Some(7790));
        assert_eq!(
            after.webhook_port, None,
            "the webhook port it collided with is dropped"
        );
        assert_eq!(after.data_dir, s.data_dir);
        assert_eq!(after.moving_from, s.moving_from);
    }

    #[test]
    fn the_same_folder_written_another_way_is_the_same_folder() {
        let dir = temp();
        std::fs::create_dir(dir.join("x")).unwrap();
        assert!(same_dir(&dir, &dir.join("x").join("..")));
        assert!(!same_dir(&dir, &temp()));
    }

    #[test]
    fn fields_from_the_page_are_checked() {
        assert_eq!(port_field(Some(&json!("")), "p"), Ok(None));
        assert_eq!(port_field(Some(&json!(8080)), "p"), Ok(Some(8080)));
        assert_eq!(port_field(Some(&json!("9000")), "p"), Ok(Some(9000)));
        assert!(port_field(Some(&json!(80)), "p").is_err());
        assert!(port_field(Some(&json!(70000)), "p").is_err());
        assert!(port_field(Some(&json!("x")), "p").is_err());
        assert!(dir_field(Some("relative/dir")).is_err());
        assert!(dir_field(Some("~other/dir")).is_err());
        assert_eq!(dir_field(Some("  ")), Ok(None));
        #[cfg(unix)]
        assert!(unusable(Path::new("/tmp"))
            .unwrap()
            .contains("other accounts"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let shared = crate::server::scratch::path("conduit-group", "");
            std::fs::create_dir(&shared).unwrap();
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o770)).unwrap();
            let why = unusable(&shared);
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                why.unwrap().contains("other accounts"),
                "a group-writable folder"
            );
            assert_eq!(unusable(&shared), None);
            std::fs::remove_dir(&shared).unwrap();
            // root's own folder
            assert!(unusable(Path::new("/var/root")).is_some());
        }
    }
}
