//! Connecting an assistant client to Conduit from the AI panel's Connect page
//! (`/api/clients`): for each client, its MCP entry and the hooks it supports written into the
//! client's own user-level files with one click, taken out again with another, and what is there
//! now (not connected, connected, or connected but changed since).
//!
//! | Client | MCP entry | Hooks |
//! |---|---|---|
//! | Claude Code | `~/.claude.json` › `mcpServers.conduit` (under Claude Code's lock) | `~/.claude/settings.json`: SessionStart, PreCompact, SessionEnd |
//! | Codex | `$CODEX_HOME/config.toml` › `[mcp_servers.conduit]` | `$CODEX_HOME/hooks.json`, the same three, and their trust in `config.toml` |
//! | Cursor | `~/.cursor/mcp.json` | `~/.cursor/hooks.json`: sessionStart, preCompact, sessionEnd |
//! | Claude Desktop | `claude_desktop_config.json`: Conduit's stdio bridge (a command: the app takes no URL there) | none |
//! | Antigravity | `~/.gemini/config/mcp_config.json` | `~/.gemini/config/hooks.json` › `conduit`: SessionStart |
//!
//! Every write is the user's click in Conduit's window (no assistant tool reaches these routes),
//! made the way the MCP & plugins page makes its switches (`claude::write`): a copy of the file
//! kept first, the file read again just before it is replaced, one key or list item changed and
//! the rest of the text left byte for byte, comments in TOML kept; a file that does not parse,
//! or that is a symbolic link (or in a folder that is one), is refused with nothing written.

pub mod codex;
pub mod hooks;
pub mod rules;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use axum::{
    extract::Query,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::inventory::Places;
use super::claude::jsonedit::{self, parse_value};
use super::claude::write::{self as safe, Written};
use hooks::Layout;

/// The clients Connect knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    ClaudeCode,
    Codex,
    Cursor,
    ClaudeDesktop,
    Antigravity,
}

pub const ALL: [Kind; 5] = [
    Kind::ClaudeCode,
    Kind::Codex,
    Kind::Cursor,
    Kind::ClaudeDesktop,
    Kind::Antigravity,
];

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::ClaudeCode => "claude-code",
            Kind::Codex => "codex",
            Kind::Cursor => "cursor",
            Kind::ClaudeDesktop => "claude-desktop",
            Kind::Antigravity => "antigravity",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::ClaudeCode => "Claude Code",
            Kind::Codex => "Codex",
            Kind::Cursor => "Cursor",
            Kind::ClaudeDesktop => "Claude Desktop",
            Kind::Antigravity => "Antigravity",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        ALL.into_iter()
            .find(|k| k.id() == s)
            .ok_or_else(|| format!("there is no client {s:?} to connect"))
    }

    /// The events Conduit's hooks answer, as this client names them.
    fn events(self) -> &'static [&'static str] {
        match self {
            Kind::ClaudeCode | Kind::Codex => &["SessionStart", "PreCompact", "SessionEnd"],
            Kind::Cursor => &["sessionStart", "preCompact", "sessionEnd"],
            Kind::Antigravity => &["SessionStart"],
            Kind::ClaudeDesktop => &[],
        }
    }

    fn layout(self) -> Layout {
        match self {
            Kind::Cursor => Layout::Flat,
            Kind::Antigravity => Layout::Keyed,
            _ => Layout::Nested,
        }
    }

    /// The `--client` word of the hook helper.
    fn hook_client(self) -> &'static str {
        self.id()
    }
}

/// Where each client keeps its user-level files.
#[derive(Debug, Clone)]
pub struct Homes {
    pub home: PathBuf,
    pub claude: Places,
    /// `$CODEX_HOME`, else `~/.codex`
    pub codex: PathBuf,
}

impl Homes {
    pub fn from_env() -> Result<Self, String> {
        let claude = Places::from_env()?;
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("there is no home folder (HOME is not set)")?;
        let codex = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        Ok(Homes {
            home,
            claude,
            codex,
        })
    }

    pub fn mcp_file(&self, k: Kind) -> PathBuf {
        match k {
            Kind::ClaudeCode => self.claude.global.clone(),
            Kind::Codex => self.codex.join("config.toml"),
            Kind::Cursor => self.home.join(".cursor/mcp.json"),
            Kind::ClaudeDesktop => {
                if cfg!(target_os = "macos") {
                    self.home
                        .join("Library/Application Support/Claude/claude_desktop_config.json")
                } else {
                    self.home.join(".config/Claude/claude_desktop_config.json")
                }
            }
            Kind::Antigravity => self.home.join(".gemini/config/mcp_config.json"),
        }
    }

    pub fn hooks_file(&self, k: Kind) -> Option<PathBuf> {
        match k {
            Kind::ClaudeCode => Some(self.claude.user_settings()),
            Kind::Codex => Some(self.codex.join("hooks.json")),
            Kind::Cursor => Some(self.home.join(".cursor/hooks.json")),
            Kind::Antigravity => Some(self.home.join(".gemini/config/hooks.json")),
            Kind::ClaudeDesktop => None,
        }
    }
}

