//! The AI panel's store: one SQLite file, `conduit-ai.db`, in the data folder. SQLite rather than
//! a JSON file because the panel's lists grow (history, activity) and are searched (FTS5 over
//! tasks, notes and skills), and because two Conduit processes on one folder (the app and a
//! development server) then share it safely instead of overwriting each other.
//!
//! The schema is versioned with `PRAGMA user_version`: each version's statements run once, in
//! order, inside one transaction, so a database is always at one whole version.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use once_cell::sync::Lazy;
use rusqlite::{Connection, OptionalExtension};

/// Each schema version, in order. A new version is appended; one already shipped never changes.
pub(super) const MIGRATIONS: &[&str] = &[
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
    // 14: never shipped. It kept a CJK copy of the text in the index through an SQL function
    // only Conduit registers, so an older Conduit, `sqlite3` or DB Browser could no longer write a
    // task, a note or a skill; 15 puts the plain index back for a store that ran it. Nothing to do
    // here
    "SELECT 1;",
    // 15: the search index is SQLite's own again (`content=` tables kept by plain triggers), so
    // any program that opens the store can write to it; Chinese and Japanese are found by
    // substring instead ([`super::tasks::cjk_words`]). Built again natively: quick even for a
    // large store, which matters since the write lock is held meanwhile
    r#"
    DROP TRIGGER IF EXISTS tasks_ai;
    DROP TRIGGER IF EXISTS tasks_ad;
    DROP TRIGGER IF EXISTS tasks_au;
    DROP TABLE IF EXISTS tasks_fts;
    CREATE VIRTUAL TABLE tasks_fts USING fts5(title, details, resolution, content='tasks', content_rowid='rowid');
    INSERT INTO tasks_fts(tasks_fts) VALUES ('rebuild');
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
    DROP TRIGGER IF EXISTS skills_ai;
    DROP TRIGGER IF EXISTS skills_ad;
    DROP TRIGGER IF EXISTS skills_au;
    DROP TABLE IF EXISTS skills_fts;
    CREATE VIRTUAL TABLE skills_fts USING fts5(name, description, body, content='skills', content_rowid='rowid');
    INSERT INTO skills_fts(skills_fts) VALUES ('rebuild');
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
    DROP TRIGGER IF EXISTS notes_ai;
    DROP TRIGGER IF EXISTS notes_ad;
    DROP TRIGGER IF EXISTS notes_au;
    DROP TABLE IF EXISTS notes_fts;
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
    "#,
    // 16: the ids prepared items were given, so read_result knows one after Conduit restarted
    // (the window may still hold its tab and send it); the latest few thousand are kept. And
    // what names a session, kept as its calls are recorded rather than worked out from every call
    // each time the list is read: the tasks it wrote (`T3,T9`; NULL until worked out once from
    // the calls of a session from before) and the topic of its first call
    r#"
    CREATE TABLE prepared (
        id  TEXT PRIMARY KEY,
        at  TEXT NOT NULL
    );
    ALTER TABLE sessions ADD COLUMN tasks TEXT;
    ALTER TABLE sessions ADD COLUMN first_topic_id TEXT;
    UPDATE sessions SET first_topic_id = (SELECT k.topic_id FROM calls k JOIN topics p ON p.id = k.topic_id WHERE k.session_id = sessions.id ORDER BY k.id LIMIT 1);
    "#,
    // 17: notes merged into another are kept as they were, so the user can take a merge back:
    // their rows (JSON), and what the note they went into held before and after (JSON: its body,
    // count, topic and whether it is hidden); the latest few hundred are kept. And which Conduit
    // prepared an item: another one running on the same store (a development server beside the
    // app) is the one whose window sends it
    r#"
    ALTER TABLE prepared ADD COLUMN pid INTEGER;
    CREATE TABLE note_merges (
        id       TEXT PRIMARY KEY,
        into_id  TEXT NOT NULL,
        notes    TEXT NOT NULL,
        before   TEXT NOT NULL,
        after    TEXT NOT NULL,
        at       TEXT NOT NULL
    );
    "#,
    // 18: work that carries on across sessions. A task's handoff gets a log beside its whole text:
    // dated lines that writers append (so several at once never overwrite each other) and that
    // Conduit adds itself when a session is cut off, compacted or ends (`kind`: note,
    // interrupted, compact, cleared, ended); `who` names the session's project or client as it
    // was then. When the whole text was last written, to tell which is newer. And per session:
    // the task it is on (picked with briefing, continue, or by starting or handing off one), the
    // project's folder (a hook names its session by it), whether it was told what needs a look
    // (once a session, across a restart too), and the last call an interruption line covered
    r#"
    CREATE TABLE task_handoffs (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        at          TEXT NOT NULL,
        by          TEXT NOT NULL,
        who         TEXT,
        kind        TEXT NOT NULL DEFAULT 'note',
        text        TEXT NOT NULL,
        session_id  TEXT
    );
    -- a task's latest lines (get T12, the task's page, the next step) and the trim to the latest
    CREATE INDEX task_handoffs_by_task ON task_handoffs(task_id, id);
    ALTER TABLE tasks ADD COLUMN handoff_set_at TEXT;
    UPDATE tasks SET handoff_set_at = handoff_at;
    ALTER TABLE sessions ADD COLUMN task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL;
    ALTER TABLE sessions ADD COLUMN project_path TEXT;
    ALTER TABLE sessions ADD COLUMN looked INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE sessions ADD COLUMN marked_call INTEGER NOT NULL DEFAULT 0;
    "#,
    // 19: per session, the client's process as its connection named it (Claude Code's pid, from
    // the header its headers helper adds; the hooks send the same), so a hook lands on the session
    // that sent it and a client gone for good is told from one not back yet; and why it ended
    // (`Ended`), so one Conduit ended takes its client back while one the user ended refuses
    r#"
    ALTER TABLE sessions ADD COLUMN client_pid INTEGER;
    ALTER TABLE sessions ADD COLUMN ended_why TEXT;
    "#,
    // 20: the recycle bin. A note or a task deleted (by the user, or by a proposal they approved)
    // is kept whole for 30 days to be restored: its rows as JSON (`data`: each table's rows, a
    // task's own tables with it), the number it had (`ref`, N12 or T3: it gets it back), why it
    // went and who deleted it. Purged by age (the index)
    r#"
    CREATE TABLE recycle_bin (
        id          TEXT PRIMARY KEY,
        kind        TEXT NOT NULL CHECK (kind IN ('note','task')),
        item_id     TEXT NOT NULL,
        ref         TEXT NOT NULL,
        title       TEXT NOT NULL,
        data        TEXT NOT NULL,
        reason      TEXT NOT NULL DEFAULT '',
        deleted_by  TEXT NOT NULL,
        deleted_at  TEXT NOT NULL
    );
    -- the purge after 30 days, and the page's order (latest deleted first)
    CREATE INDEX recycle_bin_by_time ON recycle_bin(deleted_at);
    "#,
    // 21: conversations. Several conversations of an assistant may share one connection (Claude
    // Desktop, Cursor, Antigravity): each is a session of its own, told apart by a short key
    // (`chat`, C12) that its first briefing gives or its client's hook named. A hook finds its
    // conversation by the client's own id; the folder the hook named gives the session its
    // project when the client tells Conduit none (no MCP roots); how it started (a /clear) and
    // ended say whether a later key carries on in the same session
    r#"
    CREATE TABLE conversations (
        key           TEXT PRIMARY KEY,
        token_id      TEXT,
        client        TEXT NOT NULL DEFAULT '',
        conversation  TEXT,
        folder        TEXT,
        started_by    TEXT NOT NULL DEFAULT '',
        ended         TEXT,
        session_id    TEXT REFERENCES sessions(id) ON DELETE SET NULL,
        created_at    TEXT NOT NULL
    );
    -- a hook finds its conversation by the client's own id: one per token and client
    CREATE UNIQUE INDEX conversations_by_client_id
        ON conversations(coalesce(token_id, ''), client, conversation) WHERE conversation IS NOT NULL;
    -- a session's conversations (one deleted lets go of them), and the trim by age
    CREATE INDEX conversations_by_session ON conversations(session_id);
    CREATE INDEX conversations_by_time ON conversations(created_at);
    -- the key of the conversation the session is now
    ALTER TABLE sessions ADD COLUMN chat TEXT;
    INSERT INTO refs (kind, next) VALUES ('chat', 1);
    "#,
    // 22: skills that are tested and improved (evolve.rs): their tests, the texts they had
    // before, and the last comparison of an old text with a new one
    r#"
    CREATE TABLE skill_cases (
        id          TEXT PRIMARY KEY,
        skill_id    TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
        ask         TEXT NOT NULL,
        want        TEXT NOT NULL,
        taken       INTEGER NOT NULL,
        by          TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );
    -- a skill's tests, read whenever it is open or tried
    CREATE INDEX skill_cases_by_skill ON skill_cases(skill_id);
    CREATE TABLE skill_versions (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        skill_id    TEXT NOT NULL REFERENCES skills(id) ON DELETE CASCADE,
        body        TEXT NOT NULL,
        replaced_at TEXT NOT NULL
    );
    -- a skill's earlier texts, latest first, and their trim
    CREATE INDEX skill_versions_by_skill ON skill_versions(skill_id, id);
    CREATE TABLE skill_trials (
        skill_id    TEXT PRIMARY KEY REFERENCES skills(id) ON DELETE CASCADE,
        outcome     TEXT NOT NULL
    );
    "#,
    // 23: pictures and video made for money (media.rs), and what they cost, which stays counted
    // when one is deleted
    r#"
    CREATE TABLE media (
        id          TEXT PRIMARY KEY,
        wish        TEXT NOT NULL,
        given       TEXT NOT NULL DEFAULT '[]',
        files       TEXT NOT NULL DEFAULT '[]',
        state       TEXT NOT NULL CHECK (state IN ('waiting','making','done','failed')),
        error       TEXT NOT NULL DEFAULT '',
        cost        REAL,
        by          TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );
    CREATE TABLE media_spent (
        media_id    TEXT PRIMARY KEY,
        month       TEXT NOT NULL,
        usd         REAL NOT NULL
    );
    "#,
];

