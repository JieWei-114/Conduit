//! Sessions and activity: each assistant connection, every tool call it made (arguments and a
//! summary of the answer, as masked as what the assistant saw), how long each took and how much
//! it sent, and usage per minute for the user to watch. A session ends when its connection goes,
//! or when the user ends it. Kept for the days the rules say.

use axum::{
    extract::{Path, Query},
    routing, Json, Router,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use super::changed;
use super::db::{self, new_id, now};
use crate::server::answer;

/// The most of a call's arguments and answer kept, each.
const KEEP_TEXT: usize = 8 * 1024;

pub fn start(client: &str, token_id: Option<&str>, agent: Option<&str>) -> Result<String, String> {
    let id = new_id();
    db::with(|c| {
        let agent_id: Option<String> = match agent {
            Some(a) => c
                .query_row(
                    "SELECT id FROM agents WHERE name = ?1 COLLATE NOCASE",
                    [a],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        c.execute(
            "INSERT INTO sessions (id, client, token_id, agent_id, started_at, owner_pid, owner_seen, tasks) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5, '')",
            params![id, client.chars().take(120).collect::<String>(), token_id, agent_id, now(), std::process::id()],
        )
    })?;
    eprintln!("ai panel: session {id} started ({client})");
    changed("sessions");
    Ok(id)
}

/// Name the client once it has said who it is (it says so after the session starts).
pub fn set_client(id: &str, client: &str) {
    let _ = db::with(|c| {
        c.execute(
            "UPDATE sessions SET client = ?1 WHERE id = ?2 AND client = ''",
            params![client.chars().take(120).collect::<String>(), id],
        )
    });
}

/// The folder the session's client works in (a project's), as the client said: its name, and
/// its path when the client gave one (a hook names the session's project by its path).
pub fn set_project(id: &str, project: &str, path: Option<&str>) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET project = ?1, project_path = coalesce(?2, project_path) WHERE id = ?3",
            params![project.chars().take(120).collect::<String>(), path, id],
        )
    });
    if r.is_ok() {
        changed("sessions");
    }
}

/// The topic the session took up last (its briefing's). A task it was on in another topic is
/// no longer the one it is on.
pub fn set_topic(id: &str, topic: &str) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET topic = ?1, task_id = CASE WHEN (SELECT p.name FROM tasks t JOIN topics p ON p.id = t.topic_id WHERE t.id = sessions.task_id) = ?1 COLLATE NOCASE THEN task_id END WHERE id = ?2",
            params![topic.chars().take(120).collect::<String>(), id],
        )
    });
    if r.is_ok() {
        changed("sessions");
    }
}

/// The task session `id` is on from now on (picked with briefing or continue, or started or
/// handed off), and its topic with it: later calls default to it, and a line Conduit notes when
/// the session is cut off goes on it.
pub fn pick_task(id: &str, task: &str) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET task_id = ?1, \
             topic = coalesce((SELECT p.name FROM tasks t JOIN topics p ON p.id = t.topic_id WHERE t.id = ?1), topic) \
             WHERE id = ?2 AND EXISTS (SELECT 1 FROM tasks WHERE id = ?1)",
            params![task, id],
        )
    });
    match r {
        Ok(n) if n > 0 => changed("sessions"),
        Ok(_) => {}
        Err(e) => eprintln!("ai panel: session {id} could not keep the task it is on ({e})"),
    }
}