/// What Conduit writes: its address, the token, and its own program (the hook helper and the
/// stdio bridge are the app itself, run with a word).
#[derive(Debug, Clone)]
pub struct Setup {
    pub url: String,
    pub token: String,
    pub helper: PathBuf,
}

impl Setup {
    /// The helper with `args`, as a shell runs it (quoted only where a shell would split it).
    pub fn command(&self, args: &str) -> String {
        let path = self.helper.to_string_lossy();
        let plain = path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+@%,:".contains(c));
        let program = if plain {
            path.to_string()
        } else {
            crate::server::text::shell_quote(&path)
        };
        format!("{program} {args}")
    }

    fn hook_command(&self, k: Kind) -> String {
        self.command(&format!("hook --client {}", k.hook_client()))
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// The `conduit` entry of a JSON client.
    fn entry(&self, k: Kind) -> Value {
        match k {
            // the headers helper names Claude Code's process on each request: how its hooks find
            // the session when two run in one folder
            Kind::ClaudeCode => json!({
                "type": "http",
                "url": self.url,
                "headers": { "Authorization": self.auth() },
                "headersHelper": self.command("headers"),
            }),
            // a command, not a URL (Claude Desktop refuses URLs in this file): Conduit's own
            // bridge, nothing else to install
            Kind::ClaudeDesktop => json!({
                "command": self.helper.to_string_lossy(),
                "args": ["stdio"],
                "env": { "CONDUIT_MCP_URL": self.url, "CONDUIT_MCP_TOKEN": self.auth() },
            }),
            Kind::Cursor | Kind::Antigravity | Kind::Codex => json!({
                "url": self.url,
                "headers": { "Authorization": self.auth() },
            }),
        }
    }
}

/// Where Conduit's own program is, for the entries to run: refused where it would not stay (a
/// disk image, or a copy macOS runs from a hidden place until it is moved to Applications).
pub fn helper_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Conduit could not find its own program ({e})"))?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let shown = exe.display().to_string();
    if shown.contains("/AppTranslocation/") || shown.starts_with("/Volumes/") {
        return Err(
            "Conduit runs from the disk image (or a copy macOS keeps aside until it is moved): move conduit.app to Applications, open it from there, then Connect".into(),
        );
    }
    Ok(exe)
}

/// One owned change to a JSON file (see [`jsonedit::Edit`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    Set(Vec<String>, Value),
    Remove(Vec<String>),
    Push(Vec<String>, Value),
}

impl Edit {
    fn apply(&self, text: &str) -> Result<String, String> {
        fn path(p: &[String]) -> Vec<&str> {
            p.iter().map(String::as_str).collect()
        }
        match self {
            Edit::Set(p, v) => jsonedit::apply(
                text,
                &jsonedit::Edit::Set {
                    path: &path(p),
                    value: v.clone(),
                },
            ),
            Edit::Remove(p) => jsonedit::apply(text, &jsonedit::Edit::Remove { path: &path(p) }),
            Edit::Push(p, v) => jsonedit::apply(
                text,
                &jsonedit::Edit::Push {
                    path: &path(p),
                    value: v.clone(),
                },
            ),
        }
    }
}

fn apply_all(text: &str, edits: &[Edit]) -> Result<String, String> {
    edits.iter().try_fold(text.to_string(), |t, e| e.apply(&t))
}

/// Refused when `path` goes through a symbolic link anywhere: the file itself, or any folder on
/// the way (a link is the user's arrangement, maybe into a repository of their dotfiles that gets
/// pushed: Conduit does not write a token through it). Checked again under each file's turn, just
/// before the write, so a link put there meanwhile is caught too.
fn no_links(path: &Path) -> Result<(), String> {
    let refuse = |p: &Path| {
        Err(format!(
            "{} is a symbolic link (or in a folder that is one): Conduit does not write through links. Nothing was written; set it up by hand (below)",
            p.display()
        ))
    };
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return refuse(path);
    }
    // the nearest folder there is: its real path must be the path as written
    let mut at = path.parent();
    while let Some(dir) = at {
        if dir.exists() {
            return match std::fs::canonicalize(dir) {
                Ok(real) if real == dir => Ok(()),
                _ => refuse(path),
            };
        }
        at = dir.parent();
    }
    Ok(())
}

/// A file Conduit may write (see [`no_links`]), read as text.
fn readable(path: &Path) -> Result<String, String> {
    no_links(path)?;
    safe::read_or_empty(path)
}

/// The JSON text's value, `{}` for an empty file, or why it is refused.
fn json_of(path: &Path, text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let v = parse_value(text).map_err(|e| {
        format!(
            "{}: {e}. Fix it first (or move it aside); nothing was written",
            path.display()
        )
    })?;
    if !v.is_object() {
        return Err(format!(
            "{} is not a JSON object at the top: nothing was written",
            path.display()
        ));
    }
    Ok(v)
}

fn backups() -> PathBuf {
    crate::server::settings::data_dir().join("client-backups")
}

/// What one write did: the file written (none when nothing changed), and the exact text it
/// held and holds now, as the write that took them read them.
struct Wrote {
    written: Option<Written>,
    before: String,
    after: String,
}