/// The open store, and the file it is.
struct Db {
    pub conn: Connection,
    pub path: PathBuf,
}

static DB: Lazy<Mutex<Option<Db>>> = Lazy::new(|| Mutex::new(None));

/// The file a test uses instead of the data folder's: never the user's store.
#[cfg(test)]
static TEST_PATH: Lazy<Mutex<Option<PathBuf>>> = Lazy::new(|| Mutex::new(None));

/// Where the store is: the data folder's `conduit-ai.db` (a test's own file under test).
pub(super) fn store_path() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = TEST_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return p;
    }
    crate::server::settings::data_dir().join("conduit-ai.db")
}

/// A file kept beside the store (in a test, beside the test's own).
pub fn beside(name: &str) -> PathBuf {
    let store = store_path();
    #[cfg(test)]
    let name = &format!("{}-{name}", store.file_name().unwrap_or_default().to_string_lossy());
    store.with_file_name(name)
}

/// Open (creating, owner-only, and bringing up to the current schema) the store at `path`.
fn open_at(path: &Path) -> Result<Db, String> {
    let conn = Connection::open(path)
        .map_err(|e| format!("{} could not be opened ({e})", path.display()))?;
    // WAL: readers do not wait for a writer; another process on the same file waits its turn.
    // Switching a new file to WAL while another connection does the same can answer "database is
    // locked" at once, without the busy wait (SQLite does so where waiting could deadlock), so
    // that one step is tried again for as long as the busy wait would have waited
    let setup = "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;";
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match conn.execute_batch(setup) {
            Ok(()) => break,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::DatabaseBusy
                    && std::time::Instant::now() < until =>
            {
                // a blocking sleep: never on an async worker ([`open_off_the_workers`])
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(format!("{} could not be set up ({e})", path.display())),
        }
    }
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
    copy_before_upgrade(&conn, path);
    migrate(&conn)
        .map_err(|e| format!("{} could not be brought up to date ({e})", path.display()))?;
    register_functions(&conn)
        .map_err(|e| format!("{} could not be set up ({e})", path.display()))?;
    Ok(Db {
        conn,
        path: path.to_path_buf(),
    })
}

