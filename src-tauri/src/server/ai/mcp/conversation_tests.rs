//! Conversations end to end, through the routes a client and its hooks call: several
//! conversations on one connection, a client with no roots, every client's hooks, and Claude
//! Code's hooks as an older install sends them.

use axum::body::Body;
use axum::http::StatusCode;
use serde_json::{json, Value};
use tower::ServiceExt;

use super::auth::token_file;
use crate::server::ai::panel::{self, sessions, tasks, Actor};

/// The token every test of the MCP routes uses: the store loads it once.
fn token() -> String {
    "c".repeat(64)
}

fn post(path: &str, body: &Value, session: Option<&str>, auth: &str) -> axum::http::Request<Body> {
    let mut r = axum::http::Request::post(path)
        .header("host", "localhost:7788")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {auth}"));
    if let Some(s) = session {
        r = r.header("mcp-session-id", s);
    }
    r.body(Body::from(body.to_string())).unwrap()
}

/// The JSON-RPC answer in a response (plain JSON, or the `data:` of an event stream).
async fn answer(r: axum::response::Response) -> Value {
    let body = axum::body::to_bytes(r.into_body(), 1 << 22).await.unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        return v;
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .filter_map(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .find(|v| v.get("result").is_some() || v.get("error").is_some())
        .unwrap_or_else(|| panic!("no answer in {text}"))
}

/// A connection: initialized, with `capabilities` (no roots unless given).
struct Client {
    app: axum::Router,
    session: String,
    n: u64,
}

impl Client {
    async fn connect(app: &axum::Router, name: &str) -> Client {
        let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": name, "version": "1" } } });
        let r = app
            .clone()
            .oneshot(post("/mcp", &init, None, &token()))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let session = r
            .headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        app.clone()
            .oneshot(post("/mcp", &note, Some(&session), &token()))
            .await
            .unwrap();
        Client {
            app: app.clone(),
            session,
            n: 1,
        }
    }

    /// A tool's answer: its text, parsed when it is JSON (`{"text": …}` otherwise), and every
    /// other text it came with.
    async fn call(&mut self, tool: &str, args: Value) -> (Value, Vec<String>) {
        self.n += 1;
        let req = json!({ "jsonrpc": "2.0", "id": self.n, "method": "tools/call",
            "params": { "name": tool, "arguments": args } });
        let v = answer(
            self.app
                .clone()
                .oneshot(post("/mcp", &req, Some(&self.session), &token()))
                .await
                .unwrap(),
        )
        .await;
        let texts: Vec<String> = v["result"]["content"]
            .as_array()
            .unwrap_or_else(|| panic!("{v}"))
            .iter()
            .filter_map(|c| c["text"].as_str().map(str::to_string))
            .collect();
        let first = serde_json::from_str::<Value>(&texts[0])
            .unwrap_or_else(|_| json!({ "text": texts[0] }));
        (first, texts[1..].to_vec())
    }
}

/// A hook's call: what it prints (format=text) or its JSON answer.
async fn hook(app: &axum::Router, query: &str, input: Value, auth: &str) -> (StatusCode, String) {
    let r = app
        .clone()
        .oneshot(post(&format!("/api/ai/event{query}"), &input, None, auth))
        .await
        .unwrap();
    let status = r.status();
    let body = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn in_progress(title: &str) -> tasks::Task {
    let t = tasks::create(
        &serde_json::from_value(json!({ "title": title, "topic": "Conduit" })).unwrap(),
        &Actor::You,
    )
    .unwrap();
    tasks::update(
        &t.id,
        &serde_json::from_value(json!({ "status": "in_progress", "handoff": "Next: go" }))
            .unwrap(),
        &Actor::You,
    )
    .unwrap();
    tasks::get(&t.id).unwrap().unwrap()
}

fn sessions_of_project(name: &str) -> Vec<Value> {
    sessions::list()
        .unwrap()
        .into_iter()
        .filter(|s| s["project"] == json!(name))
        .collect()
}

// before: one connection was one conversation, and a second chat's briefing on it came without
// the rules (284 characters against 3882), its task and news the first one's
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn each_conversation_on_one_connection_gets_its_own_rules_task_and_news() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let a_task = in_progress("A's work");
    let b_task = in_progress("B's work");
    let mut c = Client::connect(&app, "desktop").await;
    // chat A: its first briefing, the rules and its key
    let (a, _) = c.call("briefing", json!({})).await;
    assert!(a["rules"].is_string(), "{a}");
    let ka = a["chat"].as_str().unwrap().to_string();
    // chat B on the same connection, no key yet: a conversation of its own, the rules too
    let (b, _) = c.call("briefing", json!({})).await;
    assert!(b["rules"].is_string(), "the second conversation got no rules: {b}");
    let kb = b["chat"].as_str().unwrap().to_string();
    assert_ne!(ka, kb);
    assert!(b["chatHow"].as_str().unwrap().contains("with every call"), "{b}");
    // A again, by its key: told once, so no rules; each picks its own task
    let (a2, _) = c
        .call("briefing", json!({ "chat": ka, "task": a_task.short }))
        .await;
    assert!(a2["rules"].is_null(), "{a2}");
    c.call("briefing", json!({ "chat": kb, "task": b_task.short }))
        .await;
    // each call lands on its own conversation: `get` with no number is that conversation's task
    let (ga, _) = c.call("get", json!({ "chat": ka })).await;
    assert_eq!(ga["ref"], json!(a_task.short), "{ga}");
    let (gb, _) = c.call("get", json!({ "chat": kb })).await;
    assert_eq!(gb["ref"], json!(b_task.short), "{gb}");
    // a call that names none on a connection that carries two: nothing assumed, and it is told
    let (gx, notes) = c.call("get", json!({})).await;
    assert!(
        gx["text"].as_str().unwrap_or("").contains("several conversations"),
        "{gx}"
    );
    assert!(
        notes.iter().any(|n| n.contains("carries 2 conversations")),
        "{notes:?}"
    );
    // two sessions, one per conversation, each with its key
    let open: Vec<Value> = sessions::list()
        .unwrap()
        .into_iter()
        .filter(|s| s["endedAt"].is_null())
        .collect();
    assert_eq!(open.len(), 2, "{open:?}");
    let picked: Vec<&str> = open
        .iter()
        .map(|s| s["task"]["ref"].as_str().unwrap())
        .collect();
    assert!(picked.contains(&a_task.short.as_str()) && picked.contains(&b_task.short.as_str()));
}

// a client with no roots (Codex, cursor-agent) had no project, so its hooks found no session
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_client_without_roots_gets_its_project_from_its_hook_and_its_hooks_land_on_it() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let t = in_progress("Cursor's work");
    // the hook first: Cursor names its conversation and its workspace
    let start = json!({ "hook_event_name": "sessionStart", "conversation_id": "cv-1", "session_id": "cv-1",
        "cursor_version": "1.0", "workspace_roots": ["/w/proj-y"] });
    let (status, out) = hook(&app, "?client=cursor", start, &token()).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    let key = v["chat"].as_str().unwrap().to_string();
    assert!(
        v["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("Conduit: call briefing first, with chat: \"{key}\"")),
        "{v}"
    );
    // its connection, without roots, a call before its briefing, then the briefing with the key
    let mut c = Client::connect(&app, "Cursor").await;
    c.call("task_list", json!({})).await;
    let (b, _) = c
        .call("briefing", json!({ "chat": key, "task": t.short }))
        .await;
    assert_eq!(b["chat"], json!(key));
    let mine = sessions_of_project("proj-y");
    assert_eq!(mine.len(), 1, "{mine:?}");
    // another session of the project, going, that names no process: before, a hook could not
    // tell the two apart and noted nothing
    let other = Client::connect(&app, "other").await;
    let mut other = other;
    other
        .call("briefing", json!({ "folder": "/w/proj-y" }))
        .await;
    assert_eq!(sessions_of_project("proj-y").len(), 2);
    let compact = json!({ "hook_event_name": "preCompact", "conversation_id": "cv-1", "trigger": "auto",
        "workspace_roots": ["/w/proj-y"] });
    let (status, out) = hook(&app, "?client=cursor", compact, &token()).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["noted"], json!([t.short]), "{v}");
    assert!(v.get("unsure").is_none(), "{v}");
    // the conversation ends: its session ends with it; the connection goes on in a new one
    let end = json!({ "hook_event_name": "sessionEnd", "conversation_id": "cv-1", "reason": "completed",
        "workspace_roots": ["/w/proj-y"] });
    let (status, _) = hook(&app, "?client=cursor", end, &token()).await;
    assert_eq!(status, StatusCode::OK);
    let s = mine[0]["id"].as_str().unwrap();
    assert!(sessions::ended(s));
    let (after, _) = c.call("task_list", json!({})).await;
    assert!(
        !after["text"].as_str().unwrap_or("").contains("ended"),
        "a call after the conversation ended was refused: {after}"
    );
    // resumed by its key: the same session, taken back
    c.call("briefing", json!({ "chat": key })).await;
    assert!(!sessions::ended(s));
}

