//! Conduit's hook helper, built into Conduit itself: what an assistant client runs as its hooks
//! and headers helper, with nothing else to install (no shell, jq or curl).
//!
//! - `hook [--client claude-code|codex|cursor|antigravity]`: reads the hook's input on stdin,
//!   hands it to the running Conduit (`POST /api/ai/event`, which reads every client's input,
//!   see `server::ai::mcp::hook`) and prints the answer as that client takes it: plain text for
//!   Claude Code and Codex, `{"additional_context": …}` for Cursor, `{"injectSteps": …}` for
//!   Antigravity (a JSON object always, `{}` when there is nothing to say).
//! - `headers`: prints `{"X-Conduit-Client-Pid": …}`, the client process that runs it (its
//!   parent, past a shell it was started with), as Claude Code's `headersHelper`.
//! - `stdio`: Conduit's MCP endpoint on stdin and stdout, for a client that only starts commands
//!   (Claude Desktop): see `stdio_bridge`.
//!
//! Conduit not running, no URL or token found, anything wrong: it prints nothing (or `{}`) and
//! exits 0, so a session never waits on it or sees an error from it.
//!
//! Where Conduit is, and the token, in this order: `CONDUIT_HOOK_URL` and `CONDUIT_HOOK_TOKEN`;
//! the client's own setting of its `conduit` MCP server (its token is the one whose sessions the
//! hook is about, an agent's included); else the file the running Conduit writes beside its
//! settings (`conduit-hook.json`: its port and a token good for the hooks alone), in
//! `CONDUIT_HOME` or the app's folder. Only a loopback URL is ever used: a token is never sent
//! off this machine. The token is never printed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::server::ai::mcp::HookClient as Client;

/// What the command line asks for, when it is the helper's: its exit code (always 0). `None`:
/// not a helper command (the app starts as usual).
pub fn dispatch(args: &[String]) -> Option<i32> {
    match args.first().map(String::as_str) {
        Some("hook") => {
            let client = flag(&args[1..], "--client").and_then(|c| Client::named(&c));
            let mut input = Vec::new();
            let _ = std::io::stdin()
                .take(1024 * 1024)
                .read_to_end(&mut input);
            let out = hook(&input, client, &Env::real());
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(out.as_bytes());
            let _ = stdout.flush();
            Some(0)
        }
        Some("headers") => {
            println!("{}", headers(client_process()));
            Some(0)
        }
        // Claude Desktop's MCP server: see `stdio_bridge`
        Some("stdio") => Some(crate::stdio_bridge::run()),
        // a web page drawn in a process of its own: see `files/draw.rs`
        Some(crate::server::ai::files::draw::DRAW) => Some(crate::server::ai::files::draw::run()),
        _ => None,
    }
}

/// `--name value` or `--name=value`.
fn flag(args: &[String], name: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == name {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

/// What the helper reads of its surroundings: the environment and the home folder (a test's own).
pub(crate) struct Env {
    pub vars: std::collections::HashMap<String, String>,
    pub home: Option<PathBuf>,
    /// This process's own surroundings (its parent is the client), not a test's
    pub real: bool,
}

impl Env {
    fn real() -> Self {
        Env {
            vars: std::env::vars().collect(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            real: true,
        }
    }

    fn var(&self, k: &str) -> Option<&str> {
        self.vars
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.trim().is_empty())
    }
}

/// A hook run: the input handed to Conduit, its answer as the client takes it.
pub(crate) fn hook(input: &[u8], client: Option<Client>, env: &Env) -> String {
    let parsed: Option<Map<String, Value>> = serde_json::from_slice::<Value>(input)
        .ok()
        .and_then(|v| v.as_object().cloned());
    // Cursor also runs the hooks in Claude Code's settings, with its own input (its version and
    // conversation in it): Claude Code's hook run by Cursor says nothing, so a session is not
    // told twice (Cursor's own hook, when it is connected, answers it). The input, not the
    // environment: a Claude Code started in Cursor's terminal inherits Cursor's variables
    let in_cursor = parsed
        .as_ref()
        .is_some_and(|o| Client::of_input(o) == Client::Cursor);
    if client == Some(Client::ClaudeCode) && in_cursor {
        return String::new();
    }
    let client = client
        .or_else(|| parsed.as_ref().map(Client::of_input))
        .unwrap_or(Client::ClaudeCode);
    let start = parsed
        .as_ref()
        .and_then(|o| {
            o.get("hook_event_name")
                .or_else(|| o.get("hookEventName"))
                .and_then(Value::as_str)
        })
        .is_some_and(|e| e.eq_ignore_ascii_case("sessionstart"));
    let text = match parsed {
        Some(o) => ask_conduit(input, &o, client, env).unwrap_or_default(),
        None => String::new(),
    };
    // only a start's answer goes into the assistant's context
    let text = if start { text } else { String::new() };
    format_for(client, &text)
}

/// The answer as `client` takes it on stdout.
pub(crate) fn format_for(client: Client, text: &str) -> String {
    let text = text.trim_end();
    match client {
        Client::ClaudeCode | Client::Codex => {
            if text.is_empty() {
                String::new()
            } else {
                format!("{text}\n")
            }
        }
        // a JSON object always: an empty one says nothing
        Client::Cursor => {
            if text.is_empty() {
                "{}\n".into()
            } else {
                format!("{}\n", json!({ "additional_context": text }))
            }
        }
        // read strictly (protojson): exactly these keys
        Client::Antigravity => {
            if text.is_empty() {
                "{}\n".into()
            } else {
                format!(
                    "{}\n",
                    json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
                )
            }
        }
    }
}

/// Where a Conduit may be: its base URL (loopback only) and the Authorization value.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub base: Loopback,
    pub auth: String,
}

/// A loopback URL as the helper calls it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Loopback {
    /// as the Host header says it (`localhost:7788`, `127.0.0.1:7788`, `[::1]:7788`)
    pub host: String,
    pub port: u16,
    /// the path before `/api` (empty, or what the URL had before `/mcp`)
    pub prefix: String,
}

