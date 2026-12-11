//! The AI panel's store: one SQLite file, `conduit-ai.db`, in the data folder. SQLite rather than
//! a JSON file because the panel's lists grow (history, activity) and are searched (FTS5 over
//! tasks, memory and skills), and because two Conduit processes on one folder (the app and a
//! development server) then share it safely instead of overwriting each other.
//!
//! The schema is versioned with `PRAGMA user_version`: each version's statements run once, in
//! order, inside one transaction, so a database is always at one whole version.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use rusqlite::{Connection, OptionalExtension};

/// Each schema version, in order. A new version is appended; one already shipped never changes.
const MIGRATIONS: &[&str] = &[
    // 1: everything the panel holds
    r#"
    CREATE TABLE topics (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE COLLATE NOCASE,
        created_at  TEXT NOT NULL
    );

    CREATE TABLE tasks (
        id              TEXT PRIMARY KEY,
        title           TEXT NOT NULL,
        details         TEXT NOT NULL DEFAULT '',
        status          TEXT NOT NULL CHECK (status IN ('open','in_progress','blocked','done','wont_do')),
        blocked_reason  TEXT NOT NULL DEFAULT '',
        topic_id        TEXT REFERENCES topics(id) ON DELETE SET NULL,
        priority        INTEGER NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 4),
        due             TEXT,
        resolution      TEXT NOT NULL DEFAULT '',
        resolution_by   TEXT,
        ai_may_edit     INTEGER NOT NULL DEFAULT 1,
        created_by      TEXT NOT NULL,
        created_at      TEXT NOT NULL,
        updated_at      TEXT NOT NULL,
        closed_at       TEXT,
        closed_by       TEXT
    );
    CREATE INDEX tasks_by_status ON tasks(status, priority DESC, due);
    CREATE INDEX tasks_by_topic ON tasks(topic_id);

    CREATE TABLE task_tags (
        task_id  TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        tag      TEXT NOT NULL,
        PRIMARY KEY (task_id, tag)
    );

    CREATE TABLE task_steps (
        id       TEXT PRIMARY KEY,
        task_id  TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        pos      INTEGER NOT NULL,
        text     TEXT NOT NULL,
        done     INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX task_steps_by_task ON task_steps(task_id, pos);

    CREATE TABLE task_links (
        id       TEXT PRIMARY KEY,
        task_id  TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        kind     TEXT NOT NULL,
        ref      TEXT NOT NULL,
        label    TEXT NOT NULL DEFAULT ''
    );
    CREATE INDEX task_links_by_task ON task_links(task_id);

    CREATE TABLE task_history (
        id       INTEGER PRIMARY KEY AUTOINCREMENT,
        task_id  TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        at       TEXT NOT NULL,
        by       TEXT NOT NULL,
        field    TEXT NOT NULL,
        before   TEXT,
        after    TEXT
    );
    CREATE INDEX task_history_by_task ON task_history(task_id, id);

    CREATE VIRTUAL TABLE tasks_fts USING fts5(title, details, resolution, content='tasks', content_rowid='rowid');
    CREATE TRIGGER tasks_ai AFTER INSERT ON tasks BEGIN
        INSERT INTO tasks_fts(rowid, title, details, resolution) VALUES (new.rowid, new.title, new.details, new.resolution);
    END;
    CREATE TRIGGER tasks_ad AFTER DELETE ON tasks BEGIN
        INSERT INTO tasks_fts(tasks_fts, rowid, title, details, resolution) VALUES ('delete', old.rowid, old.title, old.details, old.resolution);
    END;
    CREATE TRIGGER tasks_au AFTER UPDATE OF title, details, resolution ON tasks BEGIN
        INSERT INTO tasks_fts(tasks_fts, rowid, title, details, resolution) VALUES ('delete', old.rowid, old.title, old.details, old.resolution);
        INSERT INTO tasks_fts(rowid, title, details, resolution) VALUES (new.rowid, new.title, new.details, new.resolution);
    END;

    CREATE TABLE agents (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE COLLATE NOCASE,
        description TEXT NOT NULL DEFAULT '',
        steps       TEXT NOT NULL DEFAULT '',
        standards   TEXT NOT NULL DEFAULT '',
        skills      TEXT NOT NULL DEFAULT '[]',
        topics      TEXT NOT NULL DEFAULT '[]',
        tools       TEXT,
        created_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL
    );

    CREATE TABLE skills (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE COLLATE NOCASE,
        description TEXT NOT NULL DEFAULT '',
        body        TEXT NOT NULL DEFAULT '',
        created_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL
    );
    CREATE VIRTUAL TABLE skills_fts USING fts5(name, description, body, content='skills', content_rowid='rowid');
    CREATE TRIGGER skills_ai AFTER INSERT ON skills BEGIN
        INSERT INTO skills_fts(rowid, name, description, body) VALUES (new.rowid, new.name, new.description, new.body);
    END;
    CREATE TRIGGER skills_ad AFTER DELETE ON skills BEGIN
        INSERT INTO skills_fts(skills_fts, rowid, name, description, body) VALUES ('delete', old.rowid, old.name, old.description, old.body);
    END;
    CREATE TRIGGER skills_au AFTER UPDATE OF name, description, body ON skills BEGIN
        INSERT INTO skills_fts(skills_fts, rowid, name, description, body) VALUES ('delete', old.rowid, old.name, old.description, old.body);
        INSERT INTO skills_fts(rowid, name, description, body) VALUES (new.rowid, new.name, new.description, new.body);
    END;

    CREATE TABLE sessions (
        id          TEXT PRIMARY KEY,
        client      TEXT NOT NULL DEFAULT '',
        token_id    TEXT,
        agent_id    TEXT,
        started_at  TEXT NOT NULL,
        ended_at    TEXT,
        calls       INTEGER NOT NULL DEFAULT 0,
        bytes_out   INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX sessions_by_start ON sessions(started_at);

    CREATE TABLE calls (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        session_id  TEXT REFERENCES sessions(id) ON DELETE CASCADE,
        at          TEXT NOT NULL,
        tool        TEXT NOT NULL,
        agent_id    TEXT,
        topic_id    TEXT,
        ok          INTEGER NOT NULL,
        summary     TEXT NOT NULL DEFAULT '',
        args        TEXT NOT NULL DEFAULT '{}',
        result      TEXT NOT NULL DEFAULT '',
        ms          INTEGER NOT NULL DEFAULT 0,
        bytes_out   INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX calls_by_at ON calls(at);
    CREATE INDEX calls_by_session ON calls(session_id, id);

    CREATE TABLE memories (
        id              TEXT PRIMARY KEY,
        scope           TEXT NOT NULL CHECK (scope IN ('global','topic','agent','session')),
        scope_ref       TEXT,
        kind            TEXT NOT NULL CHECK (kind IN ('fact','rule','decision','reference','lesson')),
        title           TEXT NOT NULL,
        body            TEXT NOT NULL DEFAULT '',
        pinned          INTEGER NOT NULL DEFAULT 0,
        disabled        INTEGER NOT NULL DEFAULT 0,
        expires_at      TEXT,
        stale           TEXT,
        recurrences     INTEGER NOT NULL DEFAULT 1,
        created_by      TEXT NOT NULL,
        source_session  TEXT REFERENCES sessions(id) ON DELETE SET NULL,
        created_at      TEXT NOT NULL,
        updated_at      TEXT NOT NULL,
        embedding       BLOB
    );
    CREATE INDEX memories_by_scope ON memories(scope, scope_ref);
    CREATE VIRTUAL TABLE memories_fts USING fts5(title, body, content='memories', content_rowid='rowid');
    CREATE TRIGGER memories_ai AFTER INSERT ON memories BEGIN
        INSERT INTO memories_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
    END;
    CREATE TRIGGER memories_ad AFTER DELETE ON memories BEGIN
        INSERT INTO memories_fts(memories_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
    END;
    CREATE TRIGGER memories_au AFTER UPDATE OF title, body ON memories BEGIN
        INSERT INTO memories_fts(memories_fts, rowid, title, body) VALUES ('delete', old.rowid, old.title, old.body);
        INSERT INTO memories_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
    END;

    CREATE TABLE inbox (
        id          TEXT PRIMARY KEY,
        kind        TEXT NOT NULL CHECK (kind IN ('question','proposal','field')),
        status      TEXT NOT NULL CHECK (status IN ('open','answered','approved','rejected','dropped')),
        title       TEXT NOT NULL,
        body        TEXT NOT NULL DEFAULT '{}',
        blocking    INTEGER NOT NULL DEFAULT 0,
        task_id     TEXT REFERENCES tasks(id) ON DELETE SET NULL,
        topic_id    TEXT REFERENCES topics(id) ON DELETE SET NULL,
        agent_id    TEXT REFERENCES agents(id) ON DELETE SET NULL,
        session_id  TEXT REFERENCES sessions(id) ON DELETE SET NULL,
        answer      TEXT,
        created_at  TEXT NOT NULL,
        handled_at  TEXT
    );
    CREATE INDEX inbox_by_status ON inbox(status, created_at);

    CREATE TABLE tokens (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        agent_id    TEXT REFERENCES agents(id) ON DELETE SET NULL,
        hash        TEXT NOT NULL UNIQUE,
        created_at  TEXT NOT NULL,
        last_used   TEXT,
        revoked_at  TEXT
    );

    CREATE TABLE instructions (
        scope       TEXT NOT NULL CHECK (scope IN ('global','topic','agent')),
        scope_ref   TEXT NOT NULL DEFAULT '',
        body        TEXT NOT NULL,
        updated_at  TEXT NOT NULL,
        PRIMARY KEY (scope, scope_ref)
    );

    CREATE TABLE summaries (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        scope       TEXT NOT NULL CHECK (scope IN ('global','topic','agent')),
        scope_ref   TEXT NOT NULL DEFAULT '',
        body        TEXT NOT NULL,
        created_by  TEXT NOT NULL,
        session_id  TEXT REFERENCES sessions(id) ON DELETE SET NULL,
        created_at  TEXT NOT NULL
    );
    CREATE INDEX summaries_by_scope ON summaries(scope, scope_ref, id);

    CREATE TABLE settings (
        key    TEXT PRIMARY KEY,
        value  TEXT NOT NULL
    );
    "#,
    // 2: which Conduit process a session runs in, so a start ends only what a stopped one left;
    // when it last made a call
    r#"
    ALTER TABLE sessions ADD COLUMN owner_pid INTEGER;
    -- its last call: a session left open by a client that went away shows as idle
    ALTER TABLE sessions ADD COLUMN last_at TEXT;
    -- when its process last said it is still running (a pid alone may be another program's)
    ALTER TABLE sessions ADD COLUMN owner_seen TEXT;
    "#,
    // 3: what a session is about: the client's folder (a project) and the topic it took up
    r#"
    ALTER TABLE sessions ADD COLUMN project TEXT;
    ALTER TABLE sessions ADD COLUMN topic TEXT;
    "#,
    // 4: each summary's version within its own scope (1, 2, 3…), still counting after old
    // versions are trimmed; those already kept are numbered in the order they were written
    r#"
    ALTER TABLE summaries ADD COLUMN version INTEGER NOT NULL DEFAULT 0;
    UPDATE summaries SET version = (
      SELECT COUNT(*) FROM summaries s2
      WHERE s2.scope = summaries.scope AND s2.scope_ref = summaries.scope_ref AND s2.id <= summaries.id
    );
    "#,
    // 5: a short number for each task and memory (T12, M7), what the user says to the assistant;
    // numbered in the order they were made, and never given again once one is deleted
    r#"
    ALTER TABLE tasks ADD COLUMN ref INTEGER;
    ALTER TABLE memories ADD COLUMN ref INTEGER;
    UPDATE tasks SET ref = (SELECT COUNT(*) FROM tasks t2 WHERE t2.created_at < tasks.created_at OR (t2.created_at = tasks.created_at AND t2.rowid <= tasks.rowid));
    UPDATE memories SET ref = (SELECT COUNT(*) FROM memories m2 WHERE m2.created_at < memories.created_at OR (m2.created_at = memories.created_at AND m2.rowid <= memories.rowid));
    CREATE UNIQUE INDEX tasks_ref ON tasks(ref);
    CREATE UNIQUE INDEX memories_ref ON memories(ref);
    CREATE TABLE refs (kind TEXT PRIMARY KEY, next INTEGER NOT NULL);
    INSERT INTO refs (kind, next) VALUES ('task', (SELECT COALESCE(MAX(ref), 0) + 1 FROM tasks));
    INSERT INTO refs (kind, next) VALUES ('memory', (SELECT COALESCE(MAX(ref), 0) + 1 FROM memories));
    "#,
    // 6: one session paused by the user, the others going on
    r#"
    ALTER TABLE sessions ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
    "#,
    // 7: sub-tasks: a task may be part of another (one level: topic, task, sub-task); a task
    // deleted leaves its sub-tasks as tasks of their own unless they are deleted with it
    r#"
    ALTER TABLE tasks ADD COLUMN parent_id TEXT REFERENCES tasks(id) ON DELETE SET NULL;
    -- a task's sub-tasks (the tree, the progress, the checks on closing and deleting)
    CREATE INDEX tasks_by_parent ON tasks(parent_id) WHERE parent_id IS NOT NULL;
    "#,
    // 8: notes: what the user keeps on record, and questions still to be answered, by topic;
    // given to the assistant only when it asks (the briefing says how many questions are open)
    r#"
    CREATE TABLE notes (
        id           TEXT PRIMARY KEY,
        ref          INTEGER NOT NULL UNIQUE,
        kind         TEXT NOT NULL CHECK (kind IN ('note','question')),
        title        TEXT NOT NULL,
        body         TEXT NOT NULL DEFAULT '',
        answer       TEXT NOT NULL DEFAULT '',
        answered_at  TEXT,
        answered_by  TEXT,
        topic_id     TEXT REFERENCES topics(id) ON DELETE SET NULL,
        created_by   TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        updated_at   TEXT NOT NULL
    );
    -- the list as the page shows it (newest first), and the open questions of a topic (briefing)
    CREATE INDEX notes_by_kind ON notes(kind, answered_at, updated_at DESC);
    CREATE INDEX notes_by_topic ON notes(topic_id) WHERE topic_id IS NOT NULL;
    CREATE VIRTUAL TABLE notes_fts USING fts5(title, body, answer, content='notes', content_rowid='rowid');
    CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, new.title, new.body, new.answer);
    END;
    CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body, answer) VALUES ('delete', old.rowid, old.title, old.body, old.answer);
    END;
    CREATE TRIGGER notes_au AFTER UPDATE OF title, body, answer ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body, answer) VALUES ('delete', old.rowid, old.title, old.body, old.answer);
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, new.title, new.body, new.answer);
    END;
    INSERT INTO refs (kind, next) VALUES ('note', 1);
    "#,
    // 9: an assistant's connection outlives a restart of Conduit: what it said when it connected
    // (to say it again for it), and the session it is
    r#"
    CREATE TABLE mcp_sessions (
        id          TEXT PRIMARY KEY,
        session_id  TEXT REFERENCES sessions(id) ON DELETE CASCADE,
        init        TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );
    -- the connection of a session (ending it ends what it may resume)
    CREATE INDEX mcp_sessions_by_session ON mcp_sessions(session_id);
    "#,
    // 10: a question asked of the user waits in the inbox and is kept in Notes: the one inbox item
    // it waits as, answered on either side
    r#"
    ALTER TABLE notes ADD COLUMN inbox_id TEXT;
    "#,
    // 11: memory becomes Notes. Notes holds four kinds, each a tab: knowledge (what was a fact or a
    // reference), lessons, questions and notes (records, decisions); a topic is a label on any of
    // them, not where it is kept. What the assistant is to follow every time (a rule) goes to the
    // instructions of its scope. Agent and session scopes go: an agent's memory is its own
    // knowledge, a session's was the session's alone.
    r#"
    DROP TRIGGER notes_ai;
    DROP TRIGGER notes_ad;
    DROP TRIGGER notes_au;
    DROP TABLE notes_fts;
    CREATE TABLE notes_new (
        id           TEXT PRIMARY KEY,
        ref          INTEGER NOT NULL UNIQUE,
        kind         TEXT NOT NULL CHECK (kind IN ('knowledge','lesson','question','note')),
        title        TEXT NOT NULL,
        body         TEXT NOT NULL DEFAULT '',
        answer       TEXT NOT NULL DEFAULT '',
        answered_at  TEXT,
        answered_by  TEXT,
        topic_id     TEXT REFERENCES topics(id) ON DELETE SET NULL,
        inbox_id     TEXT,
        -- a lesson learned again counts, rather than being kept twice
        recurrences  INTEGER NOT NULL DEFAULT 1,
        -- a knowledge naming a file that is gone (checked when it is read)
        stale        TEXT,
        -- the user's alone: never read by the assistant
        hidden       INTEGER NOT NULL DEFAULT 0,
        created_by   TEXT NOT NULL,
        created_at   TEXT NOT NULL,
        updated_at   TEXT NOT NULL
    );
    INSERT INTO notes_new (id, ref, kind, title, body, answer, answered_at, answered_by, topic_id, inbox_id, created_by, created_at, updated_at)
        SELECT id, ref, kind, title, body, answer, answered_at, answered_by, topic_id, inbox_id, created_by, created_at, updated_at FROM notes;
    INSERT INTO notes_new (id, ref, kind, title, body, topic_id, recurrences, stale, created_by, created_at, updated_at)
        SELECT m.id,
               (SELECT next FROM refs WHERE kind = 'note') + ROW_NUMBER() OVER (ORDER BY m.ref, m.created_at) - 1,
               CASE m.kind WHEN 'lesson' THEN 'lesson' WHEN 'decision' THEN 'note' ELSE 'knowledge' END,
               m.title, m.body,
               CASE WHEN m.scope = 'topic' THEN m.scope_ref END,
               m.recurrences, m.stale, m.created_by, m.created_at, m.updated_at
        FROM memories m WHERE m.kind != 'rule' AND m.scope != 'session';
    UPDATE refs SET next = (SELECT coalesce(max(ref), 0) + 1 FROM notes_new) WHERE kind = 'note';
    INSERT INTO instructions (scope, scope_ref, body, updated_at)
        SELECT CASE m.scope WHEN 'session' THEN 'global' ELSE m.scope END,
               CASE WHEN m.scope IN ('topic', 'agent') THEN m.scope_ref ELSE '' END,
               group_concat(m.title || CASE WHEN trim(m.body) != '' THEN char(10) || m.body ELSE '' END, char(10) || char(10)),
               max(m.updated_at)
        FROM memories m WHERE m.kind = 'rule'
        GROUP BY 1, 2
        ON CONFLICT(scope, scope_ref) DO UPDATE SET
            body = CASE WHEN trim(body) = '' THEN excluded.body ELSE body || char(10) || char(10) || excluded.body END,
            updated_at = excluded.updated_at;
    -- what waited to be remembered waits as a note to keep; a change to a memory is gone with it
    UPDATE inbox SET body = json_set(body, '$.type', 'note.create', '$.draft.kind',
            CASE json_extract(body, '$.draft.kind') WHEN 'lesson' THEN 'lesson' WHEN 'decision' THEN 'note' ELSE 'knowledge' END)
        WHERE status = 'open' AND json_extract(body, '$.type') = 'memory.create' AND coalesce(json_extract(body, '$.draft.kind'), 'fact') != 'rule';
    UPDATE inbox SET status = 'dropped', handled_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'),
            answer = json_object('withdrawn', json('true'), 'why', 'memory became Notes')
        WHERE status = 'open' AND json_extract(body, '$.type') IN ('memory.create', 'memory.update', 'memory.delete');
    DROP TABLE notes;
    ALTER TABLE notes_new RENAME TO notes;
    -- a tab as the page shows it, and a topic's (filter; the briefing's counts)
    CREATE INDEX notes_by_kind ON notes(kind, answered_at, ref DESC);
    CREATE INDEX notes_by_topic ON notes(topic_id) WHERE topic_id IS NOT NULL;
    CREATE VIRTUAL TABLE notes_fts USING fts5(title, body, answer, content='notes', content_rowid='rowid');
    INSERT INTO notes_fts(notes_fts) VALUES ('rebuild');
    CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, new.title, new.body, new.answer);
    END;
    CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body, answer) VALUES ('delete', old.rowid, old.title, old.body, old.answer);
    END;
    CREATE TRIGGER notes_au AFTER UPDATE OF title, body, answer ON notes BEGIN
        INSERT INTO notes_fts(notes_fts, rowid, title, body, answer) VALUES ('delete', old.rowid, old.title, old.body, old.answer);
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, new.title, new.body, new.answer);
    END;
    DROP TRIGGER memories_ai;
    DROP TRIGGER memories_ad;
    DROP TRIGGER memories_au;
    DROP TABLE memories_fts;
    DROP TABLE memories;
    DELETE FROM refs WHERE kind = 'memory';
    -- what the assistant learns waits for the user's yes, unless they let it write directly
    DELETE FROM settings WHERE key LIKE 'memory.%';
    "#,
    // 12: a task's handoff: where it stands, written as the work goes, so any session can end
    // at any time and the next picks it up
    r#"
    ALTER TABLE tasks ADD COLUMN handoff TEXT NOT NULL DEFAULT '';
    ALTER TABLE tasks ADD COLUMN handoff_at TEXT;
    ALTER TABLE tasks ADD COLUMN handoff_by TEXT;
    "#,
    // 13: a task that needs a look (overdue, urgent and untouched, its handoff gone stale) is
    // asked about; "still on it" puts it off until this day
    r#"
    ALTER TABLE tasks ADD COLUMN snooze_until TEXT;
    "#,
];

