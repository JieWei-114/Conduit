//! Registered commands: shell commands the user saves in the Commands panel and runs from there,
//! once (the output comes back when it ends) or streamed (each line as it is printed, until it
//! ends or is stopped).
//!
//! A parameter's value never passes through the shell's parser: `{{name}}` in the command
//! becomes a quoted reference to an environment variable (`"${CONDUIT_P_0}"`), and the value is
//! put in that variable. Whatever a value holds (quotes, `$(…)`, `;`, another `{{name}}`), the
//! shell passes it as one argument; a placeholder it cannot place that way is refused (see
//! [`lex`]). What the command itself then does with the argument is the command's: `eval`,
//! `sh -c` or arithmetic (`[[ … -eq … ]]`) would run code in it.
//!
//! Commands run with `/bin/sh` in the environment of the user's own shell, read once from a
//! login, interactive run of it, so they find what the user's terminal finds whatever that shell
//! is. Each command runs in its own process group; stopping it, a timeout, a closed stream, the
//! end of a run-once command and quitting Conduit end the whole group: TERM, then KILL two
//! seconds later.
//!
//! Known gap: a process that leaves the group (`setsid`, a daemon) is not reached. Left so
//! because the system gives no handle on it; such a command is the user's to stop.
//! Known gap: Windows is not supported (`cmd` expands `%VAR%` before it parses, so a value could
//! not be kept out of the parser). Left so because the app is built for macOS only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::Stream;
use once_cell::sync::Lazy;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

/// The most of each output (stdout, stderr) kept from a run; the rest is read and dropped.
const OUTPUT_MAX: usize = 1024 * 1024;
/// The longest line a stream sends as one; a longer one is sent in pieces.
const LINE_MAX: usize = 64 * 1024;
/// Longest a run-once command may take.
const TIMEOUT_MAX: u64 = 3600;
/// Default for a run-once command that names none.
const TIMEOUT_DEFAULT: u64 = 60;
/// How long the output of a run-once command is still read after the command itself ended: a
/// process it left in the background may hold the output open.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(1);
/// How long a started stream waits for its page to connect.
const PENDING_FOR: Duration = Duration::from_secs(30);
/// Between TERM and KILL when a command is ended.
const KILL_AFTER: Duration = Duration::from_secs(2);

/// What to run: the command as saved, where, for how long (run once only), and its values.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Spec {
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    /// A number, or the number as text (the panel's field).
    #[serde(default, deserialize_with = "secs")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// The Logs panel's source this stream is: what it prints is kept for the assistant too.
    #[serde(default)]
    pub log_source: Option<String>,
}

fn secs<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    })
}

impl Spec {
    /// The spec a saved command makes, with these values.
    pub(crate) fn from_saved(c: &Value, params: BTreeMap<String, String>) -> Self {
        let mut spec: Spec = serde_json::from_value(c.clone()).unwrap_or_default();
        spec.params = params;
        spec
    }
}

pub fn routes() -> Router {
    Router::new()
        .route("/run", post(run))
        .route("/start", post(start))
        .route("/stream", get(stream))
        .route("/folder", post(folder))
}

#[derive(Deserialize)]
struct FolderReq {
    #[serde(default)]
    cwd: Option<String>,
}

/// Where a working folder is, as a run would use it (`~` read as the home folder), or why it
/// cannot be: the panel checks the field when it is left, not only when Run is pressed.
async fn folder(Json(r): Json<FolderReq>) -> Json<Value> {
    Json(match working_dir(r.cwd.as_deref()) {
        Ok(d) => json!({ "ok": true, "path": d.display().to_string() }),
        Err(e) => json!({ "ok": false, "error": e }),
    })
}

/// A placeholder at the start of `s`: `{{name}}`, spaces or tabs allowed inside the braces, the
/// name of letters, digits, `_`, `-` and `.`. Its name and length. The panel uses the same rule.
fn placeholder_at(s: &str) -> Option<(&str, usize)> {
    let blank = |c: char| c == ' ' || c == '\t';
    let rest = s.strip_prefix("{{")?;
    let lead = rest.len() - rest.trim_start_matches(blank).len();
    let rest = rest.trim_start_matches(blank);
    let name_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
        .unwrap_or(rest.len());
    if name_len == 0 {
        return None;
    }
    let after = &rest[name_len..];
    let trail = after.len() - after.trim_start_matches(blank).len();
    after.trim_start_matches(blank).strip_prefix("}}")?;
    Some((&rest[..name_len], 2 + lead + name_len + trail + 2))
}

/// Every placeholder by the plain rule, in order, each once.
fn plain_placeholders(command: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < command.len() {
        if let Some((name, len)) = placeholder_at(&command[i..]) {
            if !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
            i += len;
        } else {
            i += command[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out
}

/// Whether `command` can run a parameter's value as code or as a command, whatever the quoting:
/// it evaluates its arguments (`eval`, `sh -c`, `ssh host …`, `[[ ]]`, `python -c`, …), hands a
/// value to an option that runs a program (`git -c`, `tar -I`, `find -exec`, …), or a placeholder
/// stands where a command's name goes. The rules are shared with the Commands panel, which warns
/// about these (`src/panels/commands/command-rules.json`); the assistant may not run such a
/// command.
pub(crate) fn evaluates(command: &str) -> bool {
    static RULES: Lazy<regex::Regex> = Lazy::new(|| rules_at("rules"));
    if placeholders(command).is_empty() {
        return false;
    }
    // quotes and backslashes change nothing about what a tool does with its arguments
    let plain: String = command
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '\\'))
        .collect();
    RULES.is_match(&plain)
}

/// The rules file the panel and the server share (`src/panels/commands/command-rules.json`).
static RULES_FILE: Lazy<Value> = Lazy::new(|| {
    serde_json::from_str(include_str!(
        "../../../../src/panels/commands/command-rules.json"
    ))
    .expect("the rules file is JSON")
});

/// The rules under `key` as one regular expression, ignoring case.
fn rules_at(key: &str) -> regex::Regex {
    let rules: Vec<&str> = RULES_FILE[key]
        .as_array()
        .expect("a list of rules")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    regex::Regex::new(&format!("(?i){}", rules.join("|"))).expect("the rules compile")
}

/// What in `command` looks like it changes things (`kubectl delete`, `git push`, `rm`, `DROP
/// TABLE`, a redirection into a file), as written, or None. The rules are shared with the
/// Commands panel (`writes` in `src/panels/commands/command-rules.json`): the assistant may not
/// run such a command unless the user marked it as one that only reads. Best effort: a reminder
/// that a command left unmarked as "changes things" likely does, not a proof that the others do
/// not.
pub(crate) fn writes(command: &str) -> Option<String> {
    static WRITES: Lazy<regex::Regex> = Lazy::new(|| rules_at("writes"));
    static OUTSIDE: Lazy<regex::Regex> = Lazy::new(|| rules_at("writesOutsideQuotes"));
    static STRIP: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(&format!(
            "(?i){}",
            RULES_FILE["writesStrip"].as_str().expect("a rule")
        ))
        .expect("compiles")
    });
    static QUOTED: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(RULES_FILE["quoted"].as_str().expect("a rule")).expect("compiles")
    });
    let shown = |m: regex::Match| m.as_str().trim().chars().take(40).collect::<String>();
    // quotes and backslashes change nothing about what a tool is asked to do
    let plain: String = command
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '\\'))
        .collect();
    if let Some(m) = WRITES.find(&plain) {
        return Some(shown(m));
    }
    // a `>` inside quotes is text (a jq filter), not a redirection
    let bare = QUOTED.replace_all(command, " ");
    let bare = STRIP.replace_all(&bare, " ");
    OUTSIDE.find(&bare).map(shown)
}