/// `http://localhost:7788/mcp` → the server at localhost:7788. None for anything that is not
/// plain HTTP to this machine.
pub(crate) fn loopback(url: &str) -> Option<Loopback> {
    let rest = url.trim().strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(h) = authority.strip_prefix('[') {
        let (h, p) = h.split_once(']')?;
        (format!("[{h}]"), p.strip_prefix(':')?)
    } else {
        let (h, p) = authority.rsplit_once(':')?;
        (h.to_string(), p)
    };
    if !matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "[::1]"
    ) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    let path = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    let prefix = path.strip_suffix("/mcp").unwrap_or(path).to_string();
    Some(Loopback {
        host: format!("{}:{port}", host.to_ascii_lowercase()),
        port,
        prefix,
    })
}

/// `Bearer x` as a header value is given; a bare token becomes one.
fn bearer(v: &str) -> Option<String> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    Some(match v.split_once(' ') {
        Some((scheme, t)) if scheme.eq_ignore_ascii_case("bearer") => format!("Bearer {}", t.trim()),
        _ => format!("Bearer {v}"),
    })
}

/// Cursor's `${env:NAME}` in a header value, filled from the environment; none when a variable
/// it names is not set.
fn fill_env(v: &str, env: &Env) -> Option<String> {
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find("${env:") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 6..];
        let j = after.find('}')?;
        out.push_str(env.var(&after[..j])?);
        rest = &after[j + 1..];
    }
    out.push_str(rest);
    Some(out)
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

/// A `conduit` entry of an `mcpServers` map (Claude Code, Cursor, Antigravity): its URL and
/// Authorization header.
fn from_entry(e: &Value, env: &Env) -> Option<Place> {
    let url = e
        .get("url")
        .or_else(|| e.get("serverUrl"))
        .and_then(Value::as_str)?;
    let h = e.get("headers")?;
    let auth = h
        .get("Authorization")
        .or_else(|| h.get("authorization"))
        .and_then(Value::as_str)?;
    Some(Place {
        base: loopback(url)?,
        auth: bearer(&fill_env(auth, env)?)?,
    })
}

/// The folder the client works in, as its hook input names it.
fn folder(o: &Map<String, Value>) -> Option<String> {
    ["workspace_roots", "workspacePaths"]
        .iter()
        .find_map(|k| o.get(*k)?.as_array()?.first()?.as_str())
        .or_else(|| o.get("cwd").and_then(Value::as_str))
        .map(str::to_string)
}

