//! What the AI panel's Connect page uses (`/api/mcp/*`): the endpoint's address, adding it to
//! Claude Code, the token, every tool with how it has been used, and a connection test.

use axum::{
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};

use crate::server::ai::panel;

use super::auth::{replace_token, token, token_file};
use super::{slim_tool, Conduit};

/// `s` as one single-quoted shell word.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// What the UI shows to connect a client: the endpoint, and (the development server only) a
/// command that reads the token from its file, so the token is in neither this answer nor the
/// shell history. The desktop app keeps the token with its other secrets, where only Conduit
/// reads it: the window adds it to Claude Code itself (`claude_add`) or shows it on request.
async fn info() -> Response {
    let url = format!("http://localhost:{}/mcp", crate::server::port());
    let read = crate::server::keychain::system_service()
        .is_none()
        .then(|| format!("cat {}", shell_quote(&token_file().to_string_lossy())));
    match token().as_deref() {
        Some(_) => Json(json!({
            "ok": true,
            "url": url,
            "command": read.as_ref().map(|r| format!(
                "claude mcp add --transport http -s user conduit {url} --header \"Authorization: Bearer $({r})\""
            )),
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

/// The `claude` arguments that add Conduit to Claude Code for every project (an older entry of
/// that name removed first, else `add` refuses), the token in the header.
fn claude_add_args(url: &str, token: &str) -> [Vec<String>; 2] {
    let remove = ["mcp", "remove", "conduit", "-s", "user"];
    let add = ["mcp", "add", "--transport", "http", "-s", "user", "conduit"];
    [
        remove.iter().map(|s| s.to_string()).collect(),
        add.iter()
            .map(|s| s.to_string())
            .chain([
                url.to_string(),
                "--header".into(),
                format!("Authorization: Bearer {token}"),
            ])
            .collect(),
    ]
}

/// Add Conduit to Claude Code: `claude` run with the user's own PATH, the token passed as an
/// argument (never through a shell, so never in a history). Claude Code keeps it in its own
/// settings (`~/.claude.json`).
async fn claude_add() -> Json<Value> {
    let Some(token) = token() else {
        return Json(
            json!({ "ok": false, "error": "no token: it could not be kept (see Conduit's log)" }),
        );
    };
    let url = format!("http://localhost:{}/mcp", crate::server::port());
    let path = crate::server::operate::commands::login_path().await;
    let [remove, add] = claude_add_args(&url, &token);
    let run = |args: Vec<String>| {
        let path = path.clone();
        async move {
            let mut cmd = tokio::process::Command::new("claude");
            cmd.args(&args)
                .env("PATH", path)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            tokio::time::timeout(std::time::Duration::from_secs(60), cmd.output()).await
        }
    };
    // what it says back may quote the header: the token masked
    let said = |o: &std::process::Output| {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        text.replace(token.as_str(), "•••").trim().to_string()
    };
    // none there yet is fine
    let _ = run(remove).await;
    match run(add).await {
        Err(_) => Json(json!({ "ok": false, "error": "claude did not answer within a minute" })),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Json(json!({
            "ok": false,
            "error": "claude is not found on your PATH: install Claude Code, or add Conduit by hand (Copy, with the token)",
        })),
        Ok(Err(e)) => {
            Json(json!({ "ok": false, "error": format!("claude could not be run ({e})") }))
        }
        Ok(Ok(o)) if o.status.success() => {
            eprintln!("mcp: added to Claude Code ({url})");
            Json(json!({ "ok": true, "said": said(&o) }))
        }
        Ok(Ok(o)) => {
            eprintln!("mcp: adding to Claude Code failed: {}", said(&o));
            Json(json!({ "ok": false, "error": said(&o) }))
        }
    }
}

pub fn info_routes() -> Router {
    Router::new()
        .route("/info", get(info))
        .route("/token", get(token_route))
        .route("/claude-add", axum::routing::post(claude_add))
        .route("/token/new", axum::routing::post(new_token_route))
        .route("/tools", get(tools_route))
        .route("/test", axum::routing::post(test_route))
}

/// A new default token (see `replace_token`).
async fn new_token_route() -> Json<Value> {
    match replace_token() {
        Ok(()) => Json(json!({ "ok": true })),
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
    use super::*;

    #[test]
    fn claude_code_gets_conduit_for_every_project_replacing_an_older_entry() {
        let [remove, add] = super::claude_add_args("http://localhost:7788/mcp", "tok-1");
        assert_eq!(remove, ["mcp", "remove", "conduit", "-s", "user"]);
        assert_eq!(
            &add[..7],
            ["mcp", "add", "--transport", "http", "-s", "user", "conduit"]
        );
        assert_eq!(
            &add[7..],
            [
                "http://localhost:7788/mcp",
                "--header",
                "Authorization: Bearer tok-1"
            ]
        );
    }

    #[test]
    fn the_connect_command_quotes_the_token_path() {
        assert_eq!(shell_quote("/a b/c"), "'/a b/c'");
        assert_eq!(shell_quote("/it's"), "'/it'\\''s'");
    }
}
