//! Sessions and activity: each assistant connection, every tool call it made (arguments and a
//! summary of the answer, as masked as what the assistant saw), how long each took and how much
//! it sent, and usage per minute for the user to watch. A session ends when its connection goes,
//! or when the user ends it; its session memory goes with it. Kept for the days the rules say.

use axum::{
    extract::{Path, Query},
    routing, Json, Router,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::changed;
use super::db::{self, new_id, now};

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
            "INSERT INTO sessions (id, client, token_id, agent_id, started_at, owner_pid, owner_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5)",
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

/// The folder the session's client works in (a project's), as the client said.
pub fn set_project(id: &str, project: &str) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET project = ?1 WHERE id = ?2",
            params![project.chars().take(120).collect::<String>(), id],
        )
    });
    if r.is_ok() {
        changed("sessions");
    }
}

/// The topic the session took up last (its briefing's).
pub fn set_topic(id: &str, topic: &str) {
    let r = db::with(|c| {
        c.execute(
            "UPDATE sessions SET topic = ?1 WHERE id = ?2",
            params![topic.chars().take(120).collect::<String>(), id],
        )
    });
    if r.is_ok() {
        changed("sessions");
    }
}

/// End a session (its connection went, or the user ended it): its session memory goes.
pub fn end(id: &str) -> Result<bool, String> {
    let n = db::with(|c| {
        // ended, its connection resumes nothing: a client that comes back starts anew
        c.execute("DELETE FROM mcp_sessions WHERE session_id = ?1", [id])?;
        c.execute(
            "UPDATE sessions SET ended_at = ?1 WHERE id = ?2 AND ended_at IS NULL",
            params![now(), id],
        )
    })?;
    if n > 0 {
        eprintln!("ai panel: session {id} ended");
        changed("sessions");
    }
    Ok(n > 0)
}

/// How long a session waits, with no call, for its assistant to come back (after Conduit
/// restarted, or a connection idle as long as rmcp keeps one).
pub const RESUMABLE: std::time::Duration = std::time::Duration::from_secs(8 * 3600);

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
/// not come back, so they end (and their session memory with them).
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
        if let Err(e) = end(&id) {
            eprintln!("ai panel: idle session {id} was not ended ({e})");
        }
    }
}

/// The latest calls that named one of `needles` (a task's number or id) in what they were given,
/// newest first, at most `n`: what the sessions before did on it, for the one picking it up.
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
        let sql = format!(
            "SELECT k.at, k.tool, k.summary, k.ok, s.client FROM calls k LEFT JOIN sessions s ON s.id = k.session_id WHERE {wh} ORDER BY k.id DESC LIMIT {n}"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(needles.iter()), |r| {
                Ok(json!({ "at": r.get::<_, String>(0)?, "tool": r.get::<_, String>(1)?, "what": r.get::<_, String>(2)?, "ok": r.get::<_, bool>(3)?, "by": r.get::<_, Option<String>>(4)? }))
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
            end(id)?;
            ended += 1;
        }
    }
    Ok(ended)
}