/// Why `value`, given by the assistant for a parameter, may read a local file or folder rather
/// than name a thing (a pod, a branch, a URL), or None. Refused unless the user marked that
/// parameter as one the assistant may give a path in: an absolute or home path, `..`, a `file:`
/// URL, curl's or httpie's `@file`, or a name that is a file or folder in the command's working
/// folder (`.aws/credentials` from the home folder).
pub(crate) fn local_path_in(value: &str, cwd: Option<&str>) -> Option<&'static str> {
    let v = value.trim();
    if v.starts_with('/') || v.starts_with('~') {
        return Some("it is a path on this machine");
    }
    if v.starts_with('@') || v.contains("=@") || v.contains(":@") {
        return Some("@ makes curl and httpie read a file");
    }
    if v.to_ascii_lowercase().contains("file:") {
        return Some("a file: URL reads a local file");
    }
    if v == ".." || v.starts_with("../") || v.contains("/../") || v.ends_with("/..") {
        return Some("it climbs out of the working folder with ..");
    }
    let dir = working_dir(cwd).ok()?;
    if !v.is_empty() && dir.join(v).symlink_metadata().is_ok() {
        return Some("it names a file or folder in the command's working folder");
    }
    None
}

/// The `{{name}}` placeholders in `command`, in order, each once: as the lexer reads them, or by
/// the plain rule for a command it refuses (whose run then says why).
pub(crate) fn placeholders(command: &str) -> Vec<String> {
    match lex(command) {
        Ok((_, names)) => names,
        Err(_) => plain_placeholders(command),
    }
}

/// The variable a parameter's value is passed in.
fn var(index: usize) -> String {
    format!("CONDUIT_P_{index}")
}

/// Where the lexer is in the shell's grammar.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Ctx {
    /// unquoted at the top
    Plain,
    /// unquoted inside `$(…)`
    Subst,
    /// unquoted inside backticks
    Backtick,
    Double,
    Single,
    /// `$'…'`
    AnsiC,
    /// `$((…))` or `((…))`, with its open parentheses
    Arith(usize),
    /// `${…}`, with its open braces: a value there can be read as an array index or an offset,
    /// which the shell evaluates as arithmetic, running any `$(…)` in it
    Param(usize),
    /// `$[…]`, bash's old arithmetic, with its open brackets
    Bracket(usize),
}