// an older install runs conduit-hook.sh: Claude Code's input as it is, no client named, text out
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn claude_code_s_hook_as_an_older_install_sends_it_still_works() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let start = json!({ "hook_event_name": "SessionStart", "source": "startup", "cwd": "/w/app",
        "session_id": "cc-1", "transcript_path": "/t" });
    let (status, out) = hook(&app, "?format=text", start, &token()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(out.starts_with("Conduit: call briefing first, with chat: \"C"), "{out}");
    // a compact of the same conversation: told to call briefing again, with the same key
    let key = out.split('"').nth(1).unwrap().to_string();
    let again = json!({ "hook_event_name": "SessionStart", "source": "compact", "cwd": "/w/app", "session_id": "cc-1" });
    let (_, out) = hook(&app, "?format=text", again, &token()).await;
    assert!(
        out.starts_with(&format!(
            "Conduit: your context was compacted: call briefing with again: true and chat: \"{key}\""
        )),
        "{out}"
    );
    // its other hooks answer nothing to print
    let end = json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit", "cwd": "/w/app", "session_id": "cc-1" });
    let (status, out) = hook(&app, "?format=text", end, &token()).await;
    assert_eq!((status, out.as_str()), (StatusCode::OK, ""));
    // what it never took, still refused
    let (status, _) = hook(&app, "", json!({ "hook_event_name": "Stop" }), &token()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn the_hook_token_opens_the_hooks_routes_and_nothing_else() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let hook_token = "h".repeat(64);
    super::auth::set_hook_token(&hook_token);
    let app = crate::server::app();
    let start = json!({ "hook_event_name": "SessionStart", "cwd": "/w/app" });
    let (status, _) = hook(&app, "?format=text", start.clone(), &hook_token).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = hook(&app, "", start, &"x".repeat(64)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } });
    let r = app
        .oneshot(post("/mcp", &init, None, &hook_token))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