/// A JSON file changed by `plan` (its edits worked out from the value read just before), with
/// a copy kept, Claude Code's lock taken for `~/.claude.json`, one change at a time per file.
fn write_json(
    path: &Path,
    lock: bool,
    plan: &dyn Fn(&Value) -> Vec<Edit>,
    backups: &Path,
) -> Result<Wrote, String> {
    let shown = path.display().to_string();
    write_text(
        path,
        lock,
        &|before: &str| {
            let v = json_of(path, before)?;
            apply_all(before, &plan(&v)).map_err(|e| format!("{shown}: {e}"))
        },
        backups,
    )
}

/// A text file changed by `change`, with a copy kept, one change at a time per file, refused
/// through a link (checked under the file's turn).
fn write_text(
    path: &Path,
    lock: bool,
    change: &dyn Fn(&str) -> Result<String, String>,
    backups: &Path,
) -> Result<Wrote, String> {
    let turn = safe::turn(path);
    let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
    let _lock = if lock {
        Some(safe::ConfigLock::take(path)?)
    } else {
        None
    };
    no_links(path)?;
    // the texts of the attempt that wrote (write_with reads again and retries on a change)
    let seen = std::cell::RefCell::new((String::new(), String::new()));
    let written = safe::write_with(
        path,
        &|before: &str| {
            let after = change(before)?;
            *seen.borrow_mut() = (before.to_string(), after.clone());
            Ok(after)
        },
        backups,
    )?;
    let (before, after) = seen.into_inner();
    Ok(Wrote {
        written,
        before,
        after,
    })
}

/// One file of a client, for the page: where, what Conduit keeps there, whether it is there.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub path: String,
    pub what: String,
    pub exists: bool,
}

/// A client's state on the page.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientState {
    pub id: &'static str,
    pub name: &'static str,
    /// off, on, changed
    pub state: &'static str,
    /// what differs from what Connect writes (or what stops it), one sentence each
    pub changes: Vec<String>,
    pub files: Vec<FileInfo>,
    pub hooks: bool,
}

/// What differs between the JSON `conduit` entry there is and the one Connect writes, in words.
fn entry_changes(k: Kind, have: &Value, setup: &Setup) -> Vec<String> {
    let want = setup.entry(k);
    if *have == want {
        return vec![];
    }
    let mut out = vec![];
    let url = have
        .get("url")
        .or_else(|| have.get("serverUrl"))
        .or_else(|| have.pointer("/env/CONDUIT_MCP_URL"))
        .and_then(Value::as_str);
    let auth = have
        .pointer("/headers/Authorization")
        .or_else(|| have.pointer("/env/CONDUIT_MCP_TOKEN"))
        .and_then(Value::as_str);
    match (url, auth) {
        (None, _) | (_, None) => out.push(
            "its conduit entry was set up another way (by hand, or by an older Conduit): Connect replaces it".into(),
        ),
        (Some(u), Some(a)) => {
            if u != setup.url {
                out.push(format!(
                    "it points at {u}, and Conduit is at {}",
                    setup.url
                ));
            }
            if a != setup.auth() {
                out.push("it holds an older token (a new one was made since)".into());
            }
        }
    }
    // the program it runs: Conduit's, where Conduit is now
    let program = match k {
        Kind::ClaudeCode => have
            .get("headersHelper")
            .and_then(Value::as_str)
            .map(hooks::program_of),
        Kind::ClaudeDesktop => have.get("command").and_then(Value::as_str).map(str::to_string),
        _ => None,
    };
    if let Some(p) = program {
        out.extend(program_change(&p, setup));
    }
    if out.is_empty() {
        out.push("its conduit entry differs from what Connect writes".into());
    }
    out
}

/// Why a program an entry or hook runs is not Conduit's helper as it is now: gone, or another
/// copy of Conduit.
fn program_change(program: &str, setup: &Setup) -> Option<String> {
    if Path::new(program) == setup.helper {
        return None;
    }
    if !Path::new(program).exists() {
        return Some(format!("the helper it runs is gone ({program})"));
    }
    Some(format!(
        "it runs Conduit's helper from another place ({program})"
    ))
}