/// `command` with each placeholder made a reference to its variable, and the placeholders' names
/// by index. One pass over the command as written, so a value is never scanned. The lexer follows
/// quotes, `$(…)` and backticks (nested), `$'…'`, `${…}`, arithmetic (`$((…))`, `((…))`, `$[…]`)
/// and comments. A placeholder where its value would not be one argument (single quotes) or could
/// be evaluated (arithmetic, anywhere inside `${…}`), or where the lexer does not follow the
/// grammar (a heredoc), is refused, and so is a command whose quotes or brackets do not close
/// as read: it fails closed rather than guess.
fn lex(command: &str) -> Result<(String, Vec<String>), String> {
    let mut names: Vec<String> = Vec::new();
    if plain_placeholders(command).is_empty() {
        return Ok((command.to_string(), names));
    }
    let mut out = String::with_capacity(command.len() + 32);
    let mut stack = vec![Ctx::Plain];
    let mut word_start = true;
    let mut i = 0;
    while i < command.len() {
        let rest = &command[i..];
        let ctx = *stack.last().expect("never empty");
        if let Some((name, len)) = placeholder_at(rest) {
            let index = match names.iter().position(|n| n == name) {
                Some(k) => k,
                None => {
                    names.push(name.to_string());
                    names.len() - 1
                }
            };
            if stack.contains(&Ctx::Backtick) {
                return Err(format!("{{{{{name}}}}} is inside backticks, where the shell reads backslashes and quotes again: use $(…) instead"));
            }
            if stack
                .iter()
                .any(|c| matches!(c, Ctx::Param(_) | Ctx::Bracket(_)))
            {
                return Err(format!("{{{{{name}}}}} is inside ${{…}} or $[…], where the shell can evaluate its value as code: put it in a variable first (x={{{{{name}}}}}) and use $x there"));
            }
            match ctx {
                Ctx::Param(_) | Ctx::Bracket(_) => unreachable!("refused above"),
                Ctx::Plain | Ctx::Subst | Ctx::Backtick => {
                    out.push_str(&format!("\"${{{}}}\"", var(index)))
                }
                Ctx::Double => out.push_str(&format!("${{{}}}", var(index))),
                Ctx::Single | Ctx::AnsiC => {
                    return Err(format!("{{{{{name}}}}} is inside single quotes, where its value would not be read: write it outside quotes, or inside double quotes"))
                }
                Ctx::Arith(_) => {
                    return Err(format!("{{{{{name}}}}} is inside $(( )), where the shell would run its value as code"))
                }
            }
            i += len;
            word_start = false;
            continue;
        }
        let c = rest.chars().next().expect("not at the end");
        let mut step = c.len_utf8();
        let next = rest[step..].chars().next();
        match ctx {
            Ctx::Plain | Ctx::Subst | Ctx::Backtick => {
                if c == '#' && word_start {
                    // a comment, to the end of the line, copied as it is
                    step = rest.find('\n').unwrap_or(rest.len());
                } else if rest.starts_with("<<") {
                    return Err("a command with a heredoc (<<) cannot take {{parameters}}: pass the value as an argument instead".into());
                } else if c == '\\' {
                    step += next.map_or(0, char::len_utf8);
                } else if c == '\'' {
                    stack.push(Ctx::Single);
                } else if c == '"' {
                    stack.push(Ctx::Double);
                } else if rest.starts_with("$'") {
                    stack.push(Ctx::AnsiC);
                    step = 2;
                } else if rest.starts_with("$((") {
                    stack.push(Ctx::Arith(0));
                    step = 3;
                } else if rest.starts_with("((") && word_start {
                    stack.push(Ctx::Arith(0));
                    step = 2;
                } else if rest.starts_with("$(") {
                    stack.push(Ctx::Subst);
                    step = 2;
                } else if rest.starts_with("${") {
                    stack.push(Ctx::Param(0));
                    step = 2;
                } else if rest.starts_with("$[") {
                    stack.push(Ctx::Bracket(0));
                    step = 2;
                } else if c == '`' {
                    if ctx == Ctx::Backtick {
                        stack.pop();
                    } else {
                        stack.push(Ctx::Backtick);
                    }
                } else if c == ')' && ctx == Ctx::Subst {
                    stack.pop();
                }
            }
            Ctx::Double => {
                if c == '\\' {
                    step += next.map_or(0, char::len_utf8);
                } else if c == '"' {
                    stack.pop();
                } else if rest.starts_with("$((") {
                    stack.push(Ctx::Arith(0));
                    step = 3;
                } else if rest.starts_with("$(") {
                    stack.push(Ctx::Subst);
                    step = 2;
                } else if rest.starts_with("${") {
                    stack.push(Ctx::Param(0));
                    step = 2;
                } else if rest.starts_with("$[") {
                    stack.push(Ctx::Bracket(0));
                    step = 2;
                } else if c == '`' {
                    stack.push(Ctx::Backtick);
                }
            }
            Ctx::Param(depth) => {
                if c == '\\' {
                    step += next.map_or(0, char::len_utf8);
                } else if c == '\'' {
                    stack.push(Ctx::Single);
                } else if c == '"' {
                    stack.push(Ctx::Double);
                } else if rest.starts_with("$(") {
                    stack.push(Ctx::Subst);
                    step = 2;
                } else if rest.starts_with("${") {
                    stack.push(Ctx::Param(0));
                    step = 2;
                } else if c == '`' {
                    stack.push(Ctx::Backtick);
                } else if c == '{' {
                    *stack.last_mut().expect("in param") = Ctx::Param(depth + 1);
                } else if c == '}' {
                    if depth == 0 {
                        stack.pop();
                    } else {
                        *stack.last_mut().expect("in param") = Ctx::Param(depth - 1);
                    }
                }
            }
            Ctx::Bracket(depth) => {
                if c == '[' {
                    *stack.last_mut().expect("in $[") = Ctx::Bracket(depth + 1);
                } else if c == ']' {
                    if depth == 0 {
                        stack.pop();
                    } else {
                        *stack.last_mut().expect("in $[") = Ctx::Bracket(depth - 1);
                    }
                }
            }
            Ctx::Single => {
                if c == '\'' {
                    stack.pop();
                }
            }
            Ctx::AnsiC => {
                if c == '\\' {
                    step += next.map_or(0, char::len_utf8);
                } else if c == '\'' {
                    stack.pop();
                }
            }
            Ctx::Arith(depth) => {
                if c == '(' {
                    *stack.last_mut().expect("in arith") = Ctx::Arith(depth + 1);
                } else if c == ')' {
                    if depth == 0 && next == Some(')') {
                        stack.pop();
                        step = 2;
                    } else {
                        *stack.last_mut().expect("in arith") = Ctx::Arith(depth.saturating_sub(1));
                    }
                }
            }
        }
        out.push_str(&rest[..step]);
        i += step;
        word_start = matches!(c, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(');
    }
    if stack != [Ctx::Plain] {
        return Err("the command's quotes or brackets do not close as Conduit reads them, so its {{parameters}} cannot be placed safely".into());
    }
    Ok((out, names))
}

/// `command` with each placeholder made a reference to its variable (see [`lex`]), and the
/// variables with their values. An error for a placeholder that cannot be placed safely, or one
/// with no value.
pub(crate) fn render(
    command: &str,
    params: &BTreeMap<String, String>,
) -> Result<(String, Vec<(String, String)>), String> {
    let (script, names) = lex(command)?;
    let mut vars = Vec::with_capacity(names.len());
    for (i, n) in names.iter().enumerate() {
        let value = params
            .get(n)
            .ok_or_else(|| format!("the parameter {n} has no value"))?;
        vars.push((var(i), value.clone()));
    }
    Ok((script, vars))
}

/// The working folder: `~` and `~/…` are the home folder; empty is the home folder too.
fn working_dir(cwd: Option<&str>) -> Result<PathBuf, String> {
    let home = home_dir();
    let dir = match cwd.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("~") => home,
        Some(p) if p.starts_with("~/") => home.join(&p[2..]),
        Some(p) => PathBuf::from(p),
    };
    if !dir.is_dir() {
        return Err(format!(
            "the working folder {} does not exist",
            dir.display()
        ));
    }
    Ok(dir)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// The user's shell: `$SHELL`, else the one their account names.
#[cfg_attr(test, allow(dead_code))]
fn user_shell() -> String {
    if let Ok(s) = std::env::var("SHELL") {
        if !s.is_empty() {
            return s;
        }
    }
    #[cfg(unix)]
    // SAFETY: getpwuid returns a pointer into static storage or null; it is read at once.
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_shell.is_null() {
            if let Ok(s) = std::ffi::CStr::from_ptr((*pw).pw_shell).to_str() {
                return s.to_string();
            }
        }
    }
    "/bin/sh".into()
}

/// The environment of the user's own shell after it reads their profile and rc files, read
/// once: a desktop app starts with a bare PATH, which would not find their tools. The shell
/// starts from [`base_env`], never from Conduit's own environment, so what launched Conduit (a
/// terminal, an editor, an agent, with their tokens) does not reach the commands.
#[cfg(not(test))]
async fn shell_env() -> &'static HashMap<String, String> {
    static ENV: tokio::sync::OnceCell<HashMap<String, String>> = tokio::sync::OnceCell::const_new();
    ENV.get_or_init(read_shell_env).await
}

