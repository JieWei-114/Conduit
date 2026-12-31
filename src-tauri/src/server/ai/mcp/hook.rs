//! What the assistants' hooks call (see `docs/AI.md`, "Carrying on across sessions"):
//! `GET /api/ai/now`, what a project's assistant is on now, in a few lines to print as a session
//! starts; `POST /api/ai/event`, a
//! conversation starting, compacting, clearing or ending, noted on the task its session was on,
//! answered with what to print. Every client's hook input is read here, in one place: Claude
//! Code's and Codex's (`hook_event_name`, snake_case), Cursor's (`sessionStart`, `conversation_id`,
//! `workspace_roots`) and Antigravity's (`hookEventName`, camelCase); Conduit's hook helper
//! (`hook_cli`) prints the answer in the form each client takes.
//!
//! Loopback only, like every route (the guard), with the MCP bearer token (or the hook token
//! Conduit's own helper reads, good for these two routes alone) instead of the window's session
//! key: a hook is a program on this machine. A hook touches only its token's sessions, none the
//! user paused, and lands on the session of the conversation it names (its client's own id, tied
//! to a session by the briefing that passed its key), else of the client process it names
//! (`X-Conduit-Client-Pid`). What they answer reaches the assistant, so it is masked as a tool's
//! answer is.

