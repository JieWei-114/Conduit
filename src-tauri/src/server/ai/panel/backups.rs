//! The copies of the AI panel's store (made in `db`: one a day, one before each upgrade, one before
//! each restore), and putting one back. Only Conduit's own window reaches these routes; the
//! assistant has no tool for them.
//!
//! A restore works on a copy of the backup until the last step: checked, brought up to this
//! version, given what stays as it is now ([`carry_over`]). Then what is there now is copied, and
//! only then is the store replaced, page by page inside one SQLite transaction, through the
//! connection that has it open. So a crash leaves the old store or the new one, never a mix, and
//! nothing has to be closed or restarted (another Conduit on the same folder included).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{routing, Json, Router};
use rusqlite::{backup, params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::db::{self, now, MIGRATIONS};
use super::{changed, media, sessions};
use crate::server::answer;

/// A copy as the window lists it.
#[derive(Debug, Serialize)]
pub struct Backup {
    name: String,
    /// `daily`, `upgrade` or `restore`: what it was made for
    why: &'static str,
    /// the day in its name, and the moment it was written (none when the file was touched since)
    day: String,
    at: Option<String>,
    size: u64,
    tasks: Option<i64>,
    notes: Option<i64>,
    /// why it cannot be put back, when it cannot
    #[serde(skip_serializing_if = "Option::is_none")]
    unusable: Option<String>,
}

fn dir() -> PathBuf {
    db::store_path().with_file_name("backups")
}

/// What the copy called `name` was made for, and its day; none for a file Conduit did not make.
fn made_for(name: &str) -> Option<(&'static str, String)> {
    let stem = name.strip_suffix(".db")?;
    let (why, rest) = if let Some(r) = stem.strip_prefix("conduit-ai-") {
        ("daily", r)
    } else if let Some(r) = stem.strip_prefix("before-restore-") {
        ("restore", r)
    } else {
        // before-<version>-<day>
        let (version, day) = stem.strip_prefix("before-")?.split_once('-')?;
        version.parse::<u32>().ok()?;
        ("upgrade", day)
    };
    let day = rest.get(..10)?;
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let whole = match why {
        "restore" => rest[10..].chars().all(|c| c == '-' || c.is_ascii_digit()),
        _ => rest.len() == 10,
    };
    whole.then(|| (why, day.to_string()))
}

fn version(c: &Connection) -> rusqlite::Result<usize> {
    c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map(|v| v.max(0) as usize)
}

/// Whether this Conduit can put back a store of version `v`.
fn known(v: usize) -> Result<(), String> {
    match v {
        0 => Err("it is not a copy of the AI panel's data".into()),
        v if v > MIGRATIONS.len() => Err("it was made by a newer Conduit: update Conduit to restore it".into()),
        _ => Ok(()),
    }
}

/// The copies there are, the newest first. A link, a folder, or a file with another name is not one.
fn list() -> Result<Vec<Backup>, String> {
    let entries = match std::fs::read_dir(dir()) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("{} could not be read ({e})", dir().display())),
    };
    let mut all = vec![];
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let (Some((why, day)), Ok(meta)) = (made_for(&name), std::fs::symlink_metadata(e.path())) else { continue };
        if !meta.is_file() {
            continue;
        }
        let written = meta.modified().ok().map(chrono::DateTime::<chrono::Local>::from);
        let at = written.filter(|t| t.format("%Y-%m-%d").to_string() == day).map(|t| t.to_rfc3339());
        let (mut tasks, mut notes) = (None, None);
        let looked = Connection::open_with_flags(e.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|c| {
                let count = |table: &str| c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0)).ok();
                (tasks, notes) = (count("tasks"), count("notes"));
                version(&c)
            })
            .map_err(|_| "it could not be read: the file is damaged".to_string());
        let unusable = looked.and_then(known).err();
        all.push(Backup { name, why, day, at, size: meta.len(), tasks, notes, unusable });
    }
    all.sort_by(|a, b| (&b.day, &b.at, &b.name).cmp(&(&a.day, &a.at, &a.name)));
    Ok(all)
}

/// The copy of a backup a restore works on, beside the store; gone when the restore ends.
struct Staged {
    conn: Option<Connection>,
    path: PathBuf,
}

const STAGED: &str = "conduit-ai-restoring-";