/// What git was told in the environment Conduit was started in: `GIT_DIR` and the like, set in a
/// hook. A git asked about a folder must not have them, or it answers about that other repository.
pub fn git_vars() -> impl Iterator<Item = std::ffi::OsString> {
    std::env::vars_os().map(|(name, _)| name).filter(|name| name.as_encoded_bytes().starts_with(b"GIT_"))
}

/// The PATH of the user's own shell, for a tool Conduit starts on their behalf other than a
/// command (a kubeconfig's exec plugin: `aws`, `gke-gcloud-auth-plugin`, `kubelogin`).
pub(crate) async fn login_path() -> String {
    shell_env()
        .await
        .get("PATH")
        .cloned()
        .unwrap_or_else(|| "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into())
}

/// The whole environment of the user's own shell (see [`shell_env`]), for a tool Conduit runs on
/// their behalf with their own sign-ins (`aliyun` and its IDaaS profile for an SLS source).
pub(crate) async fn login_env() -> HashMap<String, String> {
    shell_env().await.clone()
}

/// Tests run with this process's own environment: never the developer's profile.
#[cfg(test)]
async fn shell_env() -> &'static HashMap<String, String> {
    static ENV: Lazy<HashMap<String, String>> = Lazy::new(|| std::env::vars().collect());
    &ENV
}

#[cfg(not(test))]
async fn read_shell_env() -> HashMap<String, String> {
    const MARK: &str = "\u{0}CONDUIT-ENV\u{0}";
    let shell = user_shell();
    // `command` skips an alias a profile may define for printf or env
    let script = "command printf '\\000CONDUIT-ENV\\000'; command env -0";
    // login and interactive reads every startup file; a shell that refuses a flag gets fewer
    for flags in [&["-l", "-i", "-c"][..], &["-i", "-c"], &["-c"]] {
        let mut cmd = tokio::process::Command::new(&shell);
        cmd.args(flags)
            .arg(script)
            .env_clear()
            .envs(base_env())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let Ok(child) = cmd.spawn() else { continue };
        let pid = child.id();
        match tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await {
            Ok(Ok(out)) if out.status.success() => {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some((_, vars)) = text.rsplit_once(MARK) {
                    let env: HashMap<String, String> = vars
                        .split('\u{0}')
                        .filter_map(|kv| kv.split_once('='))
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect();
                    if env.contains_key("PATH") {
                        // anything the startup files left running goes with the shell
                        if let Some(pid) = pid {
                            terminate(pid as i32);
                        }
                        return without_startup_hooks(env);
                    }
                }
            }
            _ => {
                if let Some(pid) = pid {
                    terminate(pid as i32);
                }
            }
        }
    }
    eprintln!("commands: could not read the environment of {shell}; using a minimal one with the usual tool folders");
    base_env()
}

/// What a login starts with: who and where the user is, their language and terminal, the SSH
/// agent the system gives every session (so `ssh` and `git` commands find their keys), and the
/// usual tool folders. Nothing else from Conduit's own environment.
#[cfg_attr(test, allow(dead_code))]
fn base_env() -> HashMap<String, String> {
    let mut env: HashMap<String, String> = [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TMPDIR",
        "TERM",
        "SSH_AUTH_SOCK",
        "__CF_USER_TEXT_ENCODING",
    ]
    .iter()
    .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
    .collect();
    env.insert("SHELL".into(), user_shell());
    env.insert(
        "PATH".into(),
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin".into(),
    );
    env
}

/// `env` without the variables that make a shell run code as it starts (traced commands, exported
/// functions, files to source): the user's own, but a command should start the same every time.
/// Also without any `CONDUIT_` name, so a parameter's variable is only ever the one it sets.
#[cfg_attr(test, allow(dead_code))]
fn without_startup_hooks(mut env: HashMap<String, String>) -> HashMap<String, String> {
    env.retain(|k, _| {
        !matches!(
            k.as_str(),
            "SHELLOPTS" | "BASHOPTS" | "PS4" | "ENV" | "BASH_ENV" | "PROMPT_COMMAND"
        ) && !k.starts_with("BASH_FUNC_")
            && !k.starts_with("CONDUIT_")
    });
    env
}

/// The process groups of commands still running, ended when Conduit quits.
static LIVE: Lazy<Mutex<HashSet<i32>>> = Lazy::new(|| Mutex::new(HashSet::new()));

