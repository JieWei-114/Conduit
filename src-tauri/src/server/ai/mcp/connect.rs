//! What the AI panel's Connect page uses (`/api/mcp/*`): the endpoint's address, the token,
//! every tool with how it has been used, and a connection test. Connecting a client is
//! `ai::clients`.

use axum::{
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};

use crate::server::ai::panel;
use crate::server::text::shell_quote;

use super::auth::{replace_token, token, token_file};
use super::{slim_tool, Conduit};

/// What the UI shows to connect a client: the endpoint, and (the development server only) a
/// command that reads the token from its file, so the token is in neither this answer nor the
/// shell history. The desktop app keeps the token with its other secrets, where only Conduit
/// reads it: the window writes it into a client's settings itself (Connect, `ai::clients`) or
/// shows it on request.
async fn info() -> Response {
    let url = format!("http://localhost:{}/mcp", crate::server::port());
    let read = crate::server::keychain::system_service()
        .is_none()
        .then(|| format!("cat {}", shell_quote(&token_file().to_string_lossy())));
    match token().as_deref() {
        Some(_) => Json(json!({
            "ok": true,
            "url": url,
            "command": read.as_ref().map(|r| by_hand(&url, r)),
            "read": read,
        }))
        .into_response(),
        None => Json(json!({
            "ok": false,
            "error": "no token: it could not be kept (see Conduit's log)",
        }))
        .into_response(),
    }
}

/// Claude Code's `conduit` entry by hand: the address and the token in the header (Connect
/// adds the headers helper and the hooks, see `ai::clients`).
fn claude_entry(url: &str, token: &str) -> Value {
    json!({
        "type": "http",
        "url": url,
        "headers": { "Authorization": format!("Bearer {token}") },
    })
}

/// The command to run by hand where the token is in a file (`read` prints it): Claude Code's
/// entry, the token read as the command runs. Connect on the page does more (the headers helper,
/// the hooks); this is for a Claude Code Conduit cannot write for.
fn by_hand(url: &str, read: &str) -> String {
    // the JSON in single quotes, as written; the token's place (`\u0000` in it) is left for
    // the command that prints it, in double quotes
    let entry = claude_entry(url, "\u{0}")
        .to_string()
        .replace("\\u0000", &format!("'\"$({read})\"'"));
    format!("claude mcp add-json -s user conduit '{entry}'")
}

pub fn info_routes() -> Router {
    Router::new()
        .route("/info", get(info))
        .route("/token", get(token_route))
        .route("/token/new", axum::routing::post(new_token_route))
        .route("/tools", get(tools_route))
        .route("/test", axum::routing::post(test_route))
}

/// A new default token (see `replace_token`).
async fn new_token_route() -> Json<Value> {
    match replace_token() {
        Ok(()) => {
            // the sessions made with the old one are refused from now on: ended, not shown working
            panel::sessions::end_of_token(None);
            // and the hook token, which acts as the default token, is replaced with it
            super::hook::new_hook_token();
            Json(json!({ "ok": true }))
        }
        Err(e) => Json(
            json!({ "ok": false, "error": format!("the new token could not be kept ({e}); the old one still works") }),
        ),
    }
}

/// The token, for a client whose setup takes it written out (the window shows it hidden until
/// the user reveals it). Only Conduit's own window reaches this.
async fn token_route() -> Json<Value> {
    match token().as_deref() {
        Some(t) => Json(
            json!({ "ok": true, "token": t, "url": format!("http://localhost:{}/mcp", crate::server::port()) }),
        ),
        None => Json(
            json!({ "ok": false, "error": "no token: it could not be kept (see Conduit's log)" }),
        ),
    }
}

/// Every tool, what it does, and how it has been used: for the AI panel's rules.
async fn tools_route() -> Json<Value> {
    let stats = panel::sessions::tool_stats().unwrap_or_default();
    let tools: Vec<Value> = Conduit::new()
        .tool_router
        .list_all()
        .into_iter()
        .map(|t| {
            let name = t.name.to_string();
            let st = stats.get(&name);
            let description = t.description.as_deref().unwrap_or("").to_string();
            // what it costs every session's context while it is listed: its definition as the
            // assistant is given it, at about four characters a token
            let tokens = serde_json::to_string(&slim_tool(t))
                .map(|s| s.len().div_ceil(4))
                .unwrap_or(0);
            json!({
                "name": name,
                "description": description,
                "tokens": tokens,
                "lastUsed": st.map(|s| s.0.clone()),
                "today": st.map(|s| s.1).unwrap_or(0),
            })
        })
        .collect();
    Json(json!({ "ok": true, "tools": tools }))
}

/// Talk to the MCP endpoint as a client would, with the token: whether it answers, and as what.
async fn test_route() -> Json<Value> {
    let Some(token) = token() else {
        return Json(
            json!({ "ok": false, "error": "no token: it could not be kept (see Conduit's log)" }),
        );
    };
    let url = format!("http://127.0.0.1:{}/mcp", crate::server::port());
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "conduit-connection-test", "version": "1" } } });
    let r = reqwest::Client::new()
        .post(&url)
        .header("authorization", format!("Bearer {token}"))
        .header("accept", "application/json, text/event-stream")
        .header("host", format!("localhost:{}", crate::server::port()))
        .header("content-type", "application/json")
        .body(body.to_string())
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await;
    match r {
        Ok(r) if r.status().is_success() => {
            let session = r
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let text = r.text().await.unwrap_or_default();
            // the test's own session goes at once
            if let Some(s) = session {
                let _ = reqwest::Client::new()
                    .delete(&url)
                    .header("authorization", format!("Bearer {token}"))
                    .header("mcp-session-id", s)
                    .header("host", format!("localhost:{}", crate::server::port()))
                    .send()
                    .await;
            }
            Json(
                json!({ "ok": text.contains("\"conduit\""), "error": (!text.contains("\"conduit\"")).then_some("the endpoint answered, but not as Conduit") }),
            )
        }
        Ok(r) => {
            Json(json!({ "ok": false, "error": format!("the endpoint answered {}", r.status()) }))
        }
        Err(e) => {
            Json(json!({ "ok": false, "error": format!("the endpoint did not answer ({e})") }))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use crate::server::scratch::Scratch;

    #[test]
    fn the_command_by_hand_makes_the_entry_with_the_token_read_as_it_runs() {
        // Arrange
        let file = Scratch::new("mcp token ", ".txt");
        std::fs::write(&*file, "tok-2").unwrap();
        let read = format!(
            "cat {}",
            crate::server::text::shell_quote(&file.to_string_lossy())
        );
        // Act
        let cmd = super::by_hand("http://localhost:7788/mcp", &read);
        // Assert: the token is not in the command; a shell turns it into the entry, token read,
        // and no headers helper names a script the command does not install
        assert!(!cmd.contains("tok-2"), "{cmd}");
        let json = cmd
            .strip_prefix("claude mcp add-json -s user conduit ")
            .unwrap();
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf '%s' {json}"))
            .output()
            .unwrap();
        let entry: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            entry,
            json!({
                "type": "http",
                "url": "http://localhost:7788/mcp",
                "headers": { "Authorization": "Bearer tok-2" },
            })
        );
    }
}
