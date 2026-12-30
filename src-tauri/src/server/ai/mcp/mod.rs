//! Conduit as an MCP server, so Claude (or any MCP client) can work with the user's console: the
//! AI panel (tasks, notes, the inbox, agents), requests it prepares for the user to send, and
//! reads and waits through the connections the user allows (see `assistant`). Served at `/mcp`
//! on the same loopback port as the UI.
//!
//! Who can call it: the server only listens on loopback, and every route refuses a non-loopback
//! `Host`, a request through an HTTP tunnel and a request from another web site
//! (`crate::server::guard`). The rest of the API needs the window's session key, so a program on
//! this machine reaches it only through here; `/mcp` needs the bearer token (`auth`: the
//! keychain in the desktop app, else `conduit-mcp-token` beside the settings store, readable only
//! by the user's own account). Only Conduit's own window is given it, to connect a client.
//!
//! Layout: this file wires the server (sessions, the tool list, calls, prompts); `auth` keeps the
//! token, `connect` the Connect page's routes, `instructions` and `prompts` the texts, `news` what
//! an answer brings besides its data, `answer` how an answer leaves, and `tools/` the tools by area.

mod alive;
mod answer;
mod args;
mod auth;
#[cfg(test)]
mod conversation_tests;
mod connect;
mod hook;
mod instructions;
mod news;
mod prompts;
mod tools;

pub use connect::info_routes;
pub use hook::publish as publish_hook_file;
pub use hook::file_routes;
pub use hook::routes as hook_routes;
pub use hook::wait_routes;
pub(crate) use auth::token as mcp_token;
pub(crate) use hook::{Client as HookClient, HOOK_FILE};

/// Whether a tool's answer is masked as notes (see `news::answers_notes`), for the masking tests.
#[cfg(test)]
pub(crate) fn answers_notes_for_test(tool: &str) -> bool {
    answers_notes(tool)
}

use std::sync::Arc;

use axum::{middleware, Router};
use once_cell::sync::Lazy;
use rmcp::{
    handler::server::router::tool::ToolRouter,
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    tool_handler,
    transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService},
    ErrorData as McpError, ServerHandler,
};
use serde_json::{json, Value};

use crate::server::ai::{mask, panel};