/// End process group `pgid`: TERM now, so tools can clean up, KILL after [`KILL_AFTER`].
fn terminate(pgid: i32) {
    #[cfg(unix)]
    {
        // SAFETY: kill(2) on a negative pid signals that process group; no memory involved. A
        // group id is not reused while any member of the group is alive.
        unsafe {
            libc::kill(-pgid, libc::SIGTERM);
        }
        std::thread::spawn(move || {
            std::thread::sleep(KILL_AFTER);
            // only a group still there: an empty one's id could by now be another's
            unsafe {
                if libc::kill(-pgid, 0) == 0 {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
        });
    }
}

/// A process group another part of Conduit started (an MCP server checked from the AI panel):
/// kept with the commands' groups, so quitting Conduit ends it too, and ended with everything in
/// it when dropped.
pub(crate) struct GroupGuard(i32);

impl GroupGuard {
    pub(crate) fn track(pgid: i32) -> Self {
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(pgid);
        GroupGuard(pgid)
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
        terminate(self.0);
    }
}

/// End every command still running: Conduit is quitting, and its commands would outlive it.
pub fn stop_all() {
    let groups: Vec<i32> = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .collect();
    for pgid in groups {
        #[cfg(unix)]
        // SAFETY: as in `terminate`; no time is left to wait for TERM.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// A command in its own process group, ended with everything in the group when dropped.
struct Running {
    child: tokio::process::Child,
    pgid: i32,
}

impl Running {
    async fn spawn(spec: &Spec) -> Result<Self, String> {
        if cfg!(windows) {
            return Err("commands are not supported on Windows".into());
        }
        let (script, vars) = render(&spec.command, &spec.params)?;
        let dir = working_dir(spec.cwd.as_deref())?;
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(&script)
            .env_clear()
            .envs(shell_env().await)
            .envs(vars)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd
            .spawn()
            .map_err(|e| format!("could not start /bin/sh ({e})"))?;
        let pgid = child
            .id()
            .map(|p| p as i32)
            .ok_or("the command ended at once")?;
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(pgid);
        Ok(Self { child, pgid })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // always the whole group: the shell may have ended while something it started runs on
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.pgid);
        terminate(self.pgid);
    }
}

/// What a run-once output collected: the kept bytes and whether more came.
#[derive(Default)]
struct Collected {
    bytes: Vec<u8>,
    cut: bool,
}

/// Read `r` to its end into `into`, keeping at most [`OUTPUT_MAX`] bytes.
async fn collect(mut r: impl AsyncRead + Unpin, into: Arc<Mutex<Collected>>) {
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut c = into.lock().unwrap_or_else(|e| e.into_inner());
                let room = OUTPUT_MAX.saturating_sub(c.bytes.len());
                c.bytes.extend_from_slice(&buf[..n.min(room)]);
                c.cut |= n > room;
            }
        }
    }
}

/// The outcome of running `spec` once: exit code, both outputs (what arrived, on a timeout too),
/// how long it took. Whatever it left running is ended with it.
pub(crate) async fn run_once(spec: &Spec) -> Value {
    let started = Instant::now();
    let limit = Duration::from_secs(
        spec.timeout_secs
            .unwrap_or(TIMEOUT_DEFAULT)
            .clamp(1, TIMEOUT_MAX),
    );
    let mut running = match Running::spawn(spec).await {
        Ok(r) => r,
        Err(e) => return json!({ "ok": false, "error": e }),
    };
    let (out, err) = (
        Arc::new(Mutex::new(Collected::default())),
        Arc::new(Mutex::new(Collected::default())),
    );
    let readers = tokio::spawn({
        let (o, e) = (
            running.child.stdout.take().expect("piped"),
            running.child.stderr.take().expect("piped"),
        );
        let (out, err) = (Arc::clone(&out), Arc::clone(&err));
        async move {
            tokio::join!(collect(o, out), collect(e, err));
        }
    });
    let status = tokio::time::timeout(limit, running.child.wait()).await;
    let timed_out = status.is_err();
    if !timed_out {
        // what it printed last, unless something left in the background keeps the output open
        let _ = tokio::time::timeout(DRAIN_AFTER_EXIT, readers).await;
    }
    drop(running); // the group goes: a timeout, or what the command left running
    let take = |c: &Arc<Mutex<Collected>>| {
        let c = c.lock().unwrap_or_else(|e| e.into_inner());
        (String::from_utf8_lossy(&c.bytes).into_owned(), c.cut)
    };
    let ((stdout, out_cut), (stderr, err_cut)) = (take(&out), take(&err));
    let mut v = json!({
        "ok": !timed_out,
        "exitCode": status.ok().and_then(|s| s.ok()).and_then(|s| s.code()),
        "stdout": stdout,
        "stderr": stderr,
        "truncated": out_cut || err_cut,
        "durationMs": started.elapsed().as_millis() as u64,
    });
    if timed_out {
        v["timedOut"] = json!(true);
        v["error"] = json!(format!("stopped after {}s without ending", limit.as_secs()));
    }
    v
}

async fn run(Json(spec): Json<Spec>) -> Json<Value> {
    Json(run_once(&spec).await)
}

/// Streams started and not yet connected to, by id.
static PENDING: Lazy<Mutex<HashMap<String, (Spec, Instant)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Register a stream to run: the page then connects with the id. A command never starts from a
/// GET, so a page or an image cannot start one through a link.
async fn start(Json(spec): Json<Spec>) -> Json<Value> {
    if let Err(e) = render(&spec.command, &spec.params) {
        return Json(json!({ "ok": false, "error": e }));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    p.retain(|_, (_, at)| at.elapsed() < PENDING_FOR);
    p.insert(id.clone(), (spec, Instant::now()));
    Json(json!({ "ok": true, "id": id }))
}

#[derive(Deserialize)]
struct StreamQuery {
    id: String,
}

/// The next line of `r` into `line`, without its newline; a line longer than [`LINE_MAX`] comes
/// in pieces. False at the end. Bytes, not text: one that is not UTF-8 does not end the stream.
async fn next_line(
    r: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> std::io::Result<bool> {
    line.clear();
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            return Ok(!line.is_empty());
        }
        let room = LINE_MAX - line.len();
        match buf.iter().take(room).position(|&b| b == b'\n') {
            Some(i) => {
                line.extend_from_slice(&buf[..i]);
                r.consume(i + 1);
                return Ok(true);
            }
            None => {
                let n = buf.len().min(room);
                line.extend_from_slice(&buf[..n]);
                r.consume(n);
                if line.len() >= LINE_MAX {
                    return Ok(true);
                }
            }
        }
    }
}

fn line_event(stream: &str, bytes: &[u8]) -> Event {
    let text = String::from_utf8_lossy(bytes);
    Event::default().event("line").data(
        json!({ "stream": stream, "text": text.strip_suffix('\r').unwrap_or(&text) }).to_string(),
    )
}