/// The places to try, in order (see the module's doc).
pub(crate) fn places(client: Client, o: &Map<String, Value>, env: &Env) -> Vec<Place> {
    let mut out = vec![];
    if let (Some(u), Some(t)) = (env.var("CONDUIT_HOOK_URL"), env.var("CONDUIT_HOOK_TOKEN")) {
        if let (Some(base), Some(auth)) = (loopback(u), bearer(t)) {
            out.push(Place { base, auth });
        }
    }
    let home = env.home.clone();
    let at = |rel: &str| home.as_ref().map(|h| h.join(rel));
    let workspace = folder(o).map(PathBuf::from);
    match client {
        Client::ClaudeCode => {
            let config = env
                .var("CLAUDE_CONFIG_JSON")
                .map(PathBuf::from)
                .or_else(|| at(".claude.json"));
            if let Some(v) = config.as_deref().and_then(read_json) {
                let cwd = o.get("cwd").and_then(Value::as_str).unwrap_or("");
                for e in [
                    v.pointer("/mcpServers/conduit"),
                    v.get("projects")
                        .and_then(|p| p.get(cwd))
                        .and_then(|p| p.pointer("/mcpServers/conduit")),
                ]
                .into_iter()
                .flatten()
                {
                    out.extend(from_entry(e, env));
                }
            }
        }
        Client::Cursor => {
            for p in [
                workspace.as_ref().map(|w| w.join(".cursor/mcp.json")),
                at(".cursor/mcp.json"),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(e) = read_json(&p).as_ref().and_then(|v| v.pointer("/mcpServers/conduit")) {
                    out.extend(from_entry(e, env));
                }
            }
        }
        Client::Antigravity => {
            for p in [
                workspace.as_ref().map(|w| w.join(".agents/mcp_config.json")),
                at(".gemini/config/mcp_config.json"),
            ]
            .into_iter()
            .flatten()
            {
                if let Some(e) = read_json(&p).as_ref().and_then(|v| v.pointer("/mcpServers/conduit")) {
                    out.extend(from_entry(e, env));
                }
            }
        }
        Client::Codex => {
            let dir = env
                .var("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| at(".codex"));
            if let Some(p) = codex_place(dir.as_deref(), env) {
                out.push(p);
            }
        }
    }
    // the running Conduit's own word: its port, and the token for the hooks
    let conduit_home = env
        .var("CONDUIT_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| app_folder(h)));
    if let Some(v) = conduit_home
        .map(|d| d.join(crate::server::ai::mcp::HOOK_FILE))
        .as_deref()
        .and_then(read_json)
    {
        if let (Some(base), Some(auth)) = (
            v["url"].as_str().and_then(loopback),
            v["token"].as_str().and_then(bearer),
        ) {
            out.push(Place { base, auth });
        }
    }
    out.dedup();
    out
}

/// The installed app's folder (Tauri's app data folder for `my.conduit`).
fn app_folder(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/my.conduit")
    } else {
        home.join(".local/share/my.conduit")
    }
}

/// Codex's `[mcp_servers.conduit]`: its URL, and its token from the variable it names
/// (`bearer_token_env_var`), a fixed header, or a header from a variable.
fn codex_place(dir: Option<&Path>, env: &Env) -> Option<Place> {
    let text = std::fs::read_to_string(dir?.join("config.toml")).ok()?;
    let v: toml::Value = toml::from_str(&text).ok()?;
    let e = v.get("mcp_servers")?.get("conduit")?;
    let base = loopback(e.get("url")?.as_str()?)?;
    let header = |table: &str| {
        let t = e.get(table)?.as_table()?;
        t.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, v)| v.as_str())
            .map(str::to_string)
    };
    let auth = e
        .get("bearer_token_env_var")
        .and_then(|n| n.as_str())
        .and_then(|n| env.var(n))
        .and_then(bearer)
        .or_else(|| header("http_headers").and_then(|h| bearer(&h)))
        .or_else(|| {
            header("env_http_headers")
                .and_then(|n| env.var(&n).map(str::to_string))
                .and_then(|h| bearer(&h))
        })?;
    Some(Place { base, auth })
}

/// Hand the hook's input to the first Conduit that takes it; its answer's text.
fn ask_conduit(input: &[u8], o: &Map<String, Value>, client: Client, env: &Env) -> Option<String> {
    // the client process: Claude Code says it (CLAUDE_PID); else the helper's parent, past the
    // shell it was started with, as the headers helper names it
    let pid = env
        .var("CLAUDE_PID")
        .and_then(|p| p.trim().parse::<u32>().ok())
        .or_else(|| env.real.then(client_process).flatten());
    for place in places(client, o, env) {
        match post(&place, client, pid, input) {
            // a token this Conduit does not take (a stale one), or none listening there: the next
            Some((401, _)) | None => continue,
            Some((200, body)) => {
                let v: Value = serde_json::from_slice(&body).ok()?;
                return v["text"].as_str().map(str::to_string);
            }
            Some(_) => return None,
        }
    }
    None
}