/// The open store, and the file it is.
pub struct Db {
    pub conn: Connection,
    pub path: PathBuf,
}

static DB: Lazy<Mutex<Option<Db>>> = Lazy::new(|| Mutex::new(None));

/// The file a test uses instead of the data folder's: never the user's store.
#[cfg(test)]
static TEST_PATH: Lazy<Mutex<Option<PathBuf>>> = Lazy::new(|| Mutex::new(None));

/// Where the store is: the data folder's `conduit-ai.db` (a test's own file under test).
fn store_path() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return p;
    }
    crate::server::settings::data_dir().join("conduit-ai.db")
}

/// Open (creating, owner-only, and bringing up to the current schema) the store at `path`.
pub fn open_at(path: &Path) -> Result<Db, String> {
    let conn = Connection::open(path)
        .map_err(|e| format!("{} could not be opened ({e})", path.display()))?;
    // WAL: readers do not wait for a writer; another process on the same file waits its turn
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL;",
    )
    .map_err(|e| format!("{} could not be set up ({e})", path.display()))?;
    // owner-only, the store and its write-ahead files alike (they hold the same rows), new or
    // left wider by an older Conduit
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let f = PathBuf::from(format!("{}{suffix}", path.display()));
            if f.exists() {
                let _ = std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    migrate(&conn)
        .map_err(|e| format!("{} could not be brought up to date ({e})", path.display()))?;
    Ok(Db {
        conn,
        path: path.to_path_buf(),
    })
}