/// Whether process `pid` is running (one of another account counts: it exists).
fn running(pid: u32) -> bool {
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

/// Why a call in session `id` is refused, if it is: the user ended (or deleted) the session, or
/// the store could not be read to tell.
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
        Ok(_) => Some("the user ended this session in Conduit (AI panel, Sessions): start a new one to go on".into()),
        Err(e) => Some(format!("Conduit could not read its AI panel store to check this session ({e}); try again in a moment")),
    }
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
        c.execute(
            "INSERT INTO calls (session_id, at, tool, agent_id, ok, summary, args, result, ms, bytes_out) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            // the summary names what the call was about (a task's title): masked like the rest
            params![call.session, now(), call.tool, agent_id, call.ok as i64, crate::server::ai::mask::mask_text_for_ai(call.summary), cut(&call.args.to_string()), cut(call.result), call.ms as i64, call.bytes_out as i64],
        )?;
        if let Some(s) = call.session {
            c.execute(
                "UPDATE sessions SET calls = calls + 1, bytes_out = bytes_out + ?1, last_at = ?3 WHERE id = ?2",
                params![call.bytes_out as i64, s, now()],
            )?;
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
            wh.push("k.tool = ?");
            args.push(f.tool.clone().into());
        }
        if !f.agent.is_empty() {
            wh.push("a.name = ? COLLATE NOCASE");
            args.push(f.agent.clone().into());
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

/// The sessions, newest first (500 of them), or the one with id `one`.
fn list_where(one: Option<&str>) -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT s.id, s.client, t.name, a.name, s.started_at, s.ended_at, s.calls, s.bytes_out, coalesce(s.last_at, s.started_at), \
                    (SELECT count(*) FROM calls k WHERE k.session_id = s.id AND k.ok = 0), \
                    (SELECT count(*) FROM inbox i WHERE i.session_id = s.id AND i.kind = 'proposal' AND i.status = 'rejected'), \
                    s.project, s.topic, s.paused, \
                    (SELECT json_group_object(tool, n) FROM (SELECT tool, count(*) AS n FROM calls k WHERE k.session_id = s.id AND k.ok = 1 \
                       AND (tool IN ('task_add', 'memory_write', 'summary_write', 'inbox_ask', 'ask', 'session_review') OR tool LIKE '%\\_prepare' ESCAPE '\\') GROUP BY tool)) \
             FROM sessions s LEFT JOIN tokens t ON t.id = s.token_id LEFT JOIN agents a ON a.id = s.agent_id \
             WHERE ?1 IS NULL OR s.id = ?1 \
             ORDER BY s.ended_at IS NOT NULL, s.started_at DESC LIMIT 500",
        )?;
        let rows = st
            .query_map([one], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?, "client": r.get::<_, String>(1)?, "token": r.get::<_, Option<String>>(2)?,
                    "agent": r.get::<_, Option<String>>(3)?, "startedAt": r.get::<_, String>(4)?, "endedAt": r.get::<_, Option<String>>(5)?,
                    "calls": r.get::<_, i64>(6)?, "bytes": r.get::<_, i64>(7)?, "lastAt": r.get::<_, String>(8)?, "failed": r.get::<_, i64>(9)?, "rejected": r.get::<_, i64>(10)?,
                    "project": r.get::<_, Option<String>>(11)?, "topic": r.get::<_, Option<String>>(12)?,
                    // what it left: its calls that made something, by tool
                    "paused": r.get::<_, i64>(13)? != 0,
                    "made": r.get::<_, Option<String>>(14)?.and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or(json!({})),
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
    // a running one is ended first: its session memory goes, as when it ends any other way
    end(id)?;
    db::with(|c| c.execute("DELETE FROM sessions WHERE id = ?1", [id]))?;
    changed("sessions");
    changed("activity");
    Ok(())
}

pub fn delete_call(id: i64) -> Result<(), String> {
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

/// A session as Markdown, to share or look back on: who, when, and each call in order.
pub fn export(id: &str) -> Result<String, String> {
    let s = list_where(Some(id))?
        .into_iter()
        .next()
        .ok_or("there is no such session")?;
    let mut out = format!(
        "# Session {}\n\n- Client: {}\n- Agent: {}\n- Started: {}\n- Ended: {}\n- Calls: {} ({} failed)\n\n",
        id,
        s["client"].as_str().unwrap_or("unknown"),
        s["agent"].as_str().unwrap_or("none"),
        s["startedAt"].as_str().unwrap_or(""),
        s["endedAt"].as_str().unwrap_or("still open"),
        s["calls"],
        s["failed"],
    );
    let mut all = calls(&Filter {
        session: id.into(),
        every: true,
        ..Default::default()
    })?;
    all.reverse();
    for c in all {
        let args = c["args"].as_str().unwrap_or("");
        // a fence longer than any run of backticks in what it holds, so nothing closes it early
        let longest = args.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        out.push_str(&format!(
            "## {} · {}{}\n\n{}\n\n{fence}json\n{}\n{fence}\n\n",
            c["at"].as_str().unwrap_or(""),
            c["tool"].as_str().unwrap_or(""),
            if c["ok"] == true { "" } else { " (failed)" },
            c["summary"].as_str().unwrap_or(""),
            args,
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

fn answer<T: Serialize>(r: Result<T, String>) -> Json<Value> {
    match r {
        Ok(v) => Json(json!({ "ok": true, "value": v })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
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
    answer(end(&id))
}
async fn export_route(Path(id): Path<String>) -> Json<Value> {
    answer(export(&id))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn a_session_keeps_its_calls_and_its_end_takes_its_memory() {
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
        assert!(end(&s).unwrap());
        assert!(!end(&s).unwrap(), "ended twice");
        assert!(ended(&s));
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
