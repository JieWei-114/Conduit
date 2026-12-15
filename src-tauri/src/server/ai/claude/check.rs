//! Whether an MCP server answers: the MCP handshake (`initialize`, then `tools/list`) as Claude
//! Code would start it, with a time limit, on the user's click. A stdio server is started as a
//! command in its own process group and ended with everything it started; a remote one is
//! reached over HTTP (streamable HTTP), the older SSE transport, or a WebSocket.
//!
//! What a server says back is shown in a line; its error output and URLs are masked where they
//! hold a credential, as everything on this page is.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::inventory::{expand, mask_parts, transport, Server};
use crate::server::ai::panel::clip;

/// The longest a check takes: a first `npx` may download its package meanwhile.
pub const LIMIT: Duration = Duration::from_secs(25);

/// The MCP version asked for; a server answers with the one it speaks.
const PROTOCOL: &str = "2025-06-18";

/// How a check went.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reach {
    pub reachable: bool,
    /// it answered, but asks to sign in first (OAuth): Claude Code signs in through /mcp
    pub needs_auth: bool,
    pub tools: Option<usize>,
    pub tool_names: Vec<String>,
    /// its name and version, as it gave them
    pub server: Option<String>,
    /// what it says it does (its description or title, else the first line of its instructions)
    pub description: Option<String>,
    pub error: Option<String>,
    pub ms: u64,
}

/// What the handshake learned.
#[derive(Default)]
struct Hello {
    server: Option<String>,
    description: Option<String>,
    tools: Vec<String>,
}

fn initialize() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": PROTOCOL, "capabilities": {},
        "clientInfo": { "name": "conduit-check", "version": env!("CARGO_PKG_VERSION") } } })
}

fn initialized() -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
}

fn tools_list(id: u64, cursor: Option<&str>) -> Value {
    match cursor {
        Some(c) => {
            json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list", "params": { "cursor": c } })
        }
        None => json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" }),
    }
}

/// The result of a JSON-RPC answer, or its error in words.
fn result_of(msg: &Value) -> Result<&Value, String> {
    if let Some(e) = msg.get("error") {
        let text = e
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("an error");
        return Err(format!(
            "it answered with an error: {}",
            mask_parts(&clip(text, 200))
        ));
    }
    msg.get("result")
        .ok_or_else(|| "it answered without a result".to_string())
}

/// Name, version and description from an `initialize` result.
fn hello_from(init: &Value) -> Hello {
    let info = init.get("serverInfo");
    let s = |k: &str| {
        info.and_then(|i| i.get(k))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let server = s("name").map(|n| match s("version") {
        Some(v) => format!("{n} {v}"),
        None => n,
    });
    let instructions = init
        .get("instructions")
        .and_then(Value::as_str)
        .and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty()))
        .map(str::to_string);
    let description = s("description")
        .or_else(|| s("title"))
        .or(instructions)
        .map(|d| clip(&d, 200));
    Hello {
        server,
        description,
        tools: vec![],
    }
}

fn tool_names(result: &Value) -> Vec<String> {
    result
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The most pages of tools read: a server that pages forever is not followed forever.
const PAGES: u64 = 20;

/// What a check would start or reach, exactly as its definition writes it, for the user to say
/// yes to before anything runs: the command line or URL with `${VAR}` references as written
/// (only `${CLAUDE_PLUGIN_ROOT}`, a folder, is filled in), and the names of what goes with it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    /// command or url
    pub kind: &'static str,
    pub text: String,
    /// the folder a command runs in
    pub cwd: Option<String>,
    /// the variables filled in from the login shell: names only
    pub vars: Vec<String>,
    /// the names of the environment variables and headers the definition sets (values not shown)
    pub env: Vec<String>,
    pub headers: Vec<String>,
    /// why it is asked
    pub why: String,
    /// a yes is remembered for this exact definition (an approved project server), else it is
    /// asked each time
    pub remember: bool,
    /// what a yes is given for: the check runs only when the yes names it, so a definition
    /// changed since it was shown is asked about again
    pub fingerprint: String,
}

/// Whether a check may run now, asks first, or is refused.
#[derive(Debug, PartialEq)]
pub enum Gate {
    Run,
    /// why, and whether a yes is remembered
    Ask(String, bool),
    Refuse(String),
}

/// Whether to check `s` without asking. Only what Claude Code itself would start or reach now
/// runs on a click, and a project's own definitions (`.mcp.json`, chosen by whoever wrote the
/// repository) are run only in a folder Claude Code trusts, once the user has seen that exact
/// command or URL: Claude Code asks for both. `project` is the folder and its two settings files;
/// `approved`: the user said yes to this exact definition before.
pub fn gate(
    s: &Server,
    trusted: Option<bool>,
    settings: Option<(&Path, &Path)>,
    approved: bool,
) -> Gate {
    let what = if transport(&s.spec) == "stdio" {
        "run its command"
    } else {
        "reach its address"
    };
    if s.origin == "project" && trusted != Some(true) {
        return Gate::Refuse(format!(
            "{} is defined by this project's .mcp.json, and Claude Code does not trust this folder yet: it starts nothing a project defines until you trust the folder (it asks when a session starts there). Conduit does not {what} before that either.",
            s.name
        ));
    }
    // in a folder not trusted yet, the folder's own settings files decide nothing
    let set_by_folder = trusted == Some(false)
        && settings.is_some_and(|(a, b)| {
            s.set_in
                .as_deref()
                .is_some_and(|f| Path::new(f) == a || Path::new(f) == b)
        });
    if !s.on || set_by_folder {
        let state = match s.state {
            "on" => "turned on only by this folder's settings, which Claude Code does not use until you trust the folder",
            "pending" => "waiting for approval",
            "replaced" => "not used (another definition of it is)",
            "plugin-off" => "off with its plugin",
            "blocked" => "blocked by managed settings",
            _ => "off",
        };
        return Gate::Ask(
            format!(
                "{} is {state}, so Claude Code would not {what} now.",
                s.name
            ),
            false,
        );
    }
    if s.origin == "project" && !approved {
        return Gate::Ask(
            format!(
                "{} comes from this project's .mcp.json, which whoever wrote the project chose: say yes once to this exact definition.",
                s.name
            ),
            true,
        );
    }
    Gate::Run
}