// two conversations calling at once on one connection, each naming its key: none lands on the
// other's session
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conversations_calling_at_once_each_land_on_their_own_session() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let mut c = Client::connect(&app, "desktop").await;
    let (a, _) = c.call("briefing", json!({})).await;
    let (b, _) = c.call("briefing", json!({})).await;
    let (ka, kb) = (
        a["chat"].as_str().unwrap().to_string(),
        b["chat"].as_str().unwrap().to_string(),
    );
    let mut calls = vec![];
    for i in 0..20 {
        let key = if i % 2 == 0 { ka.clone() } else { kb.clone() };
        let mut cl = Client {
            app: app.clone(),
            session: c.session.clone(),
            n: 100 + i * 10,
        };
        calls.push(tokio::spawn(async move {
            cl.call("task_list", json!({ "chat": key, "q": format!("q{i}") }))
                .await
        }));
    }
    for h in calls {
        h.await.unwrap();
    }
    let by_session = |k: &str| -> Vec<String> {
        let s = panel::conversations::by_key(k, None)
            .unwrap()
            .session
            .unwrap();
        sessions::calls(&serde_json::from_value(json!({ "session": s })).unwrap())
            .unwrap()
            .iter()
            .filter(|c| c["tool"] == json!("task_list"))
            .map(|c| {
                let a: Value = serde_json::from_str(c["args"].as_str().unwrap()).unwrap();
                a["q"].as_str().unwrap_or("").to_string()
            })
            .collect()
    };
    let (on_a, on_b) = (by_session(&ka), by_session(&kb));
    assert_eq!(on_a.len(), 10, "{on_a:?}");
    assert_eq!(on_b.len(), 10, "{on_b:?}");
    for q in &on_a {
        let i: usize = q[1..].parse().unwrap();
        assert_eq!(i % 2, 0, "{q} landed on A");
    }
    for q in &on_b {
        let i: usize = q[1..].parse().unwrap();
        assert_eq!(i % 2, 1, "{q} landed on B");
    }
}

