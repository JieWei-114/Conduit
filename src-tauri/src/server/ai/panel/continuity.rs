//! Work that carries on from one session to the next: what a project's assistant is on now (for
//! a hook to print as a session starts or after its context was compacted), and what Claude
//! Code's hooks tell Conduit (a session starts, compacts, clears or ends), noted on the task the
//! session was on without the assistant having to remember to.

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use super::db;
use super::sessions::{self, Ended};
use super::tasks::{self, Task};

/// The project a hook speaks for: the folder Claude Code runs in, and its name (the folder's
/// last part), as a session's client said it (see `mcp::note_project`).
#[derive(Debug, Default, Clone)]
pub struct Project {
    pub path: Option<String>,
    pub name: Option<String>,
}

impl Project {
    /// From a folder (`cwd`) or a name.
    pub fn of(cwd: Option<&str>, name: Option<&str>) -> Self {
        let path = cwd
            .map(|p| p.trim().trim_end_matches('/').to_string())
            .filter(|p| !p.is_empty());
        let name = name
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.as_deref()
                    .and_then(|p| p.rsplit('/').next())
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
            });
        Project { path, name }
    }

    fn given(&self) -> bool {
        self.path.is_some() || self.name.is_some()
    }
}

/// One of a project's sessions, as a hook weighs it.
#[derive(Debug)]
struct Mine {
    id: String,
    open: bool,
    token: Option<String>,
    pid: Option<u32>,
    paused: bool,
}

/// The project's sessions, the latest active first. One with the folder's path is matched by it
/// (two folders of the same name are two projects); one from before paths were kept, by name.
fn sessions_of(c: &rusqlite::Connection, p: &Project) -> rusqlite::Result<Vec<Mine>> {
    if !p.given() {
        return Ok(vec![]);
    }
    c.prepare(
        "SELECT id, ended_at IS NULL, token_id, client_pid, paused != 0 FROM sessions \
         WHERE (?1 IS NOT NULL AND project_path = ?1) \
            OR (?2 IS NOT NULL AND project = ?2 COLLATE NOCASE AND (project_path IS NULL OR ?1 IS NULL)) \
         ORDER BY coalesce(last_at, started_at) DESC LIMIT 50",
    )?
    .query_map(params![p.path, p.name], |r| {
        Ok(Mine {
            id: r.get(0)?,
            open: r.get(1)?,
            token: r.get(2)?,
            pid: r.get(3)?,
            paused: r.get(4)?,
        })
    })?
    .collect()
}

/// Who sent a hook: the token it came with (`None`: the default token), the client process it
/// runs in (Claude Code's pid), when the hook named it, and the client with its own id for the
/// conversation (see `conversations`), when it gave one.
#[derive(Debug, Default, Clone)]
pub struct Sender {
    pub token: Option<String>,
    pub pid: Option<u32>,
    /// claude-code, codex, cursor, antigravity
    pub client: String,
    pub conversation: Option<String>,
}

/// What a hook says: `kind` (start, compact, cleared, ended), `why` (said in the line it leaves:
/// `auto`, `/clear`, `Claude Code exited`), how the conversation started (`source`: startup,
/// resume, clear, compact; empty for a hook that is no start) and whether it ended (`ends`:
/// `clear`, the conversation goes on under a new key; `end`).
#[derive(Debug, Default, Clone, Copy)]
pub struct Said<'a> {
    pub kind: &'a str,
    pub why: &'a str,
    pub source: &'a str,
    pub ends: Option<&'a str>,
}

/// What a hook told Conduit, and what came of it.
#[derive(Debug, Default, PartialEq)]
pub struct Noted {
    /// The sessions it was about (compact, cleared, ended): those of the client that sent it
    pub sessions: Vec<String>,
    /// The tasks a line went on, by number
    pub tasks: Vec<String>,
    /// The sessions ended (their client's process had exited)
    pub ended: Vec<String>,
    /// The sessions of conversations the hook said ended: their connection lets go of them
    pub closed: Vec<String>,
    /// Why nothing was noted when the session could not be told (several in the project)
    pub unsure: Option<String>,
    /// The conversation's key, for the assistant to pass with its briefing
    pub chat: Option<String>,
    /// The session the conversation is, when a briefing tied it to its key
    pub own: Option<String>,
}