use axum::{
    extract::{Query, Request},
    http::{header, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing, Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::auth::{require_hook_token, set_hook_token};
use super::{agent_tools, client_pid, instructions, tools};
use crate::server::ai::{mask, panel};
use panel::continuity::{self, Project, Said, Sender};

pub fn routes() -> Router {
    Router::new()
        .route("/now", routing::get(now_route))
        .route("/event", routing::post(event_route))
        .route_layer(middleware::from_fn(require_hook_token))
}

/// Files given to a chat in Henchmen (`/api/ai/files/…`): with a token the user made (Rules, Tokens),
/// as far as it may read files. Never with the hooks', nor the default one: that one is in the
/// settings of every assistant, which could then add to the user's files unasked.
pub fn file_routes() -> Router {
    async fn may(Extension(who): Extension<panel::rules::TokenIdentity>, request: Request, next: middleware::Next) -> Response {
        let refused = match agent_tools(&who) {
            _ if who.token_id.is_none() => Some("files are taken with a token of their own: make one for Henchmen in Conduit (AI, Rules, Tokens)".to_string()),
            Ok(tools) => panel::rules::refusal("source_read", tools.as_deref()),
            Err(why) => Some(why),
        };
        match refused {
            Some(why) => (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": why }))).into_response(),
            None => next.run(request).await,
        }
    }
    panel::sources::chat_routes().layer(middleware::from_fn(may)).layer(middleware::from_fn(super::auth::require_token))
}

/// What waits for the user in another app (`/api/ai/waits`, see `panel::waits`): with a token the
/// user made for it, never the one every assistant has.
pub fn wait_routes() -> Router {
    async fn may(Extension(who): Extension<panel::rules::TokenIdentity>, request: Request, next: middleware::Next) -> Response {
        if who.token_id.is_none() {
            let why = "an app says what waits with a token of its own: make one in Conduit (AI, Rules, Tokens)";
            return (StatusCode::FORBIDDEN, Json(json!({ "ok": false, "error": why }))).into_response();
        }
        next.run(request).await
    }
    panel::waits::said_routes().layer(middleware::from_fn(may)).layer(middleware::from_fn(super::auth::require_token))
}

/// The file Conduit's hook helper reads to find the running Conduit: its port, and the hook token
/// (made once, kept across starts). Beside the settings, owner-only.
pub const HOOK_FILE: &str = "conduit-hook.json";

/// The port the hook file names, once this Conduit serves (see [`publish`]).
static PUBLISHED: std::sync::OnceLock<u16> = std::sync::OnceLock::new();

/// Say where this Conduit listens, for the hook helper: written once it serves on `port`. A
/// failure is said and leaves the hooks to the client's own setting of the token.
pub fn publish(port: u16) {
    let _ = PUBLISHED.set(port);
    write_hook_file(port, true);
}

/// A new hook token, when the default token was replaced (a leak suspected): the old one is
/// refused from now on, as the old default token is.
pub(super) fn new_hook_token() {
    if let Some(port) = PUBLISHED.get() {
        write_hook_file(*port, false);
    }
}

/// The hook file: the port, and the hook token (the one there, when `keep`, else a new one).
fn write_hook_file(port: u16, keep: bool) {
    let dir = match crate::server::settings::running().file.parent() {
        Some(d) => d.to_path_buf(),
        None => return,
    };
    let path = dir.join(HOOK_FILE);
    let kept = std::fs::read_to_string(&path)
        .ok()
        .filter(|_| keep)
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["token"].as_str().map(str::to_string))
        .filter(|t| t.len() >= 32 && t.bytes().all(|b| b.is_ascii_alphanumeric()));
    let token = kept.unwrap_or_else(|| {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    });
    set_hook_token(&token);
    let body = json!({
        "url": format!("http://127.0.0.1:{port}"),
        "token": token,
        "pid": std::process::id(),
    });
    // owner-only from the moment it exists: a new file beside it, moved over it
    let tmp = dir.join(format!(".{HOOK_FILE}.{}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let _ = std::fs::remove_file(&tmp);
        let mut f = o.open(&tmp)?;
        f.write_all(body.to_string().as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        eprintln!(
            "ai panel: {} could not be written ({e}); hooks find Conduit by their client's own setting only",
            path.display()
        );
    }
}

/// What a hook may be told: what `get` would give the token's assistant (none while that tool
/// is switched off, or the token's agent may not use it). Paused, it is told so in a line.
fn refused(who: &panel::rules::TokenIdentity, tool: &str, f: &Format) -> Option<Response> {
    let allowed = match agent_tools(who) {
        Ok(a) => a,
        Err(why) => return Some((StatusCode::FORBIDDEN, why).into_response()),
    };
    match panel::rules::refusal(tool, allowed.as_deref()) {
        None => None,
        Some(_) if panel::rules::value("paused") == Value::Bool(true) => Some(say(
            f,
            json!({ "paused": true, "text": "Conduit: the user has paused the assistant (AI panel, Rules)." }),
        )),
        Some(why) => Some((StatusCode::FORBIDDEN, why).into_response()),
    }
}

#[derive(Debug, Default, Deserialize)]
struct Format {
    /// `text`: the lines alone, as a hook prints them
    #[serde(default)]
    format: String,
    /// Whose hook it is: claude-code, codex, cursor, antigravity (left out, or another word: told
    /// by the input's shape)
    #[serde(default)]
    client: String,
}

/// The answer as JSON, or (`format=text`) its `text` alone: what a hook prints.
fn say(f: &Format, v: Value) -> Response {
    let v = mask::mask_notes_for_ai(v);
    if f.format == "text" {
        let text = v["text"].as_str().unwrap_or("").to_string();
        return (
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            if text.is_empty() { text } else { text + "\n" },
        )
            .into_response();
    }
    Json(v).into_response()
}

#[derive(Debug, Deserialize)]
struct NowArgs {
    /// The folder the session runs in (Claude Code's `cwd`)
    cwd: Option<String>,
    /// Or the project by name
    project: Option<String>,
    /// The others in progress of this topic (default: the current task's)
    topic: Option<String>,
    /// Why it is asked: startup, resume, clear, compact
    source: Option<String>,
}

async fn now_route(
    Extension(who): Extension<panel::rules::TokenIdentity>,
    Query(f): Query<Format>,
    Query(a): Query<NowArgs>,
) -> Response {
    if let Some(r) = refused(&who, "get", &f) {
        return r;
    }
    let project = Project::of(a.cwd.as_deref(), a.project.as_deref());
    let r = tokio::task::spawn_blocking(move || {
        continuity::now(&project, a.topic.as_deref(), a.source.as_deref(), None, None)
    })
    .await;
    match r {
        Ok(Ok(v)) => say(&f, v),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The clients whose hooks Conduit reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    ClaudeCode,
    Codex,
    Cursor,
    Antigravity,
}

impl Client {
    pub(crate) fn named(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" => Client::ClaudeCode,
            "codex" => Client::Codex,
            "cursor" | "cursor-agent" => Client::Cursor,
            "antigravity" | "agy" => Client::Antigravity,
            _ => return None,
        })
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude-code",
            Client::Codex => "codex",
            Client::Cursor => "cursor",
            Client::Antigravity => "antigravity",
        }
    }

    /// As a line on a task names it
    fn name(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::Codex => "Codex",
            Client::Cursor => "Cursor",
            Client::Antigravity => "Antigravity",
        }
    }

    /// Told by the input's shape, when the hook did not say: Antigravity's keys are camelCase;
    /// Cursor's name its version and the conversation; the rest is Claude Code's (an older
    /// `conduit-hook.sh` sends it as it is). Codex's input is Claude Code's shape: its hook says
    /// `client=codex`.
    pub(crate) fn of_input(v: &serde_json::Map<String, Value>) -> Self {
        if v.contains_key("hookEventName") || v.contains_key("conversationId") {
            Client::Antigravity
        } else if v.contains_key("cursor_version")
            || v.contains_key("conversation_id")
            || v.contains_key("workspace_roots")
        {
            Client::Cursor
        } else {
            Client::ClaudeCode
        }
    }
}

/// One hook's input, as Conduit reads it whatever client sent it. What a line on a task says
/// (`why`) is Conduit's own words for the values the clients send: anything else is `other`, so
/// what a caller writes never reaches a task's handoff.
#[derive(Debug, PartialEq)]
struct Hook {
    client: Client,
    /// start, compact, cleared, ended
    kind: &'static str,
    why: String,
    /// whether it is answered with `now` (a start, or a start after a compact or a clear)
    answers: bool,
    /// how the conversation started: startup, resume, clear, compact (empty: no start)
    source: &'static str,
    /// the conversation ended: clear (it goes on under a new key), end
    ends: Option<&'static str>,
    /// the client's own id for the conversation
    conversation: Option<String>,
    /// the folder it runs in: its workspace's root, else its working folder
    folder: Option<String>,
}

/// A string field of the input, the first of `keys` there is.
fn field<'a>(v: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

/// The first of a list field of folders (Cursor's `workspace_roots`, Antigravity's
/// `workspacePaths`).
fn first_of<'a>(v: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    v.get(key)?.as_array()?.first()?.as_str()
}