/// The task (its id) and topic session `id` is on, as it picked them.
pub fn picked(id: &str) -> (Option<String>, Option<String>) {
    db::with(|c| {
        c.query_row(
            "SELECT task_id, nullif(trim(topic), '') FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Whether session `id` is yet to be told what needs a look, now told: once a session, kept in
/// the store so a session that carries on after Conduit restarted is not told again.
pub fn take_look(id: &str) -> bool {
    db::with(|c| {
        c.execute(
            "UPDATE sessions SET looked = 1 WHERE id = ?1 AND looked = 0",
            [id],
        )
    })
    .is_ok_and(|n| n > 0)
}

/// The calls running now, by session: a call is counted in its session only when it is recorded,
/// after it ran, so a session whose first call is still going (a long `watch`, a `read_result`
/// that waits) would read as having made none.
static RUNNING: once_cell::sync::Lazy<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
    once_cell::sync::Lazy::new(Default::default);

/// A call in progress in its session, from before it runs until after it is recorded.
pub struct CallRunning(Option<String>);

impl CallRunning {
    pub fn start(session: Option<&str>) -> Self {
        if let Some(s) = session {
            *RUNNING
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(s.to_string())
                .or_default() += 1;
        }
        CallRunning(session.map(str::to_string))
    }
}

impl Drop for CallRunning {
    fn drop(&mut self) {
        let Some(s) = &self.0 else { return };
        let mut r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = r.get_mut(s) {
            *n -= 1;
            if *n == 0 {
                r.remove(s);
            }
        }
    }
}

pub(crate) fn has_running_call(id: &str) -> bool {
    RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(id)
}

/// Why a session ended: said in the line it leaves on the task it was on when it ended without
/// wrapping up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Its connection closed: the client closed it, or Conduit closed one whose client went away.
    Closed,
    /// Its client went away without saying so: the connection dropped and did not come back.
    Gone,
    /// The user ended it in the AI panel.
    ByUser,
    /// The user deleted it: no line, they want it gone.
    Deleted,
    /// Its token was replaced or revoked.
    Token,
    /// Idle past [`RESUMABLE`]: its assistant did not come back.
    Idle,
    /// Found open by a Conduit starting after one that stopped, its assistant not back.
    LeftOpen,
    /// Its client's process is gone (a hook from a new session in its project found that the
    /// process its connection named no longer runs).
    Exited,
    /// Its connection kept no stream open (a client that only posts) and nothing came from it
    /// for [`QUIET`]: killed, as far as anything can tell. Taken back if it calls again.
    Quiet,
    /// Its client's hook said the conversation ended (its key names it: see `conversations`).
    /// Taken back only by that key (a resumed conversation), never by a call without it.
    ClientEnded,
}

impl Ended {
    /// In the words of the line it leaves ("Interrupted at … (<these>) while …").
    fn words(self) -> &'static str {
        match self {
            Ended::Closed => "the connection closed",
            Ended::Gone => "its client went away: the connection dropped",
            Ended::ByUser => "the user ended the session",
            Ended::Deleted => "the session was deleted",
            Ended::Token => "its token was replaced",
            Ended::Idle => "idle for 8 hours",
            Ended::LeftOpen => "Conduit had stopped and it did not come back",
            Ended::Exited => "its client had exited",
            Ended::Quiet => "its client kept no stream open and went quiet for 30 minutes",
            Ended::ClientEnded => "its client ended the conversation",
        }
    }

    /// As kept with the session (`ended_why`).
    fn code(self) -> &'static str {
        match self {
            Ended::Closed => "closed",
            Ended::Gone => "gone",
            Ended::ByUser => "by_user",
            Ended::Deleted => "deleted",
            Ended::Token => "token",
            Ended::Idle => "idle",
            Ended::LeftOpen => "left_open",
            Ended::Exited => "exited",
            Ended::Quiet => "quiet",
            Ended::ClientEnded => "client_ended",
        }
    }
}

/// The ends Conduit decided on its own (the user did not end it, nor did its token go): a client
/// that calls again in such a session is taken back (see [`reopen`]) rather than refused.
const CONDUIT_ENDED: &str = "'closed','gone','idle','left_open','exited','quiet'";

/// How long a connection that keeps no stream open may stay quiet before its sessions end as
/// [`Ended::Quiet`]: such a client cannot be told gone any other way. Short of the idle limit, so
/// one that was killed is not shown connected for hours; long enough for an assistant waiting on
/// its user.
pub const QUIET: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// End a session (its connection went): see [`end_as`]. The tests' shorthand.
#[cfg(test)]
pub fn end(id: &str) -> Result<bool, String> {
    end_as(id, Ended::Closed)
}

/// End a session for `why`: its tools refuse from then on. One that made no call at all (a
/// client's probe connection beside the one it works in) is not kept: it would only stand in the
/// list as a second, empty row. One whose first call is still running is kept: that call is
/// recorded in it when it ends. One that ends without wrapping up (no summary or look back after
/// its last change) leaves a line on the task it was on: when, why, and what it was doing.
pub fn end_as(id: &str, why: Ended) -> Result<bool, String> {
    let (n, marked) = db::with(|c| {
        // read under the store's lock, as a call's record is written: a call counted after this
        // finds its session ended (and refuses), one counted before keeps the session
        let busy = has_running_call(id);
        // ended by the user (or its token, or deleted), its connection resumes nothing: a client
        // that comes back starts anew. One Conduit ended on its own keeps what its connection said
        // when it connected: while ended it resumes nothing either (see `mcp::KeptConnections`),
        // but a client that calls again takes it back (`reopen`), and its connection then outlives
        // the next restart of Conduit as before
        if !CONDUIT_ENDED.contains(&format!("'{}'", why.code())) {
            c.execute("DELETE FROM mcp_sessions WHERE session_id = ?1", [id])?;
        }
        let n = c.execute(
            "UPDATE sessions SET ended_at = ?1, ended_why = ?3 WHERE id = ?2 AND ended_at IS NULL",
            params![now(), id, why.code()],
        )?;
        let mut marked = vec![];
        if n > 0 && why != Ended::Deleted && !wrapped_up_in(c, id)? {
            marked = mark_in(c, id, "interrupted", why.words())?;
        }
        if n > 0 && !busy {
            c.execute("DELETE FROM sessions WHERE id = ?1 AND calls = 0", [id])?;
        }
        Ok((n, marked))
    })?;
    if n > 0 {
        eprintln!("ai panel: session {id} ended ({})", why.words());
        changed("sessions");
    }
    if !marked.is_empty() {
        eprintln!(
            "ai panel: session {id} was cut off; noted on {}",
            marked.join(", ")
        );
        changed("tasks");
    }
    Ok(n > 0)
}

/// Whether session `id` wrapped up: its last call that changed something wrote the summary or
/// the look back (wrap-up's last steps). A session that went on working after it did not.
pub(crate) fn wrapped_up_in(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<bool> {
    let changing = CHANGING_TOOLS
        .iter()
        .map(|t| format!("'{t}'"))
        .collect::<Vec<_>>()
        .join(",");
    let last: Option<String> = c
        .query_row(
            &format!(
                "SELECT tool FROM calls WHERE session_id = ?1 AND ok = 1 \
                 AND (tool IN ({changing}) OR tool LIKE '%\\_prepare' ESCAPE '\\') ORDER BY id DESC LIMIT 1"
            ),
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(matches!(
        last.as_deref(),
        Some("summary_write" | "session_review")
    ))
}

/// The tasks in progress session `id` was on, by id: the one it picked first, then those it
/// wrote (task_add, task_update), in the order it wrote them.
fn its_tasks_in(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let Some((picked, wrote)) = c
        .query_row(
            "SELECT task_id, tasks FROM sessions WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(vec![]);
    };
    let mut ids: Vec<String> = picked.into_iter().collect();
    for r in wrote.unwrap_or_default().split(',') {
        let Some(n) = super::ref_digits(r.trim(), 'T') else {
            continue;
        };
        if let Some(t) = c
            .query_row("SELECT id FROM tasks WHERE ref = ?1", [n], |r| {
                r.get::<_, String>(0)
            })
            .optional()?
        {
            if !ids.contains(&t) {
                ids.push(t);
            }
        }
    }
    let mut open = vec![];
    for t in ids {
        let status: Option<String> = c
            .query_row("SELECT status FROM tasks WHERE id = ?1", [&t], |r| r.get(0))
            .optional()?;
        if status.as_deref() == Some("in_progress") {
            open.push(t);
        }
    }
    Ok(open)
}

/// A time as the user's clock reads it, to the minute ("2026-12-14 09:23 +08:00").
fn local_minute(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M %:z")
                .to_string()
        })
        .unwrap_or_else(|_| iso.to_string())
}

/// Note on the tasks in progress session `id` was on that it stopped (`kind`: interrupted,
/// ended, compact, cleared), `why`, and what it was doing: its last call. Once for the calls
/// it made: a line already covers them when nothing was called since (a compact, then the
/// connection closing). The tasks noted, by number.
pub(crate) fn mark_in(
    c: &rusqlite::Connection,
    id: &str,
    kind: &str,
    why: &str,
) -> rusqlite::Result<Vec<String>> {
    let last: Option<(i64, String, String, String)> = c
        .query_row(
            "SELECT id, at, tool, summary FROM calls WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((call, at, tool, summary)) = last else {
        return Ok(vec![]);
    };
    let marked: i64 = c.query_row(
        "SELECT marked_call FROM sessions WHERE id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if call <= marked {
        return Ok(vec![]);
    }
    let tasks = its_tasks_in(c, id)?;
    if tasks.is_empty() {
        return Ok(vec![]);
    }
    // an interruption is dated by the last call (when the work stopped); the others by now
    let (label, when) = match kind {
        "interrupted" => ("Interrupted", at.clone()),
        "compact" => ("Context compacted", now()),
        "cleared" => ("Context cleared", now()),
        _ => ("Session ended", now()),
    };
    let doing = super::clip(summary.trim(), 160);
    let text = if doing.is_empty() || doing == format!("Called {tool}") {
        format!("{label} at {} ({why}) while {tool}", local_minute(&when))
    } else {
        format!(
            "{label} at {} ({why}) while {tool}: {doing}",
            local_minute(&when)
        )
    };
    let mut refs = vec![];
    for t in &tasks {
        super::tasks::note_handoff_in(c, t, kind, &text, Some(id))?;
        if let Some(n) = c
            .query_row("SELECT ref FROM tasks WHERE id = ?1", [t], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()?
            .flatten()
        {
            refs.push(format!("T{n}"));
        }
    }
    c.execute(
        "UPDATE sessions SET marked_call = ?1 WHERE id = ?2",
        params![call, id],
    )?;
    Ok(refs)
}

/// End every running session made with a token (`None`: the default token) that was just
/// replaced or revoked: its client is refused from now on, so it is not shown working, nor as
/// connected now, until it connects again with the new one. How many ended.
pub fn end_of_token(token_id: Option<&str>) -> usize {
    let ids: Vec<String> = db::with(|c| {
        c.prepare("SELECT id FROM sessions WHERE ended_at IS NULL AND token_id IS ?1")?
            .query_map([token_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()
    })
    .unwrap_or_default();
    ids.iter()
        .filter(|id| end_as(id, Ended::Token).unwrap_or(false))
        .count()
}

/// How long a session waits, with no call, for its assistant to come back (after Conduit
/// restarted, or a connection idle as long as rmcp keeps one).
const RESUMABLE: std::time::Duration = std::time::Duration::from_secs(8 * 3600);

/// Conduit is quitting: its sessions stay open, for their assistants to carry on with once it is
/// back (a connection going as Conduit quits does not end its session).
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn leave_for_restart() {
    QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn quitting() -> bool {
    QUITTING.load(std::sync::atomic::Ordering::SeqCst)
}

/// When `id` was last in use: its last call, or its start.
fn last_active(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<String> {
    c.query_row(
        "SELECT coalesce((SELECT max(at) FROM calls WHERE session_id = ?1), started_at) FROM sessions WHERE id = ?1",
        [id],
        |r| r.get(0),
    )
}

fn idle_since() -> String {
    (chrono::Utc::now() - chrono::Duration::from_std(RESUMABLE).expect("fits"))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The open session the connection `mcp` is, if it has one.
pub fn of_connection(mcp: &str) -> Option<String> {
    db::with(|c| {
        c.query_row(
            "SELECT m.session_id FROM mcp_sessions m JOIN sessions s ON s.id = m.session_id WHERE m.id = ?1 AND s.ended_at IS NULL",
            [mcp],
            |r| r.get(0),
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// The connection `mcp` is session `id` (from its first call).
pub fn link_connection(mcp: &str, id: &str) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE mcp_sessions SET session_id = ?1 WHERE id = ?2",
            params![id, mcp],
        )
    });
    if let Err(e) = r {
        eprintln!("ai panel: connection {mcp} was not tied to session {id} ({e})");
    }
}

/// This Conduit's sessions no connection holds, idle past [`RESUMABLE`]: their assistant did
/// not come back, so they end.
pub fn end_idle(held: &std::collections::HashSet<String>) {
    let since = idle_since();
    let mine: Vec<String> = db::with(|c| {
        let ids: Vec<String> = c
            .prepare("SELECT id FROM sessions WHERE owner_pid = ?1 AND ended_at IS NULL")?
            .query_map([std::process::id()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut idle = vec![];
        for id in ids {
            if !held.contains(&id) && last_active(c, &id)? < since {
                idle.push(id);
            }
        }
        Ok(idle)
    })
    .unwrap_or_default();
    for id in mine {
        if let Err(e) = end_as(&id, Ended::Idle) {
            eprintln!("ai panel: idle session {id} was not ended ({e})");
        }
    }
}

/// The tools that change something (besides every `*_prepare`): what a session did on a task is
/// these, not what it read.
const CHANGING_TOOLS: &[&str] = &[
    "task_add",
    "task_update",
    "task_delete",
    "note_add",
    "note_update",
    "note_delete",
    "ask",
    "inbox_withdraw",
    "summary_write",
    "session_review",
    "skill_propose",
    "skill_test_add",
    "media_prepare",
    "flag_fields",
    "recipe_run",
    "run_command",
];

/// The latest calls that named one of `needles` (a task's number or id) in what they were given
/// and changed something, newest first, at most `n`: what the sessions before did on it, for the
/// one picking it up. A read (task_list, get) or a call that failed did nothing to it.
pub fn calls_about(needles: &[&str], n: usize) -> Result<Vec<Value>, String> {
    let needles: Vec<String> = needles
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("%\"{s}\"%"))
        .collect();
    if needles.is_empty() {
        return Ok(vec![]);
    }
    db::with(|c| {
        let wh = vec!["k.args LIKE ?"; needles.len()].join(" OR ");
        let changing = CHANGING_TOOLS
            .iter()
            .map(|t| format!("'{t}'"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT k.at, k.tool, k.summary, s.client FROM calls k LEFT JOIN sessions s ON s.id = k.session_id \
             WHERE ({wh}) AND k.ok = 1 AND (k.tool IN ({changing}) OR k.tool LIKE '%\\_prepare' ESCAPE '\\') \
             ORDER BY k.id DESC LIMIT {n}"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(needles.iter()), |r| {
                Ok(json!({ "at": r.get::<_, String>(0)?, "tool": r.get::<_, String>(1)?, "what": r.get::<_, String>(2)?, "by": r.get::<_, Option<String>>(3)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// How often a running Conduit says its sessions are still its own.
pub const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(60);

/// This process's open sessions: still running (see `end_left_open`).
pub fn heartbeat() {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET owner_seen = ?1 WHERE owner_pid = ?2 AND ended_at IS NULL",
            params![now(), std::process::id()],
        )
    });
    if let Err(e) = r {
        eprintln!("ai panel: sessions could not be marked running ({e})");
    }
}

/// Sessions a Conduit that stopped left open: ended now. A session of another Conduit still
/// running on the same store (the app and a development server) is left to it: its process is
/// there and said so within the last three heartbeats (a pid alone may belong to another
/// program by now).
pub fn end_left_open() -> Result<usize, String> {
    // what the connections of sessions that ended long ago said: none of them comes back now
    db::with(|c| {
        c.execute(
            "DELETE FROM mcp_sessions WHERE session_id IN \
             (SELECT id FROM sessions WHERE ended_at IS NOT NULL AND ended_at < ?1)",
            [idle_since()],
        )
    })?;
    let open: Vec<(String, Option<u32>, Option<String>)> = db::with(|c| {
        let mut st =
            c.prepare("SELECT id, owner_pid, owner_seen FROM sessions WHERE ended_at IS NULL")?;
        let ids = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    })?;
    let lately = (chrono::Utc::now() - chrono::Duration::from_std(HEARTBEAT * 3).expect("fits"))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let me = std::process::id();
    let left: Vec<String> = open
        .into_iter()
        .filter(|(_, pid, seen)| {
            let elsewhere = pid.is_some_and(|p| p != me && running(p));
            !(elsewhere && seen.as_deref().is_some_and(|s| s >= lately.as_str()))
        })
        .map(|(id, _, _)| id)
        .collect();
    // one its assistant may still come back to (Conduit restarted under it) is this Conduit's
    // now; the rest end
    let since = idle_since();
    let mut ended = 0;
    for id in &left {
        let resumable = db::with(|c| {
            let linked: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM mcp_sessions WHERE session_id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            Ok(linked && last_active(c, id)? >= since)
        })?;
        if resumable {
            db::with(|c| {
                c.execute(
                    "UPDATE sessions SET owner_pid = ?1, owner_seen = ?2 WHERE id = ?3",
                    params![std::process::id(), now(), id],
                )
            })?;
        } else {
            end_as(id, Ended::LeftOpen)?;
            ended += 1;
        }
    }
    Ok(ended)
}

/// Whether another Conduit, process `pid`, runs on this store now: the process is there and its
/// sessions said so within the last three heartbeats (a pid alone may be another program's by
/// now, as after a restart).
pub fn other_conduit_running(c: &rusqlite::Connection, pid: u32) -> rusqlite::Result<bool> {
    if pid == std::process::id() || !running(pid) {
        return Ok(false);
    }
    let lately = (chrono::Utc::now() - chrono::Duration::from_std(HEARTBEAT * 3).expect("fits"))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE owner_pid = ?1 AND ended_at IS NULL AND owner_seen >= ?2)",
        params![pid, lately],
        |r| r.get(0),
    )
}

/// Whether process `pid` is running (one of another account counts: it exists).
pub(crate) fn running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(p) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 checks that the process exists and sends nothing
        let r = unsafe { libc::kill(p, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Why a call in session `id` is refused, if it is: the user paused, ended (or deleted) it, its
/// token went, Conduit ended it (a connection calling in it is taken back first, see [`reopen`]),
/// or the store could not be read to tell. Each says which.
pub fn refusal(id: &str) -> Option<String> {
    let state = db::with(|c| {
        c.query_row(
            "SELECT ended_at IS NOT NULL, paused != 0 FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()
    });
    match state {
        Ok(Some((false, false))) => None,
        Ok(Some((false, true))) => Some("the user paused this session in Conduit (AI panel, Sessions): stop, and tell the user you are waiting for them to resume it".into()),
        Ok(Some((true, _))) if ended_why(id).as_deref() == Some("token") => Some("this session's token was replaced or revoked in Conduit (AI panel, Rules): connect again with the new one to go on".into()),
        Ok(Some((true, _)))
            if ended_why(id)
                .is_some_and(|w| CONDUIT_ENDED.contains(&format!("'{w}'"))) =>
        {
            Some("Conduit ended this session (its client looked gone): start a new one to go on".into())
        }
        Ok(Some((true, _))) if ended_why(id).as_deref() == Some("client_ended") => Some("this conversation ended (its client said so): start a new one, with a briefing, to go on".into()),
        Ok(_) => Some("the user ended this session in Conduit (AI panel, Sessions): start a new one to go on".into()),
        Err(e) => Some(format!("Conduit could not read its AI panel store to check this session ({e}); try again in a moment")),
    }
}

/// Why session `id` ended, as kept (`Ended::code`); none while it runs, or for one ended before
/// the reason was kept.
pub(crate) fn ended_why(id: &str) -> Option<String> {
    db::with(|c| {
        c.query_row("SELECT ended_why FROM sessions WHERE id = ?1", [id], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()
    })
    .ok()
    .flatten()
    .flatten()
}

/// Session `id`, which Conduit ended on its own (see [`CONDUIT_ENDED`]), running again: its
/// client is calling in it, so it was there after all. One the user ended, or whose token went,
/// stays ended. Whether it was taken back.
pub fn reopen(id: &str) -> bool {
    let n = db::with(|c| {
        c.execute(
            &format!(
                "UPDATE sessions SET ended_at = NULL, ended_why = NULL, owner_pid = ?2, owner_seen = ?3 \
                 WHERE id = ?1 AND ended_at IS NOT NULL AND ended_why IN ({CONDUIT_ENDED})"
            ),
            params![id, std::process::id(), now()],
        )
    })
    .unwrap_or(0);
    if n > 0 {
        eprintln!(
            "ai panel: session {id} was ended by Conduit but its client called again; taken back"
        );
        changed("sessions");
    }
    n > 0
}

/// Session `id`, whose client's hook said its conversation ended, running again: the
/// conversation was resumed and named by its key. Only that: a call without the key never takes
/// it back (see `mcp`). Whether it was.
pub fn reopen_resumed(id: &str) -> bool {
    let n = db::with(|c| {
        c.execute(
            "UPDATE sessions SET ended_at = NULL, ended_why = NULL, owner_pid = ?2, owner_seen = ?3 \
             WHERE id = ?1 AND ended_why = 'client_ended'",
            params![id, std::process::id(), now()],
        )
    })
    .unwrap_or(0);
    if n > 0 {
        eprintln!("ai panel: session {id} was resumed by its conversation's key; taken back");
        changed("sessions");
    }
    n > 0 || reopen(id)
}

/// Session `id` reads as the project in `folder` (a hook's, or what its briefing said), unless it
/// has one already (its client's roots said it).
pub fn give_project(id: &str, folder: &str) {
    if project_of(id).0.is_some() {
        return;
    }
    let p = super::continuity::Project::of(Some(folder), None);
    if let (Some(name), Some(path)) = (p.name, p.path) {
        set_project(id, &name, Some(&path));
    }
}

/// The project session `id` reads as: its name and folder, as its client or a hook said.
pub fn project_of(id: &str) -> (Option<String>, Option<String>) {
    db::with(|c| {
        c.query_row(
            "SELECT nullif(trim(project), ''), project_path FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// The client process (its pid, as its connection named it) session `id` runs in.
pub fn set_client_pid(id: &str, pid: u32) {
    if let Err(e) = db::with(|c| {
        c.execute(
            "UPDATE sessions SET client_pid = ?1 WHERE id = ?2",
            params![pid, id],
        )
    }) {
        eprintln!("ai panel: session {id} could not keep its client's process ({e})");
    }
}

/// The open session a client process (`pid`, with token `token_id`; `None`: the default token)
/// was in before its connection was replaced (Conduit restarted and the client connected anew,
/// or it reconnected): no connection holds it now (`held`), so it is that process's to carry on
/// with. The latest active, if there are several.
pub fn of_client(
    pid: u32,
    token_id: Option<&str>,
    held: &std::collections::HashSet<String>,
) -> Option<String> {
    let ids: Vec<String> = db::with(|c| {
        c.prepare(
            "SELECT id FROM sessions WHERE ended_at IS NULL AND client_pid = ?1 AND token_id IS ?2 \
             ORDER BY coalesce(last_at, started_at) DESC",
        )?
        .query_map(params![pid, token_id], |r| r.get(0))?
        .collect()
    })
    .unwrap_or_default();
    ids.into_iter().find(|id| !held.contains(id))
}

/// When session `id` was last in use: its last call, or its start.
pub fn last_active_at(id: &str) -> Option<String> {
    db::with(|c| last_active(c, id).optional()).ok().flatten()
}

/// How many calls session `id` made.
pub fn call_count(id: &str) -> i64 {
    db::with(|c| {
        c.query_row("SELECT calls FROM sessions WHERE id = ?1", [id], |r| r.get(0))
            .optional()
    })
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// Whether session `id` is kept (one that ended with no call is not).
pub fn exists(id: &str) -> bool {
    db::with(|c| {
        c.query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
            .optional()
    })
    .is_ok_and(|r| r.is_some())
}

/// Whether the user ended this session (its connection may still be there).
pub fn ended(id: &str) -> bool {
    db::with(|c| {
        c.query_row(
            "SELECT ended_at IS NOT NULL FROM sessions WHERE id = ?1",
            [id],
            |r| r.get::<_, bool>(0),
        )
        .optional()
    })
    // a session deleted while its connection is still there is over too; a store that cannot
    // be read refuses rather than lets through
    .map(|r| r.unwrap_or(true))
    .unwrap_or(true)
}

fn cut(s: &str) -> String {
    if s.len() <= KEEP_TEXT {
        return s.to_string();
    }
    let mut end = KEEP_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes in all)", &s[..end], s.len())
}

/// One tool call, as the assistant made it and as it was answered (both already masked).
pub struct Call<'a> {
    pub session: Option<&'a str>,
    pub tool: &'a str,
    pub agent: Option<&'a str>,
    pub ok: bool,
    pub summary: &'a str,
    pub args: &'a Value,
    pub result: &'a str,
    pub ms: u128,
    pub bytes_out: usize,
}

/// The topic a call was about, for Activity's topic filter: the one it names (`topic`), else the
/// topic of the task or note it names (`id`, `task`, `parent`: T12, N3 or an id), else the topic
/// its session took up last (its briefing's).
fn topic_of(
    c: &rusqlite::Connection,
    args: &Value,
    session: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    let by_name = |name: &str| {
        c.query_row(
            "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
            [name.trim()],
            |r| r.get::<_, String>(0),
        )
        .optional()
    };
    if let Some(t) = args["topic"].as_str().filter(|t| !t.trim().is_empty()) {
        if let Some(id) = by_name(t)? {
            return Ok(Some(id));
        }
    }
    for key in ["id", "task", "parent"] {
        let Some(r) = args[key].as_str().map(str::trim).filter(|r| !r.is_empty()) else {
            continue;
        };
        let (table, n) = match (super::ref_digits(r, 'T'), super::ref_digits(r, 'N')) {
            (Some(n), _) => ("tasks", Some(n)),
            (_, Some(n)) => ("notes", Some(n)),
            _ => ("tasks", None),
        };
        let found = match n {
            Some(n) => c
                .query_row(
                    &format!("SELECT topic_id FROM {table} WHERE ref = ?1"),
                    [n],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?,
            None => c
                .query_row(
                    "SELECT topic_id FROM tasks WHERE id = ?1 UNION ALL SELECT topic_id FROM notes WHERE id = ?1",
                    [r],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?,
        };
        if let Some(Some(id)) = found {
            return Ok(Some(id));
        }
    }
    let last: Option<Option<String>> = match session {
        Some(s) => c
            .query_row("SELECT topic FROM sessions WHERE id = ?1", [s], |r| {
                r.get(0)
            })
            .optional()?,
        None => None,
    };
    match last.flatten() {
        Some(t) => by_name(&t),
        None => Ok(None),
    }
}

pub fn record(call: &Call) {
    let r = db::with(|c| {
        let agent_id: Option<String> = match call.agent {
            Some(a) => c
                .query_row(
                    "SELECT id FROM agents WHERE name = ?1 COLLATE NOCASE",
                    [a],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        // a session ended and dropped as an empty probe while this call was refused: the call
        // is kept, under no session
        let session = match call.session {
            Some(s) => c
                .query_row("SELECT id FROM sessions WHERE id = ?1", [s], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?,
            None => None,
        };
        let session = session.as_deref();
        let topic_id = topic_of(c, call.args, session)?;
        c.execute(
            "INSERT INTO calls (session_id, at, tool, agent_id, ok, summary, args, result, ms, bytes_out, topic_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            // the summary names what the call was about (a task's title): masked like the rest
            params![session, now(), call.tool, agent_id, call.ok as i64, crate::server::ai::mask::mask_text_for_ai(call.summary), cut(&call.args.to_string()), cut(call.result), call.ms as i64, call.bytes_out as i64, topic_id],
        )?;
        if let Some(s) = session {
            c.execute(
                "UPDATE sessions SET calls = calls + 1, bytes_out = bytes_out + ?1, last_at = ?3, first_topic_id = coalesce(first_topic_id, ?4) WHERE id = ?2",
                params![call.bytes_out as i64, s, now(), topic_id],
            )?;
            if call.ok && matches!(call.tool, "task_add" | "task_update") {
                add_tasks(c, s, &tasks_written(call.result))?;
            }
        }
        Ok(())
    });
    if let Err(e) = r {
        eprintln!(
            "ai panel: a call to {} could not be recorded ({e})",
            call.tool
        );
    }
    changed("activity");
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub agent: String,
    /// `ok` or `failed`.
    #[serde(default)]
    pub outcome: String,
    /// The topic a call was about, by name.
    #[serde(default)]
    pub topic: String,
    /// Calls before this one's id, for the next page.
    pub before: Option<i64>,
    /// Every call from this one's id on (the timeline as far back as it was opened), not a page:
    /// new calls then add to it rather than push its oldest out.
    pub since: Option<i64>,
    /// Every call, not a page of them (an export).
    #[serde(skip)]
    pub every: bool,
}

pub fn calls(f: &Filter) -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut sql = String::from(
            "SELECT k.id, k.session_id, k.at, k.tool, a.name, k.ok, k.summary, k.args, k.result, k.ms, k.bytes_out FROM calls k LEFT JOIN agents a ON a.id = k.agent_id",
        );
        let mut wh: Vec<&str> = vec![];
        let mut args: Vec<rusqlite::types::Value> = vec![];
        if !f.session.is_empty() {
            wh.push("k.session_id = ?");
            args.push(f.session.clone().into());
        }
        if !f.tool.is_empty() {
            // `web_`: every tool that begins so
            wh.push(if f.tool.ends_with('_') { "substr(k.tool, 1, length(?)) = ?" } else { "k.tool IN (?, ?)" });
            args.push(f.tool.clone().into());
            args.push(f.tool.clone().into());
        }
        if !f.agent.is_empty() {
            wh.push("a.name = ? COLLATE NOCASE");
            args.push(f.agent.clone().into());
        }
        if !f.topic.is_empty() {
            wh.push("k.topic_id = (SELECT id FROM topics WHERE name = ? COLLATE NOCASE)");
            args.push(f.topic.clone().into());
        }
        match f.outcome.as_str() {
            "ok" => wh.push("k.ok = 1"),
            "failed" => wh.push("k.ok = 0"),
            _ => {}
        }
        if let Some(b) = f.before {
            wh.push("k.id < ?");
            args.push(b.into());
        }
        if let Some(s) = f.since {
            wh.push("k.id >= ?");
            args.push(s.into());
        }
        if !wh.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&wh.join(" AND "));
        }
        sql.push_str(if f.every || f.since.is_some() {
            " ORDER BY k.id DESC"
        } else {
            " ORDER BY k.id DESC LIMIT 200"
        });
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args), |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?, "session": r.get::<_, Option<String>>(1)?, "at": r.get::<_, String>(2)?,
                    "tool": r.get::<_, String>(3)?, "agent": r.get::<_, Option<String>>(4)?, "ok": r.get::<_, bool>(5)?,
                    "summary": r.get::<_, String>(6)?, "args": r.get::<_, String>(7)?, "result": r.get::<_, String>(8)?,
                    "ms": r.get::<_, i64>(9)?, "bytes": r.get::<_, i64>(10)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn list() -> Result<Vec<Value>, String> {
    list_where(None)
}

/// The client as it calls itself, without its version: "Claude Code 2.1.283" → "Claude Code".
pub fn client_name(client: &str) -> &str {
    let c = client.trim();
    match c.rsplit_once(char::is_whitespace) {
        Some((name, v))
            if !name.trim().is_empty()
                && v.trim_start_matches(['v', 'V'])
                    .starts_with(|ch: char| ch.is_ascii_digit()) =>
        {
            name.trim_end()
        }
        _ => c,
    }
}

/// The task numbers (T12) a call wrote, from its answer: task_add and task_update answer with
/// the task (or, for many, each) as it now stands.
fn refs_in(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            if let Some(r) = o.get("ref").and_then(Value::as_str) {
                if r.len() > 1
                    && r.starts_with('T')
                    && r[1..].bytes().all(|b| b.is_ascii_digit())
                    && !out.iter().any(|x| x == r)
                {
                    out.push(r.to_string());
                }
            }
            o.values().for_each(|x| refs_in(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| refs_in(x, out)),
        _ => {}
    }
}

/// The task numbers a task_add or task_update answer names: the answer's own JSON first (news
/// may follow it on lines of its own).
fn tasks_written(result: &str) -> Vec<String> {
    let mut refs = vec![];
    if let Some(Ok(v)) = serde_json::Deserializer::from_str(result)
        .into_iter::<Value>()
        .next()
    {
        refs_in(&v, &mut refs);
    }
    refs
}

/// Add `refs` to the tasks session `id` wrote, as it keeps them (`T3,T9`, in the order written).
/// Not yet worked out (a session from before the column): left for [`names`] to do once.
fn add_tasks(c: &rusqlite::Connection, id: &str, refs: &[String]) -> rusqlite::Result<()> {
    if refs.is_empty() {
        return Ok(());
    }
    let kept: Option<Option<String>> = c
        .query_row("SELECT tasks FROM sessions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(Some(kept)) = kept else {
        return Ok(());
    };
    let mut all: Vec<&str> = kept.split(',').filter(|r| !r.is_empty()).collect();
    for r in refs {
        if !all.contains(&r.as_str()) {
            all.push(r);
        }
    }
    c.execute(
        "UPDATE sessions SET tasks = ?1 WHERE id = ?2",
        params![all.join(","), id],
    )?;
    Ok(())
}

/// What each session is called, by what it worked on: the tasks it wrote and its topic
/// ("T39, T40 · claim"), else the topic of its first call (or the one it took up), else the
/// project it worked in, else its client without the version. Its project and client are said
/// beside it. A name changes only with the session's own work: one named by its project or client
/// carries its place among the sessions of that project or client (`Claude Code 2`, counted in the
/// order they started over every session kept), whatever the others go on to work on; two named
/// by the same work are numbered in the order they started. Read from what each session keeps
/// ([`record`] adds to it), so the list costs one pass over the sessions, not over every call.
fn names(c: &rusqlite::Connection) -> rusqlite::Result<std::collections::HashMap<String, String>> {
    // sessions from before their tasks were kept (or made by an older Conduit on the same
    // store, which keeps none): worked out from their calls; kept once the session has ended,
    // while one still open is worked out again each time, since an older Conduit may still add
    // calls to it
    let mut pending: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut ended: std::collections::HashSet<String> = Default::default();
    {
        let mut st =
            c.prepare("SELECT id, ended_at IS NOT NULL FROM sessions WHERE tasks IS NULL")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)))? {
            let (id, over) = row?;
            if over {
                ended.insert(id.clone());
            }
            pending.insert(id, vec![]);
        }
    }
    if !pending.is_empty() {
        let mut st = c.prepare(
            "SELECT session_id, result FROM calls WHERE ok = 1 AND tool IN ('task_add', 'task_update') \
             AND session_id IN (SELECT id FROM sessions WHERE tasks IS NULL) ORDER BY id",
        )?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (session, result) = row?;
            // one cut to its limit is no JSON, and its tasks go unnamed
            let refs = pending.entry(session).or_default();
            for r in tasks_written(&result) {
                if !refs.contains(&r) {
                    refs.push(r);
                }
            }
        }
        for (id, refs) in pending.iter().filter(|(id, _)| ended.contains(*id)) {
            c.execute(
                "UPDATE sessions SET tasks = ?1 WHERE id = ?2",
                params![refs.join(","), id],
            )?;
        }
    }
    let mut st = c.prepare(
        "SELECT s.id, s.client, s.project, s.topic, p.name, s.tasks \
         FROM sessions s LEFT JOIN topics p ON p.id = s.first_topic_id ORDER BY s.started_at, s.id",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let given = |s: Option<String>| s.filter(|x| !x.trim().is_empty());
    // by work: how many so far with that name; by project or client: each session's place
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut place: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    // every name given so far, so a session named by its project and one by the same words of
    // work are told apart too
    let mut taken: std::collections::HashSet<String> = Default::default();
    Ok(rows
        .into_iter()
        .map(|(id, client, project, last_topic, first_topic, tasks)| {
            let topic = given(first_topic).or(given(last_topic));
            let refs: Vec<String> = tasks
                .or_else(|| pending.get(&id).map(|r| r.join(",")))
                .unwrap_or_default()
                .split(',')
                .filter(|r| !r.is_empty())
                .map(str::to_string)
                .collect();
            // what the session is, whatever it works on: counted for every session
            let own = given(project).unwrap_or_else(|| match client_name(&client) {
                "" => "An assistant".to_string(),
                c => c.to_string(),
            });
            let at = place.entry(own.to_lowercase()).or_default();
            *at += 1;
            let base = if !refs.is_empty() {
                let mut r = refs.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
                if refs.len() > 2 {
                    r.push_str(&format!(" +{}", refs.len() - 2));
                }
                match &topic {
                    Some(t) => format!("{r} · {t}"),
                    None => r,
                }
            } else if let Some(t) = topic {
                t
            } else {
                // its project's or client's name, and its place among them (on past a name
                // a session of that work already has)
                let mut n = *at;
                let mut name = if n == 1 {
                    own.clone()
                } else {
                    format!("{own} {n}")
                };
                while !taken.insert(name.to_lowercase()) {
                    n += 1;
                    name = format!("{own} {n}");
                }
                return (id, name);
            };
            let n = seen.entry(base.to_lowercase()).or_default();
            *n += 1;
            let mut name = if *n == 1 {
                base.clone()
            } else {
                format!("{base} {n}")
            };
            while !taken.insert(name.to_lowercase()) {
                *n += 1;
                name = format!("{base} {n}");
            }
            (id, name)
        })
        .collect())
}

/// The sessions, newest first (500 of them), or the one with id `one`.
fn list_where(one: Option<&str>) -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT s.id, s.client, t.name, a.name, s.started_at, s.ended_at, s.calls, s.bytes_out, coalesce(s.last_at, s.started_at), \
                    (SELECT count(*) FROM calls k WHERE k.session_id = s.id AND k.ok = 0), \
                    (SELECT count(*) FROM inbox i WHERE i.session_id = s.id AND i.kind = 'proposal' AND i.status = 'rejected'), \
                    s.project, s.topic, s.paused, \
                    (SELECT count(*) FROM inbox i WHERE i.session_id = s.id AND i.status = 'open'), \
                    (SELECT json_group_object(tool, n) FROM (SELECT tool, count(*) AS n FROM calls k WHERE k.session_id = s.id AND k.ok = 1 \
                       AND (tool IN ('task_add', 'note_add', 'memory_write', 'summary_write', 'inbox_ask', 'ask', 'session_review') OR tool LIKE '%\\_prepare' ESCAPE '\\') GROUP BY tool)), \
                    k.id, k.ref, k.title, k.status \
             FROM sessions s LEFT JOIN tokens t ON t.id = s.token_id LEFT JOIN agents a ON a.id = s.agent_id \
                  LEFT JOIN tasks k ON k.id = s.task_id \
             WHERE ?1 IS NULL OR s.id = ?1 \
             ORDER BY s.ended_at IS NOT NULL, s.started_at DESC LIMIT 500",
        )?;
        let names = names(c)?;
        let rows = st
            .query_map([one], |r| {
                let id = r.get::<_, String>(0)?;
                Ok(json!({
                    "name": names.get(&id).cloned().unwrap_or_default(),
                    "id": id, "client": r.get::<_, String>(1)?, "token": r.get::<_, Option<String>>(2)?,
                    "agent": r.get::<_, Option<String>>(3)?, "startedAt": r.get::<_, String>(4)?, "endedAt": r.get::<_, Option<String>>(5)?,
                    "calls": r.get::<_, i64>(6)?, "bytes": r.get::<_, i64>(7)?, "lastAt": r.get::<_, String>(8)?, "failed": r.get::<_, i64>(9)?, "rejected": r.get::<_, i64>(10)?,
                    "project": r.get::<_, Option<String>>(11)?, "topic": r.get::<_, Option<String>>(12)?,
                    // what it left: its calls that made something, by tool
                    "paused": r.get::<_, i64>(13)? != 0,
                    // what it asked or proposed that still waits for the user: a delete leaves
                    // them unanswerable for any assistant
                    "waiting": r.get::<_, i64>(14)?,
                    "made": r.get::<_, Option<String>>(15)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(json!({})),
                    // the task it is on (picked, or last started or handed off); gone with the task
                    "task": match r.get::<_, Option<String>>(16)? {
                        Some(tid) => json!({
                            "id": tid, "ref": format!("T{}", r.get::<_, Option<i64>>(17)?.unwrap_or(0)),
                            "title": r.get::<_, String>(18)?, "status": r.get::<_, String>(19)?,
                        }),
                        None => Value::Null,
                    },
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Pause one session (its tools refuse until it is resumed), or resume it; the others go on.
pub fn pause(id: &str, paused: bool) -> Result<(), String> {
    let n = db::with(|c| {
        c.execute(
            "UPDATE sessions SET paused = ?1 WHERE id = ?2 AND ended_at IS NULL",
            rusqlite::params![paused as i64, id],
        )
    })?;
    if n == 0 {
        return Err("there is no such session running".into());
    }
    changed("sessions");
    Ok(())
}

pub fn delete(id: &str) -> Result<(), String> {
    // a running one is ended first, as when it ends any other way
    end_as(id, Ended::Deleted)?;
    db::with(|c| c.execute("DELETE FROM sessions WHERE id = ?1", [id]))?;
    changed("sessions");
    changed("activity");
    Ok(())
}

fn delete_call(id: i64) -> Result<(), String> {
    db::with(|c| c.execute("DELETE FROM calls WHERE id = ?1", [id]))?;
    changed("activity");
    Ok(())
}

/// Ended sessions (and calls of none) older than `days` go; 0 keeps them, as for task history.
pub fn trim(days: i64) -> Result<usize, String> {
    if days <= 0 {
        return Ok(0);
    }
    let before = (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    db::with(|c| {
        let n = c.execute(
            "DELETE FROM sessions WHERE ended_at IS NOT NULL AND ended_at < ?1",
            [&before],
        )?;
        let m = c.execute(
            "DELETE FROM calls WHERE session_id IS NULL AND at < ?1",
            [&before],
        )?;
        Ok(n + m)
    })
    .inspect(|&gone| {
        if gone > 0 {
            changed("sessions");
            changed("activity");
        }
    })
}

/// Calls and bytes sent per minute over the last hour, and which tools were called most; the
/// last minute measured against the user's lines (amber above them; nothing is stopped).
pub fn usage() -> Result<Value, String> {
    let since = (chrono::Utc::now() - chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let (minutes, tools) = db::with(|c| {
        let mut st = c.prepare("SELECT substr(at, 1, 16) AS m, count(*), sum(bytes_out) FROM calls WHERE at >= ?1 GROUP BY m ORDER BY m")?;
        let minutes = st
            .query_map([&since], |r| Ok(json!({ "minute": r.get::<_, String>(0)?, "calls": r.get::<_, i64>(1)?, "bytes": r.get::<_, i64>(2)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = c.prepare("SELECT tool, count(*), sum(bytes_out) FROM calls WHERE at >= ?1 GROUP BY tool ORDER BY count(*) DESC LIMIT 10")?;
        let tools = st
            .query_map([&since], |r| Ok(json!({ "tool": r.get::<_, String>(0)?, "calls": r.get::<_, i64>(1)?, "bytes": r.get::<_, i64>(2)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((minutes, tools))
    })?;
    let line_calls = super::rules::value("usage.callsPerMinute")
        .as_f64()
        .unwrap_or(30.0);
    let line_kb = super::rules::value("usage.kbPerMinute")
        .as_f64()
        .unwrap_or(512.0);
    let this_minute = chrono::Utc::now().format("%Y-%m-%dT%H:%M").to_string();
    let now_row = minutes.iter().find(|m| m["minute"] == this_minute.as_str());
    let calls_now = now_row.and_then(|m| m["calls"].as_f64()).unwrap_or(0.0);
    let kb_now = now_row.and_then(|m| m["bytes"].as_f64()).unwrap_or(0.0) / 1024.0;
    Ok(json!({
        "minutes": minutes, "tools": tools,
        "now": { "calls": calls_now, "kb": kb_now },
        "lines": { "calls": line_calls, "kb": line_kb },
        "above": calls_now > line_calls || kb_now > line_kb,
    }))
}

/// Each tool's last use and how often it was called today: (last, today).
pub fn tool_stats() -> Result<std::collections::HashMap<String, (String, i64)>, String> {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    db::with(|c| {
        let mut st = c.prepare("SELECT tool, max(at), sum(CASE WHEN at >= ?1 THEN 1 ELSE 0 END) FROM calls GROUP BY tool")?;
        let rows = st
            .query_map([&today], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, String>(1)?, r.get::<_, i64>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().collect())
    })
}

/// A time kept in UTC as the user's clock reads it, with its offset ("2026-12-14 09:23:05 +08:00"),
/// so an export read anywhere says when it happened.
fn local_time(iso: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        })
        .unwrap_or_else(|_| iso.to_string())
}

/// A fence longer than any run of backticks in what it holds, so nothing closes it early.
fn fenced(lang: &str, text: &str) -> String {
    let longest = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{lang}\n{text}\n{fence}")
}

/// A session as Markdown, to share or look back on: who, when (the user's local time), and each
/// call in order with what it was given and how it went (as masked as the assistant saw it).
pub fn export(id: &str) -> Result<String, String> {
    let s = list_where(Some(id))?
        .into_iter()
        .next()
        .ok_or("there is no such session")?;
    let mut out = format!(
        "# {}\n\n- Client: {}\n- Agent: {}\n- Started: {}\n- Ended: {}\n- Calls: {} ({} failed)\n\n",
        s["name"].as_str().unwrap_or("Session"),
        s["client"]
            .as_str()
            .filter(|c| !c.is_empty())
            .unwrap_or("unknown"),
        s["agent"].as_str().unwrap_or("none"),
        s["startedAt"].as_str().map(local_time).unwrap_or_default(),
        s["endedAt"]
            .as_str()
            .map(local_time)
            .unwrap_or_else(|| "still open".into()),
        s["calls"],
        s["failed"],
    );
    if let Some(p) = s["project"].as_str() {
        out.insert_str(
            out.find("- Agent:").unwrap_or(0),
            &format!("- Worked in: {p}\n"),
        );
    }
    let mut all = calls(&Filter {
        session: id.into(),
        every: true,
        ..Default::default()
    })?;
    all.reverse();
    for c in all {
        let ok = c["ok"] == true;
        out.push_str(&format!(
            "## {} · {}{}\n\n{}\n\n- Outcome: {} ({} ms, {} bytes sent to the assistant)\n\nSent:\n\n{}\n\nAnswered:\n\n{}\n\n",
            local_time(c["at"].as_str().unwrap_or("")),
            c["tool"].as_str().unwrap_or(""),
            if ok { "" } else { " (failed)" },
            c["summary"].as_str().unwrap_or(""),
            if ok { "done" } else { "failed or refused" },
            c["ms"],
            c["bytes"],
            fenced("json", c["args"].as_str().unwrap_or("")),
            fenced("", c["result"].as_str().unwrap_or("")),
        ));
    }
    Ok(out)
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route))
        .route("/calls", routing::get(calls_route))
        .route("/calls/:id", routing::delete(delete_call_route))
        .route("/usage", routing::get(usage_route))
        .route("/:id", routing::delete(delete_route))
        .route("/:id/end", routing::post(end_route))
        .route("/:id/pause", routing::post(pause_route))
        .route("/:id/export", routing::get(export_route))
}

async fn list_route() -> Json<Value> {
    answer(list())
}
async fn calls_route(Query(f): Query<Filter>) -> Json<Value> {
    answer(calls(&f))
}
async fn usage_route() -> Json<Value> {
    answer(usage())
}
async fn delete_route(Path(id): Path<String>) -> Json<Value> {
    answer(delete(&id))
}
async fn delete_call_route(Path(id): Path<i64>) -> Json<Value> {
    answer(delete_call(id))
}
#[derive(serde::Deserialize)]
struct Pause {
    paused: bool,
}

async fn pause_route(Path(id): Path<String>, Json(p): Json<Pause>) -> Json<Value> {
    answer(pause(&id, p.paused))
}

async fn end_route(Path(id): Path<String>) -> Json<Value> {
    answer(end_as(&id, Ended::ByUser))
}
async fn export_route(Path(id): Path<String>) -> Json<Value> {
    answer(export(&id))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    fn call<'a>(s: &'a str, args: &'a Value) -> Call<'a> {
        Call {
            session: Some(s),
            tool: "watch",
            agent: None,
            ok: true,
            summary: "x",
            args,
            result: "r",
            ms: 1,
            bytes_out: 1,
        }
    }

    // a session ended while its first call still ran (a long watch) was deleted as an empty
    // probe; the call's record then failed on the missing session and was lost with it
    #[test]
    fn a_session_whose_first_call_is_running_is_kept_when_it_ends() {
        let _g = fresh();
        let s = start("claude-code", None, None).unwrap();
        let running = CallRunning::start(Some(&s));
        assert!(end(&s).unwrap());
        let args = json!({});
        record(&call(&s, &args));
        drop(running);
        let l = list().unwrap();
        let row = l.iter().find(|r| r["id"] == s.as_str()).expect("kept");
        assert_eq!(row["calls"], 1);
        // a probe that made no call is still not kept
        let probe = start("claude-code", None, None).unwrap();
        end(&probe).unwrap();
        assert!(!list().unwrap().iter().any(|r| r["id"] == probe.as_str()));
        // a call counted just after its session was ended and dropped (it is refused): its
        // record is kept under no session rather than failing on the missing one
        let refused = CallRunning::start(Some(&probe));
        let args = json!({});
        record(&call(&probe, &args));
        drop(refused);
        let kept: i64 = db::with(|c| {
            c.query_row(
                "SELECT count(*) FROM calls WHERE session_id IS NULL AND tool = 'watch'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
        assert_eq!(kept, 1);
    }

    // an id starting with a multi-byte character (a Chinese task title given as `task`) made
    // the call's record panic after the tool had run, so the client never got its answer
    #[test]
    fn a_call_naming_its_task_in_any_script_is_recorded() {
        let _g = fresh();
        let s = start("claude-code", None, None).unwrap();
        for args in [
            json!({ "task": "登录修复" }),
            json!({ "id": "任务" }),
            json!({ "parent": "é1" }),
            json!({ "id": "😀" }),
        ] {
            record(&call(&s, &args));
        }
        let n = calls(&Filter {
            session: s.clone(),
            ..Default::default()
        })
        .unwrap()
        .len();
        assert_eq!(n, 4);
    }

    #[test]
    fn a_session_keeps_its_calls_and_its_end_refuses_it() {
        let _g = fresh();
        let s = start("claude-code 2.1", None, None).unwrap();
        for (tool, ok) in [("task_list", true), ("db_read", false)] {
            record(&Call {
                session: Some(&s),
                tool,
                agent: None,
                ok,
                summary: "x",
                args: &json!({ "q": "a" }),
                result: "r",
                ms: 12,
                bytes_out: 100,
            });
        }
        let l = list().unwrap();
        assert_eq!(l[0]["calls"], 2);
        assert_eq!(l[0]["failed"], 1);
        assert_eq!(
            calls(&Filter {
                session: s.clone(),
                outcome: "failed".into(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
        // the timeline open from a call on: every call since, however many come after
        let first = calls(&Filter {
            session: s.clone(),
            ..Default::default()
        })
        .unwrap()
        .last()
        .unwrap()["id"]
            .as_i64()
            .unwrap();
        assert_eq!(
            calls(&Filter {
                session: s.clone(),
                since: Some(first),
                ..Default::default()
            })
            .unwrap()
            .len(),
            2
        );
        let md = export(&s).unwrap();
        assert!(
            md.contains("db_read (failed)") && md.contains("claude-code 2.1"),
            "{md}"
        );
        // titled by its name, not its id; each call says how it went and what came back
        assert!(md.starts_with("# claude-code\n"), "{md}");
        assert!(
            !md.contains(&s),
            "the export names the session by its id: {md}"
        );
        assert!(
            md.contains("- Outcome: failed or refused") && md.contains("Answered:\n\n```\nr\n```"),
            "{md}"
        );
        assert!(end(&s).unwrap());
        assert!(!end(&s).unwrap(), "ended twice");
        assert!(ended(&s));
    }

    // the list parsed every task_add/task_update answer kept, on every tool call; now each
    // session keeps the tasks it wrote, and one from before has them worked out once
    #[test]
    fn a_session_from_before_its_tasks_were_kept_is_named_by_them_once_worked_out() {
        let _g = fresh();
        let s = start("Claude Code 2.1", None, None).unwrap();
        let args = json!({});
        record(&Call {
            tool: "task_add",
            result: &json!({ "ref": "T7", "title": "x" }).to_string(),
            ..call(&s, &args)
        });
        db::with(|c| c.execute("UPDATE sessions SET tasks = NULL WHERE id = ?1", [&s])).unwrap();
        let name = || list().unwrap()[0]["name"].as_str().unwrap().to_string();
        assert_eq!(name(), "T7");
        let kept = || -> Option<String> {
            db::with(|c| {
                c.query_row("SELECT tasks FROM sessions WHERE id = ?1", [&s], |r| {
                    r.get(0)
                })
            })
            .unwrap()
        };
        // still open, an older Conduit on the same store may add to it (keeping no tasks): worked
        // out again each time, so what it writes later still names it
        assert_eq!(kept(), None);
        record(&Call {
            tool: "task_update",
            result: &json!({ "tasks": [{ "ref": "T8" }, { "ref": "T7" }] }).to_string(),
            ..call(&s, &args)
        });
        assert_eq!(name(), "T7, T8");
        // ended: kept once worked out
        end(&s).unwrap();
        assert_eq!(name(), "T7, T8");
        assert_eq!(kept().as_deref(), Some("T7,T8"));
    }

    #[test]
    fn a_session_is_named_by_its_project_else_its_client_numbered_only_when_shared() {
        let _g = fresh();
        assert_eq!(client_name("Claude Code 2.1.283"), "Claude Code");
        assert_eq!(client_name("codex v0.9"), "codex");
        assert_eq!(client_name("Cursor"), "Cursor");
        let a = start("Claude Code 2.1", None, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = start("Claude Code 2.2", None, None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let p = start("Claude Code 2.2", None, None).unwrap();
        set_project(&p, "conduit", None);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let c3 = start("Claude Code 2.2", None, None).unwrap();
        let name = |id: &str| {
            list().unwrap().into_iter().find(|s| s["id"] == id).unwrap()["name"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(name(&a), "Claude Code");
        assert_eq!(name(&b), "Claude Code 2");
        assert_eq!(name(&p), "conduit");
        assert_eq!(name(&c3), "Claude Code 3");
        // ending one changes no other's name
        let call = |s: &str, tool: &str, args: Value, result: &str| {
            record(&Call {
                session: Some(s),
                tool,
                agent: None,
                ok: true,
                summary: "x",
                args: &args,
                result,
                ms: 1,
                bytes_out: 1,
            })
        };
        call(&a, "task_list", json!({}), "[]");
        end(&a).unwrap();
        assert_eq!(name(&b), "Claude Code 2");
        // what it worked on names it: the tasks it wrote and their topic
        let t = super::super::tasks::create(
            &serde_json::from_value(json!({ "title": "claim", "topic": "claim" })).unwrap(),
            &super::super::Actor::You,
        )
        .unwrap();
        call(
            &b,
            "task_update",
            json!({ "id": t.short }),
            // the answer with news after it (what needs a look) still names its task
            &format!(
                "{}\nNeeds a look: T9",
                json!({ "ref": t.short, "title": "claim" })
            ),
        );
        assert_eq!(name(&b), format!("{} · claim", t.short));
        // another's work does not rename a session: c stays the third Claude Code session
        // though b, before it, is named by its task now
        assert_eq!(name(&c3), "Claude Code 3");
        // the call is filed under that topic, for Activity's filter
        assert_eq!(
            calls(&Filter {
                topic: "Claim".into(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
        // a session named by its work as another is by its project: told apart
        let q = start("Claude Code 2.2", None, None).unwrap();
        set_topic(&q, "Conduit");
        assert_eq!(name(&p), "conduit");
        assert_eq!(name(&q), "Conduit 2");
        // its topic deleted, a session goes by its work, never the deleted name
        super::super::tasks::delete_topic("claim").unwrap();
        assert_eq!(name(&b), t.short);
    }

    #[test]
    fn a_session_that_made_no_call_is_not_kept_once_it_ends() {
        let _g = fresh();
        let probe = start("Claude Code 2.1", None, None).unwrap();
        let worked = start("Claude Code 2.1", None, None).unwrap();
        record(&Call {
            session: Some(&worked),
            tool: "briefing",
            agent: None,
            ok: true,
            summary: "x",
            args: &json!({}),
            result: "{}",
            ms: 1,
            bytes_out: 1,
        });
        end(&probe).unwrap();
        end(&worked).unwrap();
        let ids: Vec<Value> = list()
            .unwrap()
            .into_iter()
            .map(|s| s["id"].clone())
            .collect();
        assert_eq!(ids, vec![json!(worked)]);
    }

    #[test]
    fn deleting_a_session_says_what_waits_and_leaves_it_unanswerable_for_any_assistant() {
        let _g = fresh();
        let s = start("Claude Code 2.1", None, None).unwrap();
        let me = super::super::Actor::Assistant {
            session: Some(s.clone()),
            agent: None,
        };
        let q =
            super::super::inbox::ask("Which env?", "Where?", &[], None, false, false, None, &me)
                .unwrap();
        record(&Call {
            session: Some(&s),
            tool: "ask",
            agent: None,
            ok: true,
            summary: "x",
            args: &json!({}),
            result: "{}",
            ms: 1,
            bytes_out: 1,
        });
        assert_eq!(list().unwrap()[0]["waiting"], 1);
        delete(&s).unwrap();
        // the question stays for the user, but belongs to no session: no assistant reads it
        let it = super::super::inbox::get(&q).unwrap().unwrap();
        assert_eq!(it.status, "open");
        assert_eq!(it.session_id, None);
    }

    #[test]
    fn usage_counts_this_minute_against_the_lines_and_never_stops_anything() {
        let _g = fresh();
        super::super::rules::set(json!({ "usage.callsPerMinute": 2 }).as_object().unwrap())
            .unwrap();
        for _ in 0..3 {
            record(&Call {
                session: None,
                tool: "logs_read",
                agent: None,
                ok: true,
                summary: "",
                args: &json!({}),
                result: "",
                ms: 1,
                bytes_out: 10,
            });
        }
        let u = usage().unwrap();
        assert_eq!(u["now"]["calls"], 3.0);
        assert_eq!(u["above"], true);
        assert_eq!(u["tools"][0]["tool"], "logs_read");
    }

    #[test]
    fn a_call_kept_is_cut_to_its_limit_on_a_character() {
        let long = "é".repeat(KEEP_TEXT);
        let k = cut(&long);
        assert!(k.len() < long.len() && k.contains("bytes in all"));
    }
    #[test]
    fn a_start_ends_what_a_stopped_conduit_left_and_keeps_a_running_ones() {
        let _g = fresh();
        let me = std::process::id();
        let old = (chrono::Utc::now() - chrono::Duration::minutes(10))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        // pid 1 runs (launchd): with a recent heartbeat it is another Conduit; with an old one,
        // a pid now another program's
        db::with(|c| c.execute(
            "INSERT INTO sessions (id, started_at, owner_pid, owner_seen) VALUES ('live', ?1, 1, ?1), ('reused', ?2, 1, ?2), ('gone', ?2, NULL, NULL), ('mine', ?1, ?3, ?1)",
            params![now(), old, me],
        )).unwrap();
        assert_eq!(end_left_open().unwrap(), 3);
        assert!(!ended("live"));
        assert!(ended("reused") && ended("gone") && ended("mine"));
        // a session deleted meanwhile is over too
        assert!(refusal("never-was").is_some());
        // 0 days keeps ended sessions, as for task history
        assert_eq!(trim(0).unwrap(), 0);
    }
}