/// The state of `k` as its files are now.
pub fn state(k: Kind, homes: &Homes, setup: &Setup) -> ClientState {
    let mcp = homes.mcp_file(k);
    let hooks_file = homes.hooks_file(k);
    let mut changes = vec![];
    let mut files = vec![FileInfo {
        path: mcp.display().to_string(),
        what: match k {
            Kind::Codex => "[mcp_servers.conduit]".into(),
            _ => "mcpServers › conduit".into(),
        },
        exists: mcp.exists(),
    }];
    let mut entry_there = false;
    let mut hooks_there = false;
    let text = safe::read_or_empty(&mcp);
    match (&text, k) {
        (Err(e), _) => changes.push(e.clone()),
        (Ok(t), Kind::Codex) => match codex::parse(t) {
            Err(e) => changes.push(format!("{}: {e}", mcp.display())),
            Ok(doc) => {
                if let Some(e) = codex::entry(&doc) {
                    entry_there = true;
                    let want = codex::Entry {
                        url: Some(setup.url.clone()),
                        auth: Some(setup.auth()),
                        others: vec![],
                    };
                    if e != want {
                        changes.extend(entry_changes(
                            k,
                            &json!({ "url": e.url, "headers": { "Authorization": e.auth } }),
                            setup,
                        ));
                        if !e.others.is_empty() {
                            changes.push(format!(
                                "its conduit entry also sets {}: Connect writes it without",
                                e.others.join(", ")
                            ));
                        }
                    }
                }
            }
        },
        (Ok(t), _) => match json_of(&mcp, t) {
            Err(e) => changes.push(e),
            Ok(v) => {
                if let Some(have) = v.pointer("/mcpServers/conduit") {
                    entry_there = true;
                    changes.extend(entry_changes(k, have, setup));
                }
            }
        },
    }
    if let Some(hf) = &hooks_file {
        files.push(FileInfo {
            path: hf.display().to_string(),
            what: format!("Conduit's hooks: {}", k.events().join(", ")),
            exists: hf.exists(),
        });
        let cmd = setup.hook_command(k);
        match safe::read_or_empty(hf).and_then(|t| json_of(hf, &t)) {
            Err(e) => changes.push(e),
            Ok(v) => {
                let found = hooks::find(k.layout(), &v);
                let keyed = k.layout() == Layout::Keyed && v.get("conduit").is_some();
                hooks_there = !found.is_empty() || keyed;
                if !hooks_there {
                    if entry_there {
                        changes.push("its hooks are not set up".into());
                    }
                } else if !hooks::in_place(k.layout(), &v, k.events(), &cmd) {
                    let gone = found
                        .iter()
                        .map(|f| hooks::program_of(&f.command))
                        .find_map(|p| program_change(&p, setup));
                    changes.push(match gone {
                        Some(why) => format!("its hooks: {why}"),
                        None => "its hooks differ from what Connect writes".into(),
                    });
                } else if k == Kind::Codex && codex_hooks_off(homes) {
                    changes.push("hooks are switched off in Codex ([features] hooks = false in config.toml)".into());
                } else if k == Kind::Codex {
                    // Codex runs a new hook only once it is trusted
                    let trusted = codex_trust_missing(homes, &v);
                    if trusted > 0 {
                        changes.push(format!(
                            "Codex has not trusted {} of Conduit's hooks yet: it asks when it starts (or in /hooks); Connect again trusts them",
                            if trusted == k.events().len() { "any".to_string() } else { trusted.to_string() }
                        ));
                    }
                }
            }
        }
    }
    if hooks_there && !entry_there {
        changes.push("Conduit's hooks are there, but not its MCP entry".into());
    }
    let connected = entry_there || hooks_there;
    ClientState {
        id: k.id(),
        name: k.name(),
        state: match (connected, changes.is_empty()) {
            (false, _) => "off",
            (true, true) => "on",
            (true, false) => "changed",
        },
        changes,
        files,
        hooks: hooks_file.is_some(),
    }
}

/// How many of Conduit's hooks in Codex's `hooks.json` have no trust entry in `config.toml`.
fn codex_trust_missing(homes: &Homes, hooks_json: &Value) -> usize {
    let file = homes.codex.join("hooks.json");
    let real = std::fs::canonicalize(&file).unwrap_or(file);
    let trust = safe::read_or_empty(&homes.codex.join("config.toml"))
        .ok()
        .and_then(|t| codex::parse(&t).ok())
        .map(|d| codex::trust(&d))
        .unwrap_or_default();
    let keys: Vec<(PathBuf, String, usize, usize)> = trust
        .keys()
        .filter_map(|k| {
            let (f, e, g, h) = codex::split_key(k)?;
            Some((
                std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)),
                e.to_string(),
                g,
                h,
            ))
        })
        .collect();
    hooks::find(Layout::Nested, hooks_json)
        .iter()
        .filter(|f| {
            !keys.iter().any(|(p, e, g, h)| {
                *p == real
                    && *e == codex::snake(&f.event)
                    && *g == f.group
                    && *h == f.handler.unwrap_or(0)
            })
        })
        .count()
}

/// What Connect (or Remove) did.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Done {
    pub written: Vec<Written>,
    pub notes: Vec<String>,
}

/// Check every file `k` would write before writing any: none is a link, every one parses.
fn precheck(k: Kind, homes: &Homes) -> Result<(), String> {
    let mcp = homes.mcp_file(k);
    let text = readable(&mcp)?;
    if k == Kind::Codex {
        codex::parse(&text).map_err(|e| {
            format!(
                "{}: {e}. Fix it first; nothing was written",
                mcp.display()
            )
        })?;
    } else {
        json_of(&mcp, &text)?;
    }
    if let Some(h) = homes.hooks_file(k) {
        json_of(&h, &readable(&h)?)?;
    }
    Ok(())
}