fn migrate(conn: &Connection) -> Result<(), String> {
    let at = conn
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(|e| e.to_string())? as usize;
    if at > MIGRATIONS.len() {
        // written by a newer Conduit, which may keep things this one does not know how to keep
        return Err(format!("it was written by a newer Conduit (store version {at}, this one knows {}); update Conduit", MIGRATIONS.len()));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(at) {
        let run = || -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()
        };
        run().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Run `f` on the store, opening it in the data folder on first use (or again when the data
/// folder moved). Errors come back as text for the panel and the assistant.
/// How many daily copies of the store are kept.
pub const BACKUPS_KEPT: usize = 7;

/// A copy of the store a day, in `backups/` beside it (owner-only): tasks, notes, rules and all
/// are the user's long memory, and one disk error should not take them. The newest
/// [`BACKUPS_KEPT`] are kept. Returns the copy made today, if one was made now.
pub fn back_up_daily() -> Result<Option<PathBuf>, String> {
    let dir = store_path()
        .parent()
        .map(|p| p.join("backups"))
        .ok_or("the store has no folder")?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("{} could not be made ({e})", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let file = dir.join(format!("conduit-ai-{today}.db"));
    let made = if file.exists() {
        None
    } else {
        // a whole, consistent copy, even while the store is written
        with(|c| c.execute("VACUUM INTO ?1", [file.to_string_lossy().to_string()]))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
        }
        Some(file)
    };
    let mut old: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("conduit-ai-") && n.ends_with(".db"))
        })
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(BACKUPS_KEPT);
    for p in old.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
    Ok(made)
}