use answer::mask_answer;
use auth::require_token;
use instructions::instructions;
use news::{answers_notes, attention_news, inbox_news};
use prompts::{continue_prompt, tidy_prompt, START, WRAP_UP};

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
    // a nested type's own doc repeats what the field that holds it says
    if let Some(Value::Object(defs)) = v.get_mut("$defs") {
        for d in defs.values_mut() {
            if let Some(o) = d.as_object_mut() {
                o.remove("description");
            }
        }
    }
    match v {
        Value::Object(o) => {
            // an unsigned number's floor: a negative one is refused by name anyway (`args`)
            if o.get("minimum") == Some(&json!(0)) {
                o.remove("minimum");
            }
            o.remove("$schema");
            o.remove("format");
            // older names stay readable without being offered
            o.remove(args::ALIASES);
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
    /// This connection's conversations, each a session in the AI panel, made with its first
    /// call; shared by every copy of the handler, and ended when the last goes (the connection
    /// closed).
    session: Arc<SessionSlot>,
}

/// A connection's conversations. Most clients run one conversation per connection (Claude Code,
/// Codex, cursor-agent); some keep one connection for every chat (Claude Desktop, Cursor,
/// Antigravity). Each conversation is a session of its own, named by its key (`chat`, see
/// `panel::conversations`): a call that passes the key lands on it, one that passes none on the
/// latest the connection switched to.
#[derive(Default)]
struct SessionSlot {
    state: std::sync::Mutex<Slot>,
    /// Whether the client was asked which folder it works in (once per connection).
    asked_project: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct Slot {
    /// Its conversations' sessions, in the order they came
    held: Vec<String>,
    /// The one a call without a key lands on: the latest named or started
    current: Option<String>,
    /// Its MCP session id and its client's process (the pid header), from its first call
    mcp: Option<String>,
    pid: Option<u32>,
}

/// How many connections hold each session now: one, but a resumed conversation may be named on
/// a new connection while the old one is still closing. The rest, idle long enough, are ended
/// (see `sessions::end_idle`).
static HELD: Lazy<std::sync::Mutex<std::collections::HashMap<String, usize>>> =
    Lazy::new(Default::default);

pub fn held_sessions() -> std::collections::HashSet<String> {
    HELD.lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect()
}

/// Each connection's sessions, by its MCP session id: what the sweeps end when it goes.
static OF_CONNECTION: Lazy<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>> =
    Lazy::new(Default::default);

/// The sessions connection `mcp` holds: every conversation on it, else (a connection kept from
/// before Conduit restarted, not calling yet) the one it was tied to.
pub(crate) fn sessions_of_connection(mcp: &str) -> Vec<String> {
    let held = OF_CONNECTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(mcp)
        .cloned()
        .unwrap_or_default();
    if !held.is_empty() {
        return held;
    }
    panel::sessions::of_connection(mcp).into_iter().collect()
}

/// Sessions a connection is to let go of at its next call: the conversation ended (its client's
/// hook said so), or Conduit ended an empty one and deleted it. A call without a key then lands
/// on another of its conversations, or a new one, rather than being refused as if the user had
/// ended it.
static LET_GO: Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
    Lazy::new(Default::default);

pub(crate) fn let_go(session: &str) {
    if HELD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(session)
    {
        LET_GO
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.to_string());
    }
}

impl Slot {
    /// `id` is one of this connection's conversations.
    fn hold(&mut self, id: &str) {
        if self.held.iter().any(|h| h == id) {
            return;
        }
        self.held.push(id.to_string());
        *HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(id.to_string())
            .or_default() += 1;
        if let Some(m) = &self.mcp {
            OF_CONNECTION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(m.clone())
                .or_default()
                .push(id.to_string());
        }
    }

    /// `id` is no longer this connection's; whether no connection holds it now.
    fn release(&mut self, id: &str) -> bool {
        self.held.retain(|h| h != id);
        if let Some(m) = &self.mcp {
            if let Some(v) = OF_CONNECTION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(m)
            {
                v.retain(|h| h != id);
            }
        }
        if self.current.as_deref() == Some(id) {
            self.current = self.held.last().cloned();
        }
        unhold(id)
    }

    /// Calls without a key land on `id` from now on; the connection is tied to it, so it carries
    /// on in it after Conduit restarts.
    fn switch(&mut self, id: &str) {
        if self.current.as_deref() == Some(id) {
            return;
        }
        self.current = Some(id.to_string());
        if let Some(m) = &self.mcp {
            panel::sessions::link_connection(m, id);
            // the latest last (see `idle_conversations`)
            if let Some(v) = OF_CONNECTION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(m)
            {
                v.retain(|h| h != id);
                v.push(id.to_string());
            }
        }
    }
}

/// One connection fewer holds `id`; whether none does now.
fn unhold(id: &str) -> bool {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    match held.get_mut(id) {
        Some(n) if *n > 1 => {
            *n -= 1;
            false
        }
        Some(_) => {
            held.remove(id);
            true
        }
        None => true,
    }
}

/// The sessions whose client is there now: held by a connection that made a call (unless its
/// stream to Conduit dropped: the client was killed or cut off), or with that stream open (a
/// client that came back after Conduit restarted, not yet calling).
pub(crate) fn live_sessions() -> std::collections::HashSet<String> {
    let mut live = held_sessions();
    for mcp in alive::WATCHED.dropped() {
        for s in sessions_of_connection(&mcp) {
            live.remove(&s);
        }
    }
    for mcp in alive::WATCHED.streaming() {
        live.extend(sessions_of_connection(&mcp));
    }
    live
}

/// Close the connections whose client went away without closing them (see `alive`).
pub async fn close_gone_connections() -> usize {
    alive::WATCHED.close_gone().await
}

/// End the sessions of the connections that keep no stream open and went quiet for
/// `sessions::QUIET`: a client that only posts, killed, says nothing else. Each ends as quiet,
/// leaving its line; one whose client calls again after all is taken back (`sessions::reopen`).
/// The connection itself stays: a client that comes back finds it.
pub async fn end_quiet_connections() -> usize {
    let quiet = alive::WATCHED.quiet_at(std::time::Instant::now(), panel::sessions::QUIET);
    if quiet.is_empty() {
        return 0;
    }
    let sessions: Vec<String> = quiet
        .iter()
        .flat_map(|m| sessions_of_connection(m))
        .collect();
    tokio::task::spawn_blocking(move || end_quiet(&sessions))
        .await
        .unwrap_or(0)
}

/// End `sessions` as quiet (see [`end_quiet_connections`]): how many ended.
fn end_quiet(sessions: &[String]) -> usize {
    let mut ended = 0;
    for s in sessions {
        // a call still running (a long wait) is no quiet client; one another connection holds
        // too (a conversation resumed elsewhere) is that one's to end
        let shared = HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(s)
            .is_some_and(|n| *n > 1);
        if shared || panel::sessions::has_running_call(s) || panel::sessions::ended(s) {
            continue;
        }
        match panel::sessions::end_as(s, panel::sessions::Ended::Quiet) {
            Ok(true) => {
                ended += 1;
                // one that made no call is not kept: its connection starts anew if it calls
                if !panel::sessions::exists(s) {
                    let_go(s);
                }
            }
            Ok(false) => {}
            Err(e) => eprintln!("ai panel: quiet session {s} was not ended ({e})"),
        }
    }
    ended
}

/// The conversations a connection carries besides its latest that made no call for `quiet`:
/// let go (not ended), so a connection whose other chats went quiet is not taken for one that
/// carries several (its calls without a key are its latest's again). One that calls again with
/// its key is held again; one that never does ends at the idle limit, as any session no
/// connection holds (`sessions::end_idle`).
pub fn let_go_idle_conversations(quiet: std::time::Duration) -> usize {
    let since = (chrono::Utc::now() - chrono::Duration::from_std(quiet).unwrap_or_default())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let others: Vec<String> = OF_CONNECTION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|v| v.len() > 1)
        .flat_map(|v| v[..v.len() - 1].to_vec())
        .collect();
    let mut n = 0;
    for s in others {
        if panel::sessions::has_running_call(&s) {
            continue;
        }
        if panel::sessions::last_active_at(&s).is_none_or(|at| at < since) {
            let_go(&s);
            n += 1;
        }
    }
    n
}