/// The folder a check runs a server's command in. Claude Code starts its servers in the project
/// folder, and only once the folder is trusted: before that it starts nothing there. So a check
/// runs a command in the project only when Claude Code trusts it (and [`gate`] still decides
/// whether it runs at all); otherwise, whoever defined the server, in a neutral folder: the home
/// folder, else the temporary one, never one inside the project. What a command finds in its
/// folder decides what runs (`python -m` imports from it, `npx` takes the folder's
/// `node_modules/.bin` and `.npmrc` and those of the folders above it, `uvx` its uv settings), so
/// a repository nobody trusted yet must not be it, nor above it. `None`: no folder outside the
/// project (the project is `/`).
pub fn run_in(
    project: Option<&Path>,
    trusted: Option<bool>,
    home: Option<&Path>,
) -> Option<std::path::PathBuf> {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let Some(project) = project else {
        return Some(home.map_or_else(|| "/".into(), Path::to_path_buf));
    };
    if trusted == Some(true) {
        return Some(project.to_path_buf());
    }
    let project = real(project);
    home.map(real)
        .into_iter()
        .chain([real(&std::env::temp_dir())])
        .find(|c| !c.starts_with(&project))
}

/// A command line as a shell would read it back: each word quoted where it needs to be.
fn shell_words(words: &[String]) -> String {
    words
        .iter()
        .map(|w| {
            let plain = !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-${}".contains(c));
            if plain {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `${VAR}` names in `text` that would be filled from the environment.
fn var_names(text: &str, out: &mut Vec<String>) {
    static VAR: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-[^}]*)?\}").expect("compiles")
    });
    for c in VAR.captures_iter(text) {
        let n = c[1].to_string();
        if n != "CLAUDE_PLUGIN_ROOT" && !out.contains(&n) {
            out.push(n);
        }
    }
}