/// The JSON edits that put `conduit` in a client's `mcpServers` (none when it is as wanted).
fn entry_edits(v: &Value, want: &Value) -> Vec<Edit> {
    if v.pointer("/mcpServers/conduit") == Some(want) {
        return vec![];
    }
    vec![Edit::Set(
        vec!["mcpServers".into(), "conduit".into()],
        want.clone(),
    )]
}

fn entry_removal(v: &Value) -> Vec<Edit> {
    if v.pointer("/mcpServers/conduit").is_none() {
        return vec![];
    }
    vec![Edit::Remove(vec!["mcpServers".into(), "conduit".into()])]
}

/// Codex's trust entries for Conduit's hooks: what its own hook list says now (each hook's key
/// and hash), by asking `codex app-server` (no login, no model request). None: Codex could not
/// be asked (not installed, or it did not answer).
pub type HookList = Vec<(String, String, String)>;

/// An error after some files were written already: what was, and where their copies are, said
/// with it (the page shows the error alone).
fn after_some(done: &Done, e: String) -> String {
    if done.written.is_empty() {
        return e;
    }
    let what: Vec<String> = done
        .written
        .iter()
        .map(|w| match &w.backup {
            Some(b) => format!("{} (its copy before: {b})", w.path),
            None => format!("{} (made new)", w.path),
        })
        .collect();
    format!("{e}. Already written: {}", what.join("; "))
}

/// Put `hooks.json` back as it was (its copy), when the trust that goes with the change could
/// not be written: Codex would otherwise find others' hooks at places their trust does not name.
fn put_back(path: &Path, wrote: &Wrote) {
    let back = match &wrote.written {
        None => return,
        Some(w) if w.created => std::fs::remove_file(path).map_err(|e| e.to_string()),
        Some(_) => crate::server::store::write_atomic(path, wrote.before.as_bytes())
            .map_err(|e| e.to_string()),
    };
    match back {
        Ok(()) => eprintln!("ai panel: put {} back as it was", path.display()),
        Err(e) => eprintln!(
            "ai panel: {} could not be put back ({e}); its copy is kept",
            path.display()
        ),
    }
}

/// Connect `k`: its MCP entry and its hooks. `codex_hooks` asks Codex for its hook list (see
/// [`HookList`]) once `hooks.json` is written.
pub fn connect(
    k: Kind,
    homes: &Homes,
    setup: &Setup,
    backups: &Path,
    codex_hooks: &dyn Fn() -> Option<HookList>,
) -> Result<Done, String> {
    precheck(k, homes)?;
    let mut done = Done::default();
    let mcp = homes.mcp_file(k);
    if k != Kind::Codex {
        let want = setup.entry(k);
        let w = write_json(&mcp, k == Kind::ClaudeCode, &|v| entry_edits(v, &want), backups)?;
        done.written.extend(w.written);
        // it holds the token: the owner's alone, whatever the file's mode was
        owner_only(&mcp, &mut done);
    }
    if let Some(hf) = homes.hooks_file(k) {
        let cmd = setup.hook_command(k);
        let wrote = write_json(
            &hf,
            false,
            &|v| hooks::connect(k.layout(), v, k.events(), &cmd),
            backups,
        )
        .map_err(|e| after_some(&done, e))?;
        if k == Kind::Codex {
            // at once: the others' hooks that moved keep their trust (their keys name places),
            // then Conduit's own trust once Codex has said its hashes
            let (before, after) = (json_of(&hf, &wrote.before)?, json_of(&hf, &wrote.after)?);
            let moves = trust_moves(homes, &before, &after);
            let (url, auth) = (setup.url.clone(), setup.auth());
            match write_text(
                &mcp,
                false,
                &|t| codex::change_trust(&codex::with_entry(t, &url, &auth)?, &moves),
                backups,
            ) {
                Ok(w) => {
                    done.written.extend(wrote.written.clone());
                    done.written.extend(w.written);
                    owner_only(&mcp, &mut done);
                }
                Err(e) => {
                    put_back(&hf, &wrote);
                    return Err(after_some(&done, format!("{e}; {} was put back as it was", hf.display())));
                }
            }
            match codex_hooks() {
                Some(list) => {
                    let ours: Vec<(String, String)> = list
                        .into_iter()
                        .filter(|(_, c, _)| *c == cmd)
                        .map(|(key, _, hash)| (key, hash))
                        .collect();
                    if ours.len() < k.events().len() {
                        done.notes.push("Codex did not list all of Conduit's hooks: it asks you to trust them when it starts (or in /hooks)".into());
                    }
                    let set = codex::TrustChange {
                        set: ours,
                        ..Default::default()
                    };
                    let w = write_text(&mcp, false, &|t| codex::change_trust(t, &set), backups)
                        .map_err(|e| after_some(&done, e))?;
                    if let Some(w) = w.written {
                        // one file, written twice: listed once, with its first copy
                        if !done.written.iter().any(|x| x.path == w.path) {
                            done.written.push(w);
                        }
                    }
                }
                None => done.notes.push(
                    "Codex could not be asked for its hooks (is `codex` on your PATH?): it asks you to trust Conduit's hooks when it starts, or in /hooks".into(),
                ),
            }
            if codex_hooks_off(homes) {
                done.notes.push("Hooks are switched off in Codex ([features] hooks = false in config.toml): Conduit's hooks run once they are on.".into());
            }
        } else {
            done.written.extend(wrote.written);
        }
    }
    match k {
        Kind::ClaudeDesktop => done
            .notes
            .push("Quit and reopen Claude Desktop: it reads its servers when it starts.".into()),
        Kind::Cursor => done.notes.push(
            "Cursor asks once before it uses a new MCP server: say yes when it does.".into(),
        ),
        _ => {}
    }
    Ok(done)
}