/// The sessions whose connection Conduit is closing because their client went away: they end
/// as gone, not as closed by the client.
static GONE: Lazy<std::sync::Mutex<std::collections::HashSet<String>>> =
    Lazy::new(Default::default);

fn mark_gone(session: &str) {
    GONE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(session.to_string());
}

/// The connection went: each of its sessions no other connection holds ends, unless Conduit is
/// quitting, when it waits for its assistant to come back.
impl Drop for SessionSlot {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let held = std::mem::take(&mut st.held);
        if let Some(m) = &st.mcp {
            OF_CONNECTION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(m);
        }
        for s in held {
            let gone = GONE.lock().unwrap_or_else(|e| e.into_inner()).remove(&s);
            if !unhold(&s) {
                continue;
            }
            LET_GO.lock().unwrap_or_else(|e| e.into_inner()).remove(&s);
            // what it was told once is told again to whatever comes back, and not kept meanwhile
            instructions::forget(&s);
            tools::briefing::forget(&s);
            if panel::sessions::quitting() {
                continue;
            }
            let why = if gone {
                panel::sessions::Ended::Gone
            } else {
                panel::sessions::Ended::Closed
            };
            if let Err(e) = panel::sessions::end_as(&s, why) {
                eprintln!("ai panel: session {s} could not be ended ({e})");
            }
        }
    }
}

/// What a call says of the conversation it is in: the key it names (`chat`), and whether it is
/// a briefing (one without a key may start a conversation), asking again (`again`).
#[derive(Debug, Default)]
struct Route {
    chat: Option<String>,
    briefing: bool,
    again: bool,
}

/// What a tool may know of the conversation its call is in (see [`this_call`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct ThisCall {
    /// The conversation's key
    pub chat: Option<String>,
    /// How many conversations the connection carries
    pub conversations: usize,
    /// The call named no conversation on a connection that carries several: it was made in the
    /// latest one, and nothing of a conversation's own (its task, its news) is assumed
    pub unnamed: bool,
    /// A key it named that is no conversation of its token's
    pub unknown: Option<String>,
}

tokio::task_local! {
    static CALL: ThisCall;
}

