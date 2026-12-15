//! What Claude Code's hooks call (see `docs/AI.md`, Hooks): `GET /api/ai/now`, what a project's
//! assistant is on now, in a few lines to print as a session starts; `POST /api/ai/event`, a
//! session starting, compacting, clearing or ending, noted on the task it was on, answered with
//! what to print. Loopback only, like every route (the guard), with the MCP bearer token instead
//! of the window's session key: a hook is a script on this machine, set up with the same token
//! as the assistant's connection. A hook touches only its token's sessions, none the user paused,
//! and lands on the session of the client process it names (`X-Conduit-Client-Pid`, as the
//! connection named it). What they answer reaches the assistant, so it is masked as a tool's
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

use super::auth::require_token;
use super::{agent_tools, client_pid, instructions, tools};
use crate::server::ai::{mask, panel};
use panel::continuity::{self, Project, Sender};

pub fn routes() -> Router {
    Router::new()
        .route("/now", routing::get(now_route))
        .route("/event", routing::post(event_route))
        .route_layer(middleware::from_fn(require_token))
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
        continuity::now(&project, a.topic.as_deref(), a.source.as_deref())
    })
    .await;
    match r {
        Ok(Ok(v)) => say(&f, v),
        Ok(Err(e)) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// What a hook sends: Claude Code's hook input as it comes (`hook_event_name`, `cwd`, and
/// `source`, `trigger` or `reason`), passed on unread by the script. Unknown fields are
/// Claude Code's own (`session_id`, `transcript_path`): not kept. Which session sent it is the
/// client process the script names in a header (see [`client_pid`]).
#[derive(Debug, Default, Deserialize)]
struct HookInput {
    hook_event_name: Option<String>,
    cwd: Option<String>,
    /// SessionStart: startup, resume, clear, compact
    source: Option<String>,
    /// PreCompact: manual, auto
    trigger: Option<String>,
    /// SessionEnd: clear, logout, prompt_input_exit, other…
    reason: Option<String>,
}

/// One hook's input, as what Conduit notes (kind, why) and whether it answers with `now`. The
/// `why` is Conduit's own words for the values Claude Code sends: anything else is `other`, so
/// what a caller writes never reaches a task's handoff.
fn read_hook(h: &HookInput) -> Result<(&'static str, &'static str, bool), String> {
    let event = h.hook_event_name.as_deref().unwrap_or("");
    Ok(match event {
        "SessionStart" => match h.source.as_deref().unwrap_or("startup") {
            "clear" => ("cleared", "/clear", true),
            // PreCompact noted it already, when that hook is set up; the line is not made twice
            "compact" => ("compact", "compacted", true),
            _ => ("start", "", true),
        },
        "PreCompact" => (
            "compact",
            match h.trigger.as_deref() {
                Some("manual") => "/compact",
                Some("auto") | None => "auto",
                Some(_) => "other",
            },
            false,
        ),
        "SessionEnd" => match h.reason.as_deref().unwrap_or("other") {
            // SessionStart (clear) notes it, on the session that goes on
            "clear" => ("none", "", false),
            "logout" => ("ended", "Claude Code logged out", false),
            "prompt_input_exit" => ("ended", "Claude Code exited", false),
            _ => ("ended", "Claude Code ended the session: other", false),
        },
        "" => {
            return Err("hook_event_name is missing: send Claude Code's hook input as it is".into())
        }
        e => {
            return Err(format!(
                "{e} is not a hook Conduit takes: SessionStart, PreCompact or SessionEnd"
            ))
        }
    })
}

async fn event_route(
    Extension(who): Extension<panel::rules::TokenIdentity>,
    Query(f): Query<Format>,
    request: Request,
) -> Response {
    let from = Sender {
        token: who.token_id.clone(),
        pid: client_pid(request.headers()),
    };
    // it writes on tasks: what task_update may, as the token's assistant
    if let Some(r) = refused(&who, "task_update", &f) {
        return r;
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), 64 * 1024).await else {
        return (StatusCode::PAYLOAD_TOO_LARGE, "a hook's input is small").into_response();
    };
    let h: HookInput = match serde_json::from_slice(&body) {
        Ok(h) => h,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("not a hook's input ({e})")).into_response()
        }
    };
    let (kind, why, answers) = match read_hook(&h) {
        Ok(x) => x,
        Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
    };
    let project = Project::of(h.cwd.as_deref(), None);
    let source = h.source.clone();
    let event = h.hook_event_name.clone().unwrap_or_default();
    // a new session: the connections whose client went away (the sweep's own rule) are closed
    // now rather than at its next round, so their sessions end before the project is looked at
    if kind == "start" {
        super::close_gone_connections().await;
    }
    let live = super::live_sessions();
    type Done = (Value, Vec<String>, &'static str);
    let r = tokio::task::spawn_blocking(move || -> Result<Done, String> {
        let noted = if kind == "none" {
            Default::default()
        } else {
            continuity::event(kind, &project, why, &from, &live)?
        };
        if let Some(u) = &noted.unsure {
            eprintln!(
                "ai panel: warning: hook {event} ({}) noted nothing: {u}",
                project.name.as_deref().unwrap_or("no project")
            );
        }
        eprintln!(
            "ai panel: hook {event} ({}){}{}",
            project.name.as_deref().unwrap_or("no project"),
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
        let mut v = if answers {
            continuity::now(&project, None, source.as_deref())?
        } else {
            json!({ "text": "" })
        };
        v["noted"] = json!(noted.tasks);
        v["ended"] = json!(noted.ended.len());
        if let Some(u) = &noted.unsure {
            v["unsure"] = json!(u);
        }
        Ok((v, noted.sessions, kind))
    })
    .await;
    match r {
        Ok(Ok((v, sessions, kind))) => {
            // compacted or cleared, the assistant lost what it was told once: its next briefing
            // gives the rules and each explanation again
            if matches!(kind, "compact" | "cleared") {
                for s in &sessions {
                    instructions::forget(s);
                    tools::briefing::forget(s);
                }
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

    fn hook(v: Value) -> Result<(&'static str, &'static str, bool), String> {
        read_hook(&serde_json::from_value(v).unwrap())
    }

    #[test]
    fn each_hook_is_read_as_what_conduit_notes() {
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionStart", "source": "startup", "cwd": "/w" }))
                .unwrap(),
            ("start", "", true)
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionStart", "source": "clear" }))
                .unwrap()
                .0,
            "cleared"
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionStart", "source": "compact" }))
                .unwrap()
                .0,
            "compact"
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "PreCompact", "trigger": "manual" })).unwrap(),
            ("compact", "/compact", false)
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "PreCompact" })).unwrap().1,
            "auto"
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionEnd", "reason": "clear" }))
                .unwrap()
                .0,
            "none"
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit" }))
                .unwrap(),
            ("ended", "Claude Code exited", false)
        );
        // Claude Code's own fields are taken and left
        assert!(hook(
            json!({ "hook_event_name": "SessionEnd", "session_id": "x", "transcript_path": "/t" })
        )
        .is_ok());
        assert!(hook(json!({ "hook_event_name": "Stop" })).is_err());
        // what a caller writes is never what the line says: Conduit's words, else `other`
        let long = "x".repeat(60_000);
        assert_eq!(
            hook(json!({ "hook_event_name": "PreCompact", "trigger": long }))
                .unwrap()
                .1,
            "other"
        );
        assert_eq!(
            hook(json!({ "hook_event_name": "SessionEnd", "reason": "password=hunter2" })).unwrap(),
            ("ended", "Claude Code ended the session: other", false)
        );
        assert!(hook(json!({})).is_err());
    }
}