/// A file that holds the token made the owner's alone (mode 600) when others could read it,
/// and the user told.
fn owner_only(path: &Path, done: &mut Done) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(m) = std::fs::metadata(path) else { return };
        if m.permissions().mode() & 0o077 != 0 {
            match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => done.notes.push(format!(
                    "{} holds the token now, so it was made readable by you alone.",
                    path.display()
                )),
                Err(e) => done.notes.push(format!(
                    "{} holds the token and others can read it ({e}): make it yours alone (chmod 600).",
                    path.display()
                )),
            }
        }
    }
}

/// Whether Codex's hooks are switched off in its `config.toml` (`[features] hooks = false`;
/// on by default).
fn codex_hooks_off(homes: &Homes) -> bool {
    safe::read_or_empty(&homes.codex.join("config.toml"))
        .ok()
        .and_then(|t| codex::parse(&t).ok())
        .and_then(|d| {
            d.get("features")?
                .as_table_like()?
                .get("hooks")?
                .as_bool()
        })
        == Some(false)
}

/// Remove `k`: Conduit's entry and Conduit's hooks, nothing else.
pub fn remove(k: Kind, homes: &Homes, backups: &Path) -> Result<Done, String> {
    precheck(k, homes)?;
    let mut done = Done::default();
    let mcp = homes.mcp_file(k);
    if let Some(hf) = homes.hooks_file(k) {
        let wrote = write_json(&hf, false, &|v| hooks::removal(k.layout(), v), backups)?;
        if k == Kind::Codex {
            let (before, after) = (json_of(&hf, &wrote.before)?, json_of(&hf, &wrote.after)?);
            let moves = trust_moves(homes, &before, &after);
            match write_text(
                &mcp,
                false,
                &|t| codex::change_trust(&codex::without_entry(t)?, &moves),
                backups,
            ) {
                Ok(w) => {
                    done.written.extend(wrote.written.clone());
                    done.written.extend(w.written);
                }
                Err(e) => {
                    put_back(&hf, &wrote);
                    return Err(format!("{e}; {} was put back as it was", hf.display()));
                }
            }
            return Ok(done);
        }
        done.written.extend(wrote.written);
    }
    let w = write_json(&mcp, k == Kind::ClaudeCode, &entry_removal, backups)
        .map_err(|e| after_some(&done, e))?;
    done.written.extend(w.written);
    Ok(done)
}