// a client that only posts, killed, kept its session open (shown connected) for 8 hours
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_quiet_client_that_only_posts_ends_and_is_taken_back_if_it_calls_again() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let t = in_progress("Posted work");
    let mut c = Client::connect(&app, "posts-only").await;
    c.call("briefing", json!({ "task": t.short })).await;
    c.call("task_update", json!({ "handoffAdd": "did a" })).await;
    let s = super::sessions_of_connection(&c.session)[0].clone();
    // one with a call still running is no quiet client
    let running = sessions::CallRunning::start(Some(&s));
    assert_eq!(super::end_quiet(std::slice::from_ref(&s)), 0);
    drop(running);
    assert_eq!(super::end_quiet(std::slice::from_ref(&s)), 1);
    assert!(sessions::ended(&s));
    let (log, _) = tasks::handoff_log(&t.id, 5).unwrap();
    assert!(log[0].text.contains("went quiet"), "{}", log[0].text);
    // it calls again after all: the same session, taken back
    let (v, _) = c.call("task_list", json!({})).await;
    assert!(v.is_array() || v.is_object(), "{v}");
    assert!(!sessions::ended(&s));
    // an empty one is not kept, and its connection starts anew rather than being refused
    let mut e = Client::connect(&app, "empty").await;
    let req = json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" });
    answer(
        e.app
            .clone()
            .oneshot(post("/mcp", &req, Some(&e.session), &token()))
            .await
            .unwrap(),
    )
    .await;
    let empty = super::sessions_of_connection(&e.session)[0].clone();
    assert_eq!(super::end_quiet(std::slice::from_ref(&empty)), 1);
    assert!(!sessions::exists(&empty));
    let (v, _) = e.call("task_list", json!({})).await;
    assert!(
        !v["text"].as_str().unwrap_or("").contains("ended this session"),
        "{v}"
    );
}