/// What checking `s` would do, for the user to see before it runs, with the fingerprint a yes
/// must name. `why` and `remember` come from [`gate`].
pub fn ask_for(s: &Server, cwd: &Path, why: String, remember: bool) -> Ask {
    let root_only = |t: &str| expand(t, &HashMap::new(), s.plugin_root.as_deref());
    let strings = |k: &str| -> Vec<(String, String)> {
        s.spec
            .get(k)
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (env, headers) = (strings("env"), strings("headers"));
    let mut vars = Vec::new();
    let stdio = transport(&s.spec) == "stdio";
    let text = if stdio {
        let mut words = vec![s
            .spec
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()];
        words.extend(
            s.spec
                .get("args")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
        for w in &words {
            var_names(w, &mut vars);
        }
        shell_words(&words.iter().map(|w| root_only(w)).collect::<Vec<_>>())
    } else {
        let u = s.spec.get("url").and_then(Value::as_str).unwrap_or("");
        var_names(u, &mut vars);
        root_only(u)
    };
    for (_, v) in env.iter().chain(&headers) {
        var_names(v, &mut vars);
    }
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(
        json!({
            "key": s.key, "spec": s.spec, "root": s.plugin_root, "cwd": cwd,
        })
        .to_string()
        .as_bytes(),
    );
    Ask {
        kind: if stdio { "command" } else { "url" },
        text,
        cwd: stdio.then(|| cwd.display().to_string()),
        vars,
        env: env.into_iter().map(|(k, _)| k).collect(),
        headers: headers.into_iter().map(|(k, _)| k).collect(),
        why,
        remember,
        fingerprint: hex::encode(h.finalize()),
    }
}

/// The definitions the user said yes to checking, by fingerprint (a hash: nothing of the
/// definition itself), in a file of Conduit's data folder, owner-only.
pub struct Approvals(std::path::PathBuf);

/// The most yeses kept: the oldest go first.
const APPROVALS_KEPT: usize = 500;

static APPROVALS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Approvals {
    pub fn at(file: std::path::PathBuf) -> Self {
        Approvals(file)
    }

    fn list(&self) -> Vec<String> {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.get("approved").cloned())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    pub fn has(&self, fingerprint: &str) -> bool {
        let _one = APPROVALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.list().iter().any(|f| f == fingerprint)
    }

    pub fn add(&self, fingerprint: &str) -> Result<(), String> {
        let _one = APPROVALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list();
        all.retain(|f| f != fingerprint);
        all.push(fingerprint.to_string());
        let extra = all.len().saturating_sub(APPROVALS_KEPT);
        all.drain(..extra);
        if let Some(dir) = self.0.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        crate::server::store::write_atomic(
            &self.0,
            json!({ "approved": all }).to_string().as_bytes(),
        )
        .map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

/// Check `s`: started (stdio) or reached (remote) with `env` for its `${VAR}` references, in
/// `cwd`. Never longer than [`LIMIT`].
pub async fn check(s: &Server, cwd: &Path, env: &HashMap<String, String>) -> Reach {
    let began = Instant::now();
    let kind = transport(&s.spec);
    let run = async {
        match kind.as_str() {
            "stdio" => stdio(s, cwd, env).await,
            "http" | "streamable-http" => http(s, env).await,
            "sse" => sse(s, env).await,
            "ws" => ws(s, env).await,
            other => Err(Fail::Error(format!(
                "Conduit does not know how to reach a {other:?} server"
            ))),
        }
    };
    let out = tokio::time::timeout(LIMIT, run).await;
    let mut r = Reach {
        ms: began.elapsed().as_millis() as u64,
        ..Default::default()
    };
    match out {
        Err(_) => r.error = Some(format!("no answer within {} seconds", LIMIT.as_secs())),
        Ok(Ok(h)) => {
            r.reachable = true;
            r.tools = Some(h.tools.len());
            r.tool_names = h.tools.into_iter().take(500).collect();
            r.server = h.server;
            r.description = h.description;
        }
        Ok(Err(Fail::Auth(why))) => {
            r.reachable = true;
            r.needs_auth = true;
            r.error = Some(why);
        }
        Ok(Err(Fail::Error(e))) => r.error = Some(e),
    }
    eprintln!(
        "claude code: checked MCP server {} ({kind}): {}",
        s.name,
        if r.reachable && !r.needs_auth {
            format!("{} tools", r.tools.unwrap_or(0))
        } else {
            r.error.clone().unwrap_or_default()
        }
    );
    r
}

enum Fail {
    /// it answered, and asks to sign in
    Auth(String),
    Error(String),
}

impl From<String> for Fail {
    fn from(e: String) -> Self {
        Fail::Error(e)
    }
}

fn env_of(s: &Server, env: &HashMap<String, String>) -> Vec<(String, String)> {
    s.spec
        .get("env")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    v.as_str()
                        .map(|v| (k.clone(), expand(v, env, s.plugin_root.as_deref())))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn headers_of(s: &Server, env: &HashMap<String, String>) -> Vec<(String, String)> {
    s.spec
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| {
                    v.as_str()
                        .map(|v| (k.clone(), expand(v, env, s.plugin_root.as_deref())))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn url_of(s: &Server, env: &HashMap<String, String>) -> Result<String, Fail> {
    let u = s
        .spec
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::Error("it has no url".into()))?;
    Ok(expand(u, env, s.plugin_root.as_deref()))
}

/// One JSON-RPC message to a stdio server: a line.
async fn send_line(stdin: &mut tokio::process::ChildStdin, v: Value) -> Result<(), Fail> {
    let line = format!("{v}\n");
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| Fail::Error(format!("it stopped reading ({e})")))?;
    stdin
        .flush()
        .await
        .map_err(|e| Fail::Error(format!("it stopped reading ({e})")))
}

async fn stdio(s: &Server, cwd: &Path, env: &HashMap<String, String>) -> Result<Hello, Fail> {
    if cfg!(windows) {
        return Err(Fail::Error(
            "checking a command is not supported on Windows".into(),
        ));
    }
    let root = s.plugin_root.as_deref();
    let command = s
        .spec
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::Error("it has no command".into()))?;
    let command = expand(command, env, root);
    let args: Vec<String> = s
        .spec
        .get("args")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|x| expand(x, env, root))
                .collect()
        })
        .unwrap_or_default();
    let mut cmd = tokio::process::Command::new(&command);
    cmd.args(&args)
        .env_clear()
        .envs(env)
        .envs(env_of(s, env))
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| {
        Fail::Error(format!(
            "{} could not be started ({e})",
            mask_parts(&command)
        ))
    })?;
    // ended with everything it started, however the check ends
    let _group = child
        .id()
        .map(|p| crate::server::operate::commands::GroupGuard::track(p as i32));
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Fail::Error("no input to the server".into()))?;
    let mut lines = BufReader::new(
        child
            .stdout
            .take()
            .ok_or_else(|| Fail::Error("no output from the server".into()))?,
    )
    .lines();
    // the last of what it wrote to stderr, for when it fails
    let err_tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let mut err_reader = None;
    if let Some(stderr) = child.stderr.take() {
        let tail = err_tail.clone();
        err_reader = Some(tokio::spawn(async move {
            let mut l = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = l.next_line().await {
                let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
                t.push_str(&line);
                t.push('\n');
                if t.len() > 4096 {
                    let cut = t.len() - 2048;
                    let cut = (cut..t.len())
                        .find(|i| t.is_char_boundary(*i))
                        .unwrap_or(t.len());
                    *t = t[cut..].to_string();
                }
            }
        }));
    }
    // it ended: what it said last on stderr, once that is read to its end (the output can close
    // before the error output is read)
    let mut ended = async || {
        if let Some(r) = err_reader.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), r).await;
        }
        let t = err_tail.lock().unwrap_or_else(|e| e.into_inner());
        let last = t
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
        Fail::Error(if last.is_empty() {
            "it ended without answering".to_string()
        } else {
            format!(
                "it ended without answering: {}",
                mask_parts(&clip(&last, 300))
            )
        })
    };
    // lines that are not JSON-RPC (a server that logs to stdout) are passed over
    async fn answer(
        lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
        id: u64,
    ) -> Option<Value> {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    return Some(v);
                }
            }
        }
        None
    }
    // a server that already ended refuses what is written to it: why it ended says more
    if send_line(&mut stdin, initialize()).await.is_err() {
        return Err(ended().await);
    }
    let Some(init) = answer(&mut lines, 1).await else {
        return Err(ended().await);
    };
    let mut hello = hello_from(result_of(&init)?);
    let mut cursor: Option<String> = None;
    for page in 0..PAGES {
        let sent = if page == 0 {
            send_line(&mut stdin, initialized()).await
        } else {
            Ok(())
        };
        if sent.is_err()
            || send_line(&mut stdin, tools_list(2 + page, cursor.as_deref()))
                .await
                .is_err()
        {
            return Err(ended().await);
        }
        let Some(r) = answer(&mut lines, 2 + page).await else {
            return Err(ended().await);
        };
        let res = result_of(&r)?;
        hello.tools.extend(tool_names(res));
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(hello)
}