impl Drop for Staged {
    fn drop(&mut self) {
        drop(self.conn.take());
        remove_staged(&self.path);
    }
}

fn remove_staged(path: &Path) {
    for s in ["", "-journal", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{s}", path.display()));
    }
}

/// What a restore cut short (Conduit was killed) left beside the store: a whole copy of the
/// user's data, so it does not stay.
pub fn clear_cut_short() {
    let Some(entries) = db::store_path().parent().and_then(|d| std::fs::read_dir(d).ok()) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.split(STAGED).nth(1).and_then(|r| r.split('.').next()).and_then(|p| p.parse().ok()) else { continue };
        if !sessions::running(pid) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

impl Staged {
    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("open until dropped")
    }

    /// `backup` copied, found whole and one of ours, and brought up to this version.
    fn of(backup: &Path) -> Result<Self, String> {
        let path = db::beside(&format!("{STAGED}{}.db", std::process::id()));
        remove_staged(&path);
        let mut staged = Staged { conn: None, path };
        copy_file(backup, &staged.path).map_err(|e| format!("it could not be copied ({e})"))?;
        let c = Connection::open(&staged.path).map_err(|e| e.to_string())?;
        known(version(&c).map_err(|_| "it is damaged".to_string())?)?;
        whole(&c).map_err(|e| format!("it is damaged ({e})"))?;
        db::migrate(&c).map_err(|e| format!("it could not be brought up to this version ({e})"))?;
        ours(&c)?;
        staged.conn = Some(c);
        Ok(staged)
    }
}

/// Copied through the file itself, never a link put in its place since it was listed.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let (mut read, mut write) = (std::fs::OpenOptions::new(), std::fs::OpenOptions::new());
    read.read(true);
    write.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        read.custom_flags(libc::O_NOFOLLOW);
        write.mode(0o600);
    }
    let mut from = read.open(from)?;
    if !from.metadata()?.is_file() {
        return Err(std::io::Error::other("it is not a file"));
    }
    std::io::copy(&mut from, &mut write.open(to)?).map(|_| ())
}

