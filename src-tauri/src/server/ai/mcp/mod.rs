//! Conduit as an MCP server, so Claude (or any MCP client) can work with the user's console: the
//! AI panel (tasks, notes, the inbox, agents), requests it prepares for the user to send, and
//! reads and waits through the connections the user allows (see `assistant`). Served at `/mcp`
//! on the same loopback port as the UI.
//!
//! Who can call it: the server only listens on loopback, and every route refuses a non-loopback
//! `Host`, a request through an HTTP tunnel and a request from another web site
//! (`crate::server::guard`). The rest of the API needs the window's session key, so a program on
//! this machine reaches it only through here; `/mcp` needs the bearer token kept in
//! `conduit-mcp-token` beside the settings store, readable only by the user's own account. The
//! token is never sent over HTTP: the connect command reads it from that file.
//!
//! Layout: this file wires the server (sessions, the tool list, calls, prompts); `auth` keeps the
//! token, `connect` the Connect page's routes, `instructions` and `prompts` the texts, `news` what
//! an answer brings besides its data, `answer` how an answer leaves, and `tools/` the tools by area.

mod answer;
mod auth;
mod connect;
mod instructions;
mod news;
mod prompts;
mod tools;

pub use connect::info_routes;

use std::sync::Arc;

use axum::{middleware, Router};
use once_cell::sync::Lazy;
use rmcp::{
    handler::server::router::tool::ToolRouter,
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    tool_handler,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
    ErrorData as McpError, ServerHandler,
};
use serde_json::{json, Value};

use crate::server::ai::{mask, panel};

use answer::mask_answer;
use auth::require_token;
use instructions::INSTRUCTIONS;
use news::{answers_notes, attention_news, inbox_news};
use prompts::{tidy_prompt, CONTINUE, CONTINUE_TASK, START, WRAP_UP};

/// A tool as the assistant is given it: its schema without what tells it nothing (the JSON
/// Schema dialect, `null` beside the type of a field that is optional anyway, a number's storage
/// format). The same fields, the same meaning, fewer tokens in every session's context.
fn slim_tool(mut t: rmcp::model::Tool) -> rmcp::model::Tool {
    let mut schema = Value::Object((*t.input_schema).clone());
    slim_schema(&mut schema);
    if let Value::Object(o) = schema {
        t.input_schema = std::sync::Arc::new(o);
    }
    t.output_schema = None;
    t
}