/// A conversation id as a client gives it: short, printable; anything else is none.
fn conversation_id(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty() && s.chars().count() <= 200 && !s.chars().any(char::is_control))
        .then(|| s.to_string())
}

/// A folder as a hook names it: an absolute path, of a sane length.
fn folder_of(s: &str) -> Option<String> {
    let s = s.trim();
    (s.starts_with('/') && s.len() <= 1024 && !s.chars().any(char::is_control))
        .then(|| s.to_string())
}

fn read_hook(v: &Value, client: Option<Client>) -> Result<Hook, String> {
    let Some(o) = v.as_object() else {
        return Err("a hook's input is a JSON object".into());
    };
    let client = client.unwrap_or_else(|| Client::of_input(o));
    let c = client.name();
    let event = field(o, &["hook_event_name", "hookEventName"]).unwrap_or("");
    let (kind, why, answers, source, ends): (&str, String, bool, &str, Option<&str>) =
        match event.to_ascii_lowercase().as_str() {
            "sessionstart" => match field(o, &["source"]).unwrap_or("startup") {
                "clear" => ("cleared", "/clear".into(), true, "clear", None),
                // PreCompact noted it already, when that hook is set up; the line is not made twice
                "compact" => ("compact", "compacted".into(), true, "compact", None),
                "resume" => ("start", String::new(), true, "resume", None),
                _ => ("start", String::new(), true, "startup", None),
            },
            // Codex has both; one noted, the other finds nothing new to note
            "precompact" | "postcompact" => (
                "compact",
                match field(o, &["trigger"]) {
                    Some("manual") => "/compact",
                    Some("auto") | None => "auto",
                    Some(_) => "other",
                }
                .into(),
                false,
                "",
                None,
            ),
            "sessionend" => match field(o, &["reason"]).unwrap_or("other") {
                // the conversation goes on under the key the next start gives
                "clear" => ("cleared", "/clear".into(), false, "", Some("clear")),
                "logout" => ("ended", format!("{c} logged out"), false, "", Some("end")),
                "prompt_input_exit" | "exit" => {
                    ("ended", format!("{c} exited"), false, "", Some("end"))
                }
                "resume" => (
                    "ended",
                    format!("{c} went to another conversation"),
                    false,
                    "",
                    Some("end"),
                ),
                "completed" => ("ended", format!("{c} ended the session"), false, "", Some("end")),
                r @ ("aborted" | "error") => (
                    "ended",
                    format!("{c} ended the session: {r}"),
                    false,
                    "",
                    Some("end"),
                ),
                _ => (
                    "ended",
                    format!("{c} ended the session: other"),
                    false,
                    "",
                    Some("end"),
                ),
            },
            "" => {
                return Err(
                    "the hook's event is missing (hook_event_name, or hookEventName): send the hook's input as the client gave it".into(),
                )
            }
            _ => {
                return Err(format!(
                    "{} is not a hook Conduit takes: SessionStart, PreCompact, PostCompact or SessionEnd (Cursor: sessionStart, preCompact, sessionEnd)",
                    panel::clip(event, 40)
                ))
            }
        };
    let conversation =
        field(o, &["conversation_id", "conversationId", "session_id"]).and_then(conversation_id);
    // a workspace's root before the working folder, which may be a folder inside it
    let folder = first_of(o, "workspace_roots")
        .or_else(|| first_of(o, "workspacePaths"))
        .or_else(|| field(o, &["cwd"]))
        .and_then(folder_of);
    Ok(Hook {
        client,
        kind,
        why,
        answers,
        source,
        ends,
        conversation,
        folder,
    })
}