/// SQLite's own check of the whole file. The search indexes are built again first: a copy an older
/// Conduit made may hold them out of step with its rows, which is no damage.
fn whole(c: &Connection) -> Result<(), String> {
    let check = || -> rusqlite::Result<String> {
        c.execute_batch("PRAGMA journal_mode = DELETE;")?;
        let indexes: Vec<String> = c
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND sql LIKE 'CREATE VIRTUAL TABLE%fts5%'")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for t in indexes {
            let t = t.replace('"', "\"\"");
            c.execute(&format!("INSERT INTO \"{t}\"(\"{t}\") VALUES ('rebuild')"), [])?;
        }
        c.query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
    };
    match check() {
        Ok(s) if s == "ok" => Ok(()),
        Ok(s) => Err(s),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether `c`, at this version, has every table the AI panel's store has.
fn ours(c: &Connection) -> Result<(), String> {
    let tables = |c: &Connection| -> rusqlite::Result<std::collections::HashSet<String>> {
        c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?.query_map([], |r| r.get(0))?.collect()
    };
    let new = Connection::open_in_memory().map_err(|e| e.to_string())?;
    db::migrate(&new)?;
    let (want, have) = (tables(&new).map_err(|e| e.to_string())?, tables(c).map_err(|e| e.to_string())?);
    match want.is_subset(&have) {
        true => Ok(()),
        false => Err("it is not a copy of the AI panel's data".into()),
    }
}

/// What a restore leaves as it is now, written into the copy (`staged`) from the store at `live`:
/// - tokens: one revoked or replaced since the backup must not work again;
/// - the assistants connected now, whose sessions would otherwise vanish under them;
/// - a pause and the tools switched off, so no restore gives the assistant back what was taken;
/// - pictures and videos, whose files a backup does not hold, and what they cost this month;
/// - the numbers given out (T12, N3), so none is given twice.
fn carry_over(staged: &Connection, live: &Path) -> Result<(), String> {
    let work = || -> rusqlite::Result<()> {
        // rows are replaced by hand here: with foreign keys on, replacing a session deletes its calls
        staged.execute_batch("PRAGMA foreign_keys = OFF;")?;
        staged.execute("ATTACH ?1 AS now", [live.to_string_lossy()])?;
        let tx = db::begin(staged)?;
        tx.execute_batch(
            "INSERT OR IGNORE INTO main.refs SELECT * FROM now.refs;
             UPDATE main.refs SET next = max(next, coalesce((SELECT n.next FROM now.refs n WHERE n.kind = refs.kind), 0));

             INSERT OR REPLACE INTO main.tokens SELECT * FROM now.tokens;

             INSERT OR REPLACE INTO main.sessions SELECT * FROM now.sessions
                 WHERE ended_at IS NULL OR id IN (SELECT id FROM main.sessions WHERE ended_at IS NULL);
             UPDATE main.sessions SET ended_at = coalesce(last_at, started_at), ended_why = 'left_open'
                 WHERE ended_at IS NULL AND id NOT IN (SELECT id FROM now.sessions WHERE ended_at IS NULL);
             UPDATE main.sessions SET task_id = NULL WHERE task_id NOT IN (SELECT id FROM main.tasks);
             UPDATE main.sessions SET marked_call = min(marked_call, coalesce((SELECT max(id) FROM main.calls), 0));
             DELETE FROM main.mcp_sessions;
             INSERT INTO main.mcp_sessions SELECT * FROM now.mcp_sessions
                 WHERE session_id IS NULL OR session_id IN (SELECT id FROM main.sessions);
             INSERT OR REPLACE INTO main.conversations SELECT * FROM now.conversations;
             UPDATE main.conversations SET session_id = NULL WHERE session_id NOT IN (SELECT id FROM main.sessions);
             INSERT OR REPLACE INTO main.prepared SELECT * FROM now.prepared;

             DELETE FROM main.media_spent;
             INSERT INTO main.media_spent SELECT * FROM now.media_spent;",
        )?;
        // as deleting an agent does: without its agent a token would be one for every tool
        tx.execute(
            "UPDATE main.tokens SET revoked_at = coalesce(revoked_at, ?1), agent_id = NULL WHERE agent_id NOT IN (SELECT id FROM main.agents)",
            [now()],
        )?;
        let made: Vec<String> = tx.prepare("SELECT id FROM main.media")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for id in made.iter().filter(|id| !media::folder(id).is_dir()) {
            tx.execute("DELETE FROM main.media WHERE id = ?1", [id])?;
        }
        tx.execute_batch(
            "UPDATE main.media SET state = 'failed', error = 'A backup was restored while it was made. It may have been charged: your account with the maker says.' WHERE state = 'making';
             INSERT OR REPLACE INTO main.media SELECT * FROM now.media;",
        )?;
        keep_switches(&tx)?;
        tx.commit()?;
        staged.execute_batch("DETACH now;")
    };
    work().map_err(|e| format!("what stays as it is could not be kept ({e})"))
}

/// The pause and the switched-off tools: on in either, on after. Search by meaning stays as it
/// is: it is a model on this Mac, which a restore neither downloads nor deletes.
fn keep_switches(c: &Connection) -> rusqlite::Result<()> {
    let read = |from: &str, key: &str| -> rusqlite::Result<Option<Value>> {
        let v: Option<String> = c.query_row(&format!("SELECT value FROM {from}.settings WHERE key = ?1"), [key], |r| r.get(0)).optional()?;
        Ok(v.and_then(|v| serde_json::from_str(&v).ok()))
    };
    let write = |key: &str, v: Value| c.execute("INSERT OR REPLACE INTO main.settings (key, value) VALUES (?1, ?2)", params![key, v.to_string()]);
    if read("now", "paused")? == Some(Value::Bool(true)) {
        write("paused", Value::Bool(true))?;
    }
    let off = |from| Ok::<_, rusqlite::Error>(read(from, "tools.disabled")?.and_then(|v| v.as_array().cloned()).unwrap_or_default());
    let mut tools = off("main")?;
    for t in off("now")? {
        if !tools.contains(&t) {
            tools.push(t);
        }
    }
    write("tools.disabled", Value::Array(tools))?;
    write("notes.meaning", read("now", "notes.meaning")?.unwrap_or(Value::Bool(false)))?;
    Ok(())
}

/// Counts what other connections changed in the store: the same before and after, nobody did.
fn others_wrote(c: &Connection) -> Result<i64, String> {
    c.query_row("PRAGMA data_version", [], |r| r.get(0)).map_err(|e| e.to_string())
}

/// The whole of `from` in place of what `live` holds, as one transaction.
fn overwrite(from: &Connection, live: &mut Connection) -> Result<(), String> {
    // on disk before it is said to be done; the store's everyday writes may wait for the next sync
    live.execute_batch("PRAGMA synchronous = FULL;").map_err(|e| e.to_string())?;
    let until = Instant::now() + Duration::from_secs(5);
    let done = backup::Backup::new(from, live).map_err(|e| e.to_string()).and_then(|b| loop {
        match b.step(-1) {
            Ok(backup::StepResult::Done) => break Ok(()),
            Ok(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            Ok(_) => break Err("another program is writing to it".to_string()),
            Err(e) => break Err(e.to_string()),
        }
    });
    let _ = live.execute_batch("PRAGMA synchronous = NORMAL;");
    if done.is_ok() {
        // the write-ahead log holds the whole store now: emptied, not left to double its size
        let _ = live.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    }
    done
}

/// Put the copy called `name` back. What is there now is copied first: that copy's name.
fn restore(name: &str) -> Result<String, String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.try_lock().map_err(|_| "a backup is being restored already")?;
    // found in the list, never made into a path: `../x`, a link or another file is not there
    let b = list()?.into_iter().find(|b| b.name == name).ok_or("there is no such backup")?;
    let unchanged = |why: String| format!("Nothing was changed: {why}.");
    if let Some(why) = b.unusable {
        return Err(unchanged(format!("this backup cannot be restored, {why}")));
    }
    let staged = Staged::of(&dir().join(&b.name)).map_err(|e| unchanged(format!("this backup cannot be restored, {e}")))?;
    let kept = format!("before-restore-{}.db", chrono::Local::now().format("%Y-%m-%d-%H%M%S-%3f"));
    let copy = dir().join(&kept);
    // the store is held from its copy to its replacement, so nothing written between is lost
    let done = db::with(|live| {
        Ok((|| {
            let seen = others_wrote(live)?;
            db::keep_copy(live, &copy).map_err(|e| format!("what you have now could not be copied first ({e})"))?;
            carry_over(staged.conn(), &db::store_path())?;
            if others_wrote(live)? != seen {
                return Err("another Conduit wrote to it meanwhile; try again".to_string());
            }
            overwrite(staged.conn(), live).map_err(|e| format!("the data could not be replaced ({e})"))
        })())
    })
    .map_err(|e| format!("what you have now could not be read, so it could not be copied first ({e})"))
    .and_then(|r| r);
    if let Err(e) = done {
        let _ = std::fs::remove_file(&copy);
        eprintln!("ai panel: backup {name} was not restored ({e})");
        return Err(unchanged(e));
    }
    eprintln!("ai panel: backup {name} is restored; what was there is in {}", copy.display());
    if let Err(e) = db::trim_copies(&dir(), "before-restore-") {
        eprintln!("ai panel: older copies made before a restore were not trimmed ({e})");
    }
    changed("all");
    super::super::mcp::tools_changed();
    Ok(kept)
}

pub fn routes() -> Router {
    Router::new().route("/", routing::get(list_route)).route("/restore", routing::post(restore_route))
}

/// Off the async workers: a copy reads and writes the whole store.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string()))
}