/// A hook says a session of `project` started, compacted, cleared or ended (see [`Said`]).
/// `from`: who sent it. `live`: the sessions whose client is there now. Only the sender's token's
/// sessions are touched, and none the user paused.
///
/// - The conversation the hook names by its client's own id gets its key (made the first time),
///   which the hook's answer gives the assistant for its briefing; the folder the hook named is
///   kept with it, for a session whose client tells Conduit none.
/// - start: a new session in the project. The project's open sessions whose client process is
///   gone for good (the pid their connection named no longer runs) end now, each leaving its
///   line, rather than waiting out the idle limit. Nothing else is taken as gone here: a client
///   not connected yet (Conduit restarted, it has not called since) or one that keeps no stream
///   open is still there as far as anything can tell. Those whose connection dropped are ended
///   by the connections' sweep (`mcp::alive`), which the hook runs first.
/// - compact, cleared, ended: the sender's session gets a line on the task it is on: the session
///   of the conversation the hook names (a briefing with its key tied them). Without one, the
///   session whose connection named the same client process. When none did (no headers helper,
///   or a hook that names no process), only when it can be no other: one session of the project
///   still going that may be the sender's (one tied to another process is not). Several: nothing
///   is noted, never the latest guessed, and `unsure` says why.
/// - ended: as compact, unless it wrapped up. A conversation's own session ends with it (its
///   client said so; a connection that carries other conversations goes on); one told by its
///   process or project ends when its connection goes.
pub fn event(
    said: &Said,
    project: &Project,
    from: &Sender,
    live: &HashSet<String>,
) -> Result<Noted, String> {
    let kind = said.kind;
    if !matches!(kind, "start" | "compact" | "cleared" | "ended") {
        return Err(format!(
            "{kind} is not something a hook says: start, compact, cleared or ended"
        ));
    }
    // the line is written where every later session reads it: no secret in it, whatever sent it
    let why = if crate::server::ai::mask::secret_in_writing(said.why).is_some() {
        "other"
    } else {
        said.why
    };
    let why = super::clip(why, 40);
    let mut out = Noted::default();
    // the conversation, by the client's own id: one a hook names first is made, unless it is
    // already over (an end names one Conduit may never have seen)
    let conv = match from.conversation.as_deref() {
        Some(c) if kind != "ended" => Some(super::conversations::from_hook(
            from.token.as_deref(),
            &from.client,
            c,
            project.path.as_deref(),
            said.source,
        )?),
        Some(c) => super::conversations::find(from.token.as_deref(), &from.client, c),
        None => None,
    };
    out.chat = conv.as_ref().map(|c| c.key.clone());
    // the conversation's own session, when the hook may touch it: the sender's token's, going,
    // not paused. One it may not is never touched, nor another guessed in its place
    let bound: Option<String> = conv.as_ref().and_then(|c| c.session.clone());
    let own: Option<String> = match &bound {
        Some(s) => {
            let ok = db::with(|c| {
                c.query_row(
                    "SELECT ended_at IS NULL AND paused = 0 AND token_id IS ?2 FROM sessions WHERE id = ?1",
                    params![s, from.token],
                    |r| r.get::<_, bool>(0),
                )
                .optional()
            })?;
            (ok == Some(true)).then(|| s.clone())
        }
        None => None,
    };
    out.own = own.clone();
    if let (Some(s), Some(f)) = (&own, project.path.as_deref()) {
        sessions::give_project(s, f);
    }
    let mine: Vec<Mine> = db::with(|c| sessions_of(c, project))?
        .into_iter()
        .filter(|m| m.open && !m.paused && m.token == from.token)
        .collect();
    if kind == "start" {
        for m in &mine {
            let exited = m
                .pid
                .is_some_and(|p| Some(p) != from.pid && !sessions::running(p));
            if exited && sessions::end_as(&m.id, Ended::Exited)? {
                out.ended.push(m.id.clone());
            }
        }
        return Ok(out);
    }
    let targets: Vec<String> = match (&bound, &own) {
        (Some(_), Some(s)) => vec![s.clone()],
        (Some(_), None) => vec![],
        (None, _) => match from.pid {
            Some(p) if mine.iter().any(|m| m.pid == Some(p)) => mine
                .iter()
                .filter(|m| m.pid == Some(p))
                .map(|m| m.id.clone())
                .collect(),
            // no session tied to its process: only when it can be no other. A session tied to
            // another process is not the sender's; one tied to none may be
            _ => {
                let going: Vec<&Mine> = mine
                    .iter()
                    .filter(|m| live.contains(&m.id) && (from.pid.is_none() || m.pid.is_none()))
                    .collect();
                if going.len() > 1 {
                    out.unsure = Some(format!(
                        "{} sessions of the project are going and the hook names none of them (see the headers helper in docs/AI.md)",
                        going.len()
                    ));
                }
                match going.as_slice() {
                    [one] => vec![one.id.clone()],
                    _ => vec![],
                }
            }
        },
    };
    for s in &targets {
        let tasks = db::with(|c| {
            if kind == "ended" && sessions::wrapped_up_in(c, s)? {
                return Ok(vec![]);
            }
            sessions::mark_in(c, s, kind, &why)
        })?;
        for t in tasks {
            if !out.tasks.contains(&t) {
                out.tasks.push(t);
            }
        }
    }
    // what the conversation became, only when its session may be touched (or it has none yet)
    if let (Some(c), Some(how)) = (&conv, said.ends.filter(|_| bound.is_none() || own.is_some())) {
        super::conversations::set_ended(&c.key, how);
        // over: its session ends with it (a /clear goes on in the same session, under the key
        // the next start gives)
        if how == "end" {
            for s in &targets {
                if Some(s) == own.as_ref() && sessions::end_as(s, Ended::ClientEnded)? {
                    out.closed.push(s.clone());
                }
            }
        }
    }
    if !out.tasks.is_empty() {
        super::changed("tasks");
    }
    out.sessions = targets;
    Ok(out)
}