/// The conversation the running call is in, as its connection told it apart.
pub(crate) fn this_call() -> ThisCall {
    CALL.try_with(Clone::clone).unwrap_or_default()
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
    /// The session a call lands on, and what the tool may know of its conversation.
    ///
    /// A connection's first call makes its first session, named after the client: the one it was
    /// before, when it comes back after Conduit restarted (`mcp`: its connection's id), or when
    /// its client process (`pid`, see [`client_pid`]) connects anew while its session is held by
    /// no connection: the same process, so the same session. Then:
    /// - a call naming a conversation's key (`chat`) lands on that conversation's session; a key a
    ///   hook gave and no session took yet goes to the latest session when it has no key (or its
    ///   conversation was cleared, and this key is what came after), else to a new one;
    /// - a briefing naming none is a new conversation when the latest already has a key (a chat
    ///   of an app that keeps one connection for all), unless it asks again (`again`) or the
    ///   connection is one process's (`pid`: one conversation at a time); never one conversation's
    ///   rules, task or news handed to another;
    /// - any other call lands on the latest.
    ///
    /// One Conduit ended on its own while this connection holds it is taken back (see
    /// `sessions::reopen`).
    fn resolve(
        &self,
        client: &str,
        who: &panel::rules::TokenIdentity,
        mcp: Option<&str>,
        pid: Option<u32>,
        route: &Route,
    ) -> (Option<String>, ThisCall) {
        let token = who.token_id.as_deref();
        let mut st = self.session.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.mcp.is_none() {
            st.mcp = mcp.map(str::to_string);
        }
        if st.pid.is_none() {
            st.pid = pid;
        }
        // what this connection is to let go of: a conversation its client ended, an empty
        // session Conduit deleted
        let gone: Vec<String> = {
            let mut l = LET_GO.lock().unwrap_or_else(|e| e.into_inner());
            st.held.iter().filter(|h| l.remove(*h)).cloned().collect()
        };
        for g in gone {
            if st.release(&g) {
                instructions::forget(&g);
                tools::briefing::forget(&g);
            }
        }
        if st.current.is_none() {
            // its first call (or each conversation it held was let go)
            let before = if st.held.is_empty() {
                mcp.and_then(panel::sessions::of_connection).or_else(|| {
                    pid.and_then(|p| panel::sessions::of_client(p, token, &held_sessions()))
                })
            } else {
                None
            };
            let id = match before {
                Some(id) => {
                    eprintln!("ai panel: session {id} carries on");
                    Ok(id)
                }
                None => panel::sessions::start(client, token, who.agent.as_deref()),
            };
            match id {
                Ok(id) => {
                    if let Some(p) = pid {
                        panel::sessions::set_client_pid(&id, p);
                    }
                    st.hold(&id);
                    st.current = Some(id.clone());
                    if let Some(m) = mcp {
                        panel::sessions::link_connection(m, &id);
                    }
                }
                Err(e) => {
                    eprintln!("ai panel: a session could not be started ({e})");
                    return (None, ThisCall::default());
                }
            }
        } else if let Some(id) = st.current.as_deref() {
            if !client.is_empty() {
                panel::sessions::set_client(id, client);
            }
        }
        let mut call = ThisCall::default();
        let named = route.chat.as_deref().and_then(|k| {
            let c = panel::conversations::by_key(k, token);
            if c.is_none() {
                call.unknown = Some(panel::clip(k, 20));
            }
            c
        });
        if let Some(conv) = &named {
            let target = match &conv.session {
                Some(s) => {
                    st.hold(s);
                    // a conversation its client ended, resumed: taken back by its key
                    panel::sessions::reopen_resumed(s);
                    Some(s.clone())
                }
                None => self.bind(&mut st, conv, client, who),
            };
            if let Some(t) = target {
                if let Some(f) = &conv.folder {
                    panel::sessions::give_project(&t, f);
                }
                let before = st.current.clone();
                st.switch(&t);
                // the session this call's connection made before naming its conversation (a
                // resumed one, named on a new connection): empty, it is no conversation of its own
                if let Some(b) = before.filter(|b| *b != t) {
                    if panel::conversations::chat_of(&b).is_none()
                        && panel::sessions::call_count(&b) == 0
                        && !panel::sessions::has_running_call(&b)
                        && st.release(&b)
                    {
                        instructions::forget(&b);
                        tools::briefing::forget(&b);
                        let _ = panel::sessions::end_as(&b, panel::sessions::Ended::Closed);
                    }
                }
            }
        } else if route.briefing {
            if let Some(cur) = st.current.clone() {
                match panel::conversations::chat_of(&cur) {
                    None => {
                        if let Err(e) = panel::conversations::start_for(&cur, token) {
                            eprintln!("ai panel: session {cur} got no conversation key ({e})");
                        }
                    }
                    // one process (the pid header), or Claude Code: one conversation at a time;
                    // `again` from the one conversation there is (with several, which one asks
                    // is not known: a new one, told everything again)
                    Some(_)
                        if st.pid.is_some()
                            || panel::sessions::client_name(client) == "Claude Code"
                            || (route.again && st.held.len() == 1) => {}
                    Some(_) => {
                        if let Some(n) = self.new_conversation(&mut st, client, who) {
                            if let Err(e) = panel::conversations::start_for(&n, token) {
                                eprintln!("ai panel: session {n} got no conversation key ({e})");
                            }
                            st.switch(&n);
                        }
                    }
                }
            }
        }
        let session = st.current.clone();
        if let Some(s) = session.as_deref() {
            panel::sessions::reopen(s);
            call.chat = panel::conversations::chat_of(s);
        }
        call.conversations = st.held.len();
        call.unnamed = st.held.len() > 1 && named.is_none() && !route.briefing;
        (session, call)
    }

    /// The session conversation `conv` (a key its hook gave, no session took yet) is from now on:
    /// the latest one, when it has no key yet, or when this conversation is what came after a
    /// /clear of it (one client process: the same session goes on, told its rules again); else a
    /// new one.
    fn bind(
        &self,
        st: &mut Slot,
        conv: &panel::conversations::Conversation,
        client: &str,
        who: &panel::rules::TokenIdentity,
    ) -> Option<String> {
        let cur = st.current.clone()?;
        let had = panel::conversations::chat_of(&cur);
        let cleared = had
            .as_deref()
            .and_then(|k| panel::conversations::by_key(k, who.token_id.as_deref()))
            .is_some_and(|c| c.ended.as_deref() == Some("clear"));
        // what came after a /clear: of the latest when it said so, or when it is the only one
        let target = if had.is_none()
            || cleared
            || (conv.started_by == "clear" && st.held.len() == 1)
        {
            if had.is_some() {
                instructions::forget(&cur);
                tools::briefing::forget(&cur);
            }
            cur
        } else {
            self.new_conversation(st, client, who)?
        };
        if let Err(e) = panel::conversations::bind(&conv.key, &target) {
            eprintln!(
                "ai panel: conversation {} was not tied to session {target} ({e})",
                conv.key
            );
        }
        Some(target)
    }

    /// A new session on this connection, for a conversation that joins it: in the project of the
    /// latest (the folder is the connection's), of the same client process.
    fn new_conversation(
        &self,
        st: &mut Slot,
        client: &str,
        who: &panel::rules::TokenIdentity,
    ) -> Option<String> {
        let id = match panel::sessions::start(client, who.token_id.as_deref(), who.agent.as_deref())
        {
            Ok(id) => id,
            Err(e) => {
                eprintln!("ai panel: a session for a new conversation could not be started ({e})");
                return None;
            }
        };
        if let Some(cur) = st.current.as_deref() {
            if let (Some(name), path) = panel::sessions::project_of(cur) {
                panel::sessions::set_project(&id, &name, path.as_deref());
            }
        }
        if let Some(p) = st.pid {
            panel::sessions::set_client_pid(&id, p);
        }
        st.hold(&id);
        eprintln!(
            "ai panel: session {id} is a new conversation on a connection that carries {}",
            st.held.len()
        );
        Some(id)
    }

    /// Who is calling: the token's identity (its agent), the session the call lands on, and what
    /// the tool may know of its conversation.
    fn caller(
        &self,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
        route: &Route,
    ) -> (panel::rules::TokenIdentity, Option<String>, ThisCall) {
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
                client_label(c.title.as_deref().unwrap_or(&c.name), &c.version)
            })
            .unwrap_or_default();
        let parts = context.extensions.get::<axum::http::request::Parts>();
        let mcp = parts
            .and_then(|p| p.headers.get("mcp-session-id"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let pid = parts.and_then(|p| client_pid(&p.headers));
        let (session, call) = self.resolve(client.trim(), &who, mcp.as_deref(), pid, route);
        (who, session, call)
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
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current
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
        if let Some(r) = root {
            if let Some(name) = project_name(&r.uri, r.name.as_deref()) {
                panel::sessions::set_project(session, &name, project_path(&r.uri).as_deref());
            }
        }
    }
}