/// `conduit_fold(text)`: the text lower-cased in every script (SQLite's own `lower` knows ASCII
/// alone, so `ÉCOLE` or a full-width `ＡＰＩ` would never find itself), for search. On Conduit's
/// own connection and in its queries only, never in the schema (a trigger, an index): any other
/// program can still write the store (see migration 14).
pub(crate) fn register_functions(conn: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "conduit_fold",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
    )
}

pub(super) fn migrate(conn: &Connection) -> Result<(), String> {
    let at = conn
        .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .map_err(|e| e.to_string())? as usize;
    if at > MIGRATIONS.len() {
        // written by a newer Conduit, which may keep things this one does not know how to keep
        return Err(format!("it was written by a newer Conduit (store version {at}, this one knows {}); update Conduit", MIGRATIONS.len()));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(at) {
        // the version is read again under the write lock: another connection (another Conduit
        // process on the same store) may have run this step since the read above, and running it
        // twice would fail on what it already made
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| e.to_string())?;
        let run = || -> rusqlite::Result<()> {
            let now: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if now as usize > i {
                return Ok(());
            }
            conn.execute_batch(sql)?;
            conn.pragma_update(None, "user_version", (i + 1) as i64)
        };
        match run() {
            Ok(()) => conn.execute_batch("COMMIT").map_err(|e| e.to_string())?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.to_string());
            }
        }
    }
    Ok(())
}