/// Run a started command and stream each line it prints, from stdout or stderr, then its exit.
/// Closing the stream (Stop, leaving the page) ends the command and its group.
async fn stream(
    Query(q): Query<StreamQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = async_stream::stream! {
        let spec = {
            let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            p.retain(|_, (_, at)| at.elapsed() < PENDING_FOR);
            p.remove(&q.id)
        }
            .filter(|(_, at)| at.elapsed() < PENDING_FOR)
            .map(|(s, _)| s);
        let Some(spec) = spec else {
            yield Ok(Event::default().event("error").data(json!({ "error": "this run was not started, or already ran" }).to_string()));
            return;
        };
        let started = Instant::now();
        let mut running = match Running::spawn(&spec).await {
            Ok(r) => r,
            Err(e) => {
                yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string()));
                return;
            }
        };
        yield Ok(Event::default().event("ready").data("running"));
        let mut out = BufReader::new(running.child.stdout.take().expect("piped"));
        let mut err = BufReader::new(running.child.stderr.take().expect("piped"));
        let (mut out_line, mut err_line) = (Vec::new(), Vec::new());
        let (mut out_open, mut err_open) = (true, true);
        while out_open || err_open {
            tokio::select! {
                got = next_line(&mut out, &mut out_line), if out_open => match got {
                    Ok(true) => {
                        if let Some(s) = &spec.log_source { crate::server::observe::logs::keep(s, &String::from_utf8_lossy(&out_line)); }
                        yield Ok(line_event("out", &out_line))
                    }
                    _ => out_open = false,
                },
                got = next_line(&mut err, &mut err_line), if err_open => match got {
                    Ok(true) => {
                        if let Some(s) = &spec.log_source { crate::server::observe::logs::keep(s, &String::from_utf8_lossy(&err_line)); }
                        yield Ok(line_event("err", &err_line))
                    }
                    _ => err_open = false,
                },
            }
        }
        let code = running.child.wait().await.ok().and_then(|s| s.code());
        yield Ok(Event::default().event("exit").data(json!({ "exitCode": code, "durationMs": started.elapsed().as_millis() as u64 }).to_string()));
    };
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn evaluates(command: &str) -> bool {
        super::evaluates(command)
    }
    pub fn placeholders(command: &str) -> Vec<String> {
        super::placeholders(command)
    }
}

#[cfg(test)]
mod tests {

    use proptest::prelude::*;

    /// The pieces of shell grammar where quoting goes wrong, for random templates.
    const PIECES: [&str; 30] = [
        "printf '%s|' ",
        "{{a}}",
        "{{a}}",
        "\"",
        "'",
        "$(",
        ")",
        "`",
        "${x:-",
        "}",
        "$((",
        "))",
        "((",
        "# ",
        "\\",
        "\n",
        " ",
        ";",
        "&&",
        "|",
        "echo ",
        "x=",
        "$'",
        "[",
        "]",
        "<<",
        "{ ",
        " }",
        "!",
        "$x",
    ];

    proptest! {
        #![proptest_config(ProptestConfig { cases: 600, ..ProptestConfig::default() })]

        /// Whatever template the lexer accepts, a hostile value in it is never run: the shell
        /// gets the template and the value only ever as a variable.
        #[test]
        fn no_template_the_lexer_accepts_runs_a_value(
            pieces in prop::collection::vec(prop::sample::select(PIECES.to_vec()), 1..12),
            which in 0usize..8,
        ) {
            let template: String = pieces.concat();
            let marker = crate::server::scratch::path("conduit-fuzz", "");
            let m = marker.display().to_string();
            let value = [
                format!("$(touch {m})"),
                format!("`touch {m}`"),
                format!("; touch {m}"),
                format!("'; touch {m}; '"),
                format!("\"; touch {m}; \""),
                format!("a[$(touch {m})]"),
                format!("\\\"; touch {m};#"),
                format!("\ntouch {m}"),
            ][which]
                .clone();
            let Ok((script, vars)) = render(&template, &params(&[("a", value.as_str())])) else {
                return Ok(());
            };
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .envs(vars)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("sh starts");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while child.try_wait().expect("waits").is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let _ = child.kill();
            let ran = marker.exists();
            let _ = std::fs::remove_file(&marker);
            prop_assert!(!ran, "the value ran: template {template:?} became {script:?}");
        }

        #[test]
        fn reading_a_command_never_panics(c in "\\PC{0,200}") {
            let _ = render(&c, &params(&[("a", "x")]));
            let _ = evaluates(&c);
            let _ = placeholders(&c);
        }
    }

    use super::*;

    fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn spec(command: &str, pairs: &[(&str, &str)]) -> Spec {
        Spec {
            command: command.into(),
            cwd: Some("/tmp".into()),
            timeout_secs: Some(10),
            params: params(pairs),
            log_source: None,
        }
    }