pub fn with<T>(f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T, String> {
    let mut guard = DB.lock().unwrap_or_else(|e| e.into_inner());
    let want = store_path();
    if guard.as_ref().map(|d| d.path != want).unwrap_or(true) {
        *guard = Some(open_at(&want)?);
    }
    let db = guard.as_mut().expect("opened above");
    f(&mut db.conn).map_err(|e| e.to_string())
}

/// Use the store at `path` from now on: tests, each with its own file.
#[cfg(test)]
pub fn use_at(path: &Path) -> Result<(), String> {
    *TEST_PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_path_buf());
    *DB.lock().unwrap_or_else(|e| e.into_inner()) = Some(open_at(path)?);
    Ok(())
}

/// Now, as the store keeps times: RFC 3339 in UTC, to the millisecond, so they sort as text.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The next short number for a `task` or a `memory` (never one given before).
pub fn next_ref(c: &Connection, kind: &str) -> rusqlite::Result<i64> {
    let n: i64 = c.query_row("SELECT next FROM refs WHERE kind = ?1", [kind], |r| {
        r.get(0)
    })?;
    c.execute("UPDATE refs SET next = next + 1 WHERE kind = ?1", [kind])?;
    Ok(n)
}

/// `id` as stored: a short number (`T12`, `#12`, `t12` for a task; `M7` for a memory) found in
/// `table`, anything else as it is.
pub fn canon(table: &str, letter: char, id: &str) -> Result<String, String> {
    let t = id.trim();
    let t = t.strip_prefix('#').unwrap_or(t);
    let digits = t
        .strip_prefix(letter)
        .or_else(|| t.strip_prefix(letter.to_ascii_lowercase()))
        .unwrap_or(t);
    let Ok(n) = digits.parse::<i64>() else {
        return Ok(id.trim().to_string());
    };
    if digits.len() != t.len() || t.chars().all(|c| c.is_ascii_digit()) {
        let found: Option<String> = with(|c| {
            c.query_row(
                &format!("SELECT id FROM {table} WHERE ref = ?1"),
                [n],
                |r| r.get(0),
            )
            .optional()
        })?;
        return found.ok_or_else(|| format!("there is no {letter}{n}"));
    }
    Ok(id.trim().to_string())
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_store_from_before_numbers_its_tasks_and_memories_in_the_order_they_were_made() {
        let c = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..4] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", 4).unwrap();
        for (id, at) in [
            ("later", "2026-12-02T00:00:00Z"),
            ("first", "2026-12-01T00:00:00Z"),
        ] {
            c.execute("INSERT INTO tasks (id, title, status, created_by, created_at, updated_at) VALUES (?1, ?1, 'open', 'you', ?2, ?2)", [id, at]).unwrap();
        }
        migrate(&c).unwrap();
        let refs: Vec<(String, i64)> = c
            .prepare("SELECT id, ref FROM tasks ORDER BY ref")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(refs, [("first".to_string(), 1), ("later".to_string(), 2)]);
        assert_eq!(next_ref(&c, "task").unwrap(), 3);
        assert_eq!(next_ref(&c, "note").unwrap(), 1);
    }

    #[test]
    fn the_store_is_copied_once_a_day_and_only_the_latest_week_is_kept() {
        let _g = super::super::tasks::tests::fresh();
        let dir = store_path().parent().unwrap().join("backups");
        std::fs::create_dir_all(&dir).unwrap();
        for d in 1..=9 {
            std::fs::write(dir.join(format!("conduit-ai-2026-11-{d:02}.db")), b"x").unwrap();
        }
        with(|c| {
            c.execute(
                "INSERT INTO topics (id, name, created_at) VALUES ('t', 'kept', '2026-12-01')",
                [],
            )
        })
        .unwrap();
        let made = back_up_daily().unwrap().expect("made today");
        assert!(back_up_daily().unwrap().is_none(), "once a day");
        let copy = Connection::open(&made).unwrap();
        let n: i64 = copy
            .query_row("SELECT count(*) FROM topics WHERE name = 'kept'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1, "a whole copy");
        let left = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(left, BACKUPS_KEPT);
        assert!(made.exists(), "today's is among those kept");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn memory_becomes_notes_by_kind_and_its_rules_become_instructions() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        for sql in &MIGRATIONS[..10] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", 10).unwrap();
        c.execute_batch(
            "INSERT INTO topics (id, name, created_at) VALUES ('t1', 'checkout', '2026-12-01');
             INSERT INTO agents (id, name, created_at, updated_at) VALUES ('a1', 'Reviewer', '2026-12-01', '2026-12-01');
             INSERT INTO notes (id, ref, kind, title, created_by, created_at, updated_at) VALUES ('q1', 1, 'question', 'Why?', 'you', '2026-12-01', '2026-12-01');
             UPDATE refs SET next = 2 WHERE kind = 'note';
             INSERT INTO instructions (scope, scope_ref, body, updated_at) VALUES ('global', '', 'Be brief.', '2026-12-01');
             INSERT INTO memories (id, ref, scope, scope_ref, kind, title, body, recurrences, created_by, created_at, updated_at) VALUES
               ('f', 1, 'topic', 't1', 'fact', 'Prod has 18 shards', 'REDIS.PROMOTION', 1, 'you', '2026-12-01', '2026-12-01'),
               ('r', 2, 'global', NULL, 'reference', 'Runbook', 'https://wiki/x', 1, 'you', '2026-12-02', '2026-12-02'),
               ('l', 3, 'global', NULL, 'lesson', 'Back up first', '', 3, 'assistant', '2026-12-03', '2026-12-03'),
               ('d', 4, 'topic', 't1', 'decision', 'Ship on Monday', '', 1, 'you', '2026-12-04', '2026-12-04'),
               ('g', 5, 'global', NULL, 'rule', 'Answer in Chinese', 'technical terms in English', 1, 'you', '2026-12-05', '2026-12-05'),
               ('t', 6, 'topic', 't1', 'rule', 'Never touch prod Redis', '', 1, 'you', '2026-12-06', '2026-12-06'),
               ('s', 7, 'session', 'x', 'fact', 'only this session', '', 1, 'assistant', '2026-12-07', '2026-12-07');
             INSERT INTO inbox (id, kind, status, title, body, created_at) VALUES
               ('p1', 'proposal', 'open', 'Remember: x', '{\"type\":\"memory.create\",\"draft\":{\"title\":\"x\",\"kind\":\"fact\"}}', '2026-12-08'),
               ('p2', 'proposal', 'open', 'Change memory: y', '{\"type\":\"memory.update\",\"memory\":\"f\"}', '2026-12-08');",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        migrate(&c).unwrap();
        let notes: Vec<(i64, String, String, Option<String>, i64)> = c
            .prepare("SELECT ref, kind, title, topic_id, recurrences FROM notes ORDER BY ref")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let t1 = Some("t1".to_string());
        assert_eq!(
            notes,
            [
                (1, "question".into(), "Why?".into(), None, 1),
                (
                    2,
                    "knowledge".into(),
                    "Prod has 18 shards".into(),
                    t1.clone(),
                    1
                ),
                (3, "knowledge".into(), "Runbook".into(), None, 1),
                (4, "lesson".into(), "Back up first".into(), None, 3),
                (5, "note".into(), "Ship on Monday".into(), t1, 1),
            ]
        );
        assert_eq!(
            next_ref(&c, "note").unwrap(),
            6,
            "numbered on from the notes there"
        );
        let instr = |scope: &str, r: &str| -> String {
            c.query_row(
                "SELECT body FROM instructions WHERE scope = ?1 AND scope_ref = ?2",
                [scope, r],
                |x| x.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            instr("global", ""),
            "Be brief.\n\nAnswer in Chinese\ntechnical terms in English"
        );
        assert_eq!(instr("topic", "t1"), "Never touch prod Redis");
        let found: i64 = c
            .query_row(
                "SELECT count(*) FROM notes_fts WHERE notes_fts MATCH 'shards'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "searchable");
        let (t1, t2): (String, String) = c
            .query_row("SELECT (SELECT json_extract(body, '$.type') FROM inbox WHERE id = 'p1'), (SELECT status FROM inbox WHERE id = 'p2')", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((t1.as_str(), t2.as_str()), ("note.create", "dropped"));
        let gone: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'memories%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(gone, 0);
    }
    use super::*;

    fn temp() -> crate::server::scratch::Scratch {
        crate::server::scratch::Scratch::new("conduit-ai", ".db")
    }

    #[test]
    fn a_new_store_is_at_the_latest_version_owner_only_and_searchable() {
        let p = temp();
        let db = open_at(&p).unwrap();
        let v: i64 = db
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |f: &Path| std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&p), 0o600);
            // the write-ahead files hold the same rows: owner-only too, and one left wider is
            // narrowed when the store is opened again
            let wal = PathBuf::from(format!("{}-wal", p.display()));
            assert_eq!(mode(&wal), 0o600);
            std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o644)).unwrap();
            drop(open_at(&p).unwrap());
            assert_eq!(mode(&wal), 0o600);
        }
        db.conn
            .execute(
                "INSERT INTO tasks (id, title, details, status, created_by, created_at, updated_at) VALUES ('t1', 'Rollout stuck', 'pods in a crash loop', 'open', 'you', ?1, ?1)",
                [now()],
            )
            .unwrap();
        let hit: String = db.conn.query_row("SELECT t.id FROM tasks_fts f JOIN tasks t ON t.rowid = f.rowid WHERE tasks_fts MATCH 'crash'", [], |r| r.get(0)).unwrap();
        assert_eq!(hit, "t1");
        // the index follows an edit, and a delete
        db.conn
            .execute(
                "UPDATE tasks SET details = 'image pull failed' WHERE id = 't1'",
                [],
            )
            .unwrap();
        let n: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'crash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        db.conn
            .execute("DELETE FROM tasks WHERE id = 't1'", [])
            .unwrap();
        let n: i64 = db
            .conn
            .query_row(
                "SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'image'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        drop(db);
        // opened again: nothing runs twice
        let again = open_at(&p).unwrap();
        let v: i64 = again
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_store_from_a_newer_conduit_is_refused_untouched() {
        let p = temp();
        {
            let c = Connection::open(&p).unwrap();
            c.pragma_update(None, "user_version", 99).unwrap();
        }
        let e = open_at(&p).err().unwrap();
        assert!(e.contains("newer Conduit"), "{e}");
        let c = Connection::open(&p).unwrap();
        let v: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 99);
        let _ = std::fs::remove_file(&p);
    }
}