/// Run `f` on the store, opening it in the data folder on first use (or again when the data
/// folder moved). Errors come back as text for the panel and the assistant.
/// How many daily copies of the store are kept.
pub(super) const BACKUPS_KEPT: usize = 7;

/// A whole, consistent copy of the store at `file` (owner-only), even while it is written.
fn copy_whole(c: &Connection, file: &Path) -> Result<(), String> {
    c.execute("VACUUM INTO ?1", [file.to_string_lossy().to_string()])
        .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
    }
    // the search indexes find rows by rowid, which a VACUUM may number anew in tables keyed
    // by text (tasks, notes, skills): built again from the copy's own rows, so a copy put
    // back finds what it holds
    let rebuilt = Connection::open(file).and_then(|b| {
        b.execute_batch(
            "INSERT INTO tasks_fts(tasks_fts) VALUES ('rebuild');
             INSERT INTO notes_fts(notes_fts) VALUES ('rebuild');
             INSERT INTO skills_fts(skills_fts) VALUES ('rebuild');",
        )
    });
    if let Err(e) = rebuilt {
        eprintln!(
            "ai panel: the search index of backup {} was not rebuilt ({e}): its rows are whole, but put back, a search may miss some",
            file.display()
        );
    }
    Ok(())
}

/// A whole copy of the store as `file` in the `backups` folder (made owner-only if it is not
/// there), on disk when this returns.
pub(super) fn keep_copy(conn: &Connection, file: &Path) -> Result<(), String> {
    let dir = file.parent().ok_or("a backup needs a folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{} could not be made ({e})", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    // under another name until it is whole: one cut short is no copy
    let part = file.with_extension("part");
    let _ = std::fs::remove_file(&part);
    copy_whole(conn, &part)?;
    std::fs::File::open(&part).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    std::fs::rename(&part, file).map_err(|e| e.to_string())?;
    // the name too: a power cut must not leave the copy without it
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(|e| e.to_string())
}

/// Before a newer Conduit changes the store's form: a copy as it was, `backups/before-<version>-<date>.db`,
/// since an older Conduit cannot open it afterwards and the day's copy may be hours old. A copy
/// that cannot be made is told, and does not keep the user out of their store.
fn copy_before_upgrade(conn: &Connection, path: &Path) {
    let at = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap_or(0) as usize;
    if at == 0 || at >= MIGRATIONS.len() {
        return;
    }
    let file = path.with_file_name("backups").join(format!("before-{}-{}.db", MIGRATIONS.len(), chrono::Local::now().format("%Y-%m-%d")));
    if file.exists() {
        return;
    }
    match keep_copy(conn, &file) {
        Ok(()) => eprintln!("ai panel: the store as it was (version {at}) is kept in {}", file.display()),
        Err(e) => eprintln!("ai panel: no copy of the store was made before its upgrade ({e})"),
    }
}

/// A copy of the store a day, in `backups/` beside it (owner-only): tasks, notes, rules and all
/// are the user's long memory, and one disk error should not take them. The newest
/// [`BACKUPS_KEPT`] are kept. Returns the copy made today, if one was made now.
pub fn back_up_daily() -> Result<Option<PathBuf>, String> {
    let dir = store_path().with_file_name("backups");
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let file = dir.join(format!("conduit-ai-{today}.db"));
    let made = if file.exists() {
        None
    } else {
        with(|c| Ok(keep_copy(c, &file)))??;
        Some(file)
    };
    trim_copies(&dir, "conduit-ai-")?;
    Ok(made)
}

/// Of the copies in `dir` whose name starts with `kind` and a date, the newest [`BACKUPS_KEPT`]
/// stay.
pub(super) fn trim_copies(dir: &Path, kind: &str) -> Result<(), String> {
    let mut old: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(kind) && n.ends_with(".db"))
        })
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(BACKUPS_KEPT);
    for p in old.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