/// How Codex's trust entries follow `hooks.json` from `before` to `after`: Conduit's own that
/// left are dropped, and every other hook keeps its trust at its new place. A hook is followed
/// by its command and its order among the hooks of its event, which Conduit's change keeps.
fn trust_moves(homes: &Homes, before: &Value, after: &Value) -> codex::TrustChange {
    let file = homes.codex.join("hooks.json");
    let real = std::fs::canonicalize(&file).unwrap_or(file);
    let trust = safe::read_or_empty(&homes.codex.join("config.toml"))
        .ok()
        .and_then(|t| codex::parse(&t).ok())
        .map(|d| codex::trust(&d))
        .unwrap_or_default();
    // every handler of an event in order: (group, handler, ours)
    let places = |v: &Value, event: &str| -> Vec<(usize, usize, bool)> {
        v.pointer(&format!("/hooks/{event}"))
            .and_then(Value::as_array)
            .map(|groups| {
                groups
                    .iter()
                    .enumerate()
                    .flat_map(|(g, grp)| {
                        grp.get("hooks")
                            .and_then(Value::as_array)
                            .map(|hs| {
                                hs.iter()
                                    .enumerate()
                                    .map(|(h, x)| {
                                        let ours = x
                                            .get("command")
                                            .and_then(Value::as_str)
                                            .is_some_and(hooks::is_ours);
                                        (g, h, ours)
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut change = codex::TrustChange::default();
    for key in trust.keys() {
        let Some((f, event_snake, g, h)) = codex::split_key(key) else {
            continue;
        };
        if std::fs::canonicalize(f).unwrap_or_else(|_| PathBuf::from(f)) != real {
            continue;
        }
        let Some(event) = before
            .get("hooks")
            .and_then(Value::as_object)
            .and_then(|o| o.keys().find(|e| codex::snake(e) == event_snake))
        else {
            continue;
        };
        let was = places(before, event);
        let Some(i) = was.iter().position(|(pg, ph, _)| *pg == g && *ph == h) else {
            continue;
        };
        if was[i].2 {
            // Conduit's own: kept only where the very same hook still is
            let at = format!("/hooks/{event}/{g}/hooks/{h}");
            if before.pointer(&at).is_none() || before.pointer(&at) != after.pointer(&at) {
                change.drop.push(key.clone());
            }
            continue;
        }
        // the n-th of the others' hooks of this event stays the n-th
        let nth = was[..i].iter().filter(|x| !x.2).count();
        let now = places(after, event);
        if let Some((ng, nh, _)) = now.iter().filter(|x| !x.2).nth(nth) {
            if (*ng, *nh) != (g, h) {
                change.moves.push((
                    key.clone(),
                    format!("{f}:{event_snake}:{ng}:{nh}"),
                ));
            }
        }
    }
    change
}

// ---- routes ----

pub fn routes() -> Router {
    Router::new()
        .route("/", get(list_route))
        .route("/connect", post(connect_route))
        .route("/remove", post(remove_route))
        .route("/rules", get(rules_route).post(rules_write_route))
}

fn fail(e: impl std::fmt::Display) -> Json<Value> {
    Json(json!({ "ok": false, "error": e.to_string() }))
}

/// What Connect writes now; or why it cannot.
fn setup_now() -> Result<Setup, String> {
    let token = crate::server::ai::mcp::mcp_token()
        .ok_or("no token: it could not be kept (see Conduit's log)")?;
    Ok(Setup {
        url: format!("http://localhost:{}/mcp", crate::server::port()),
        token,
        helper: helper_path()?,
    })
}

async fn list_route() -> Json<Value> {
    let homes = match Homes::from_env() {
        Ok(h) => h,
        Err(e) => return fail(e),
    };
    // the page shows every client even when Conduit's program is where it cannot be named
    let (setup, problem) = match setup_now() {
        Ok(s) => (s, None),
        Err(e) => (
            Setup {
                url: format!("http://localhost:{}/mcp", crate::server::port()),
                token: crate::server::ai::mcp::mcp_token().unwrap_or_default(),
                helper: std::env::current_exe().unwrap_or_default(),
            },
            Some(e),
        ),
    };
    let helper = setup.helper.display().to_string();
    let r = tokio::task::spawn_blocking(move || {
        ALL.iter()
            .map(|k| state(*k, &homes, &setup))
            .collect::<Vec<_>>()
    })
    .await;
    match r {
        Ok(clients) => Json(json!({
            "ok": true,
            "value": {
                "clients": clients,
                "problem": problem,
                "home": std::env::var("HOME").ok(),
                "helper": helper,
            }
        })),
        Err(e) => fail(format!("the files could not be read ({e})")),
    }
}

#[derive(Deserialize)]
struct ClientBody {
    client: String,
}

async fn connect_route(Json(b): Json<ClientBody>) -> Json<Value> {
    let k = match Kind::parse(&b.client) {
        Ok(k) => k,
        Err(e) => return fail(e),
    };
    let (homes, setup) = match Homes::from_env().and_then(|h| Ok((h, setup_now()?))) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    // Codex's hook list, asked on this runtime from the blocking write (it waits on a process)
    let rt = tokio::runtime::Handle::current();
    let codex_home = homes.codex.clone();
    let path = crate::server::operate::commands::login_path().await;
    let done = {
        let (homes, setup) = (homes.clone(), setup.clone());
        tokio::task::spawn_blocking(move || {
            connect(k, &homes, &setup, &backups(), &|| {
                rt.block_on(codex_hook_list(&codex_home, &path))
            })
        })
        .await
    };
    finish(k, "connected", done, homes, setup).await
}

async fn remove_route(Json(b): Json<ClientBody>) -> Json<Value> {
    let k = match Kind::parse(&b.client) {
        Ok(k) => k,
        Err(e) => return fail(e),
    };
    let homes = match Homes::from_env() {
        Ok(h) => h,
        Err(e) => return fail(e),
    };
    let done = {
        let homes = homes.clone();
        tokio::task::spawn_blocking(move || remove(k, &homes, &backups())).await
    };
    let setup = setup_now().unwrap_or(Setup {
        url: String::new(),
        token: String::new(),
        helper: PathBuf::new(),
    });
    finish(k, "removed from", done, homes, setup).await
}

async fn finish(
    k: Kind,
    did: &str,
    done: Result<Result<Done, String>, tokio::task::JoinError>,
    homes: Homes,
    setup: Setup,
) -> Json<Value> {
    match done {
        Ok(Ok(d)) => {
            eprintln!(
                "ai panel: {did} {} ({} file(s) written)",
                k.name(),
                d.written.len()
            );
            crate::server::ai::panel::changed("clients");
            let now = tokio::task::spawn_blocking(move || state(k, &homes, &setup))
                .await
                .ok();
            Json(json!({ "ok": true, "value": { "done": d, "state": now } }))
        }
        Ok(Err(e)) => {
            eprintln!("ai panel: {} not {did}: {e}", k.name());
            fail(e)
        }
        Err(e) => fail(format!("the change could not be made ({e})")),
    }
}

/// Codex's hook list: `codex app-server` asked `hooks/list` (each hook's key, command and
/// hash), the program then stopped. None when Codex is not there or does not answer in time.
pub async fn codex_hook_list(codex_home: &Path, path: &str) -> Option<HookList> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut cmd = tokio::process::Command::new("codex");
    cmd.arg("app-server")
        .env("PATH", path)
        .env("CODEX_HOME", codex_home)
        .current_dir(codex_home.parent().unwrap_or(Path::new("/")))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = cmd.spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let mut lines = BufReader::new(child.stdout.take()?).lines();
    let ask = async {
        let init = json!({ "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "conduit", "title": "Conduit", "version": env!("CARGO_PKG_VERSION") } } });
        stdin.write_all(format!("{init}\n").as_bytes()).await.ok()?;
        loop {
            let line = lines.next_line().await.ok()??;
            let Ok(m) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if m["id"] == 1 {
                let next = format!(
                    "{}\n{}\n",
                    json!({ "method": "initialized" }),
                    json!({ "id": 2, "method": "hooks/list", "params": {} })
                );
                stdin.write_all(next.as_bytes()).await.ok()?;
            } else if m["id"] == 2 {
                return Some(m);
            }
        }
    };
    let answer = tokio::time::timeout(std::time::Duration::from_secs(30), ask).await;
    let _ = child.kill().await;
    let m = answer.ok()??;
    let mut out = vec![];
    for scope in m.pointer("/result/data")?.as_array()? {
        for h in scope.get("hooks").and_then(Value::as_array).into_iter().flatten() {
            if let (Some(key), Some(cmd), Some(hash)) = (
                h["key"].as_str(),
                h["command"].as_str(),
                h["currentHash"].as_str(),
            ) {
                if h["source"] == "user" {
                    out.push((key.to_string(), cmd.to_string(), hash.to_string()));
                }
            }
        }
    }
    Some(out)
}

#[derive(Deserialize)]
struct RulesQuery {
    client: String,
    project: Option<String>,
}

fn rules_file(client: &str, project: Option<&str>) -> Result<PathBuf, String> {
    let project = super::claude::project_of(project)?
        .ok_or("pick a project folder first: the rules file belongs to a project")?;
    rules::file_for(client, &project)
        .ok_or_else(|| "this client reads no rules file from a project folder".to_string())
}

async fn rules_route(Query(q): Query<RulesQuery>) -> Json<Value> {
    match rules_file(&q.client, q.project.as_deref()) {
        Ok(path) => Json(json!({
            "ok": true,
            "value": tokio::task::spawn_blocking(move || rules::state(&path)).await.ok(),
        })),
        Err(e) => fail(e),
    }
}

#[derive(Deserialize)]
struct RulesBody {
    client: String,
    project: Option<String>,
    /// true: add the block; false: take it out
    add: bool,
}

async fn rules_write_route(Json(b): Json<RulesBody>) -> Json<Value> {
    let path = match rules_file(&b.client, b.project.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let add = b.add;
    let r = tokio::task::spawn_blocking(move || write_rules(&path, add, &backups()).map(|w| (w, rules::state(&path)))).await;
    match r {
        Ok(Ok((written, state))) => {
            crate::server::ai::panel::changed("clients");
            Json(json!({ "ok": true, "value": { "written": written, "state": state } }))
        }
        Ok(Err(e)) => fail(e),
        Err(e) => fail(format!("the change could not be made ({e})")),
    }
}

/// Add the block to the rules file at `path`, or take it out (the file going when nothing but
/// Conduit's is left in it). A new file is readable by all, as a project's files are.
pub fn write_rules(path: &Path, add: bool, backups: &Path) -> Result<Option<Written>, String> {
    let shown = path.display().to_string();
    let text = readable(path)?;
    let existed = path.exists();
    if add {
        rules::added(path, &text).map_err(|e| format!("{shown}: {e}"))?;
        let w = write_text(
            path,
            false,
            &|t| rules::added(path, t).map_err(|e| format!("{shown}: {e}")),
            backups,
        )?
        .written;
        #[cfg(unix)]
        if !existed && w.is_some() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
        }
        return Ok(w);
    }
    match rules::removed(path, &text).map_err(|e| format!("{shown}: {e}"))? {
        Some(_) => write_text(
            path,
            false,
            &|t| {
                rules::removed(path, t)
                    .map_err(|e| format!("{shown}: {e}"))?
                    .ok_or_else(|| format!("{shown} changed meanwhile: try again"))
            },
            backups,
        )
        .map(|w| w.written),
        // only Conduit's was in it: the file goes, a copy kept
        None => {
            let turn = safe::turn(path);
            let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
            no_links(path)?;
            if safe::read_or_empty(path)? != text {
                return Err(format!("{shown} changed meanwhile: try again"));
            }
            let backup = safe::back_up(path, &text, backups)?;
            std::fs::remove_file(path)
                .map_err(|e| format!("{shown} could not be removed ({e})"))?;
            eprintln!("ai panel: removed {shown} (only Conduit's block was in it)");
            Ok(Some(Written {
                path: shown,
                backup: Some(backup.display().to_string()),
                created: false,
            }))
        }
    }
}