/// What a call that named no conversation is told on a connection that carries several.
fn unnamed_note(this: &ThisCall) -> String {
    let mut note = format!(
        "Conduit: this connection carries {} conversations and this call named none, so it went to the latest one, and nothing of a conversation's own (its task, its news) was assumed. Pass `chat` (the key your briefing gave you, C12) with each call.",
        this.conversations
    );
    if let Some(k) = &this.unknown {
        note.push_str(&format!(" {k} is no conversation Conduit gave: call briefing without chat for one."));
    }
    note
}

/// A client as it calls itself, with its version (`Claude Code 2.1.283`): the version once,
/// when its name already ends with it.
fn client_label(name: &str, version: &str) -> String {
    let (name, version) = (name.trim(), version.trim());
    if version.is_empty() || name.ends_with(&format!(" {version}")) || name == version {
        name.to_string()
    } else {
        format!("{name} {version}")
    }
}

/// The header naming the client's process: Claude Code's pid, added by its headers helper
/// (`conduit-hook.sh headers`) to every request of its connection, and sent by the hooks it runs
/// (see docs/AI.md, "Carrying on across sessions"). What ties a hook to the session it is about.
pub(crate) const CLIENT_PID: &str = "x-conduit-client-pid";

/// The client's process, as `headers` name it (see [`CLIENT_PID`]); none when it is not a pid.
pub(crate) fn client_pid(headers: &axum::http::HeaderMap) -> Option<u32> {
    headers
        .get(CLIENT_PID)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|p| *p > 1)
}