fn slim_schema(v: &mut Value) {
    match v {
        Value::Object(o) => {
            o.remove("$schema");
            o.remove("format");
            // ["string", "null"] → "string": a field left out is the same as null here
            if let Some(Value::Array(types)) = o.get("type") {
                let kept: Vec<Value> = types.iter().filter(|t| *t != "null").cloned().collect();
                if kept.len() == 1 {
                    o.insert("type".into(), kept[0].clone());
                }
            }
            for x in o.values_mut() {
                slim_schema(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(slim_schema),
        _ => {}
    }
}

/// The connections that listed the tools: told when the list changes (a tool switched on or off).
static LISTENERS: Lazy<
    std::sync::Mutex<std::collections::HashMap<String, rmcp::Peer<rmcp::RoleServer>>>,
> = Lazy::new(Default::default);

/// Tell every connected assistant to list the tools again; one that went away is forgotten.
pub fn tools_changed() {
    let peers = std::mem::take(&mut *LISTENERS.lock().unwrap_or_else(|e| e.into_inner()));
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        return;
    };
    rt.spawn(async move {
        for (s, p) in peers {
            if p.notify_tool_list_changed().await.is_ok() {
                LISTENERS
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .entry(s)
                    .or_insert(p);
            }
        }
    });
}

#[derive(Clone)]
pub struct Conduit {
    tool_router: ToolRouter<Self>,
    /// This connection's session in the AI panel, made with its first call; shared by every
    /// copy of the handler, and ended when the last goes (the connection closed).
    session: Arc<SessionSlot>,
}

#[derive(Default)]
struct SessionSlot {
    id: std::sync::Mutex<Option<String>>,
    /// Whether the client was asked which folder it works in (once per connection).
    asked_project: std::sync::atomic::AtomicBool,
}

/// The sessions a connection holds now: the rest, idle long enough, are ended (see
/// `sessions::end_idle`).
static HELD: Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
    Lazy::new(Default::default);

pub fn held_sessions() -> std::collections::HashSet<String> {
    HELD.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The connection went: its session ends, unless Conduit is
/// quitting, when it waits for its assistant to come back.
impl Drop for SessionSlot {
    fn drop(&mut self) {
        if let Some(s) = self.id.lock().unwrap_or_else(|e| e.into_inner()).take() {
            HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(&s);
            if panel::sessions::quitting() {
                return;
            }
            if let Err(e) = panel::sessions::end(&s) {
                eprintln!("ai panel: session {s} could not be ended ({e})");
            }
        }
    }
}

/// What each connection said when it connected, kept in the AI panel's store: after Conduit
/// restarts, a client coming back with its session id carries on in that session (rmcp replays
/// its `initialize`) rather than being told the session is gone, which Claude Code takes as the
/// end of the server.
struct KeptConnections;

#[async_trait::async_trait]
impl rmcp::transport::streamable_http_server::session::store::SessionStore for KeptConnections {
    async fn load(
        &self,
        id: &str,
    ) -> Result<
        Option<rmcp::transport::streamable_http_server::session::store::SessionState>,
        rmcp::transport::streamable_http_server::session::store::SessionStoreError,
    > {
        let id = id.to_string();
        let init: Option<String> = tokio::task::spawn_blocking(move || {
            panel::db::with(|c| {
                // one whose session ended resumes nothing
                c.query_row(
                    "SELECT m.init FROM mcp_sessions m LEFT JOIN sessions s ON s.id = m.session_id WHERE m.id = ?1 AND (m.session_id IS NULL OR s.ended_at IS NULL)",
                    [&id],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })
            })
        })
        .await??;
        Ok(match init {
            Some(t) => Some(serde_json::from_str(&t)?),
            None => None,
        })
    }

    async fn store(
        &self,
        id: &str,
        state: &rmcp::transport::streamable_http_server::session::store::SessionState,
    ) -> Result<(), rmcp::transport::streamable_http_server::session::store::SessionStoreError>
    {
        let (id, init) = (id.to_string(), serde_json::to_string(state)?);
        tokio::task::spawn_blocking(move || {
            panel::db::with(|c| {
                c.execute(
                    "INSERT INTO mcp_sessions (id, init, created_at) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO UPDATE SET init = excluded.init",
                    rusqlite::params![id, init, panel::db::now()],
                )
            })
        })
        .await??;
        Ok(())
    }

    async fn delete(
        &self,
        id: &str,
    ) -> Result<(), rmcp::transport::streamable_http_server::session::store::SessionStoreError>
    {
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            panel::db::with(|c| c.execute("DELETE FROM mcp_sessions WHERE id = ?1", [&id]))
        })
        .await??;
        Ok(())
    }
}