async fn list_route() -> Json<Value> {
    answer(blocking(list).await)
}

#[derive(Deserialize)]
struct Which {
    name: String,
}
async fn restore_route(Json(w): Json<Which>) -> Json<Value> {
    answer(blocking(move || restore(&w.name)).await)
}

#[cfg(test)]
mod tests {
    use super::super::tasks::{self, tests::fresh};
    use super::*;

    /// A store in a folder of its own, as a data folder has it.
    struct Home(PathBuf);
    impl Home {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!("conduit-restore-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&d).unwrap();
            db::use_at(&d.join("s.db")).unwrap();
            Home(d)
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn task(title: &str) -> String {
        tasks::create(&serde_json::from_value(serde_json::json!({ "title": title })).unwrap(), &super::super::Actor::You).unwrap().short
    }
    fn sql(q: &str) {
        db::with(|c| c.execute_batch(q)).unwrap();
    }
    fn one<T: rusqlite::types::FromSql>(q: &str) -> T {
        db::with(|c| c.query_row(q, [], |r| r.get(0))).unwrap()
    }
    fn titles() -> Vec<String> {
        db::with(|c| c.prepare("SELECT title FROM tasks ORDER BY ref")?.query_map([], |r| r.get(0))?.collect()).unwrap()
    }
    fn backed_up() -> String {
        db::back_up_daily().unwrap().unwrap().file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn a_backup_put_back_replaces_the_data_and_keeps_what_was_there() {
        let _g = fresh();
        let home = Home::new();
        task("kept rollout");
        let name = backed_up();
        task("written since");
        sql("UPDATE tasks SET title = 'changed' WHERE ref = 1");
        let mut told = super::super::changes();
        // Act
        let kept = restore(&name).unwrap();
        // Assert: the backup's data, found by search, through the connection that was open
        assert_eq!(titles(), ["kept rollout"]);
        assert_eq!(one::<i64>("SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'rollout'"), 1);
        assert_eq!(one::<i64>("SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'since'"), 0);
        assert!(std::iter::from_fn(|| told.try_recv().ok()).any(|w| w == "all"), "open pages read again");
        assert_eq!(task("next"), "T3", "T2 was given already");
        #[cfg(unix)]
        for f in [home.0.join("s.db"), dir().join(&kept)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600, "{}", f.display());
        }
        // nothing is left beside the store, and what was there can be put back the same way
        assert!(!std::fs::read_dir(&home.0).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains(STAGED)));
        restore(&kept).unwrap();
        assert_eq!(titles(), ["changed", "written since"]);
    }