// a conversation resumed in a new process (`claude --resume`): its key, from the hook, brings the
// same session back on the new connection, and the connection is that one conversation, not two
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_resumed_conversation_carries_on_in_its_session_on_a_new_connection() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let t = in_progress("Resumed work");
    let start = json!({ "hook_event_name": "SessionStart", "source": "startup", "cwd": "/w/app", "session_id": "cc-7" });
    let (_, out) = hook(&app, "?client=claude-code", start, &token()).await;
    let key = serde_json::from_str::<Value>(&out).unwrap()["chat"]
        .as_str()
        .unwrap()
        .to_string();
    let mut first = Client::connect(&app, "Claude Code").await;
    first
        .call("briefing", json!({ "chat": key, "task": t.short }))
        .await;
    let s = panel::conversations::by_key(&key, None)
        .unwrap()
        .session
        .unwrap();
    // the process exits: its hook ends the conversation, then the connection closes
    let end = json!({ "hook_event_name": "SessionEnd", "reason": "prompt_input_exit", "cwd": "/w/app", "session_id": "cc-7" });
    hook(&app, "?client=claude-code", end, &token()).await;
    assert!(sessions::ended(&s));
    let del = axum::http::Request::delete("/mcp")
        .header("host", "localhost:7788")
        .header("authorization", format!("Bearer {}", token()))
        .header("mcp-session-id", &first.session)
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(del).await.unwrap();
    // resumed: the same conversation id, the same key
    let resume = json!({ "hook_event_name": "SessionStart", "source": "resume", "cwd": "/w/app", "session_id": "cc-7" });
    let (_, out) = hook(&app, "?client=claude-code", resume, &token()).await;
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["chat"], json!(key));
    let mut second = Client::connect(&app, "Claude Code").await;
    let (b, _) = second.call("briefing", json!({ "chat": key })).await;
    assert_eq!(b["chat"], json!(key));
    assert!(!sessions::ended(&s), "the resumed session was not taken back");
    // one conversation on the connection: a call without the key is that conversation's
    let (g, notes) = second.call("get", json!({})).await;
    assert_eq!(g["ref"], json!(t.short), "{g}");
    assert!(notes.iter().all(|n| !n.contains("conversations")), "{notes:?}");
    assert_eq!(super::sessions_of_connection(&second.session), vec![s.clone()]);
}

// a client that runs one conversation per connection but names no process (Codex, cursor-agent)
// and an assistant that calls briefing again without its key (a topic change)
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_second_briefing_without_the_key_is_a_new_conversation_until_the_first_goes_quiet() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let t = in_progress("Codex's work");
    let mut c = Client::connect(&app, "Codex").await;
    let (first, _) = c.call("briefing", json!({ "task": t.short })).await;
    let (second, _) = c.call("briefing", json!({ "topic": "Conduit" })).await;
    // which conversation asked is not known: the second is told everything, under its own key
    assert!(second["rules"].is_string(), "{second}");
    assert_ne!(first["chat"], second["chat"]);
    // the first one makes no call any more: let go once it has been quiet
    // (other tests' connections may be let go too: the count is at least this one)
    assert!(super::let_go_idle_conversations(std::time::Duration::ZERO) >= 1);
    let (_, notes) = c.call("task_list", json!({})).await;
    assert!(notes.iter().all(|n| !n.contains("conversations")), "{notes:?}");
    assert_eq!(super::sessions_of_connection(&c.session).len(), 1);
    // its key brings it back
    let (g, _) = c
        .call("get", json!({ "chat": first["chat"].as_str().unwrap() }))
        .await;
    assert_eq!(g["ref"], json!(t.short), "{g}");
    // Claude Code runs one conversation at a time: a briefing without the key is the same one
    let mut cc = Client::connect(&app, "claude-code").await;
    let init_named = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "claude-code", "title": "Claude Code", "version": "2.1.283" } } });
    let r = app
        .clone()
        .oneshot(post("/mcp", &init_named, None, &token()))
        .await
        .unwrap();
    cc.session = r.headers()["mcp-session-id"].to_str().unwrap().to_string();
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    app.clone()
        .oneshot(post("/mcp", &note, Some(&cc.session), &token()))
        .await
        .unwrap();
    let (a, _) = cc.call("briefing", json!({})).await;
    let (b, _) = cc.call("briefing", json!({ "topic": "Conduit" })).await;
    assert_eq!(a["chat"], b["chat"], "{b}");
    assert!(b["rules"].is_null(), "{b}");
}

// `again` without a key on a connection that carries several: which one lost its context is not
// known, so none of theirs is reset; a new conversation is told everything
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn briefing_again_without_a_key_never_resets_another_conversation() {
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let app = crate::server::app();
    let mut c = Client::connect(&app, "desktop").await;
    let (a, _) = c.call("briefing", json!({})).await;
    let (b, _) = c.call("briefing", json!({})).await;
    let (again, _) = c.call("briefing", json!({ "again": true })).await;
    assert!(again["rules"].is_string());
    assert_ne!(again["chat"], a["chat"]);
    assert_ne!(again["chat"], b["chat"]);
    // A and B are still told once only
    let (a2, _) = c.call("briefing", json!({ "chat": a["chat"] })).await;
    assert!(a2["rules"].is_null(), "{a2}");
}