/// [`open_at`] where it may wait (another process holding the file: the busy retry, a
/// migration's write lock): on an async worker of a multi-threaded runtime, the worker's other
/// tasks move elsewhere meanwhile (`block_in_place`) instead of stalling behind it. The open
/// happens once, at start, but a request may be the first to need the store.
fn open_off_the_workers(path: &Path) -> Result<Db, String> {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(RuntimeFlavor::MultiThread) => tokio::task::block_in_place(|| open_at(path)),
        _ => open_at(path),
    }
}

/// What is done with a thing just written, before it is kept: written and this are kept together,
/// or neither is.
pub type AndThen<'a, T> = &'a dyn Fn(&Connection, &T) -> rusqlite::Result<Result<(), String>>;

/// For [`AndThen`]: nothing more.
pub fn no_more<T>(_: &Connection, _: &T) -> rusqlite::Result<Result<(), String>> {
    Ok(Ok(()))
}

/// Several statements as one: a transaction that takes the write lock at its start, so what it
/// reads first is still so when it writes. Dropped before its commit, nothing of it is kept.
pub fn begin(c: &Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)
}

pub fn with<T>(f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T, String> {
    let mut guard = DB.lock().unwrap_or_else(|e| e.into_inner());
    let want = store_path();
    if guard.as_ref().map(|d| d.path != want).unwrap_or(true) {
        *guard = Some(open_off_the_workers(&want)?);
    }
    let db = guard.as_mut().expect("opened above");
    f(&mut db.conn).map_err(|e| e.to_string())
}

/// Use the store at `path` from now on: tests, each with its own file.
#[cfg(test)]
pub fn use_at(path: &Path) -> Result<(), String> {
    // the store's lock is held while the path changes, so a `with` on another thread opens the
    // new file only after this has (never a second connection migrating it at the same time)
    let mut db = DB.lock().unwrap_or_else(|e| e.into_inner());
    *TEST_PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(path.to_path_buf());
    *db = Some(open_at(path)?);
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
    fn connections_opening_a_new_store_at_once_each_bring_it_up_to_date_once() {
        // Arrange: one new store, opened by several connections at the same moment, as two
        // Conduit processes starting together (or during an upgrade) would
        let p = crate::server::scratch::Scratch::new("conduit-migrate", ".db");
        let start = std::sync::Arc::new(std::sync::Barrier::new(6));
        // Act
        let opened: Vec<Result<Db, String>> = (0..6)
            .map(|_| {
                let (p, start) = (p.to_path_buf(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    open_at(&p)
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect();
        // Assert: none failed on a step another had run, and the store is at the last version
        for o in &opened {
            assert!(o.is_ok(), "{:?}", o.as_ref().err());
        }
        let c = Connection::open(&*p).unwrap();
        let v: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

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

    /// A store as an unreleased build left it at version 14: its index kept by triggers calling
    /// `fts_text()`, a function only that build registered (its rows' copy in the index left out
    /// here: SQLite checks a trigger's functions only when it runs).
    const OLD_14: &str = r#"
    DROP TRIGGER tasks_ai; DROP TRIGGER tasks_ad; DROP TRIGGER tasks_au; DROP TABLE tasks_fts;
    CREATE VIRTUAL TABLE tasks_fts USING fts5(title, details, resolution);
    CREATE TRIGGER tasks_ai AFTER INSERT ON tasks BEGIN
        INSERT INTO tasks_fts(rowid, title, details, resolution) VALUES (new.rowid, fts_text(new.title), fts_text(new.details), fts_text(new.resolution));
    END;
    CREATE TRIGGER tasks_ad AFTER DELETE ON tasks BEGIN DELETE FROM tasks_fts WHERE rowid = old.rowid; END;
    CREATE TRIGGER tasks_au AFTER UPDATE OF title, details, resolution ON tasks BEGIN
        DELETE FROM tasks_fts WHERE rowid = old.rowid;
        INSERT INTO tasks_fts(rowid, title, details, resolution) VALUES (new.rowid, fts_text(new.title), fts_text(new.details), fts_text(new.resolution));
    END;
    DROP TRIGGER skills_ai; DROP TRIGGER skills_ad; DROP TRIGGER skills_au; DROP TABLE skills_fts;
    CREATE VIRTUAL TABLE skills_fts USING fts5(name, description, body);
    CREATE TRIGGER skills_ai AFTER INSERT ON skills BEGIN
        INSERT INTO skills_fts(rowid, name, description, body) VALUES (new.rowid, fts_text(new.name), fts_text(new.description), fts_text(new.body));
    END;
    CREATE TRIGGER skills_ad AFTER DELETE ON skills BEGIN DELETE FROM skills_fts WHERE rowid = old.rowid; END;
    DROP TRIGGER notes_ai; DROP TRIGGER notes_ad; DROP TRIGGER notes_au; DROP TABLE notes_fts;
    CREATE VIRTUAL TABLE notes_fts USING fts5(title, body, answer);
    CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, fts_text(new.title), fts_text(new.body), fts_text(new.answer));
    END;
    CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN DELETE FROM notes_fts WHERE rowid = old.rowid; END;
    CREATE TRIGGER notes_au AFTER UPDATE OF title, body, answer ON notes BEGIN
        DELETE FROM notes_fts WHERE rowid = old.rowid;
        INSERT INTO notes_fts(rowid, title, body, answer) VALUES (new.rowid, fts_text(new.title), fts_text(new.body), fts_text(new.answer));
    END;
    "#;

    /// A store brought to `version` by the migrations before it.
    fn store_at(version: usize) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..version] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", version as i64)
            .unwrap();
        register_functions(&c).unwrap();
        c
    }

    /// Writes and searches as a program other than Conduit would make them: plain SQL, no
    /// function of Conduit's, on every table that has an index.
    fn written_by_another_program(c: &Connection) {
        c.execute_batch(
            "INSERT INTO tasks (id, ref, title, status, created_by, created_at, updated_at) VALUES ('x', 90, 'Rollout stuck 检查支付回调', 'open', 'you', '2026-12-01', '2026-12-01');
             UPDATE tasks SET details = 'pods crash on 退款' WHERE id = 'x';
             INSERT INTO notes (id, ref, kind, title, created_by, created_at, updated_at) VALUES ('n', 90, 'knowledge', 'Ledger lag 对账延迟', 'you', '2026-12-01', '2026-12-01');
             UPDATE notes SET body = 'after pulsar' WHERE id = 'n';
             INSERT INTO skills (id, name, created_at, updated_at) VALUES ('s', 'slow-queries', '2026-12-01', '2026-12-01');
             UPDATE skills SET body = '查慢查询' WHERE id = 's';",
        )
        .unwrap_or_else(|e| panic!("a plain write failed: {e}"));
        let n = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(
            n("SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'crash'"),
            1
        );
        assert_eq!(
            n("SELECT count(*) FROM notes_fts WHERE notes_fts MATCH 'pulsar'"),
            1
        );
        assert_eq!(
            n("SELECT count(*) FROM skills_fts WHERE skills_fts MATCH 'slow'"),
            1
        );
        c.execute_batch("DELETE FROM tasks WHERE id = 'x'; DELETE FROM notes WHERE id = 'n'; DELETE FROM skills WHERE id = 's';")
            .unwrap();
        assert_eq!(
            n("SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'crash'"),
            0
        );
        // the index is whole: FTS5's own check finds nothing out of step
        for t in ["tasks_fts", "notes_fts", "skills_fts"] {
            c.execute(
                &format!("INSERT INTO {t}({t}) VALUES ('integrity-check')"),
                [],
            )
            .unwrap_or_else(|e| panic!("{t}: {e}"));
        }
    }

    #[test]
    fn the_index_needs_no_function_of_conduits_so_other_programs_can_write() {
        // a new store
        let c = store_at(MIGRATIONS.len());
        let uses: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE sql LIKE '%fts_text%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(uses, 0);
        written_by_another_program(&c);
    }

    #[test]
    fn a_store_left_by_the_unreleased_cjk_index_is_put_back_and_writable_again() {
        // Arrange: version 14 as the unreleased build made it, with a row in each table
        let c = store_at(13);
        c.execute("INSERT INTO tasks (id, ref, title, status, created_by, created_at, updated_at) VALUES ('t', 1, '检查支付回调 checkout', 'open', 'you', '2026-12-01', '2026-12-01')", []).unwrap();
        c.execute_batch(OLD_14).unwrap();
        c.pragma_update(None, "user_version", 14).unwrap();
        // without the function, as any other program (or this build) has it: every write failed
        let e = c
            .execute("UPDATE tasks SET title = 'x' WHERE id = 't'", [])
            .unwrap_err();
        assert!(e.to_string().contains("fts_text"), "{e}");
        // Act
        migrate(&c).unwrap();
        // Assert: the kept row is found again, and plain writes work
        let n: i64 = c
            .query_row(
                "SELECT count(*) FROM tasks_fts WHERE tasks_fts MATCH 'checkout'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "kept rows are indexed again");
        written_by_another_program(&c);
    }

    #[test]
    fn a_store_from_before_finds_its_chinese_by_any_characters_side_by_side() {
        let c = store_at(13);
        c.execute("INSERT INTO tasks (id, ref, title, status, created_by, created_at, updated_at) VALUES ('t', 1, '检查支付回调', 'open', 'you', '2026-12-01', '2026-12-01')", []).unwrap();
        migrate(&c).unwrap();
        let hit = |q: &str| -> i64 {
            let (cond, words) =
                crate::server::ai::panel::tasks::cjk_filter(q, &["title", "details", "resolution"])
                    .unwrap();
            c.query_row(
                &format!("SELECT count(*) FROM tasks WHERE {cond}"),
                rusqlite::params_from_iter(words),
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(hit("支付"), 1);
        assert_eq!(hit("付回调"), 1);
        assert_eq!(hit("回"), 1, "one character too");
        assert_eq!(hit("支付 回调"), 1);
        assert_eq!(hit("退款"), 0);
        c.execute("UPDATE tasks SET title = '退款' WHERE id = 't'", [])
            .unwrap();
        assert_eq!(hit("支付"), 0, "and follow an edit");
    }

    #[test]
    fn bringing_a_large_store_up_to_date_holds_the_write_lock_only_briefly() {
        // Arrange: 10,000 tasks and 10,000 notes, CJK and Latin, as a long-used store has
        let c = store_at(13);
        c.execute_batch("BEGIN").unwrap();
        for i in 0..10_000 {
            c.execute(
                "INSERT INTO tasks (id, ref, title, details, status, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, 'open', 'you', '2026-12-01', '2026-12-01')",
                rusqlite::params![format!("t{i}"), i, format!("检查支付回调 rollout {i}"), "pods in a crash loop after the deploy; 对账延迟 ".repeat(8)],
            )
            .unwrap();
            c.execute(
                "INSERT INTO notes (id, ref, kind, title, body, created_by, created_at, updated_at) VALUES (?1, ?2, 'knowledge', ?3, ?4, 'you', '2026-12-01', '2026-12-01')",
                rusqlite::params![format!("n{i}"), i, format!("Ledger lag {i}"), "reconciliation runs after pulsar, so lag rises first ".repeat(8)],
            )
            .unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
        // Act: timed by this thread's CPU time, not the clock, so tests and builds running beside
        // it (they share the CPU) do not fail it; the work is all on this thread
        let cpu = || {
            let mut t = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: a valid timespec to fill, for a clock every supported system has
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
            std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
        };
        let (started, wall) = (cpu(), std::time::Instant::now());
        migrate(&c).unwrap();
        let took = cpu() - started;
        // Assert: well inside the 5 s another Conduit process waits for the lock before it fails
        eprintln!(
            "migrations 14-17 over 10k tasks and 10k notes: {took:?} CPU, {:?} wall",
            wall.elapsed()
        );
        assert!(took < std::time::Duration::from_millis(2500), "{took:?}");
    }

    #[test]
    fn an_older_store_is_kept_as_it_was_before_it_is_upgraded() {
        // Arrange: a store of the version before this one, with something in it
        let dir = std::env::temp_dir().join(format!("conduit-upgrade-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("new")).unwrap();
        let path = dir.join("s.db");
        let old = MIGRATIONS.len() - 1;
        {
            let c = Connection::open(&path).unwrap();
            MIGRATIONS[..old].iter().for_each(|m| c.execute_batch(m).unwrap());
            c.pragma_update(None, "user_version", old as i64).unwrap();
            c.execute("INSERT INTO topics (id, name, created_at) VALUES ('t', 'kept', '2026-12-01')", []).unwrap();
        }
        // Act
        drop(open_at(&path).unwrap());
        // Assert: the copy is of the old version and whole, and a store already new gets none
        let kept: Vec<_> = std::fs::read_dir(dir.join("backups")).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(kept.len(), 1, "one copy, nothing half written: {kept:?}");
        assert!(kept[0].file_name().unwrap().to_string_lossy().starts_with(&format!("before-{}-", MIGRATIONS.len())));
        let c = Connection::open(&kept[0]).unwrap();
        assert_eq!(c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), old as i64);
        assert_eq!(c.query_row("SELECT count(*) FROM topics WHERE name = 'kept'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(open_at(&dir.join("new/s.db")).unwrap());
        assert!(!dir.join("new/backups").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_store_is_copied_once_a_day_and_only_the_latest_week_is_kept() {
        let _g = super::super::tasks::tests::fresh();
        // a folder of its own: beside the other tests' stores, a copy one of them makes counts too
        let home = crate::server::scratch::Scratch::new("conduit-daily", "");
        std::fs::create_dir_all(&*home).unwrap();
        use_at(&home.join("s.db")).unwrap();
        let dir = home.join("backups");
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
        super::super::tasks::create(
            &serde_json::from_value(serde_json::json!({ "title": "kept in the copy" })).unwrap(),
            &super::super::Actor::You,
        )
        .unwrap();
        // one cut short earlier today (Conduit was closed meanwhile) is no copy: made again
        let today = chrono::Local::now().format("%Y-%m-%d");
        let part = store_path().with_file_name("backups").join(format!("conduit-ai-{today}.part"));
        std::fs::create_dir_all(part.parent().unwrap()).unwrap();
        std::fs::write(&part, "half").unwrap();
        let made = back_up_daily().unwrap().expect("made today");
        assert!(!part.exists(), "the copy is written beside its name, then given it");
        assert!(back_up_daily().unwrap().is_none(), "once a day");
        let copy = Connection::open(&made).unwrap();
        let n: i64 = copy
            .query_row("SELECT count(*) FROM topics WHERE name = 'kept'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1, "a whole copy");
        // its search indexes agree with its own rows (a VACUUM may number rows anew)
        for t in ["tasks_fts", "notes_fts", "skills_fts"] {
            copy.execute(
                &format!("INSERT INTO {t}({t}) VALUES ('integrity-check')"),
                [],
            )
            .unwrap_or_else(|e| panic!("{t}: {e}"));
        }
        let left = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(left, BACKUPS_KEPT);
        assert!(made.exists(), "today's is among those kept");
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
    fn the_store_opens_from_an_async_worker_of_either_runtime() {
        // multi-threaded (the app, `serve`): the wait moves off the worker; current-thread (where
        // `block_in_place` would panic): opened as it is
        for multi in [true, false] {
            let p = temp();
            let rt = if multi {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .build()
            } else {
                tokio::runtime::Builder::new_current_thread().build()
            }
            .unwrap();
            let opened = rt.block_on(async {
                let p = p.to_path_buf();
                tokio::spawn(async move { open_off_the_workers(&p).map(|_| ()) })
                    .await
                    .unwrap()
            });
            assert!(opened.is_ok(), "{multi}: {opened:?}");
        }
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