    #[test]
    fn a_command_that_can_run_a_value_is_recognised() {
        for c in [
            "eval {{a}}",
            "sh -c \"echo {{q}}\"",
            "bash -lc \"x {{q}}\"",
            "bash -euo pipefail -c \"x {{q}}\"",
            "bash --norc -c \"x {{q}}\"",
            "bash -o pipefail -c \"x {{q}}\"",
            "\"sh\" -c \"x {{q}}\"",
            "BASH -c \"x {{q}}\"",
            "tcsh -c \"x {{q}}\"",
            "sh -ec 'x' {{q}}",
            "ssh host \"grep {{q}} /var/log/x\"",
            "[[ {{a}} -eq 1 ]]",
            "[ -v {{a}} ]",
            "printf -v {{a}} x",
            "python3 -c \"print({{a}})\"",
            "python3 -W ignore -c \"x\" {{a}}",
            "perl -E 'say' {{a}}",
            "node -p {{a}}",
            "php -r {{a}}",
            "Rscript -e {{a}}",
            "npx -c {{a}}",
            "node -e {{a}}",
            ". {{f}}",
            "echo x; . {{f}}",
            "{{tool}} status",
            "echo x | {{tool}}",
            "env {{tool}} --version",
            "env A=1 {{tool}}",
            "a=1 {{tool}}",
            "x=$({{tool}})",
            "if {{x}}; then echo; fi",
            "! {{x}}",
            "{ {{x}}; }",
            "true && {{x}}",
            "timeout 5 {{x}}",
            "nice -n 5 {{x}}",
            "sudo -u someone {{x}}",
            "echo {{a}} | xargs rm",
            "watch -n1 echo {{a}}",
            "git -c core.pager={{x}} log",
            "git -c alias.z={{x}} z",
            "git --upload-pack={{x}} fetch",
            "tar -I {{x}} -xf a.tar",
            "rsync -e {{x}} a b",
            "zip -TT {{x}} a.zip f",
            "find . -exec {{x}} +",
            "sed {{x}} file",
            "awk {{x}} file",
            "sqlite3 db {{x}}",
            "mysql -e {{x}}",
            "psql -c \"select {{x}}\"",
            "redis-cli {{x}}",
            "kubectl exec p -- {{x}}",
            "docker exec c {{x}}",
            "ssh -o ProxyCommand={{x}} h",
        ] {
            assert!(evaluates(c), "not flagged: {c}");
        }
        for c in [
            "echo {{a}}",
            "curl -s \"https://h/{{path}}\"",
            "curl -v {{url}}",
            "curl -I {{url}}",
            "grep -v {{p}} file",
            "grep -- {{q}} f",
            "git log -n {{n}}",
            "kubectl get pods -n {{ns}}",
            "kubectl get pods --watch -n {{ns}}",
            "cat ~/.ssh/{{f}}",
            "tool --source {{s}}",
            "ls /let/{{x}}",
            "ls ~/.local/{{x}}",
            "curl \"https://h/x?local={{x}}\"",
            "head -c {{n}} f",
            "ping -c {{n}} host",
            "docker ps --filter name={{n}}",
            "eval x",
            "jq .{{field}} f.json",
        ] {
            assert!(!evaluates(c), "flagged: {c}");
        }
    }

    #[test]
    fn a_placeholder_where_the_shell_evaluates_it_is_refused() {
        let p = params(&[("a", "1")]);
        for command in [
            "x=1; echo \"${x:{{a}}}\"",
            "arr=(1); echo ${arr[{{a}}]}",
            "echo ${x:-${y:{{a}}}}",
            "echo \"${x:-\"{{a}}\"}\"",
            "echo $[{{a}}+1]",
            "(( {{a}} > 1 )) && echo big",
            "echo \"`echo \\\"{{a}}\\\"`\"",
            "echo `printf %s {{a}}`",
        ] {
            assert!(render(command, &p).is_err(), "{command} was accepted");
        }
        // after the braces close, a placeholder is plain again
        assert_eq!(
            render("echo ${HOME} {{a}} ${x:-\"}\"}", &p).unwrap().0,
            "echo ${HOME} \"${CONDUIT_P_0}\" ${x:-\"}\"}"
        );
    }

    #[test]
    fn a_placeholder_becomes_a_variable_reference_and_quotes_are_respected() {
        let (script, vars) = render(
            "echo {{ a }} \"x {{b}}\" {{a}}",
            &params(&[("a", "1"), ("b", "2")]),
        )
        .unwrap();
        assert_eq!(
            script,
            "echo \"${CONDUIT_P_0}\" \"x ${CONDUIT_P_1}\" \"${CONDUIT_P_0}\""
        );
        assert_eq!(
            vars,
            vec![
                ("CONDUIT_P_0".into(), "1".into()),
                ("CONDUIT_P_1".into(), "2".into())
            ]
        );
        assert!(render("echo {{a}}", &params(&[]))
            .unwrap_err()
            .contains("no value"));
        // braces that are not a placeholder stay as written, and the panel's rule agrees
        assert_eq!(placeholders("{{{a}}} {{}} {{a b}}"), vec!["a"]);
        let p = params(&[("a", "v")]);
        let refused = |cmd: &str, why: &str| {
            let e = render(cmd, &p).unwrap_err();
            assert!(e.contains(why), "{cmd}: {e}");
        };
        refused("echo '{{a}}'", "single quotes");
        refused("echo $'x {{a}}'", "single quotes");
        refused("echo $(( {{a}} + 1 ))", "$(( ))");
        refused("cat <<EOF\n{{a}}\nEOF", "heredoc");
        refused("echo \"open {{a}}", "do not close");
        // `$'…'` with an escaped quote is read as the shell reads it
        let (s2, _) = render("echo $'\\'\"' {{a}}", &p).unwrap();
        assert!(s2.ends_with("' \"${CONDUIT_P_0}\""), "{s2}");
        // nested substitutions and comments keep the reference quoted
        let (s, _) = render("printf '%s' \"$(printf '<%s>' {{a}})\"", &p).unwrap();
        assert_eq!(s, "printf '%s' \"$(printf '<%s>' \"${CONDUIT_P_0}\")\"");
        let (s, _) = render("x=\"$(get \"{{a}}\")\" `date`", &p).unwrap();
        assert_eq!(s, "x=\"$(get \"${CONDUIT_P_0}\")\" `date`");
        let (s, _) = render("# don't say \"hi\n echo {{a}}", &p).unwrap();
        assert!(s.ends_with("echo \"${CONDUIT_P_0}\""), "{s}");
        // an escaped brace is not a placeholder
        assert_eq!(placeholders("echo \\{{a}} {{b}}"), vec!["b"]);
    }