/// `POST /api/ai/event` to `place`: the status and the body, or none when nothing answered in
/// time.
fn post(place: &Place, client: Client, pid: Option<u32>, body: &[u8]) -> Option<(u16, Vec<u8>)> {
    let deadline = Instant::now() + Duration::from_secs(4);
    let v4: std::net::SocketAddr = (std::net::Ipv4Addr::LOCALHOST, place.base.port).into();
    let v6: std::net::SocketAddr = (std::net::Ipv6Addr::LOCALHOST, place.base.port).into();
    // `localhost` is either stack, as Conduit listens on both
    let addrs = if place.base.host.starts_with("localhost:") {
        vec![v4, v6]
    } else if place.base.host.starts_with('[') {
        vec![v6]
    } else {
        vec![v4]
    };
    let mut stream = addrs
        .iter()
        .find_map(|a| std::net::TcpStream::connect_timeout(a, Duration::from_millis(800)).ok())?;
    let left = deadline.saturating_duration_since(Instant::now());
    stream.set_read_timeout(Some(left.max(Duration::from_millis(100)))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut req = format!(
        "POST {}/api/ai/event?format=json&client={} HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        place.base.prefix,
        client.id(),
        place.base.host,
        place.auth,
        body.len()
    );
    if let Some(p) = pid {
        req.push_str(&format!("X-Conduit-Client-Pid: {p}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    stream.write_all(body).ok()?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        if Instant::now() >= deadline || raw.len() > 4 * 1024 * 1024 {
            return None;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(_) => return None,
        }
    }
    parse_response(&raw)
}

/// An HTTP/1.1 response's status and body (a chunked one put together).
pub(crate) fn parse_response(raw: &[u8]) -> Option<(u16, Vec<u8>)> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let body = &raw[end + 4..];
    if !chunked {
        return Some((status, body.to_vec()));
    }
    let mut out = Vec::new();
    let mut rest = body;
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&rest[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(rest.get(..size)?);
        rest = rest.get(size + 2..)?;
    }
    Some((status, out))
}

/// The headers helper's answer: the client process, when it is one.
pub(crate) fn headers(pid: Option<u32>) -> String {
    match pid {
        Some(p) => json!({ "X-Conduit-Client-Pid": p.to_string() }).to_string(),
        None => "{}".into(),
    }
}

/// The client process that runs the helper: its parent, or the parent of the shell it was
/// started with (`sh -c`).
fn client_process() -> Option<u32> {
    let parent = u32::try_from(unsafe { libc::getppid() }).ok()?;
    match process(parent) {
        Some((name, grand)) if name.ends_with("sh") => Some(grand).filter(|p| *p > 1),
        _ => Some(parent).filter(|p| *p > 1),
    }
}

/// A process's name and its parent.
#[cfg(target_os = "macos")]
fn process(pid: u32) -> Option<(String, u32)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is a proc_bsdinfo of `size` bytes, which PROC_PIDTBSDINFO fills
    let n = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        )
    };
    if n != size {
        return None;
    }
    let name: Vec<u8> = info
        .pbi_comm
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    Some((String::from_utf8_lossy(&name).into_owned(), info.pbi_ppid))
}