impl Conduit {
    /// This connection's session: made with its first call, named after the client; the one it
    /// was before, when it comes back after Conduit restarted (`mcp`: its connection's id).
    fn session(
        &self,
        client: &str,
        who: &panel::rules::TokenIdentity,
        mcp: Option<&str>,
    ) -> Option<String> {
        let mut s = self.session.id.lock().unwrap_or_else(|e| e.into_inner());
        if s.is_none() {
            let before = mcp.and_then(panel::sessions::of_connection);
            let id = match before {
                Some(id) => {
                    eprintln!("ai panel: session {id} carries on");
                    Ok(id)
                }
                None => {
                    panel::sessions::start(client, who.token_id.as_deref(), who.agent.as_deref())
                }
            };
            match id {
                Ok(id) => {
                    if let Some(m) = mcp {
                        panel::sessions::link_connection(m, &id);
                    }
                    HELD.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.clone());
                    *s = Some(id);
                }
                Err(e) => eprintln!("ai panel: a session could not be started ({e})"),
            }
        } else if let Some(id) = s.as_deref() {
            if !client.is_empty() {
                panel::sessions::set_client(id, client);
            }
        }
        s.clone()
    }

    /// Who is calling: the token's identity (its agent) and this connection's session.
    fn caller(
        &self,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> (panel::rules::TokenIdentity, Option<String>) {
        let who = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.extensions.get::<panel::rules::TokenIdentity>().cloned())
            .unwrap_or_default();
        // as the client calls itself ("Claude Code 2.1.283"), its id when it gives no title
        let client = context
            .peer
            .peer_info()
            .map(|i| {
                let c = &i.client_info;
                format!("{} {}", c.title.as_deref().unwrap_or(&c.name), c.version)
            })
            .unwrap_or_default();
        let mcp = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.headers.get("mcp-session-id"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let session = self.session(client.trim(), &who, mcp.as_deref());
        (who, session)
    }

    /// The identity, and the session if this connection has one already: for what is no call of
    /// its own (the list of prompts a client asks for as it connects) and starts none.
    fn caller_so_far(
        &self,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> (panel::rules::TokenIdentity, Option<String>) {
        let who = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|p| p.extensions.get::<panel::rules::TokenIdentity>().cloned())
            .unwrap_or_default();
        let session = self
            .session
            .id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        (who, session)
    }

    /// The folder the client works in (its first root: a project's folder), asked once per
    /// connection, so the session reads as that project. A client that has no roots, or does
    /// not answer within a few seconds, is left as it is.
    // Roots are deprecated (SEP-2577) but remain how Claude Code tells its folder; until a client
    // offers another way, the session's project comes from them.
    #[allow(deprecated)]
    async fn note_project(
        &self,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
        session: Option<&str>,
    ) {
        let Some(session) = session else { return };
        if self
            .session
            .asked_project
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let has_roots = context
            .peer
            .peer_info()
            .is_some_and(|i| i.capabilities.roots.is_some());
        if !has_roots {
            return;
        }
        let asked =
            tokio::time::timeout(std::time::Duration::from_secs(3), context.peer.list_roots())
                .await;
        let root = match asked {
            Ok(Ok(r)) => r.roots.into_iter().next(),
            Ok(Err(e)) => {
                eprintln!(
                    "ai panel: session {session}: the client's folder could not be asked ({e})"
                );
                None
            }
            Err(_) => None,
        };
        if let Some(name) = root.and_then(|r| project_name(&r.uri, r.name.as_deref())) {
            panel::sessions::set_project(session, &name);
        }
    }
}

/// A project's name from its root: the root's own name, or its folder's.
fn project_name(uri: &str, name: Option<&str>) -> Option<String> {
    if let Some(n) = name.map(str::trim).filter(|n| !n.is_empty()) {
        return Some(n.to_string());
    }
    let path = uri
        .strip_prefix("file://")
        .unwrap_or(uri)
        .trim_end_matches('/');
    let last = path.rsplit('/').next().filter(|s| !s.is_empty())?;
    // a root's path is percent-encoded (a space as %20)
    Some(
        percent_encoding::percent_decode_str(last)
            .decode_utf8_lossy()
            .into_owned(),
    )
}

impl Conduit {
    fn new() -> Self {
        Self {
            tool_router: Self::tasks_router()
                + Self::briefing_router()
                + Self::notes_router()
                + Self::inbox_router()
                + Self::agents_router()
                + Self::summaries_router()
                + Self::panels_router()
                + Self::requests_router()
                + Self::data_router()
                + Self::recipes_router()
                + Self::observe_router()
                + Self::deploy_router()
                + Self::watch_router()
                + Self::commands_router(),
            session: Arc::new(SessionSlot::default()),
        }
    }
}