    #[test]
    fn a_restore_gives_no_token_or_tool_back_and_cuts_off_no_one_connected() {
        let _g = fresh();
        let _home = Home::new();
        sql("INSERT INTO agents (id, name, created_at, updated_at) VALUES ('a', 'Reviewer', '1', '1');
             INSERT INTO tokens (id, name, agent_id, hash, created_at) VALUES ('revoked', 'x', NULL, 'h1', '1'), ('replaced', 'y', NULL, 'h2', '1');
             INSERT INTO sessions (id, started_at) VALUES ('ended-since', '1'), ('open', '1');
             INSERT INTO calls (session_id, at, tool, ok) VALUES ('open', '1', 'task_list', 1);");
        let name = backed_up();
        sql("UPDATE tokens SET revoked_at = '2' WHERE id = 'revoked';
             UPDATE tokens SET hash = 'h3' WHERE id = 'replaced';
             INSERT INTO agents (id, name, created_at, updated_at) VALUES ('b', 'New', '2', '2');
             INSERT INTO tokens (id, name, agent_id, hash, created_at) VALUES ('of-new-agent', 'z', 'b', 'h4', '2');
             UPDATE sessions SET ended_at = '2', ended_why = 'by_user' WHERE id = 'ended-since';
             INSERT INTO tasks (id, title, status, created_by, created_at, updated_at) VALUES ('t', 'later', 'open', 'you', '2', '2');
             INSERT INTO sessions (id, started_at, task_id) VALUES ('new', '2', 't');
             INSERT INTO mcp_sessions (id, session_id, init, created_at) VALUES ('m', 'new', '{}', '2');
             INSERT INTO media_spent (media_id, month, usd) VALUES ('p', '2026-12', 4.0);
             INSERT INTO settings (key, value) VALUES ('paused', 'true'), ('tools.disabled', '[\"db_read\"]');");
        // Act
        restore(&name).unwrap();
        // Assert
        assert_eq!(one::<i64>("SELECT count(*) FROM tokens WHERE id = 'revoked' AND revoked_at IS NULL"), 0);
        assert_eq!(one::<String>("SELECT hash FROM tokens WHERE id = 'replaced'"), "h3");
        assert_eq!(one::<i64>("SELECT count(*) FROM tokens WHERE id = 'of-new-agent' AND revoked_at IS NULL"), 0, "without its agent it would reach every tool");
        assert_eq!(super::super::rules::value("paused"), Value::Bool(true));
        assert_eq!(super::super::rules::value("tools.disabled"), serde_json::json!(["db_read"]));
        assert!(!sessions::ended("new") && !sessions::ended("open"));
        assert_eq!(sessions::ended_why("ended-since").as_deref(), Some("by_user"));
        assert_eq!(sessions::of_connection("m").as_deref(), Some("new"));
        assert_eq!(one::<i64>("SELECT count(*) FROM calls"), 1, "a session kept keeps its calls");
        assert_eq!(one::<f64>("SELECT sum(usd) FROM media_spent"), 4.0);
        assert_eq!(one::<i64>("SELECT count(*) FROM pragma_foreign_key_check"), 0);
    }

    #[test]
    fn a_backup_from_an_older_conduit_is_brought_up_to_date() {
        let _g = fresh();
        let _home = Home::new();
        // version 10 kept knowledge in another table, which the upgrade turns into notes
        std::fs::create_dir_all(dir()).unwrap();
        let old = Connection::open(dir().join("before-11-2026-11-02.db")).unwrap();
        MIGRATIONS[..10].iter().for_each(|m| old.execute_batch(m).unwrap());
        old.execute_batch(
            "PRAGMA user_version = 10;
             INSERT INTO memories (id, ref, scope, kind, title, created_by, created_at, updated_at) VALUES ('f', 1, 'global', 'fact', 'Prod has 18 shards', 'you', '1', '1');",
        )
        .unwrap();
        drop(old);
        restore("before-11-2026-11-02.db").unwrap();
        assert_eq!(one::<String>("SELECT n.title FROM notes_fts f JOIN notes n ON n.rowid = f.rowid WHERE notes_fts MATCH 'shards'"), "Prod has 18 shards");
        assert_eq!(db::with(|c| version(c)).unwrap(), MIGRATIONS.len());
    }

    #[test]
    fn whatever_is_wrong_nothing_is_touched() {
        let _g = fresh();
        let _home = Home::new();
        task("mine");
        let good = backed_up();
        let bytes = std::fs::read(dir().join(&good)).unwrap();
        let bad = |name: &str, f: &dyn Fn(&Path)| {
            f(&dir().join(name));
            name.to_string()
        };
        let mut cases = vec![
            // newer than this Conduit, which may hold what it does not know how to keep
            bad("before-99-2026-01-01.db", &|p| {
                std::fs::write(p, &bytes).unwrap();
                Connection::open(p).unwrap().pragma_update(None, "user_version", 99).unwrap();
            }),
            // damaged in the middle, though its first page reads well
            bad("conduit-ai-2026-01-02.db", &|p| {
                let mut b = bytes.clone();
                let n = b.len();
                b[8192..n].fill(0xAB);
                std::fs::write(p, b).unwrap();
            }),
            // another program's database, and an empty file, which SQLite opens as a new one
            bad("conduit-ai-2026-01-03.db", &|p| {
                Connection::open(p).unwrap().execute_batch(&format!("CREATE TABLE x (y); PRAGMA user_version = {}", MIGRATIONS.len())).unwrap();
            }),
            bad("conduit-ai-2026-01-04.db", &|p| std::fs::write(p, b"").unwrap()),
            // not in the list: a path, a file of another name
            bad("notes.db", &|p| std::fs::write(p, &bytes).unwrap()),
            format!("../backups/{good}"),
            dir().join(&good).to_string_lossy().into_owned(),
            "../s.db".into(),
            String::new(),
        ];
        #[cfg(unix)]
        cases.push(bad("conduit-ai-2026-01-05.db", &|p| std::os::unix::fs::symlink(dir().join(&good), p).unwrap()));
        let there = || std::fs::read_dir(dir()).unwrap().count();
        let before = there();
        for name in &cases {
            assert!(restore(name).is_err(), "{name:?} was restored");
            assert_eq!(titles(), ["mine"], "{name:?}");
            assert_eq!(there(), before, "{name:?} left a copy behind");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn without_a_copy_of_what_is_there_now_nothing_is_replaced() {
        let _g = fresh();
        let _home = Home::new();
        let good = backed_up();
        task("since");
        // a folder nothing can be added to, whatever its mode
        let lock = |flag: &str| assert!(std::process::Command::new("chflags").arg(flag).arg(dir()).status().unwrap().success());
        lock("uchg");
        let e = restore(&good);
        lock("nouchg");
        assert!(e.as_ref().is_err_and(|e| e.contains("could not be copied first")), "{e:?}");
        assert_eq!(titles(), ["since"]);
    }
}