async fn event_route(
    Extension(who): Extension<panel::rules::TokenIdentity>,
    Query(f): Query<Format>,
    request: Request,
) -> Response {
    let pid = client_pid(request.headers());
    // it writes on tasks: what task_update may, as the token's assistant
    if let Some(r) = refused(&who, "task_update", &f) {
        return r;
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), 64 * 1024).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "a hook's input is small").into_response();
    };
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("not a hook's input ({e})")).into_response()
        }
    };
    let h = match read_hook(&v, Client::named(&f.client)) {
        Ok(h) => h,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    let from = Sender {
        token: who.token_id.clone(),
        pid,
        client: h.client.id().into(),
        conversation: h.conversation.clone(),
    };
    let project = Project::of(h.folder.as_deref(), None);
    // a new session: the connections whose client went away (the sweep's own rule) are closed
    // now rather than at its next round, so their sessions end before the project is looked at
    if h.kind == "start" {
        super::close_gone_connections().await;
    }
    let live = super::live_sessions();
    let kind = h.kind;
    type Done = (Value, Vec<String>, Vec<String>);
    let r = tokio::task::spawn_blocking(move || -> Result<Done, String> {
        let said = Said {
            kind: h.kind,
            why: &h.why,
            source: h.source,
            ends: h.ends,
        };
        let noted = continuity::event(&said, &project, &from, &live)?;
        let named = project.name.as_deref().unwrap_or("no project");
        if let Some(u) = &noted.unsure {
            eprintln!(
                "ai panel: warning: {} hook {} ({named}) noted nothing: {u}",
                from.client, h.kind
            );
        }
        eprintln!(
            "ai panel: {} hook {} ({named}){}{}{}",
            from.client,
            h.kind,
            noted
                .chat
                .as_deref()
                .map(|k| format!(", conversation {k}"))
                .unwrap_or_default(),
            if noted.tasks.is_empty() {
                String::new()
            } else {
                format!("; noted on {}", noted.tasks.join(", "))
            },
            if noted.ended.is_empty() {
                String::new()
            } else {
                format!("; ended {} left open", noted.ended.len())
            }
        );
        let mut v = if h.answers {
            // the start, else what it started after: a compact or a clear
            let source = match h.kind {
                "compact" => "compact",
                "cleared" => "clear",
                _ => h.source,
            };
            // the task of the session it is about, when that one is known for sure
            let own = match noted.sessions.as_slice() {
                [one] => Some(one.as_str()),
                _ => noted.own.as_deref(),
            };
            continuity::now(&project, None, Some(source), noted.chat.as_deref(), own)?
        } else {
            json!({ "text": "" })
        };
        v["noted"] = json!(noted.tasks);
        v["ended"] = json!(noted.ended.len());
        if let Some(k) = &noted.chat {
            v["chat"] = json!(k);
        }
        if let Some(u) = &noted.unsure {
            v["unsure"] = json!(u);
        }
        Ok((v, noted.sessions, noted.closed))
    })
    .await;
    match r {
        Ok(Ok((v, sessions, closed))) => {
            // compacted or cleared, the assistant lost what it was told once: its next briefing
            // gives the rules and each explanation again
            if matches!(kind, "compact" | "cleared") {
                for s in &sessions {
                    instructions::forget(s);
                    tools::briefing::forget(s);
                }
            }
            // a conversation its client ended: its connection (which may carry others) lets go
            for s in &closed {
                super::let_go(s);
                instructions::forget(s);
                tools::briefing::forget(s);
            }
            say(&f, v)
        }
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(v: Value) -> Result<Hook, String> {
        read_hook(&v, None)
    }

    fn said(h: &Hook) -> (&'static str, &str, bool) {
        (h.kind, h.why.as_str(), h.answers)
    }

    #[test]
    fn claude_code_s_hooks_are_read_as_before() {
        let h = hook(json!({ "hook_event_name": "SessionStart", "source": "startup", "cwd": "/w", "session_id": "s-1" })).unwrap();
        assert_eq!(said(&h), ("start", "", true));
        assert_eq!(h.client, Client::ClaudeCode);
        assert_eq!(h.conversation.as_deref(), Some("s-1"));
        assert_eq!(h.folder.as_deref(), Some("/w"));
        let h = hook(json!({ "hook_event_name": "SessionStart", "source": "clear" })).unwrap();
        assert_eq!((h.kind, h.source), ("cleared", "clear"));
        let h = hook(json!({ "hook_event_name": "SessionStart", "source": "compact" })).unwrap();
        assert_eq!((h.kind, h.source), ("compact", "compact"));
        assert_eq!(
            said(&hook(json!({ "hook_event_name": "PreCompact", "trigger": "manual" })).unwrap()),
            ("compact", "/compact", false)
        );
        assert_eq!(hook(json!({ "hook_event_name": "PreCompact" })).unwrap().why, "auto");
        // a /clear ends the conversation, which goes on under the key the next start gives
        let h = hook(json!({ "hook_event_name": "SessionEnd", "reason": "clear" })).unwrap();
        assert_eq!((h.kind, h.ends), ("cleared", Some("clear")));
        let h = hook(json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit" }))
            .unwrap();
        assert_eq!(said(&h), ("ended", "Claude Code exited", false));
        assert_eq!(h.ends, Some("end"));
        assert!(hook(json!({ "hook_event_name": "Stop" })).is_err());
        assert!(hook(json!({})).is_err());
        assert!(hook(json!([1])).is_err());
    }

    // before: Codex's PostCompact, Cursor's and Antigravity's hooks were all refused (400)
    #[test]
    fn every_client_s_hooks_are_read_in_one_place() {
        // Codex: Claude Code's shape, with PostCompact besides; its hook says it is Codex
        let codex = |v: Value| read_hook(&v, Some(Client::Codex)).unwrap();
        let h = codex(json!({ "hook_event_name": "PostCompact", "trigger": "auto", "session_id": "th-9", "cwd": "/w/app", "model": "gpt" }));
        assert_eq!((h.kind, h.why.as_str(), h.client), ("compact", "auto", Client::Codex));
        assert_eq!(h.conversation.as_deref(), Some("th-9"));
        let h = codex(json!({ "hook_event_name": "SessionEnd", "reason": "other" }));
        assert_eq!(h.why, "Codex ended the session: other");
        // Cursor: camelCase events, the conversation and the workspace's root
        let cursor = json!({ "hook_event_name": "sessionStart", "conversation_id": "cv-1", "session_id": "cv-1", "cursor_version": "1.0", "workspace_roots": ["/w/app"], "model": "x" });
        let h = hook(cursor).unwrap();
        assert_eq!((h.kind, h.answers, h.client), ("start", true, Client::Cursor));
        assert_eq!(h.conversation.as_deref(), Some("cv-1"));
        assert_eq!(h.folder.as_deref(), Some("/w/app"));
        let h = hook(json!({ "hook_event_name": "preCompact", "conversation_id": "cv-1", "trigger": "manual" })).unwrap();
        assert_eq!((h.kind, h.why.as_str()), ("compact", "/compact"));
        for (reason, why) in [
            ("completed", "Cursor ended the session"),
            ("aborted", "Cursor ended the session: aborted"),
            ("error", "Cursor ended the session: error"),
        ] {
            let h = hook(json!({ "hook_event_name": "sessionEnd", "conversation_id": "cv-1", "reason": reason })).unwrap();
            assert_eq!((h.kind, h.why.as_str(), h.ends), ("ended", why, Some("end")));
        }
        // Antigravity: camelCase keys; its workspace before its working folder (a folder inside)
        let h = hook(json!({ "hookEventName": "SessionStart", "conversationId": "ag-1", "workspacePaths": ["/w/app"], "cwd": "/w/app/sub", "modelName": "g" })).unwrap();
        assert_eq!((h.kind, h.client), ("start", Client::Antigravity));
        assert_eq!(h.conversation.as_deref(), Some("ag-1"));
        assert_eq!(h.folder.as_deref(), Some("/w/app"));
        // the client named by the hook wins over the shape
        assert_eq!(
            read_hook(&json!({ "hook_event_name": "SessionStart" }), Client::named("codex"))
                .unwrap()
                .client,
            Client::Codex
        );
        assert_eq!(Client::named("emacs"), None);
    }

    #[test]
    fn what_a_caller_writes_never_reaches_a_line_nor_a_conversation_id_unchecked() {
        // Conduit's words, else `other`
        let long = "x".repeat(60_000);
        assert_eq!(hook(json!({ "hook_event_name": "PreCompact", "trigger": long })).unwrap().why, "other");
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionEnd", "reason": "password=hunter2" }))
                .unwrap()
                .why,
            "Claude Code ended the session: other"
        );
        // an id too long or with control characters, a folder that is no absolute path: none
        let h = hook(json!({ "hook_event_name": "SessionStart", "session_id": "a".repeat(201), "cwd": "relative/dir" })).unwrap();
        assert_eq!((h.conversation, h.folder), (None, None));
        let h = hook(json!({ "hook_event_name": "SessionStart", "session_id": "a\nb" })).unwrap();
        assert_eq!(h.conversation, None);
        // an unknown event is named back cut short
        let e = hook(json!({ "hook_event_name": "y".repeat(500) })).unwrap_err();
        assert!(e.len() < 300, "{e}");
    }
}