/// The task session `id` is on: the one it picked, else the last one it wrote that is still in
/// progress.
fn task_of(c: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<String>> {
    let Some((picked, wrote)): Option<(Option<String>, Option<String>)> = c
        .query_row(
            "SELECT task_id, tasks FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let open = |t: &str| -> rusqlite::Result<bool> {
        Ok(c.query_row(
            "SELECT status IN ('open','in_progress','blocked') FROM tasks WHERE id = ?1",
            [t],
            |r| r.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false))
    };
    if let Some(t) = picked {
        if open(&t)? {
            return Ok(Some(t));
        }
    }
    for r in wrote.unwrap_or_default().split(',').rev() {
        let Some(n) = super::ref_digits(r.trim(), 'T') else {
            continue;
        };
        let found: Option<String> = c
            .query_row(
                "SELECT id FROM tasks WHERE ref = ?1 AND status = 'in_progress'",
                [n],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// The task a project's assistant is on now: the one session `own` is on, when the hook is
/// about one (never another conversation's in its place); else the one the project's latest
/// session is on, of the latest that has one.
fn current_task(
    c: &rusqlite::Connection,
    p: &Project,
    own: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    if let Some(s) = own {
        return task_of(c, s);
    }
    for id in sessions_of(c, p)?.into_iter().take(10).map(|m| m.id) {
        if let Some(t) = task_of(c, &id)? {
            return Ok(Some(t));
        }
    }
    Ok(None)
}

/// The line of a task's log worth saying with it: the latest, when Conduit noted it (a session
/// cut off, compacted, ended) or when it is newer than the whole handoff.
fn last_line(t: &Task) -> Option<&tasks::HandoffEntry> {
    let e = t.handoff_log.first()?;
    let newer = t
        .handoff_set_at
        .as_deref()
        .is_none_or(|s| e.at.as_str() > s);
    (e.kind != "note" || newer).then_some(e)
}

/// What a project's assistant is on now, compact enough for a hook to print as a session
/// starts: the task (its next step, its last line), and the others in progress (of its topic,
/// or of `topic`), a few. `source`: why the hook asks (startup, resume, clear, compact); `chat`:
/// the conversation's key, for the briefing; `own`: the session the hook is about, when it is
/// known (its task, not the project's latest).
pub fn now(
    project: &Project,
    topic: Option<&str>,
    source: Option<&str>,
    chat: Option<&str>,
    own: Option<&str>,
) -> Result<Value, String> {
    let current = db::with(|c| current_task(c, project, own))?
        .map(|id| tasks::get(&id))
        .transpose()?
        .flatten();
    let topic = topic
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| current.as_ref().and_then(|t| t.topic.clone()));
    let in_progress = tasks::list(&tasks::Filter {
        status: "in_progress".into(),
        topic: topic.clone().unwrap_or_default(),
        limit: Some(50),
        ..Default::default()
    })?;
    let others: Vec<&Task> = in_progress
        .iter()
        .filter(|t| current.as_ref().is_none_or(|c| c.id != t.id))
        .collect();
    const SHOWN: usize = 4;
    let line = |t: &Task| {
        let mut v = json!({ "ref": t.short, "title": t.title });
        if let Some(n) = &t.next {
            v["next"] = json!(n);
        }
        if let Some(x) = &t.topic {
            v["topic"] = json!(x);
        }
        if let Some(e) = t.handoff_log.first().filter(|e| e.kind == "interrupted") {
            v["cutOff"] = json!(e.at);
        }
        v
    };
    let task = current.as_ref().map(|t| {
        let mut v = json!({ "ref": t.short, "title": t.title, "status": t.status });
        if let Some(x) = &t.topic {
            v["topic"] = json!(x);
        }
        if let Some(n) = &t.next {
            v["next"] = json!(n);
        }
        if let Some(e) = last_line(t) {
            v["last"] = json!({ "at": e.at, "kind": e.kind, "text": e.text });
        }
        v
    });
    let mut out = json!({
        "task": task,
        "others": others.iter().take(SHOWN).map(|t| line(t)).collect::<Vec<_>>(),
        "more": others.len().saturating_sub(SHOWN),
    });
    if let Some(t) = &topic {
        out["topic"] = json!(t);
    }
    out["text"] = json!(text(&out, current.as_ref(), source, chat));
    if let Some(k) = chat {
        out["chat"] = json!(k);
    }
    Ok(out)
}

/// The line a hook prints first, after which the assistant calls `briefing` (with its
/// conversation's key, when the hook named the conversation): at the start, for the rules and
/// where things stand; after its context was compacted or cleared, again, for the rules it lost.
fn briefing_line(source: Option<&str>, chat: Option<&str>) -> String {
    let key = chat
        .map(|k| format!(" and chat: \"{k}\""))
        .unwrap_or_default();
    match source {
        Some(s @ ("compact" | "clear")) => format!(
            "Conduit: your context was {}: call briefing with again: true{key} to get its rules back.",
            if s == "compact" { "compacted" } else { "cleared" }
        ),
        _ => match chat {
            Some(k) => format!(
                "Conduit: call briefing first, with chat: \"{k}\" (this conversation's key: pass it with each later briefing)."
            ),
            None => "Conduit: call briefing first.".into(),
        },
    }
}

/// [`now`] in a few lines, for a hook to print into the assistant's context: the briefing line,
/// then the task the project's assistant is on and the others in progress, if any.
fn text(v: &Value, current: Option<&Task>, source: Option<&str>, chat: Option<&str>) -> String {
    let mut out: Vec<String> = vec![briefing_line(source, chat)];
    let clip = |s: &str, n: usize| super::clip(s, n);
    if let Some(t) = current {
        out.push(format!(
            "Conduit: on {} \"{}\" ({}{})",
            t.short,
            clip(&t.title, 80),
            t.status.replace('_', " "),
            t.topic
                .as_deref()
                .map(|x| format!(" · {x}"))
                .unwrap_or_default()
        ));
        if let Some(n) = &t.next {
            out.push(format!("- Next: {}", clip(n, 160)));
        }
        if let Some(e) = last_line(t) {
            out.push(format!("- {}", clip(&e.text, 200)));
        }
        if matches!(source, Some("compact" | "clear" | "resume")) {
            out.push(format!(
                "- Re-read its handoff (get {} with section \"handoff\") before going on, and keep adding to it (handoffAdd).",
                t.short
            ));
        }
    }
    let others = v["others"].as_array().cloned().unwrap_or_default();
    if !others.is_empty() {
        let named: Vec<String> = others
            .iter()
            .map(|o| {
                format!(
                    "{} {}{}",
                    o["ref"].as_str().unwrap_or(""),
                    clip(o["title"].as_str().unwrap_or(""), 40),
                    if o["cutOff"].is_string() {
                        " (cut off)"
                    } else {
                        ""
                    }
                )
            })
            .collect();
        let more = v["more"].as_u64().unwrap_or(0);
        out.push(format!(
            "{}: {}{}",
            if current.is_some() {
                "Also in progress"
            } else {
                "Conduit: in progress"
            },
            named.join(" · "),
            if more > 0 {
                format!(" (+{more} more: task_list)")
            } else {
                String::new()
            }
        ));
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::super::{sessions, Actor};
    use super::*;

    fn session_in(project: &str, path: &str) -> String {
        let s = sessions::start("Claude Code 2.1", None, None).unwrap();
        sessions::set_project(&s, project, Some(path));
        s
    }

    /// A session of the Claude Code process `pid` (its connection named it), on task `t`, with a
    /// call made.
    fn of_process(pid: u32, t: &Task, did: &str) -> String {
        let s = session_in("app", "/w/app");
        sessions::set_client_pid(&s, pid);
        sessions::pick_task(&s, &t.id);
        call(&s, "task_update", did);
        s
    }

    fn from(pid: Option<u32>) -> Sender {
        Sender {
            pid,
            client: "claude-code".into(),
            ..Default::default()
        }
    }

    /// A hook that says `kind` and `why` alone (no conversation id: told by process or project).
    fn ev(
        kind: &str,
        p: &Project,
        why: &str,
        from: &Sender,
        live: &HashSet<String>,
    ) -> Result<Noted, String> {
        event(
            &Said {
                kind,
                why,
                ..Default::default()
            },
            p,
            from,
            live,
        )
    }

    /// A process that ran and is gone: its pid runs nothing now.
    fn gone_pid() -> u32 {
        let mut c = std::process::Command::new("true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        assert!(!sessions::running(pid));
        pid
    }

    fn call(s: &str, tool: &str, summary: &str) {
        sessions::record(&sessions::Call {
            session: Some(s),
            tool,
            agent: None,
            ok: true,
            summary,
            args: &json!({}),
            result: "{}",
            ms: 1,
            bytes_out: 1,
        });
    }

    fn task(title: &str, topic: &str) -> Task {
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": title, "topic": topic })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        tasks::update(
            &t.id,
            &serde_json::from_value(
                json!({ "status": "in_progress", "handoff": "Done: a\nNext: b" }),
            )
            .unwrap(),
            &Actor::You,
        )
        .unwrap();
        tasks::get(&t.id).unwrap().unwrap()
    }

    #[test]
    fn a_project_is_its_folder_and_its_name_is_the_folder_s_last_part() {
        let p = Project::of(Some("/Users/j/code/conduit/"), None);
        assert_eq!(p.path.as_deref(), Some("/Users/j/code/conduit"));
        assert_eq!(p.name.as_deref(), Some("conduit"));
        assert!(!Project::of(Some("  "), None).given());
    }

    #[test]
    fn now_names_the_task_the_project_s_latest_session_is_on_with_its_next_step_and_last_line() {
        let _g = fresh();
        let t = task("Make work carry on", "Conduit");
        let other = task("Trim the tokens", "Conduit");
        let elsewhere = task("Elsewhere", "claim");
        let s = session_in("app", "/w/app");
        sessions::pick_task(&s, &t.id);
        call(&s, "task_update", "Changed the handoff");
        sessions::end_as(&s, Ended::Gone).unwrap();
        let v = now(&Project::of(Some("/w/app"), None), None, Some("startup"), None, None).unwrap();
        assert_eq!(v["task"]["ref"], json!(t.short), "{v}");
        assert_eq!(v["task"]["next"], json!("b"));
        assert_eq!(v["task"]["last"]["kind"], json!("interrupted"));
        // the others of its topic, not another topic's
        let others: Vec<&str> = v["others"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["ref"].as_str().unwrap())
            .collect();
        assert_eq!(others, vec![other.short.as_str()]);
        assert!(!others.contains(&elsewhere.short.as_str()));
        let text = v["text"].as_str().unwrap();
        // first what to do (the briefing), then where the work stands
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("Conduit: call briefing first."), "{text}");
        assert!(
            lines.next().unwrap().starts_with(&format!(
                "Conduit: on {} \"Make work carry on\" (in progress · Conduit)",
                t.short
            )),
            "{text}"
        );
        assert!(
            text.contains("- Next: b") && text.contains("Interrupted at "),
            "{text}"
        );
        assert!(text.lines().count() <= 5 && text.len() < 700, "{text}");
        // with the conversation's key, for the briefing
        let keyed = now(&Project::of(Some("/w/app"), None), None, Some("startup"), Some("C3"), None)
            .unwrap();
        assert!(
            keyed["text"]
                .as_str()
                .unwrap()
                .starts_with("Conduit: call briefing first, with chat: \"C3\""),
            "{keyed}"
        );
        // after a compact or a clear: told to call briefing again for the rules it lost, and to
        // read the handoff again
        for (source, said) in [("compact", "compacted"), ("clear", "cleared")] {
            let after =
                now(&Project::of(Some("/w/app"), None), None, Some(source), Some("C3"), None).unwrap();
            let text = after["text"].as_str().unwrap();
            assert!(
                text.starts_with(&format!("Conduit: your context was {said}: call briefing with again: true and chat: \"C3\"")),
                "{text}"
            );
            assert!(text.contains("Re-read its handoff (get"), "{text}");
        }
        // another folder of the same name is another project
        let none = now(&Project::of(Some("/x/app"), None), None, None, None, None).unwrap();
        assert!(none["task"].is_null(), "{none}");
        for x in [&t, &other, &elsewhere] {
            tasks::update(
                &x.id,
                &serde_json::from_value(json!({ "status": "done" })).unwrap(),
                &Actor::You,
            )
            .unwrap();
        }
        // nothing in progress anywhere: the briefing line alone
        let quiet = now(&Project::of(Some("/w/app"), None), None, None, None, None).unwrap();
        assert_eq!(quiet["text"], json!("Conduit: call briefing first."), "{quiet}");
    }

    #[test]
    fn a_compact_and_an_end_are_noted_once_on_the_task_the_session_is_on() {
        let _g = fresh();
        let t = task("Carry on", "Conduit");
        let s = session_in("app", "/w/app");
        sessions::pick_task(&s, &t.id);
        call(&s, "get", "Read T1");
        let live: HashSet<String> = [s.clone()].into();
        let p = Project::of(Some("/w/app"), None);
        let n = ev("compact", &p, "auto", &from(None), &live).unwrap();
        assert_eq!(n.tasks, vec![t.short.clone()]);
        // nothing called since: the end adds nothing, nor does the connection closing
        assert!(ev("ended", &p, "Claude Code exited", &from(None), &live)
            .unwrap()
            .tasks
            .is_empty());
        sessions::end(&s).unwrap();
        let (log, _) = tasks::handoff_log(&t.id, 10).unwrap();
        assert_eq!(log.len(), 1, "{log:?}");
        assert_eq!(log[0].kind, "compact");
        assert!(
            log[0].text.starts_with("Context compacted at ")
                && log[0].text.contains("(auto) while get: Read T1"),
            "{}",
            log[0].text
        );
        assert_eq!(log[0].by, "conduit");
        assert_eq!(log[0].who.as_deref(), Some("app"));
        // a line Conduit notes is no handoff written: the task can still go stale
        assert_eq!(
            tasks::get(&t.id).unwrap().unwrap().handoff_by.as_deref(),
            Some("you")
        );
    }

    #[test]
    fn a_session_that_wrapped_up_leaves_no_line_and_one_that_went_on_after_does() {
        let _g = fresh();
        let t = task("Carry on", "Conduit");
        let s = session_in("app", "/w/app");
        sessions::pick_task(&s, &t.id);
        call(&s, "task_update", "Changed");
        call(&s, "summary_write", "Wrote");
        call(&s, "session_review", "Looked back");
        // reading after wrap-up is still wrapped up
        call(&s, "task_list", "Listed");
        sessions::end(&s).unwrap();
        assert_eq!(tasks::handoff_log(&t.id, 10).unwrap().1, 0);
        let s2 = session_in("app", "/w/app");
        sessions::pick_task(&s2, &t.id);
        call(&s2, "summary_write", "Wrote");
        call(&s2, "task_update", "Changed after");
        sessions::end_as(&s2, Ended::Idle).unwrap();
        let (log, _) = tasks::handoff_log(&t.id, 10).unwrap();
        assert_eq!(log.len(), 1);
        assert!(
            log[0]
                .text
                .contains("(idle for 8 hours) while task_update: Changed after"),
            "{}",
            log[0].text
        );
        // deleted by the user: no line
        let s3 = session_in("app", "/w/app");
        sessions::pick_task(&s3, &t.id);
        call(&s3, "task_update", "x");
        sessions::delete(&s3).unwrap();
        assert_eq!(tasks::handoff_log(&t.id, 10).unwrap().1, 1);
    }

    #[test]
    fn a_new_session_ends_only_the_sessions_whose_client_process_is_gone() {
        let _g = fresh();
        let t = task("Carry on", "Conduit");
        let p = Project::of(Some("/w/app"), None);
        let none: HashSet<String> = HashSet::new();
        // Claude Code was killed (or the machine restarted): the process its connection named
        // runs no more
        let exited = of_process(gone_pid(), &t, "Changed T1");
        // Conduit restarted: a client not back yet, that keeps no stream open and names no
        // process. Nothing says it is gone: it stays, and its next call goes through
        let not_back = session_in("app", "/w/app");
        call(&not_back, "get", "Read");
        // a client whose process runs, not connected now
        let running = of_process(std::process::id(), &t, "Read");
        // another token's, and one the user paused: not this hook's to end
        let theirs = sessions::start("Claude Code 2.1", Some("tok-2"), None).unwrap();
        sessions::set_project(&theirs, "app", Some("/w/app"));
        sessions::set_client_pid(&theirs, gone_pid());
        call(&theirs, "get", "Read");
        let paused = of_process(gone_pid(), &t, "Read");
        sessions::pause(&paused, true).unwrap();
        // and one in another project
        let away = session_in("web", "/w/web");
        sessions::set_client_pid(&away, gone_pid());
        call(&away, "get", "Read");

        let n = ev("start", &p, "", &from(Some(std::process::id() + 1)), &none).unwrap();
        assert_eq!(n.ended, vec![exited.clone()]);
        assert!(sessions::ended(&exited));
        for s in [&not_back, &running, &theirs, &paused, &away] {
            assert!(!sessions::ended(s), "{s} was ended");
        }
        assert_eq!(sessions::refusal(&not_back), None);
        let (log, _) = tasks::handoff_log(&t.id, 10).unwrap();
        assert!(
            log[0]
                .text
                .contains("(its client had exited) while task_update: Changed T1"),
            "{}",
            log[0].text
        );
        assert!(ev("nonsense", &Project::default(), "", &from(None), &none).is_err());
    }

    #[test]
    fn a_session_conduit_ended_takes_its_client_back_and_one_the_user_ended_refuses() {
        let _g = fresh();
        let t = task("Carry on", "Conduit");
        let s = of_process(gone_pid(), &t, "Changed");
        // its connection, as kept for a restart of Conduit
        db::with(|c| {
            c.execute(
                "INSERT INTO mcp_sessions (id, init, created_at) VALUES ('mcp-back', '{}', ?1)",
                [db::now()],
            )
        })
        .unwrap();
        sessions::link_connection("mcp-back", &s);
        sessions::end_as(&s, Ended::Exited).unwrap();
        let why = sessions::refusal(&s).unwrap();
        assert!(why.starts_with("Conduit ended this session"), "{why}");
        assert_eq!(
            sessions::of_connection("mcp-back"),
            None,
            "an ended session resumed"
        );
        // its client calls again after all: running again, and its connection carries on in it
        // after a restart as before
        assert!(sessions::reopen(&s));
        assert_eq!(sessions::refusal(&s), None);
        assert_eq!(
            sessions::of_connection("mcp-back").as_deref(),
            Some(s.as_str())
        );
        sessions::end_as(&s, Ended::ByUser).unwrap();
        let kept: i64 = db::with(|c| {
            c.query_row(
                "SELECT count(*) FROM mcp_sessions WHERE id = 'mcp-back'",
                [],
                |r| r.get(0),
            )
        })
        .unwrap();
        assert_eq!(kept, 0, "a session the user ended keeps its connection");
        assert!(!sessions::reopen(&s));
        assert!(sessions::refusal(&s)
            .unwrap()
            .starts_with("the user ended this session"));
    }

    #[test]
    fn a_hook_lands_on_the_session_of_the_client_that_sent_it() {
        let _g = fresh();
        let mine = task("Mine", "Conduit");
        let theirs = task("Theirs", "Conduit");
        // two Claude Codes in one folder; B called last, so it is the project's latest
        let (pa, pb) = (std::process::id(), std::process::id() + 7);
        let a = of_process(pa, &mine, "Changed mine");
        let b = of_process(pb, &theirs, "Changed theirs");
        let p = Project::of(Some("/w/app"), None);
        let live: HashSet<String> = [a.clone(), b.clone()].into();
        // A exits: the line goes on A's task, not on B's
        let n = ev("ended", &p, "Claude Code exited", &from(Some(pa)), &live).unwrap();
        assert_eq!(n.sessions, vec![a.clone()]);
        assert_eq!(n.tasks, vec![mine.short.clone()]);
        assert_eq!(tasks::handoff_log(&theirs.id, 10).unwrap().1, 0);
        // B compacts: only B is told again what it was told once
        let n = ev("compact", &p, "auto", &from(Some(pb)), &live).unwrap();
        assert_eq!(n.sessions, vec![b.clone()]);
        assert_eq!(n.tasks, vec![theirs.short.clone()]);
        // A's own interruption later is still noted (its mark was not used up by another's hook)
        call(&a, "task_update", "Changed mine again");
        sessions::end_as(&a, Ended::Gone).unwrap();
        let (log, _) = tasks::handoff_log(&mine.id, 10).unwrap();
        assert_eq!(log[0].kind, "interrupted", "{log:?}");
        assert_eq!(tasks::handoff_log(&theirs.id, 10).unwrap().1, 1);
    }

    #[test]
    fn without_a_process_to_tell_them_apart_a_hook_notes_nothing_rather_than_guess() {
        let _g = fresh();
        let t1 = task("One", "Conduit");
        let t2 = task("Two", "Conduit");
        let p = Project::of(Some("/w/app"), None);
        let a = session_in("app", "/w/app");
        sessions::pick_task(&a, &t1.id);
        call(&a, "task_update", "x");
        let b = session_in("app", "/w/app");
        sessions::pick_task(&b, &t2.id);
        call(&b, "task_update", "y");
        let both: HashSet<String> = [a.clone(), b.clone()].into();
        // two going, neither named: nothing noted, and why
        let n = ev("compact", &p, "auto", &from(Some(4242)), &both).unwrap();
        assert!(n.sessions.is_empty() && n.tasks.is_empty(), "{n:?}");
        assert!(
            n.unsure.as_deref().unwrap().starts_with("2 sessions"),
            "{n:?}"
        );
        assert_eq!(tasks::handoff_log(&t1.id, 10).unwrap().1, 0);
        assert_eq!(tasks::handoff_log(&t2.id, 10).unwrap().1, 0);
        // B's connection names another process: A is the only one that can be the sender
        sessions::set_client_pid(&b, 4343);
        let n = ev("compact", &p, "auto", &from(Some(4242)), &both).unwrap();
        assert_eq!(n.sessions, vec![a.clone()]);
        // a hook that names no process cannot rule B out
        call(&a, "get", "z");
        let n = ev("compact", &p, "auto", &from(None), &both).unwrap();
        assert!(n.sessions.is_empty() && n.unsure.is_some(), "{n:?}");
    }

    #[test]
    fn a_hook_leaves_another_token_s_sessions_and_a_paused_one_alone_and_writes_no_secret() {
        let _g = fresh();
        let t = task("Carry on", "Conduit");
        let p = Project::of(Some("/w/app"), None);
        let s = of_process(4242, &t, "Changed");
        let live: HashSet<String> = [s.clone()].into();
        let other = Sender {
            token: Some("tok-2".into()),
            pid: Some(4242),
            ..Default::default()
        };
        assert!(ev("ended", &p, "Claude Code exited", &other, &live)
            .unwrap()
            .sessions
            .is_empty());
        sessions::pause(&s, true).unwrap();
        assert!(ev("compact", &p, "auto", &from(Some(4242)), &live)
            .unwrap()
            .sessions
            .is_empty());
        sessions::pause(&s, false).unwrap();
        assert_eq!(tasks::handoff_log(&t.id, 10).unwrap().1, 0);
        // a reason holding a secret is not written; a long one is cut
        let n = ev(
            "ended",
            &p,
            "Login for UAT: user admin, password: hunter2x",
            &from(Some(4242)),
            &live,
        )
        .unwrap();
        assert_eq!(n.tasks, vec![t.short.clone()]);
        let (log, _) = tasks::handoff_log(&t.id, 10).unwrap();
        assert!(log[0].text.contains("(other) while"), "{}", log[0].text);
        assert!(!log[0].text.contains("hunter2x"));
        call(&s, "get", "Read");
        ev("compact", &p, &"y".repeat(500), &from(Some(4242)), &live).unwrap();
        let (log, _) = tasks::handoff_log(&t.id, 10).unwrap();
        assert!(log[0].text.len() < 200, "{}", log[0].text);
    }
}