/// The tools a connection made with an agent's token may use (None: every tool); when its agent
/// cannot be found, an error (never every tool).
fn agent_tools(who: &panel::rules::TokenIdentity) -> Result<Option<Vec<String>>, String> {
    match who.agent.as_deref() {
        None => Ok(None),
        Some(a) => match panel::agents::agent(a) {
            Ok(Some(ag)) => Ok(ag.tools),
            Ok(None) => Err(format!(
                "this connection's token is for the agent {a}, which is gone"
            )),
            Err(e) => Err(format!("this connection's agent could not be read ({e})")),
        },
    }
}

/// Why `tool` is refused now, if it is: the session ended, a pause, the tool switched off, or an
/// agent's token without it.
fn refusal_for(
    tool: &str,
    session: Option<&str>,
    who: &panel::rules::TokenIdentity,
) -> Option<String> {
    if let Some(why) = session.and_then(panel::sessions::refusal) {
        return Some(why);
    }
    match agent_tools(who) {
        Ok(tools) => panel::rules::refusal(tool, tools.as_deref()),
        Err(why) => Some(why),
    }
}

/// Why a wait (or a prompt) should stop now: the user paused the assistant or ended its session.
fn stop_waiting(me: &panel::Actor) -> Option<String> {
    if let panel::Actor::Assistant {
        session: Some(s), ..
    } = me
    {
        if let Some(why) = panel::sessions::refusal(s) {
            return Some(why);
        }
    }
    (panel::rules::value("paused") == Value::Bool(true)).then(|| {
        "the user has paused the assistant in Conduit (AI panel, Rules). Stop, and tell the user you are waiting for them to resume it.".to_string()
    })
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Conduit {
    /// Every call goes through here: refused while the user has paused the assistant, switched the
    /// tool off, or the connection's agent token does not allow it; otherwise made as this
    /// session (and agent), and kept in the AI panel's activity, masked as the assistant saw it.
    /// The tools this connection may use, and only those: one the user switched off (Rules) or
    /// its agent's token does not allow is left out, so it costs the assistant no context.
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, McpError> {
        let (who, session) = self.caller(&context);
        if let Some(s) = session {
            LISTENERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(s, context.peer.clone());
        }
        let allowed = agent_tools(&who).ok().flatten();
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .filter(|t| panel::rules::listed(&t.name, allowed.as_deref()))
            .map(slim_tool)
            .collect();
        Ok(rmcp::model::ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, McpError> {
        let (who, session) = self.caller(&context);
        self.note_project(&context, session.as_deref()).await;
        let tool = request.name.to_string();
        // what it sent, as the assistant sent it (secrets masked), for the record
        let args = mask::mask_for_ai(Value::Object(request.arguments.clone().unwrap_or_default()));
        let refusal = refusal_for(&tool, session.as_deref(), &who);
        let record = |ok: bool, summary: &str, text: &str, ms: u128| {
            panel::sessions::record(&panel::sessions::Call {
                session: session.as_deref(),
                tool: &tool,
                agent: who.agent.as_deref(),
                ok,
                summary,
                args: &args,
                result: text,
                ms,
                bytes_out: text.len(),
            });
        };
        if let Some(why) = refusal {
            record(false, &format!("Refused: {why}"), &why, 0);
            return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
        }
        let actor = panel::Actor::Assistant {
            session: session.clone(),
            agent: who.agent.clone(),
        };
        let started = std::time::Instant::now();
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let (mut out, said) = panel::CURRENT
            .scope(
                actor,
                panel::SUMMARY.scope(std::cell::RefCell::new(None), async {
                    let out = self.tool_router.call(tcc).await;
                    (out, panel::SUMMARY.with(|s| s.borrow().clone()))
                }),
            )
            .await;
        let ms = started.elapsed().as_millis();
        // whatever a tool answers (a task the user wrote, a row, a log line) is masked on the way
        // out, so no tool can hand the provider a secret
        // an error from the framework (arguments that do not parse) may quote what was sent
        if let Err(e) = &mut out {
            e.message = mask::mask_text_for_ai(&e.message).into();
        }
        if let Ok(rmcp::model::CallToolResponse::Complete(r)) = &mut out {
            for c in r.content.iter_mut() {
                if let ContentBlock::Text(t) = c {
                    t.text = mask_answer(&t.text, answers_notes(&tool));
                }
            }
            if let Some(v) = r.structured_content.take() {
                r.structured_content = Some(if answers_notes(&tool) {
                    mask::mask_notes_for_ai(v)
                } else {
                    mask::mask_for_ai(v)
                });
            }
            // what the user answered in the inbox meanwhile comes with this answer, so the
            // assistant need not sit waiting for it
            if let Some(news) = session.as_deref().and_then(|s| inbox_news(s, &tool)) {
                r.content
                    .push(ContentBlock::text(mask::mask_notes_text_for_ai(&news)));
            }
            // tasks that need a look: told once a session, for the assistant to ask about
            if let Some(news) = session.as_deref().and_then(|s| attention_news(s, &tool)) {
                r.content
                    .push(ContentBlock::text(mask::mask_notes_text_for_ai(&news)));
            }
        }
        match &out {
            Ok(rmcp::model::CallToolResponse::Complete(r)) => {
                let text: String = r
                    .content
                    .iter()
                    .filter_map(|c| c.as_text().map(|t| t.text.clone()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let ok = r.is_error != Some(true);
                let summary = said.unwrap_or_else(|| {
                    if ok {
                        format!("Called {tool}")
                    } else {
                        text.chars().take(200).collect()
                    }
                });
                record(ok, &summary, &text, ms);
            }
            Ok(_) => record(
                true,
                &said.unwrap_or_else(|| format!("Called {tool}")),
                "",
                ms,
            ),
            Err(e) => record(false, &e.message, &e.message, ms),
        }
        out
    }

    /// The protocol before 2026-07-28 only. There a connection is one session, one conversation
    /// of the assistant's, which Conduit's sessions, session memory and Activity are built on;
    /// from 2026-07-28 every request stands alone, with nothing to tell one conversation from
    /// another. A client that speaks both (Claude Code asks for the new one first) then uses this.
    fn supported_protocol_versions(
        &self,
    ) -> std::borrow::Cow<'static, [rmcp::model::ProtocolVersion]> {
        std::borrow::Cow::Owned(
            rmcp::model::ProtocolVersion::KNOWN_VERSIONS
                .iter()
                .filter(|v| v.as_str() < rmcp::model::ProtocolVersion::NO_INITIALIZE.as_str())
                .cloned()
                .collect(),
        )
    }

    async fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListPromptsResult, McpError> {
        // offered as they would be given: none while paused or after the session ended, skills
        // only where skill_get may be used
        let (who, session) = self.caller_so_far(&context);
        let me = panel::Actor::Assistant {
            session: session.clone(),
            agent: who.agent.clone(),
        };
        if stop_waiting(&me).is_some() || agent_tools(&who).is_err() {
            return Ok(rmcp::model::ListPromptsResult::default());
        }
        let mut prompts = vec![
            rmcp::model::Prompt::new(
                "start",
                Some("Start with Conduit: the briefing (your instructions, notes, where work stands)"),
                None,
            ),
            rmcp::model::Prompt::new(
                "wrap-up",
                Some("Wrap up the session: tasks and their handoffs, the summary, a look back"),
                None,
            ),
            rmcp::model::Prompt::new(
                "tidy",
                Some("Tidy Conduit: notes that say the same, what closed tasks leave to keep, tasks in progress with no handoff"),
                None,
            ),
            rmcp::model::Prompt::new(
                "continue",
                Some("Pick up where an earlier session left off: a task's handoff, what was done on it, what bears on it"),
                Some(vec![rmcp::model::PromptArgument::new("task")
                    .with_description("The task to pick up (T12); left out: choose among those in progress")
                    .with_required(false)]),
            ),
        ];
        let skills = if refusal_for("skill_get", session.as_deref(), &who).is_none() {
            panel::agents::skill_prompts()
        } else {
            vec![]
        };
        for (name, s) in skills {
            let about = if s.description.is_empty() {
                &s.name
            } else {
                &s.description
            };
            prompts.push(rmcp::model::Prompt::new(
                name,
                Some(format!("Skill: {about}")),
                None,
            ));
        }
        Ok(rmcp::model::ListPromptsResult {
            prompts,
            ..Default::default()
        })
    }

    /// A prompt is given like a tool's answer: not while paused or after the session ended,
    /// masked, and on the record.
    async fn get_prompt(
        &self,
        request: rmcp::model::GetPromptRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::GetPromptResponse, McpError> {
        let (who, session) = self.caller(&context);
        self.note_project(&context, session.as_deref()).await;
        let what = format!("prompt {}", request.name);
        let record = |ok: bool, summary: &str, text: &str| {
            panel::sessions::record(&panel::sessions::Call {
                session: session.as_deref(),
                tool: &what,
                agent: who.agent.as_deref(),
                ok,
                summary,
                args: &json!({ "name": request.name }),
                result: text,
                ms: 0,
                bytes_out: text.len(),
            });
        };
        let me = panel::Actor::Assistant {
            session: session.clone(),
            agent: who.agent.clone(),
        };
        // start and wrap-up as any session may; a skill as skill_get would give it
        let own = matches!(
            request.name.as_str(),
            "start" | "wrap-up" | "continue" | "tidy"
        );
        let refused = stop_waiting(&me)
            .or_else(|| agent_tools(&who).err())
            .or_else(|| {
                (!own)
                    .then(|| refusal_for("skill_get", session.as_deref(), &who))
                    .flatten()
            });
        if let Some(why) = refused {
            record(false, &format!("Refused: {why}"), &why);
            return Err(McpError::invalid_request(why, None));
        }
        let text = if request.name == "start" {
            START.to_string()
        } else if request.name == "wrap-up" {
            WRAP_UP.to_string()
        } else if request.name == "tidy" {
            mask::mask_notes_text_for_ai(&tidy_prompt())
        } else if request.name == "continue" {
            let task = request
                .arguments
                .as_ref()
                .and_then(|a| a.get("task"))
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty());
            match task {
                Some(t) => CONTINUE_TASK.replace("{task}", t),
                None => CONTINUE.to_string(),
            }
        } else {
            match panel::agents::skill_prompts()
                .into_iter()
                .find(|(n, _)| *n == request.name)
            {
                Some((_, s)) => mask::mask_notes_text_for_ai(&format!(
                    "Follow the skill \"{}\" from Conduit:\n\n{}",
                    s.name, s.body
                )),
                None => {
                    let why = format!("there is no prompt {}", request.name);
                    record(false, &why, &why);
                    return Err(McpError::invalid_params(why, None));
                }
            }
        };
        record(true, &format!("Took the prompt {}", request.name), &text);
        Ok(
            rmcp::model::GetPromptResult::new(vec![rmcp::model::PromptMessage::new_text(
                rmcp::model::Role::User,
                text,
            )])
            .into(),
        )
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("conduit", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }
}

pub fn routes() -> Router {
    // a connection idle this long is closed, and its session ends.
    // An assistant is often idle for a long while (the user reads, thinks, is away), so it is
    // long; a client that goes away without saying so shows as idle meanwhile.
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(std::time::Duration::from_secs(8 * 3600));
    let mut config = StreamableHttpServerConfig::default().enforce_origin_validation();
    config.session_store = Some(Arc::new(KeptConnections));
    let service = StreamableHttpService::new(|| Ok(Conduit::new()), Arc::new(sessions), config);
    Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(require_token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use auth::token_file;
    use axum::http::StatusCode;

    #[test]
    fn every_parameter_of_every_tool_says_what_it_is() {
        // an assistant fills a field it is told nothing about by guess: each one has a description,
        // nested ones (a batch's items) too
        fn walk(tool: &str, at: &str, v: &serde_json::Value, missing: &mut Vec<String>) {
            if let Some(props) = v.get("properties").and_then(|p| p.as_object()) {
                for (k, p) in props {
                    let described = p
                        .get("description")
                        .and_then(|d| d.as_str())
                        .is_some_and(|d| !d.trim().is_empty());
                    if !described {
                        missing.push(format!("{tool}: {at}{k}"));
                    }
                    walk(tool, &format!("{at}{k}."), p, missing);
                }
            }
            for key in ["items", "$defs", "definitions"] {
                match v.get(key) {
                    Some(serde_json::Value::Object(o)) if key != "items" => {
                        for (name, d) in o {
                            walk(tool, &format!("{at}{name}."), d, missing);
                        }
                    }
                    Some(x) => walk(tool, at, x, missing),
                    None => {}
                }
            }
        }
        let mut missing = vec![];
        for t in super::Conduit::new().tool_router.list_all() {
            walk(
                &t.name,
                "",
                &serde_json::Value::Object((*t.input_schema).clone()),
                &mut missing,
            );
        }
        assert!(
            missing.is_empty(),
            "parameters with no description:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn a_session_reads_as_its_project_folder() {
        assert_eq!(
            super::project_name("file:///Users/j/Desktop/My%20Project/", None).as_deref(),
            Some("My Project")
        );
        assert_eq!(
            super::project_name("file:///Users/j/code/conduit", Some(" Conduit app ")).as_deref(),
            Some("Conduit app")
        );
        assert_eq!(super::project_name("file:///", None), None);
    }

    /// The whole path a client takes: the guard, the token check, then rmcp answering
    /// `initialize` and listing the tools.
    // it reads the AI panel's store (the tools an agent may use), so it holds the store's test
    // guard across its requests: no other test may use the store meanwhile
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_client_with_the_token_initializes_and_sees_the_tools() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        use axum::body::Body;
        use tower::ServiceExt;
        let token = "c".repeat(64);
        // Only this test sends a token, so it is the one that loads it.
        std::fs::write(token_file(), &token).unwrap();
        let post = |body: &str, session: Option<&str>| {
            let mut r = axum::http::Request::post("/mcp")
                .header("host", "localhost:7788")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("authorization", format!("Bearer {token}"));
            if let Some(s) = session {
                r = r.header("mcp-session-id", s);
            }
            r.body(Body::from(body.to_owned())).unwrap()
        };
        let app = crate::server::app();
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
        let answer = app.clone().oneshot(post(init, None)).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let session = answer
            .headers()
            .get("mcp-session-id")
            .map(|v| v.to_str().unwrap().to_owned());
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains(r#""name":"conduit""#));
        let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        app.clone()
            .oneshot(post(note, session.as_deref()))
            .await
            .unwrap();
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
        let answer = app.oneshot(post(list, session.as_deref())).await.unwrap();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body);
        for tool in [
            "briefing",
            "get",
            "note_add",
            "note_list",
            "ask",
            "agent_get",
            "skill_get",
            "summary_write",
            "session_review",
            "task_list",
            "task_add",
            "task_update",
            "task_delete",
            "connections",
            "http_prepare",
            "grpc_prepare",
            "read_result",
            "db_read",
            "redis_read",
            "watch",
            "run_command",
            "logs_read",
            "config_read",
            "config_diff",
            "metrics_read",
            "flag_fields",
        ] {
            assert!(text.contains(tool), "{tool} in {text}");
        }
    }
}