#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(String, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (name, rest) = stat.split_once(" (")?.1.rsplit_once(") ")?;
    let ppid = rest.split_whitespace().nth(1)?.parse().ok()?;
    Some((name.to_string(), ppid))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process(_pid: u32) -> Option<(String, u32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path, vars: &[(&str, &str)]) -> Env {
        Env {
            vars: vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            home: Some(home.to_path_buf()),
            real: false,
        }
    }

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("conduit-hookcli-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_a_loopback_url_is_ever_called() {
        let l = loopback("http://localhost:7788/mcp").unwrap();
        assert_eq!((l.host.as_str(), l.port, l.prefix.as_str()), ("localhost:7788", 7788, ""));
        assert_eq!(loopback("http://127.0.0.1:65464/").unwrap().port, 65464);
        assert_eq!(loopback("http://[::1]:7788/mcp").unwrap().host, "[::1]:7788");
        for bad in [
            "https://localhost:7788/mcp",
            "http://example.com:7788/mcp",
            "http://localhost.evil.com:7788/mcp",
            "http://user@localhost:7788/mcp",
            "http://localhost/mcp",
            "http://localhost:0/mcp",
            "ftp://localhost:21",
        ] {
            assert_eq!(loopback(bad), None, "{bad}");
        }
    }

    #[test]
    fn claude_codes_hook_run_by_cursor_says_nothing_and_calls_nobody() {
        // Arrange: a "Conduit" that only counts who calls it
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", l.local_addr().unwrap().port());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let calls = calls.clone();
            std::thread::spawn(move || {
                for s in l.incoming() {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    drop(s);
                }
            });
        }
        let called = || calls.load(std::sync::atomic::Ordering::SeqCst);
        let home = temp();
        let input = br#"{"hook_event_name":"SessionStart","session_id":"s1","cwd":"/p"}"#;
        let by_cursor = br#"{"hook_event_name":"sessionStart","conversation_id":"c","cursor_version":"3.7.42","workspace_roots":["/p"]}"#;
        let vars = [("CONDUIT_HOOK_URL", url.as_str()), ("CONDUIT_HOOK_TOKEN", "t")];
        // Act: Cursor runs the hooks in Claude Code's settings too, with its own input
        let mut cursor = vars.to_vec();
        cursor.push(("CURSOR_VERSION", "3.7.42"));
        let out = hook(by_cursor, Some(Client::ClaudeCode), &env(&home, &cursor));
        // Assert: nothing printed, nobody called; Claude Code's own run calls Conduit
        assert_eq!(out, "");
        assert_eq!(called(), 0, "Conduit was called");
        // Claude Code itself (in Cursor's terminal too: Cursor's variables inherited) calls Conduit
        let _ = hook(input, Some(Client::ClaudeCode), &env(&home, &cursor));
        assert_eq!(called(), 1, "Claude Code's own hook did not call Conduit");
        // Cursor's own hook, in Cursor, still answers (a JSON object)
        let own = hook(br#"{"hook_event_name":"sessionStart","conversation_id":"c"}"#, Some(Client::Cursor), &env(&home, &cursor));
        assert_eq!(own, "{}\n");
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn each_client_gets_the_answer_in_the_form_it_takes() {
        let t = "Conduit: call briefing first, with chat: \"C3\".\nConduit: on T1 \"x\"";
        assert_eq!(format_for(Client::ClaudeCode, t), format!("{t}\n"));
        assert_eq!(format_for(Client::Codex, ""), "");
        let cursor: Value = serde_json::from_str(&format_for(Client::Cursor, t)).unwrap();
        assert_eq!(cursor, json!({ "additional_context": t }));
        assert_eq!(format_for(Client::Cursor, ""), "{}\n");
        // Antigravity reads it strictly: these keys and no other
        let agy: Value = serde_json::from_str(&format_for(Client::Antigravity, t)).unwrap();
        assert_eq!(
            agy,
            json!({ "injectSteps": [{ "systemMessage": { "systemMessage": t } }] })
        );
        assert_eq!(format_for(Client::Antigravity, ""), "{}\n");
    }

    #[test]
    fn conduit_is_found_in_each_client_s_own_setting_then_its_own_file() {
        let home = temp();
        let tok = "t".repeat(64);
        // nothing anywhere: nowhere to go
        assert!(places(Client::Cursor, &Map::new(), &env(&home, &[])).is_empty());
        // Claude Code: ~/.claude.json, user scope or the folder's
        std::fs::write(
            home.join(".claude.json"),
            json!({ "projects": { "/w/app": { "mcpServers": { "conduit": { "type": "http", "url": "http://localhost:7001/mcp", "headers": { "Authorization": format!("Bearer {tok}") } } } } } }).to_string(),
        )
        .unwrap();
        let o = json!({ "cwd": "/w/app" }).as_object().unwrap().clone();
        let p = places(Client::ClaudeCode, &o, &env(&home, &[]));
        assert_eq!(p[0].base.port, 7001);
        assert_eq!(p[0].auth, format!("Bearer {tok}"));
        // Codex: its config.toml, the token from the variable it names
        let codex = home.join(".codex");
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(
            codex.join("config.toml"),
            "[mcp_servers.conduit]\nurl = \"http://127.0.0.1:7002/mcp\"\nbearer_token_env_var = \"CONDUIT_MCP_TOKEN\"\n",
        )
        .unwrap();
        let e = env(&home, &[("CONDUIT_MCP_TOKEN", &tok)]);
        let p = places(Client::Codex, &Map::new(), &e);
        assert_eq!((p[0].base.port, p[0].auth.as_str()), (7002, format!("Bearer {tok}").as_str()));
        // without the variable: not this one
        assert!(places(Client::Codex, &Map::new(), &env(&home, &[])).is_empty());
        // Cursor: the workspace's setting first, then the user's, `${env:…}` filled
        let ws = home.join("ws");
        std::fs::create_dir_all(ws.join(".cursor")).unwrap();
        std::fs::write(
            ws.join(".cursor/mcp.json"),
            json!({ "mcpServers": { "conduit": { "url": "http://localhost:7003/mcp", "headers": { "Authorization": "Bearer ${env:CONDUIT_MCP_TOKEN}" } } } }).to_string(),
        )
        .unwrap();
        let o = json!({ "workspace_roots": [ws.to_string_lossy()] }).as_object().unwrap().clone();
        let p = places(Client::Cursor, &o, &e);
        assert_eq!((p[0].base.port, p[0].auth.as_str()), (7003, format!("Bearer {tok}").as_str()));
        // Antigravity: ~/.gemini/config/mcp_config.json (`serverUrl` too)
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            json!({ "mcpServers": { "conduit": { "serverUrl": "http://localhost:7004/mcp", "headers": { "Authorization": format!("Bearer {tok}") } } } }).to_string(),
        )
        .unwrap();
        assert_eq!(places(Client::Antigravity, &Map::new(), &e)[0].base.port, 7004);
        // a setting that points off this machine is never used
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            json!({ "mcpServers": { "conduit": { "url": "http://evil.example:7004/mcp", "headers": { "Authorization": format!("Bearer {tok}") } } } }).to_string(),
        )
        .unwrap();
        assert!(places(Client::Antigravity, &Map::new(), &e).is_empty());
        // Conduit's own file, last; and the variables, first
        let ch = home.join("conduit-home");
        std::fs::create_dir_all(&ch).unwrap();
        std::fs::write(
            ch.join(crate::server::ai::mcp::HOOK_FILE),
            json!({ "url": "http://127.0.0.1:7005", "token": "h".repeat(64) }).to_string(),
        )
        .unwrap();
        let e = env(
            &home,
            &[
                ("CONDUIT_HOME", ch.to_str().unwrap()),
                ("CONDUIT_HOOK_URL", "http://localhost:7006/mcp"),
                ("CONDUIT_HOOK_TOKEN", &tok),
            ],
        );
        let p = places(Client::Antigravity, &Map::new(), &e);
        let ports: Vec<u16> = p.iter().map(|x| x.base.port).collect();
        assert_eq!(ports, vec![7006, 7005]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_response_is_read_whole_chunked_or_not() {
        let plain = b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n{\"text\":\"\"}";
        assert_eq!(parse_response(plain), Some((200, b"{\"text\":\"\"}".to_vec())));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"te\r\n7\r\nxt\":1}\n\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked), Some((200, b"{\"text\":1}\n".to_vec())));
        assert_eq!(parse_response(b"garbage"), None);
    }

    #[test]
    fn with_no_conduit_there_a_hook_says_nothing_and_a_json_client_gets_an_empty_object() {
        let home = temp();
        // a port nothing listens on
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let e = env(
            &home,
            &[
                ("CONDUIT_HOOK_URL", &format!("http://127.0.0.1:{port}/mcp")),
                ("CONDUIT_HOOK_TOKEN", &"t".repeat(64)),
            ],
        );
        let start = br#"{"hook_event_name":"SessionStart","source":"startup","cwd":"/w"}"#;
        let began = Instant::now();
        assert_eq!(hook(start, Some(Client::ClaudeCode), &e), "");
        assert_eq!(hook(start, Some(Client::Codex), &e), "");
        assert_eq!(hook(b"not json", Some(Client::Cursor), &e), "{}\n");
        assert_eq!(
            hook(br#"{"hookEventName":"SessionStart"}"#, None, &e),
            "{}\n"
        );
        assert!(began.elapsed() < Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn the_headers_helper_names_a_process_or_nothing() {
        assert_eq!(headers(Some(4242)), r#"{"X-Conduit-Client-Pid":"4242"}"#);
        assert_eq!(headers(None), "{}");
        // this test's own process: a name and a parent
        let (name, parent) = process(std::process::id()).unwrap();
        assert!(!name.is_empty() && parent > 0);
    }
}