/// A project's folder from its root (`file:///Users/j/My%20Project/` → `/Users/j/My Project`):
/// what a hook names it by (the folder Claude Code runs in). None for a root that is no file.
fn project_path(uri: &str) -> Option<String> {
    let path = uri.strip_prefix("file://")?;
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8_lossy()
        .into_owned();
    let path = path.trim_end_matches('/');
    (!path.is_empty()).then(|| path.to_string())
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
                + Self::sources_router()
                + Self::summaries_router()
                + Self::panels_router()
                + Self::requests_router()
                + Self::data_router()
                + Self::recipes_router()
                + Self::observe_router()
                + Self::deploy_router()
                + Self::watch_router()
                + Self::commands_router()
                + Self::code_router()
                + Self::media_router()
                + Self::web_router(),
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
        let (who, session, _) = self.caller(&context, &Route::default());
        if let Some(s) = session {
            LISTENERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(s, context.peer.clone());
        }
        let allowed = agent_tools(&who).ok().flatten();
        let has_key = panel::media::has_key();
        let has_code = !crate::server::ai::code::folders().is_empty();
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .filter(|t| panel::rules::listed(&t.name, allowed.as_deref()))
            // with no code to look in they would only cost context
            .filter(|t| has_code || !t.name.starts_with("code_"))
            .filter(|t| has_key || t.name != "media_prepare")
            .map(slim_tool)
            .collect();
        Ok(rmcp::model::ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        mut request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, McpError> {
        let tool = request.name.to_string();
        // the conversation the call names by its key: briefing takes `chat` as its own field;
        // any other tool has it taken out before its arguments are checked
        let briefing = tool == "briefing";
        let chat = request.arguments.as_mut().and_then(|a| {
            let v = if briefing {
                a.get("chat").cloned()
            } else {
                a.remove("chat")
            };
            v.and_then(|v| v.as_str().map(str::to_string))
        });
        let again = briefing
            && request
                .arguments
                .as_ref()
                .is_some_and(|a| a.get("again") == Some(&Value::Bool(true)));
        let route = Route {
            chat,
            briefing,
            again,
        };
        let (who, session, this) = self.caller(&context, &route);
        self.note_project(&context, session.as_deref()).await;
        // what clients add that is no parameter (`_meta`, a dummy): out before the record, the
        // check and the tool alike
        if let (Some(t), Some(a)) = (self.tool_router.get(&tool), request.arguments.as_mut()) {
            args::drop_ignored(&t.input_schema, a);
        }
        // what it sent, as the assistant sent it (secrets masked), for the record
        let args = mask::mask_for_ai(Value::Object(request.arguments.clone().unwrap_or_default()));
        // counted as running from before its session is checked until it is recorded (dropped at
        // the end of this function): a session whose first call is still running is not taken for
        // an empty probe and deleted, and the user ending it at that moment cannot slip between
        // the check and the record
        let _running = panel::sessions::CallRunning::start(session.as_deref());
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
        // one rule for every tool: what it does not take, or takes in another shape, is refused
        // by name before it runs (see `args`)
        if let Some(t) = self.tool_router.get(&tool) {
            let given = request.arguments.clone().unwrap_or_default();
            if let Err(why) = args::check(&tool, &t.input_schema, &given) {
                let why = mask::mask_text_for_ai(&why);
                record(false, &why, &why, 0);
                return Ok(CallToolResult::error(vec![ContentBlock::text(why)]).into());
            }
        }
        let actor = panel::Actor::Assistant {
            session: session.clone(),
            agent: who.agent.clone(),
        };
        let started = std::time::Instant::now();
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let (mut out, said) = CALL
            .scope(
                this.clone(),
                panel::CURRENT.scope(
                    actor,
                    panel::SUMMARY.scope(std::cell::RefCell::new(None), async {
                        let out = self.tool_router.call(tcc).await;
                        (out, panel::SUMMARY.with(|s| s.borrow().clone()))
                    }),
                ),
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
            // a call that named no conversation on a connection that carries several: what is
            // a conversation's own (its news) is not told, and the assistant is asked for its key
            if this.unnamed {
                r.content.push(ContentBlock::text(unnamed_note(&this)));
            } else {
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

    /// The handshake, as rmcp makes it, with the instructions for this connection: with an
    /// agent's token, only the rules about the tools that agent may use.
    async fn initialize(
        &self,
        request: rmcp::model::InitializeRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        let mut info = self.negotiate_initialize(&request)?;
        let (who, _) = self.caller_so_far(&context);
        if who.agent.is_some() {
            // an agent that is gone is refused at its first call; meanwhile told every rule
            let allowed = agent_tools(&who).ok().flatten();
            info.instructions = Some(instructions(who.agent.as_deref(), allowed.as_deref()));
        }
        Ok(info)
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
        let (who, session, this) = self.caller(&context, &Route::default());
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
            // on a connection that carries several conversations, which one asked is not known
            match continue_prompt(task, session.as_deref().filter(|_| this.conversations < 2)) {
                Ok(text) => text,
                Err(why) => {
                    record(false, &why, &why);
                    return Err(McpError::invalid_params(why, None));
                }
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
        .with_instructions(instructions(None, None))
    }

    /// Conduit offers tools and prompts, no resources; a client that asks anyway (Claude Code
    /// does) gets an empty list rather than a bare "resources/list" error.
    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, McpError> {
        Ok(rmcp::model::ListResourcesResult::default())
    }

    async fn list_resource_templates(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourceTemplatesResult, McpError> {
        Ok(rmcp::model::ListResourceTemplatesResult::default())
    }

    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, McpError> {
        Err(McpError::invalid_params(
            format!("Conduit has no resource {}: what it holds is read with its tools (briefing, get, task_list, note_list)", request.uri),
            None,
        ))
    }
}

pub fn routes() -> Router {
    // connections idle for hours close (see `alive::WATCHED`); one whose client went away
    // without saying so closes once its stream has been gone a while (`close_gone_connections`)
    let mut config = StreamableHttpServerConfig::default().enforce_origin_validation();
    config.session_store = Some(Arc::new(KeptConnections));
    let limit = config.max_request_body_bytes;
    let service = StreamableHttpService::new(|| Ok(Conduit::new()), alive::WATCHED.clone(), config);
    Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(limit, read_whole_body))
        .layer(middleware::from_fn(require_token))
}

/// An MCP message is read to its end before it is answered, a too-large one too. rmcp answers
/// 413 once its limit is passed and stops reading; the connection then closes with the rest
/// unread, and the client, still sending, gets a reset (`write ECONNRESET`) instead of the
/// answer. Past `limit` the rest is read and dropped, up to 64 MB (the cap the rest of the server
/// reads to), so a client cannot hold the server with an endless body.
async fn read_whole_body(
    axum::extract::State(limit): axum::extract::State<usize>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    use futures_util::StreamExt;
    const DRAIN: usize = 64 * 1024 * 1024;
    let too_large = || {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "the request is too large: a message to Conduit's MCP server may be at most {} MB",
                limit / (1024 * 1024)
            ),
        )
            .into_response()
    };
    let (parts, body) = request.into_parts();
    let mut stream = body.into_data_stream();
    let mut kept = bytes::BytesMut::new();
    let mut total = 0usize;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return (StatusCode::BAD_REQUEST, "the request body was cut off").into_response();
        };
        total += chunk.len();
        if total > DRAIN {
            return too_large();
        }
        if total <= limit {
            kept.extend_from_slice(&chunk);
        } else if !kept.is_empty() {
            kept = bytes::BytesMut::new();
        }
    }
    if total > limit {
        return too_large();
    }
    next.run(axum::extract::Request::from_parts(
        parts,
        axum::body::Body::from(kept.freeze()),
    ))
    .await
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

    // every session carries every listed tool's schema: the prepare tools' once took 4.5K, 4.2K
    // and 3.8K (now about 3.4K, 3.3K, 3.0K); what each field takes in detail is in conduit_guide
    // (the panel's), not here
    #[test]
    fn the_prepare_tools_schemas_stay_small() {
        for t in super::Conduit::new().tool_router.list_all() {
            if !["http_prepare", "grpc_prepare", "ws_prepare"].contains(&t.name.as_ref()) {
                continue;
            }
            let slim = super::slim_tool(t.clone());
            let size = serde_json::to_string(&*slim.input_schema).unwrap().len()
                + slim.description.as_deref().map_or(0, str::len);
            assert!(size <= 3500, "{} takes {size} bytes", t.name);
        }
    }

    #[test]
    fn a_client_is_named_with_its_version_once() {
        assert_eq!(
            client_label("Claude Code", "2.1.283"),
            "Claude Code 2.1.283"
        );
        assert_eq!(
            client_label("Claude Code 2.1.283", "2.1.283"),
            "Claude Code 2.1.283"
        );
        assert_eq!(client_label("cursor", ""), "cursor");
    }

    #[test]
    fn a_client_process_is_named_by_a_pid_and_nothing_else() {
        let mut h = axum::http::HeaderMap::new();
        assert_eq!(client_pid(&h), None);
        h.insert(CLIENT_PID, "4242".parse().unwrap());
        assert_eq!(client_pid(&h), Some(4242));
        for bad in ["", "0", "1", "-3", "42x", "99999999999"] {
            h.insert(CLIENT_PID, bad.parse().unwrap());
            assert_eq!(client_pid(&h), None, "{bad}");
        }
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

    /// A too-large message is read to its end before the 413, so the client gets the answer and
    /// not a reset; one within the limit reaches rmcp whole, however it was split.
    #[tokio::test]
    async fn a_too_large_message_is_read_to_its_end_and_answered_413() {
        use axum::{body::Body, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tower::ServiceExt;
        let app = Router::new()
            .route(
                "/mcp",
                post(|b: axum::body::Bytes| async move { b.len().to_string() }),
            )
            .layer(middleware::from_fn_with_state(1024, super::read_whole_body));
        // `chunks` pieces of 300 bytes; `sent` counts the ones the server pulled
        let send = |chunks: usize, sent: Arc<AtomicUsize>| {
            let body = Body::from_stream(futures_util::stream::iter((0..chunks).map(move |_| {
                sent.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(vec![b'x'; 300])
            })));
            app.clone()
                .oneshot(axum::http::Request::post("/mcp").body(body).unwrap())
        };
        let read = |r: axum::response::Response| async {
            let status = r.status();
            let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        };
        let sent = Arc::new(AtomicUsize::new(0));
        let (status, body) = read(send(3, sent.clone()).await.unwrap()).await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "900"));
        // 100 × 300 bytes against a 1 KB limit: every piece read, then the answer
        let sent = Arc::new(AtomicUsize::new(0));
        let (status, body) = read(send(100, sent.clone()).await.unwrap()).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(body.contains("too large"), "{body}");
        assert_eq!(sent.load(Ordering::SeqCst), 100, "the rest was left unread");
        // past the 64 MB drain cap reading stops: still a 413
        let sent = Arc::new(AtomicUsize::new(0));
        let big = Body::from_stream(futures_util::stream::iter((0..80).map({
            let sent = sent.clone();
            move |_| {
                sent.fetch_add(1, Ordering::SeqCst);
                Ok::<_, std::io::Error>(vec![b'x'; 1024 * 1024])
            }
        })));
        let r = app
            .oneshot(axum::http::Request::post("/mcp").body(big).unwrap())
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(sent.load(Ordering::SeqCst) < 80);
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
        let answer = app
            .clone()
            .oneshot(post(list, session.as_deref()))
            .await
            .unwrap();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&body).into_owned();
        // a client that asks for resources gets none, not a bare "resources/list" error
        let res = r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#;
        let answer = app.oneshot(post(res, session.as_deref())).await.unwrap();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        let res = String::from_utf8_lossy(&body);
        assert!(
            res.contains(r#""resources":[]"#) && !res.contains("error"),
            "{res}"
        );
        for tool in [
            "briefing",
            "get",
            "note_add",
            "note_list",
            "source_read",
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