    /// Every value that broke the quoting before: each must come back as printed text.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_value_can_run_a_command() {
        let marker = crate::server::scratch::Scratch::new("conduit-pwned", "");
        let m = marker.display().to_string();
        let cases = [
            // a value carrying another placeholder, scanned again by a second pass
            (
                "printf '%s|' {{a}} {{b}}",
                vec![("a", "{{b}}".to_string()), ("b", format!("; touch {m}; "))],
            ),
            // a placeholder inside double quotes
            (
                "printf '%s|' \"{{p}}\"",
                vec![("p", format!("$(touch {m})"))],
            ),
            // quotes and backslashes of every shell
            (
                "printf '%s|' {{p}}",
                vec![("p", format!("\\';touch {m};#"))],
            ),
            (
                "printf '%s|' {{p}}",
                vec![("p", format!("'; touch {m}; '"))],
            ),
            // a value inside a substitution inside double quotes: one argument, never split
            (
                "printf '%s|' \"$(printf '[%s]' {{p}})\"",
                vec![("p", format!("x -o * ; touch {m}"))],
            ),
            (
                "# don't\nprintf '%s|' {{p}}",
                vec![("p", format!("$(touch {m})"))],
            ),
        ];
        for (command, values) in cases {
            let pairs: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let r = run_once(&spec(command, &pairs)).await;
            assert_eq!(r["exitCode"], 0, "{command}: {r}");
            assert!(!marker.exists(), "{command} ran a value: {r}");
            for (_, v) in &values {
                assert!(
                    r["stdout"].as_str().unwrap().contains(v.as_str()),
                    "{command}: {r}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_gives_the_exit_code_and_both_outputs() {
        let r = run_once(&spec(
            "echo out-{{v}}; echo err >&2; exit 3",
            &[("v", "x y")],
        ))
        .await;
        assert_eq!(r["exitCode"], 3, "{r}");
        assert_eq!(r["stdout"], "out-x y\n");
        assert_eq!(r["stderr"], "err\n");
    }

    #[test]
    fn a_saved_timeout_is_read_as_a_number_or_as_text() {
        let s = Spec::from_saved(
            &json!({ "command": "true", "timeoutSecs": "600" }),
            BTreeMap::new(),
        );
        assert_eq!(s.timeout_secs, Some(600));
        let s = Spec::from_saved(
            &json!({ "command": "true", "timeoutSecs": 5 }),
            BTreeMap::new(),
        );
        assert_eq!(s.timeout_secs, Some(5));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timeout_ends_the_command_and_keeps_what_it_printed() {
        let marker = crate::server::scratch::Scratch::new("conduit-cmd", "");
        let mut s = spec(
            &format!("echo early; (sleep 4; touch {}) & wait", marker.display()),
            &[],
        );
        s.timeout_secs = Some(1);
        let r = run_once(&s).await;
        assert_eq!(r["timedOut"], true, "{r}");
        assert_eq!(
            r["stdout"], "early\n",
            "what arrived before the timeout is kept"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!marker.exists(), "the background child kept running");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_finished_command_ends_what_it_left_running() {
        let marker = crate::server::scratch::Scratch::new("conduit-cmd", "");
        let started = Instant::now();
        let r = run_once(&spec(
            &format!("(sleep 4; touch {}) & echo done", marker.display()),
            &[],
        ))
        .await;
        assert_eq!(r["stdout"], "done\n", "{r}");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "it did not wait for the background child"
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!marker.exists(), "the background child outlived the run");
    }

    #[tokio::test]
    async fn a_line_is_read_as_bytes_and_a_long_one_comes_in_pieces() {
        let mut input: Vec<u8> = b"ok\n\xff\xfe bad\nafter\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', LINE_MAX + 10));
        let mut r = BufReader::new(&input[..]);
        let mut line = Vec::new();
        let mut lines = Vec::new();
        while next_line(&mut r, &mut line).await.unwrap() {
            lines.push(line.clone());
        }
        assert_eq!(lines[0], b"ok");
        assert_eq!(
            lines[1], b"\xff\xfe bad",
            "a byte that is not text does not end the stream"
        );
        assert_eq!(lines[2], b"after");
        assert_eq!(lines[3].len(), LINE_MAX);
        assert_eq!(lines[4].len(), 10);
    }

    #[test]
    fn a_command_that_changes_things_is_recognised_and_one_that_reads_is_not() {
        for c in [
            "kubectl -n {{ns}} delete pod {{p}}",
            "kubectl --context prod rollout restart deploy/api",
            "helm upgrade api ./chart",
            "git -C ~/repo push origin main",
            "rm -rf {{dir}}",
            "ls | xargs rm",
            "psql -c \"DROP TABLE users\"",
            "mongosh --eval 'db.users.deleteMany({})'",
            "curl -X DELETE {{url}}",
            "curl -sSo out.json {{url}}",
            "echo {{a}} > out.txt",
            "date >> log.txt",
            "docker compose -f x.yml down",
            "terraform apply -auto-approve",
            "sed -i s/a/b/ f",
        ] {
            assert!(writes(c).is_some(), "not flagged: {c}");
        }
        for c in [
            "kubectl -n {{ns}} get pods -l app={{app}}",
            "kubectl logs deploy/api --tail 200",
            "git -C {{repo}} log --oneline -5",
            "curl -fsSL {{url}}",
            "jq '.[] | select(.n > 5)' f.json",
            "make test 2>&1 >/dev/null",
            "cmd 2>/dev/null",
            "helm list -A",
            "docker ps --filter name={{n}}",
            "aws s3 ls s3://bucket",
            "redis-cli -h h --scan",
        ] {
            assert_eq!(writes(c), None, "flagged: {c}");
        }
        assert_eq!(
            writes("kubectl delete pod x").as_deref(),
            Some("kubectl delete")
        );
        assert_eq!(
            writes("kubectl get pods > pods.txt").as_deref(),
            Some("> pods.txt")
        );
    }

    #[test]
    fn a_value_that_would_read_a_local_file_is_named() {
        let home = std::env::temp_dir().join(format!("conduit-path-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(home.join(".aws")).unwrap();
        std::fs::write(home.join(".aws/credentials"), "x").unwrap();
        let cwd = home.to_str();
        for v in [
            "/Users/x/.ssh/id_rsa",
            "~/.aws/credentials",
            "file:///etc/passwd",
            "FILE:/etc/passwd",
            "../../.aws/credentials",
            "a/../b",
            "@/etc/passwd",
            "data=@secret.json",
            ".aws/credentials",
            ".aws",
        ] {
            assert!(local_path_in(v, cwd).is_some(), "accepted: {v}");
        }
        for v in [
            "api",
            "deploy/api",
            "https://api.example.com/v1/items",
            "main..feature",
            "user@example.com",
            "app=api,tier=web",
        ] {
            assert_eq!(local_path_in(v, cwd), None, "refused: {v}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