// lines were picked first and masked after, and matched as they were: the end of a private key
// without its BEGIN line and a Secret's data without its kind went out, and `contains` found a
// masked value a character at a time
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn no_cut_or_guess_gets_a_secret_out_of_a_read_tool() {
    // Arrange: a secret by its name, a private key and a Kubernetes Secret, in a file that is a
    // log and that a command prints; and in a query's answer, as the database and the window give it
    let _g = tasks::tests::fresh();
    std::fs::write(token_file(), token()).unwrap();
    let key = "PRIVATE KEY";
    let text = format!(
        "started\n-----BEGIN {key}-----\nMIIEvZeb1\nMIIEvZeb2\nMIIEvZeb3\n-----END {key}-----\n\
         DB_PASSWORD=ZebPass91\napiVersion: v1\ndata:\n  db-url: ZebU2VjcmV0\nkind: Secret\nready\n"
    );
    let log = crate::server::scratch::Scratch::new("conduit-secrets", ".log");
    std::fs::write(&log, &text).unwrap();
    let path = log.display().to_string();
    let saved = json!({
        "conduit.logs.sources.v1": json!([{ "name": "app", "kind": "file", "path": path, "aiRead": true }]).to_string(),
        "conduit.commands.v1": json!([{ "name": "show", "command": format!("cat '{path}'"), "aiRun": true, "readsOnly": true }]).to_string(),
    });
    let store = crate::server::store::file();
    std::fs::write(&store, saved.to_string()).unwrap();
    let app = crate::server::app();
    let mut c = Client::connect(&app, "desktop").await;
    let count = text.lines().count();
    // Act, Assert: wherever the answer is cut, nothing of them is in it, and what is no secret is
    for n in 1..=count {
        for (tool, by) in [("logs_read", "connection"), ("run_command", "name")] {
            let name = if by == "name" { "show" } else { "app" };
            let (v, _) = c.call(tool, json!({ by: name, "lines": n })).await;
            let v = v.to_string();
            assert!(v.contains("ready") && !v.contains("Zeb"), "{tool}, {n}: {v}");
        }
    }
    // a line is found by what is shown of it, never by what is masked
    for (contains, found) in [("db-url", true), ("ZebU2", false), ("MIIEv", false), ("ZebPass9", false)] {
        let (v, _) = c.call("logs_read", json!({ "connection": "app", "contains": contains })).await;
        assert_eq!(v["lines"].as_array().unwrap().len(), found as usize, "{v}");
        let (v, _) = c.call("run_command", json!({ "name": "show", "contains": contains.to_lowercase() })).await;
        assert_eq!(!v["stdout"].as_str().unwrap().trim().is_empty(), found, "{v}");
        let wait = c.call("watch", json!({ "source": "log", "connection": "app", "contains": contains, "timeout_seconds": 1 }));
        let write = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
            f.write_all(text.as_bytes()).unwrap();
        };
        let ((v, _), ()) = tokio::join!(wait, write);
        assert_eq!(v["found"], found, "{contains}: {v}");
        assert!(!v["message"].to_string().contains("Zeb"), "{v}");
        std::fs::write(&log, &text).unwrap();
    }
    std::fs::remove_file(store).unwrap();
    // a pipeline's log, its lines after their time as GitHub writes them
    let timed: String = text.lines().map(|l| format!("2026-12-25T10:00:00.1234567Z {l}\n")).collect();
    for n in 1..=count {
        let end = crate::server::operate::ci::tail_of(&timed, n, 8 << 10);
        assert!(end.contains("ready") && !end.contains("Zeb"), "{n}: {end}");
    }
}
