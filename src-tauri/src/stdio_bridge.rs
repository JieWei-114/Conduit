//! `conduit-app stdio`: Conduit's MCP endpoint for a client that starts its servers as commands
//! and talks to them on stdin and stdout (Claude Desktop, whose config file takes no URL). Each
//! line the client writes is one JSON-RPC message, posted to Conduit (streamable HTTP); what
//! Conduit answers (a JSON body, or the messages of an event stream) is written back a line each.
//! Once the client has initialized, a GET stream carries what Conduit sends on its own.
//!
//! Where Conduit is and the token: `CONDUIT_MCP_URL` (a loopback URL only: the token never leaves
//! this machine) and `CONDUIT_MCP_TOKEN`, which Connect writes into the client's entry. No process
//! id is sent: one Claude Desktop holds many chats, which Conduit must not take for one.
//!
//! Conduit not running: every request is answered with an error that says so, and the bridge
//! keeps reading, so a chat works again once Conduit is open.

use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Run the bridge until stdin ends: the exit code.
pub fn run() -> i32 {
    let url = std::env::var("CONDUIT_MCP_URL").unwrap_or_default();
    let token = std::env::var("CONDUIT_MCP_TOKEN").unwrap_or_default();
    if crate::hook_cli::loopback(&url).is_none() {
        eprintln!("conduit stdio: CONDUIT_MCP_URL must be Conduit's address on this machine (http://localhost:<port>/mcp); Connect Claude Desktop again from Conduit");
        return 2;
    }
    let auth = match token.trim() {
        "" => {
            eprintln!("conduit stdio: CONDUIT_MCP_TOKEN is not set; Connect Claude Desktop again from Conduit");
            return 2;
        }
        t if t.to_ascii_lowercase().starts_with("bearer ") => t.to_string(),
        t => format!("Bearer {t}"),
    };
    // a runtime of its own, on a thread of its own: the caller may already be inside one
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        rt.block_on(bridge(url, auth))
    })
    .join()
    .unwrap_or(1)
}

/// What the bridge keeps between messages.
#[derive(Clone)]
struct Link {
    http: reqwest::Client,
    url: String,
    auth: String,
    session: Arc<Mutex<Option<String>>>,
    protocol: Arc<Mutex<Option<String>>>,
    out: mpsc::UnboundedSender<String>,
}

impl Link {
    fn post(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut r = self
            .http
            .post(&self.url)
            .header("authorization", &self.auth)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(s) = self.session.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            r = r.header("mcp-session-id", s);
        }
        if let Some(p) = self.protocol.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            r = r.header("mcp-protocol-version", p);
        }
        r
    }

    /// One message to the client, on a line.
    fn say(&self, m: &Value) {
        let _ = self.out.send(m.to_string());
    }

    /// An error answer to a request (none for a notification or a response).
    fn fail(&self, m: &Value, why: &str) {
        if let (Some(id), true) = (m.get("id"), m.get("method").is_some()) {
            self.say(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": why } }));
        }
    }
}

async fn bridge(url: String, auth: String) -> i32 {
    let (out, mut lines_out) = mpsc::unbounded_channel::<String>();
    // stdout, one writer: lines never interleave
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(l) = lines_out.recv().await {
            if stdout.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });
    let link = Link {
        // loopback only: no proxy may take the token elsewhere
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("an HTTP client"),
        url,
        auth,
        session: Arc::new(Mutex::new(None)),
        protocol: Arc::new(Mutex::new(None)),
        out,
    };
    let mut stdin = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut listening = false;
    while let Ok(Some(line)) = stdin.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(m) = serde_json::from_str::<Value>(line) else {
            eprintln!("conduit stdio: a line that is not JSON was skipped");
            continue;
        };
        let method = m.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "initialize" {
            // waited for: what follows needs the session it opens
            send(&link, &m).await;
            continue;
        }
        let method = method.to_string();
        // a notification or a response is sent in its turn, before what follows it is read (the
        // initialized notification before the first request); a request on its own, so a long
        // call holds up nothing
        if m.get("id").is_none() || m.get("method").is_none() {
            send(&link, &m).await;
        } else {
            let l = link.clone();
            tokio::spawn(async move { send(&l, &m).await });
        }
        if method == "notifications/initialized" && !listening {
            listening = true;
            tokio::spawn(listen(link.clone()));
        }
    }
    // the client is gone: the session goes with it
    let session = link.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(s) = session {
        let _ = link
            .http
            .delete(&link.url)
            .header("authorization", &link.auth)
            .header("mcp-session-id", s)
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await;
    }
    drop(link);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), writer).await;
    0
}

/// Post one message; write back what Conduit answers.
async fn send(link: &Link, m: &Value) {
    let r = match link.post(m).send().await {
        Ok(r) => r,
        Err(_) => {
            return link.fail(
                m,
                "Conduit is not running (or not at its address): open Conduit, then try again",
            )
        }
    };
    if let Some(s) = r.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        *link.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(s.to_string());
    }
    let status = r.status().as_u16();
    match status {
        200..=299 => {}
        401 | 403 => {
            return link.fail(
                m,
                "Conduit refused the token (a new one was made): Connect Claude Desktop again in Conduit, then restart it",
            )
        }
        404 => {
            return link.fail(
                m,
                "Conduit no longer knows this connection: restart Claude Desktop",
            )
        }
        s => return link.fail(m, &format!("Conduit answered {s}")),
    }
    let stream = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.starts_with("text/event-stream"));
    if stream {
        events(link, r).await;
        return;
    }
    let Ok(body) = r.bytes().await else { return };
    if body.is_empty() {
        return;
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Array(all)) => all.iter().for_each(|x| note_and_say(link, x)),
        Ok(v) => note_and_say(link, &v),
        Err(_) => link.fail(m, "Conduit's answer was not JSON"),
    }
}

/// A message from Conduit to the client; the protocol version an initialize answer names is
/// kept for the requests after it.
fn note_and_say(link: &Link, v: &Value) {
    if let Some(p) = v.pointer("/result/protocolVersion").and_then(Value::as_str) {
        *link.protocol.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.to_string());
    }
    link.say(v);
}

/// The messages of an event stream, each written as it comes.
async fn events(link: &Link, r: reqwest::Response) {
    let mut body = r.bytes_stream();
    let mut buf: Vec<u8> = vec![];
    let mut data = String::new();
    while let Some(Ok(chunk)) = body.next().await {
        buf.extend_from_slice(&chunk);
        while let Some(i) = buf.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = buf.drain(..=i).collect();
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !data.is_empty() {
                    if let Ok(v) = serde_json::from_str::<Value>(&data) {
                        note_and_say(link, &v);
                    }
                    data.clear();
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(d.strip_prefix(' ').unwrap_or(d));
            }
        }
    }
}

/// What Conduit sends on its own (a request for roots, a list that changed): the GET stream,
/// opened again a moment after it drops, for as long as the client is there.
async fn listen(link: Link) {
    loop {
        let session = link.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(s) = session else { return };
        let r = link
            .http
            .get(&link.url)
            .header("authorization", &link.auth)
            .header("accept", "text/event-stream")
            .header("mcp-session-id", s)
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => events(&link, r).await,
            // no such stream there: Conduit sends everything in its answers
            Ok(r) if r.status().as_u16() == 405 => return,
            _ => {}
        }
        if link.out.is_closed() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