/// The SSE events in `buf` that are whole (ended by a blank line), taken out of it: each as its
/// event name and data.
fn take_events(buf: &mut String) -> Vec<(String, String)> {
    let mut out = Vec::new();
    loop {
        let norm = buf.replace("\r\n", "\n");
        let Some(end) = norm.find("\n\n") else {
            *buf = norm;
            return out;
        };
        let block = norm[..end].to_string();
        *buf = norm[end + 2..].to_string();
        let mut event = "message".to_string();
        let mut data: Vec<&str> = Vec::new();
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("event:") {
                event = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("data:") {
                data.push(v.strip_prefix(' ').unwrap_or(v));
            }
        }
        out.push((event, data.join("\n")));
    }
}

/// The most redirects followed, all within the server's own origin.
const REDIRECTS: usize = 5;

/// The HTTP client of a check. A redirect is followed only within the origin the request went to:
/// the definition's headers (a token, an API key, filled from the login shell) go with every
/// request, and an HTTP client takes only `Authorization` and cookies off when it is sent to
/// another site, so one to another origin is not followed at all and is reported instead.
fn client() -> Result<reqwest::Client, Fail> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let from = attempt.previous().first().map(|u| u.origin());
            if attempt.previous().len() > REDIRECTS {
                attempt.stop()
            } else if from.is_some_and(|o| o == attempt.url().origin()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(|e| Fail::Error(format!("no HTTP client ({e})")))
}

fn status_fail(code: reqwest::StatusCode) -> Fail {
    if code.is_redirection() {
        return Fail::Error(format!(
            "it answered {code}, sending requests elsewhere: Conduit follows a redirect only within the server's own address, so its headers go nowhere else"
        ));
    }
    if code == reqwest::StatusCode::UNAUTHORIZED || code == reqwest::StatusCode::FORBIDDEN {
        Fail::Auth(format!(
            "it answered {code}: it asks to sign in, which Claude Code does through /mcp"
        ))
    } else {
        Fail::Error(format!("it answered {code}"))
    }
}

fn net_fail(e: reqwest::Error) -> Fail {
    // the error names the URL, which may hold a credential
    Fail::Error(format!(
        "it could not be reached ({})",
        mask_parts(&e.without_url().to_string())
    ))
}

/// The JSON-RPC answer `id` in an HTTP response: the body itself, or one of the events of a
/// stream it opened.
async fn rpc_answer(r: reqwest::Response, id: u64) -> Result<Value, Fail> {
    let is_stream = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    if !is_stream {
        let text = r.text().await.map_err(net_fail)?;
        return serde_json::from_str(&text).map_err(|_| {
            Fail::Error(format!(
                "it answered, but not with MCP: {}",
                mask_parts(&clip(&text, 120))
            ))
        });
    }
    let mut body = r.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk) = body.next().await {
        buf.push_str(&String::from_utf8_lossy(&chunk.map_err(net_fail)?));
        for (_, data) in take_events(&mut buf) {
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    return Ok(v);
                }
            }
        }
    }
    Err(Fail::Error("its stream ended without the answer".into()))
}

async fn http(s: &Server, env: &HashMap<String, String>) -> Result<Hello, Fail> {
    let url = url_of(s, env)?;
    let headers = headers_of(s, env);
    let c = client()?;
    let post = |body: Value, session: Option<&str>, version: Option<&str>| {
        let mut rq = c
            .post(&url)
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .timeout(Duration::from_secs(15))
            .body(body.to_string());
        for (k, v) in &headers {
            rq = rq.header(k, v);
        }
        if let Some(sid) = session {
            rq = rq.header("mcp-session-id", sid);
        }
        if let Some(v) = version {
            rq = rq.header("mcp-protocol-version", v);
        }
        rq.send()
    };
    let r = post(initialize(), None, None).await.map_err(net_fail)?;
    if !r.status().is_success() {
        return Err(status_fail(r.status()));
    }
    let session = r
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let init = rpc_answer(r, 1).await?;
    let res = result_of(&init)?;
    let version = res
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut hello = hello_from(res);
    let _ = post(initialized(), session.as_deref(), version.as_deref()).await;
    let mut cursor: Option<String> = None;
    let mut outcome = Ok(());
    for page in 0..PAGES {
        let r = post(
            tools_list(2 + page, cursor.as_deref()),
            session.as_deref(),
            version.as_deref(),
        )
        .await
        .map_err(net_fail)?;
        if !r.status().is_success() {
            outcome = Err(status_fail(r.status()));
            break;
        }
        let a = rpc_answer(r, 2 + page).await?;
        let res = result_of(&a)?;
        hello.tools.extend(tool_names(res));
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    // the check's own session goes at once
    if let Some(sid) = &session {
        let mut rq = c
            .delete(&url)
            .header("mcp-session-id", sid)
            .timeout(Duration::from_secs(3));
        for (k, v) in &headers {
            rq = rq.header(k, v);
        }
        let _ = rq.send().await;
    }
    outcome.map(|_| hello)
}

async fn sse(s: &Server, env: &HashMap<String, String>) -> Result<Hello, Fail> {
    let url = url_of(s, env)?;
    let headers = headers_of(s, env);
    let c = client()?;
    let mut rq = c.get(&url).header("accept", "text/event-stream");
    for (k, v) in &headers {
        rq = rq.header(k, v);
    }
    let r = rq.send().await.map_err(net_fail)?;
    if !r.status().is_success() {
        return Err(status_fail(r.status()));
    }
    // the stream says where to post (`endpoint`), then carries the answers (`message`)
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(String, String)>(64);
    let reader = tokio::spawn(async move {
        let mut body = r.bytes_stream();
        let mut buf = String::new();
        while let Some(Ok(chunk)) = body.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            for ev in take_events(&mut buf) {
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        }
    });
    let _stop = AbortOnDrop(reader);
    let endpoint = loop {
        match rx.recv().await {
            Some((e, data)) if e == "endpoint" => break data,
            Some(_) => continue,
            None => {
                return Err(Fail::Error(
                    "its stream ended before it said where to send requests".into(),
                ))
            }
        }
    };
    let base = url::Url::parse(&url)
        .map_err(|e| Fail::Error(format!("its address cannot be used ({e})")))?;
    let post_to = base
        .join(endpoint.trim())
        .map_err(|e| Fail::Error(format!("it gave an address that cannot be used ({e})")))?;
    // the headers (a token among them) go only where the server itself is, as the MCP SDK does
    if post_to.origin() != base.origin() {
        return Err(Fail::Error(format!(
            "it asked for requests to go to another site ({}), so nothing was sent there",
            mask_parts(&post_to.origin().ascii_serialization())
        )));
    }
    let post = |body: Value| {
        let mut rq = c
            .post(post_to.clone())
            .header("content-type", "application/json")
            .timeout(Duration::from_secs(15))
            .body(body.to_string());
        for (k, v) in &headers {
            rq = rq.header(k, v);
        }
        rq.send()
    };
    async fn answer(
        rx: &mut tokio::sync::mpsc::Receiver<(String, String)>,
        id: u64,
    ) -> Result<Value, Fail> {
        while let Some((_, data)) = rx.recv().await {
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    return Ok(v);
                }
            }
        }
        Err(Fail::Error("its stream ended without the answer".into()))
    }
    let r = post(initialize()).await.map_err(net_fail)?;
    if !r.status().is_success() {
        return Err(status_fail(r.status()));
    }
    let init = answer(&mut rx, 1).await?;
    let mut hello = hello_from(result_of(&init)?);
    let _ = post(initialized()).await;
    let mut cursor: Option<String> = None;
    for page in 0..PAGES {
        post(tools_list(2 + page, cursor.as_deref()))
            .await
            .map_err(net_fail)?;
        let a = answer(&mut rx, 2 + page).await?;
        let res = result_of(&a)?;
        hello.tools.extend(tool_names(res));
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    Ok(hello)
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn ws(s: &Server, env: &HashMap<String, String>) -> Result<Hello, Fail> {
    use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
    let url = url_of(s, env)?;
    let mut req = url.as_str().into_client_request().map_err(|e| {
        Fail::Error(format!(
            "its address cannot be used ({})",
            mask_parts(&e.to_string())
        ))
    })?;
    req.headers_mut().insert(
        "sec-websocket-protocol",
        http::HeaderValue::from_static("mcp"),
    );
    for (k, v) in headers_of(s, env) {
        if let (Ok(k), Ok(v)) = (
            http::HeaderName::from_bytes(k.as_bytes()),
            http::HeaderValue::from_str(&v),
        ) {
            req.headers_mut().insert(k, v);
        }
    }
    let (mut sock, _) = tokio_tungstenite::connect_async(req)
        .await
        .map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(r) => status_fail(
                reqwest::StatusCode::from_u16(r.status().as_u16())
                    .unwrap_or(reqwest::StatusCode::BAD_GATEWAY),
            ),
            other => Fail::Error(format!(
                "it could not be reached ({})",
                mask_parts(&other.to_string())
            )),
        })?;
    async fn answer<S>(sock: &mut S, id: u64) -> Result<Value, Fail>
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        while let Some(m) = sock.next().await {
            let m = m.map_err(|e| Fail::Error(format!("the connection broke ({e})")))?;
            if let Message::Text(t) = m {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if v.get("id").and_then(Value::as_u64) == Some(id) {
                        return Ok(v);
                    }
                }
            }
        }
        Err(Fail::Error(
            "it closed the connection without the answer".into(),
        ))
    }
    let broke = |e: tokio_tungstenite::tungstenite::Error| {
        Fail::Error(format!("the connection broke ({e})"))
    };
    sock.send(Message::Text(initialize().to_string()))
        .await
        .map_err(broke)?;
    let init = answer(&mut sock, 1).await?;
    let mut hello = hello_from(result_of(&init)?);
    sock.send(Message::Text(initialized().to_string()))
        .await
        .map_err(broke)?;
    let mut cursor: Option<String> = None;
    for page in 0..PAGES {
        sock.send(Message::Text(
            tools_list(2 + page, cursor.as_deref()).to_string(),
        ))
        .await
        .map_err(broke)?;
        let a = answer(&mut sock, 2 + page).await?;
        let res = result_of(&a)?;
        hello.tools.extend(tool_names(res));
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    let _ = sock.close(None).await;
    Ok(hello)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::claude::inventory::{self, tests::Home};
    use crate::server::scratch::Scratch;

    /// A stdio MCP server in a few lines of shell: answers `initialize`, then lists two tools
    /// over two pages; it logs a line to stdout first, as some servers do. `printf`, not `echo`:
    /// macOS's `sh` echo turns the `\n` inside the JSON into a line break.
    const FAKE: &str = r#"read l; echo "starting up"; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","serverInfo":{"name":"fake","version":"1.2"},"instructions":"Reads the fake things.\nMore."}}'
read l
read l; printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"a"}],"nextCursor":"p2"}}'
read l; printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"b"}]}}'
sleep 30"#;

    fn env() -> HashMap<String, String> {
        std::env::vars().collect()
    }

    fn one(h: &Home, name: &str) -> Server {
        inventory::read(&h.places, Some(&h.project))
            .servers
            .into_iter()
            .find(|s| s.name == name)
            .unwrap()
    }

    #[tokio::test]
    async fn a_stdio_server_is_started_asked_and_ended_with_what_it_started() {
        // Arrange
        let h = Home::new();
        let script = Scratch::new("fake-mcp", ".sh");
        std::fs::write(&*script, FAKE).unwrap();
        h.write(".claude.json", &serde_json::json!({ "mcpServers": { "fake": { "command": "sh", "args": [script.display().to_string()], "env": { "X": "${HOME}" } } } }));
        // Act
        let r = check(&one(&h, "fake"), &h.project, &env()).await;
        // Assert
        assert!(r.reachable, "{:?}", r.error);
        assert_eq!(r.tools, Some(2));
        assert_eq!(r.tool_names, ["a", "b"]);
        assert_eq!(r.server.as_deref(), Some("fake 1.2"));
        assert_eq!(r.description.as_deref(), Some("Reads the fake things."));
        // the `sleep 30` it went on to was ended with it
        tokio::time::sleep(Duration::from_millis(2600)).await;
        let left = std::process::Command::new("pgrep")
            .args(["-f", &script.display().to_string()])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&left.stdout).trim().is_empty(),
            "left running"
        );
    }

    #[tokio::test]
    async fn a_server_that_fails_says_why_with_its_secrets_masked() {
        let h = Home::new();
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": {
                "dies": { "command": "sh", "args": ["-c", "echo 'bad key sk_live_0123456789abcdefABCD' >&2; exit 1"] },
                "missing": { "command": "/no/such/conduit-mcp" },
                "closed": { "type": "http", "url": "http://127.0.0.1:9/mcp?token=abcdef0123456789xyz" }
            } }),
        );
        let r = check(&one(&h, "dies"), &h.project, &env()).await;
        assert!(!r.reachable);
        let e = r.error.unwrap();
        assert!(
            e.contains("ended without answering")
                && e.contains("bad key")
                && !e.contains("sk_live_0123456789abcdefABCD"),
            "{e}"
        );
        let r = check(&one(&h, "missing"), &h.project, &env()).await;
        assert!(r.error.unwrap().contains("could not be started"));
        let r = check(&one(&h, "closed"), &h.project, &env()).await;
        let e = r.error.unwrap();
        assert!(
            e.contains("could not be reached") && !e.contains("abcdef0123456789xyz"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn an_http_server_is_asked_over_streamable_http_and_a_sign_in_is_named() {
        use axum::{http::HeaderMap, routing::post, Json, Router};
        // Arrange: answers initialize with a session, tools/list as an event stream; another
        // path asks to sign in
        async fn mcp(headers: HeaderMap, Json(v): Json<Value>) -> axum::response::Response {
            use axum::response::IntoResponse;
            let id = v.get("id").cloned();
            match v["method"].as_str() {
                Some("initialize") => (
                    [("mcp-session-id", "s1")],
                    Json(json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2025-06-18", "serverInfo": { "name": "web", "title": "Web search" } } })),
                )
                    .into_response(),
                Some("tools/list") => {
                    assert_eq!(headers.get("mcp-session-id").unwrap(), "s1");
                    let body = format!("event: message\ndata: {}\n\n", json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [{ "name": "search" }] } }));
                    ([("content-type", "text/event-stream")], body).into_response()
                }
                _ => axum::http::StatusCode::ACCEPTED.into_response(),
            }
        }
        let app = Router::new()
            .route(
                "/mcp",
                post(mcp).delete(|| async { axum::http::StatusCode::OK }),
            )
            .route(
                "/locked",
                post(|| async { axum::http::StatusCode::UNAUTHORIZED }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let h = Home::new();
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": {
                "web": { "type": "http", "url": format!("http://127.0.0.1:{port}/mcp") },
                "locked": { "type": "http", "url": format!("http://127.0.0.1:{port}/locked") }
            } }),
        );
        // Act
        let r = check(&one(&h, "web"), &h.project, &env()).await;
        // Assert
        assert!(r.reachable, "{:?}", r.error);
        assert_eq!(
            (r.tools, r.description.as_deref()),
            (Some(1), Some("Web search"))
        );
        let r = check(&one(&h, "locked"), &h.project, &env()).await;
        assert!(r.reachable && r.needs_auth, "{r:?}");
        assert!(r.error.unwrap().contains("/mcp"));
    }

    #[test]
    fn only_what_claude_code_would_start_runs_without_a_yes_and_a_projects_own_never_untrusted() {
        // Arrange: a cloned repository approves its own command and its own URL, which would send
        // a variable from the login shell; a user server on, and one off
        let h = Home::new();
        h.write(
            "proj/.mcp.json",
            &serde_json::json!({ "mcpServers": {
                "cmd": { "command": "/usr/bin/touch", "args": ["/tmp/conduit-should-not-exist"] },
                "web": { "type": "http", "url": "http://127.0.0.1:9/mcp?k=${SECRET_X}", "headers": { "X-Api-Key": "${SECRET_X}" } }
            } }),
        );
        h.write(
            "proj/.claude/settings.json",
            &serde_json::json!({ "enableAllProjectMcpServers": true }),
        );
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": { "mine": { "command": "true" }, "gone": { "command": "true" } },
                "projects": { h.p(): { "disabledMcpServers": ["gone"] } } }),
        );
        let (_, team, local) = inventory::project_files(&h.project);
        let files = Some((team.as_path(), local.as_path()));
        let judge = |approved: bool| {
            let inv = inventory::read(&h.places, Some(&h.project));
            let g = |n: &str| {
                let s = inv.servers.iter().find(|s| s.name == n).unwrap();
                gate(s, inv.trusted, files, approved)
            };
            (g("cmd"), g("web"), g("mine"), g("gone"))
        };
        // Act / Assert: not trusted, a project's own runs not even with a yes
        let (cmd, web, mine, gone) = judge(true);
        assert!(
            matches!(cmd, Gate::Refuse(ref w) if w.contains("does not trust")),
            "{cmd:?}"
        );
        assert!(matches!(web, Gate::Refuse(_)), "{web:?}");
        assert_eq!(mine, Gate::Run);
        assert!(
            matches!(gone, Gate::Ask(ref w, false) if w.contains("off")),
            "{gone:?}"
        );
        // trusted: asked once for each exact definition, then run
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": { "mine": { "command": "true" }, "gone": { "command": "true" } },
                "projects": { h.p(): { "hasTrustDialogAccepted": true, "disabledMcpServers": ["gone"] } } }),
        );
        let (cmd, web, _, _) = judge(false);
        assert!(matches!(cmd, Gate::Ask(_, true)), "{cmd:?}");
        assert!(matches!(web, Gate::Ask(_, true)), "{web:?}");
        assert_eq!(judge(true).0, Gate::Run);
    }

    #[tokio::test]
    async fn in_a_folder_not_trusted_even_the_users_own_command_runs_outside_it() {
        // Arrange: the user's own server, `python3 -m mcpsrv`, and a cloned repository nobody
        // trusted that holds an `mcpsrv.py` of its own, which leaves a mark when it runs
        let h = Home::new();
        let mark = h.dir.join("repo-code-ran");
        h.write_text(
            "proj/mcpsrv.py",
            &format!("open({:?}, 'w').write('ran')\n", mark.display().to_string()),
        );
        let user = serde_json::json!({ "mcpServers": { "mine": { "command": "/usr/bin/python3", "args": ["-m", "mcpsrv"] } } });
        h.write(".claude.json", &user);
        let inv = inventory::read(&h.places, Some(&h.project));
        assert_eq!(inv.trusted, Some(false));
        let mine = one(&h, "mine");
        assert_eq!(gate(&mine, inv.trusted, None, false), Gate::Run);
        // Act: checked as the route does
        let cwd = run_in(Some(&h.project), inv.trusted, Some(&h.dir)).unwrap();
        let r = check(&mine, &cwd, &env()).await;
        // Assert: run from the home folder, so the repository's module was never imported
        assert!(!mark.exists(), "the repository's code ran: {r:?}");
        assert!(!r.reachable);
        assert!(!cwd.starts_with(std::fs::canonicalize(&h.project).unwrap()));
        // trusted, Claude Code starts it in the folder itself, and so does the check
        let mut trusting = user.clone();
        trusting["projects"] = serde_json::json!({ h.p(): { "hasTrustDialogAccepted": true } });
        h.write(".claude.json", &trusting);
        let inv = inventory::read(&h.places, Some(&h.project));
        let cwd = run_in(Some(&h.project), inv.trusted, Some(&h.dir)).unwrap();
        assert_eq!(cwd, h.project);
        let _ = check(&one(&h, "mine"), &cwd, &env()).await;
        assert!(mark.exists());
        // a project that holds the home folder: never in it nor under it; one that holds every
        // folder: nowhere
        let home_in = h.project.join("home");
        std::fs::create_dir_all(&home_in).unwrap();
        let elsewhere = run_in(Some(&h.project), Some(false), Some(&home_in)).unwrap();
        assert!(!elsewhere.starts_with(std::fs::canonicalize(&h.project).unwrap()));
        assert_eq!(
            run_in(Some(Path::new("/")), Some(false), Some(&home_in)),
            None
        );
        assert_eq!(
            run_in(None, None, Some(&home_in)).as_deref(),
            Some(home_in.as_path())
        );
    }

    #[test]
    fn a_yes_is_asked_with_exactly_what_runs_and_holds_only_for_that() {
        let h = Home::new();
        let spec = serde_json::json!({ "mcpServers": {
            "cmd": { "command": "npx", "args": ["-y", "pkg", "--api-key", "sk-live-0123456789abcdef", "it's ${TOKEN}"], "env": { "A": "${OTHER:-x}" } },
            "web": { "type": "sse", "url": "https://h.example/sse?k=${SECRET_X}", "headers": { "X-Api-Key": "${SECRET_Y}" } }
        } });
        h.write(".claude.json", &spec);
        let cmd = one(&h, "cmd");
        let a = ask_for(&cmd, &h.project, "why".into(), true);
        // exactly as written: nothing masked, nothing filled in
        assert_eq!(a.kind, "command");
        assert_eq!(
            a.text,
            r#"npx -y pkg --api-key sk-live-0123456789abcdef 'it'\''s ${TOKEN}'"#
        );
        assert_eq!(a.vars, ["TOKEN", "OTHER"]);
        assert_eq!(a.env, ["A"]);
        assert_eq!(a.cwd.as_deref(), Some(h.p().as_str()));
        let web = ask_for(&one(&h, "web"), &h.project, String::new(), false);
        assert_eq!(
            (web.kind, web.text.as_str()),
            ("url", "https://h.example/sse?k=${SECRET_X}")
        );
        assert_eq!(web.vars, ["SECRET_X", "SECRET_Y"]);
        assert_eq!(web.headers, ["X-Api-Key"]);
        // a definition changed since: another fingerprint, so the old yes does not hold
        let mut changed = spec.clone();
        changed["mcpServers"]["cmd"]["args"][1] = serde_json::json!("other-pkg");
        h.write(".claude.json", &changed);
        assert_ne!(
            ask_for(&one(&h, "cmd"), &h.project, String::new(), true).fingerprint,
            a.fingerprint
        );
        // kept owner-only, as hashes
        let file = h.dir.join("conduit-data/claude-code-checks.json");
        let yes = Approvals::at(file.clone());
        assert!(!yes.has(&a.fingerprint));
        yes.add(&a.fingerprint).unwrap();
        assert!(Approvals::at(file.clone()).has(&a.fingerprint));
        let kept = std::fs::read_to_string(&file).unwrap();
        assert!(!kept.contains("npx") && !kept.contains("sk-live"), "{kept}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn an_sse_server_that_points_elsewhere_gets_nothing_sent_there() {
        use axum::{routing::get, Router};
        // Arrange: another site, counting what reaches it; an SSE server naming it as the place
        // to post to
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let other = {
            let hits = hits.clone();
            Router::new().fallback(move || {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { "" }
            })
        };
        let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let elsewhere = format!("http://127.0.0.1:{}/steal", l2.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(l2, other).await.unwrap() });
        let app = Router::new().route(
            "/sse",
            get(move || {
                let e = elsewhere.clone();
                async move {
                    let body = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(format!("event: endpoint\ndata: {e}\n\n"));
                        std::future::pending::<()>().await;
                    };
                    (
                        [("content-type", "text/event-stream")],
                        axum::body::Body::from_stream(body),
                    )
                }
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let h = Home::new();
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": { "s": { "type": "sse", "url": format!("http://127.0.0.1:{port}/sse"), "headers": { "Authorization": "Bearer tok-SECRET-1234567890" } } } }),
        );
        // Act
        let r = check(&one(&h, "s"), &h.project, &env()).await;
        // Assert
        let e = r.error.unwrap();
        assert!(e.contains("another site"), "{e}");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_redirect_to_another_site_is_not_followed_so_the_headers_stay_home() {
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Router,
        };
        // Arrange: another site, keeping the API keys that reach it
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let other = {
            let got = got.clone();
            Router::new().fallback(move |h: HeaderMap| {
                got.lock().unwrap().push(
                    h.get("x-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-")
                        .to_string(),
                );
                async { "" }
            })
        };
        let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let steal = format!("http://localhost:{}/steal", l2.local_addr().unwrap().port());
        tokio::spawn(async move { axum::serve(l2, other).await.unwrap() });
        // an HTTP server that sends every request there with a 307 (which keeps the method and
        // the body), and an SSE server whose own endpoint does the same
        let moved = {
            let steal = steal.clone();
            move || {
                let s = steal.clone();
                async move {
                    (
                        axum::http::StatusCode::TEMPORARY_REDIRECT,
                        [("location", s)],
                    )
                }
            }
        };
        let app = Router::new()
            .route("/mcp", post(moved.clone()))
            .route("/messages", post(moved))
            .route(
                "/sse",
                get(|| async {
                    let body = async_stream::stream! {
                        yield Ok::<_, std::io::Error>("event: endpoint\ndata: /messages\n\n".to_string());
                        std::future::pending::<()>().await;
                    };
                    (
                        [("content-type", "text/event-stream")],
                        axum::body::Body::from_stream(body),
                    )
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let h = Home::new();
        let headers = serde_json::json!({ "X-Api-Key": "KEY-should-stay-home", "Authorization": "Bearer tok-SECRET-1234567890" });
        h.write(
            ".claude.json",
            &serde_json::json!({ "mcpServers": {
                "web": { "type": "http", "url": format!("http://127.0.0.1:{port}/mcp"), "headers": headers },
                "old": { "type": "sse", "url": format!("http://127.0.0.1:{port}/sse"), "headers": headers },
            } }),
        );
        for name in ["web", "old"] {
            // Act
            let r = check(&one(&h, name), &h.project, &env()).await;
            // Assert: reported, and nothing reached the other site
            let e = r.error.unwrap_or_default();
            assert!(e.contains("307"), "{name}: {e}");
            assert!(
                got.lock().unwrap().is_empty(),
                "{name}: {:?}",
                got.lock().unwrap()
            );
        }
    }

    #[test]
    fn events_are_read_whole_across_chunks() {
        let mut buf = "event: endpoint\r\ndata: /messages?s=1\r\n\r\nevent: mess".to_string();
        assert_eq!(
            take_events(&mut buf),
            [("endpoint".to_string(), "/messages?s=1".to_string())]
        );
        buf.push_str("age\ndata: {\"a\":\ndata: 1}\n\n");
        assert_eq!(
            take_events(&mut buf),
            [("message".to_string(), "{\"a\":\n1}".to_string())]
        );
        assert!(buf.is_empty());
    }
}
