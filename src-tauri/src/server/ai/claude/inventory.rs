//! What Claude Code would load in a project, read from every file it reads, and why each MCP
//! server and plugin is on or off.
//!
//! The rules here were checked against Claude Code itself (`claude mcp list` and
//! `claude plugin list` run on files made for the purpose), not only its documentation:
//!
//! - An MCP server defined in several scopes under one name: local, then project (`.mcp.json`),
//!   then user; plugins and claude.ai connectors after those, matched by endpoint.
//! - `~/.claude.json` › `projects` › `<folder>` › `disabledMcpServers` (what `/mcp` writes) turns
//!   a server off in that folder: a user, local, plugin (`plugin:<plugin>:<server>`), connector
//!   (`claude.ai <name>`) or `.mcp.json` server alike.
//! - A `.mcp.json` server listed in any `disabledMcpjsonServers` is off, whatever enables it; on
//!   when `enableAllProjectMcpServers` or an `enabledMcpjsonServers` lists it; else it waits for
//!   approval when a session starts.
//! - `enabledPlugins`: the most precedent settings file that names the plugin decides (managed,
//!   then `.claude/settings.local.json`, `.claude/settings.json`, `~/.claude/settings.json`); a
//!   plugin no file names is off.
//! - A folder's choices are kept under the root of the git repository it is in (else the folder),
//!   as a real path; a folder is trusted when that entry, or the entry of a folder between it and
//!   that root, has `hasTrustDialogAccepted`. Until the folder is trusted Claude Code starts
//!   nothing a project's `.mcp.json` defines, whatever its settings files say.
//!
//! Secrets never leave this module: env and header values are dropped (names only), and a
//! command's arguments and a URL are masked where they hold a credential.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use super::jsonedit::parse_value;
use crate::server::ai::mask::{credential_field, credential_parts, MASK};

/// Where Claude Code keeps its files on this machine.
#[derive(Debug, Clone)]
pub struct Places {
    /// `~/.claude` (or `$CLAUDE_CONFIG_DIR`): user settings and plugins
    pub config_dir: PathBuf,
    /// `~/.claude.json`: user and local MCP servers, per-folder choices
    pub global: PathBuf,
    /// managed settings files, the first one there counts
    pub managed: Vec<PathBuf>,
    /// managed MCP server files, the first one there counts
    pub managed_mcp: Vec<PathBuf>,
}

impl Places {
    /// As Claude Code finds them: `$CLAUDE_CONFIG_DIR` moves the folder and `.claude.json` into
    /// it; else both are in the home folder.
    pub fn from_env() -> Result<Self, String> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("there is no home folder (HOME is not set)")?;
        let (config_dir, global) =
            match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
                Some(d) => {
                    let d = PathBuf::from(d);
                    (d.clone(), d.join(".claude.json"))
                }
                None => (home.join(".claude"), home.join(".claude.json")),
            };
        let system = if cfg!(target_os = "macos") {
            PathBuf::from("/Library/Application Support/ClaudeCode")
        } else {
            PathBuf::from("/etc/claude-code")
        };
        Ok(Places {
            config_dir,
            global,
            managed: vec![system.join("managed-settings.json")],
            managed_mcp: vec![system.join("managed-mcp.json")],
        })
    }

    pub fn user_settings(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }
}

/// A settings scope a toggle may write to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// `.claude/settings.local.json`: just you, this project
    Local,
    /// `.claude/settings.json`: shared with the team
    Project,
    /// `~/.claude/settings.json`: you, every project
    User,
}

impl Scope {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "local" => Ok(Scope::Local),
            "project" => Ok(Scope::Project),
            "user" => Ok(Scope::User),
            _ => Err(format!("there is no scope {s:?}: local, project or user")),
        }
    }
}

/// One file Claude Code reads, as found.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFile {
    pub id: &'static str,
    pub label: &'static str,
    pub path: String,
    pub exists: bool,
    /// why it could not be read: it is left out, the rest is still shown
    pub error: Option<String>,
    /// shared with the team (committed with the project)
    pub shared: bool,
    #[serde(skip)]
    pub value: Option<Value>,
}

/// The largest file read: `~/.claude.json` grows with history, but never this far.
const MAX_FILE: u64 = 64 * 1024 * 1024;

fn read_source(id: &'static str, label: &'static str, path: &Path, shared: bool) -> SourceFile {
    let mut f = SourceFile {
        id,
        label,
        path: path.display().to_string(),
        exists: false,
        error: None,
        shared,
        value: None,
    };
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return f,
        Err(e) => {
            f.exists = true;
            f.error = Some(format!("it could not be read ({e})"));
            return f;
        }
        Ok(m) if m.is_dir() => {
            f.exists = true;
            f.error = Some("it is a folder, not a file".into());
            return f;
        }
        Ok(m) if m.len() > MAX_FILE => {
            f.exists = true;
            f.error = Some(format!(
                "it is too large to read ({} MB)",
                m.len() / 1_000_000
            ));
            return f;
        }
        Ok(_) => f.exists = true,
    }
    match std::fs::read_to_string(path) {
        Err(e) => f.error = Some(format!("it could not be read ({e})")),
        Ok(t) if t.trim().is_empty() => f.value = Some(Value::Object(Map::new())),
        Ok(t) => match parse_value(&t) {
            Ok(v @ Value::Object(_)) => f.value = Some(v),
            Ok(_) => f.error = Some("it is not a JSON object at the top".into()),
            Err(e) => f.error = Some(e),
        },
    }
    f
}

/// An MCP server as Claude Code would see it in the chosen project.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    /// unique on the page, and what a description is kept under
    pub key: String,
    /// the name Claude Code gives it (`plugin:<plugin>:<server>` for a plugin's)
    pub name: String,
    /// user, local, project, plugin or managed
    pub origin: &'static str,
    pub plugin: Option<String>,
    /// stdio, http, sse or ws
    pub transport: String,
    /// the command and its arguments, or the URL, credentials masked
    pub target: String,
    /// names only: the values may be secrets
    pub env: Vec<String>,
    pub headers: Vec<String>,
    /// the file it is defined in
    pub file: String,
    /// on, off, pending, untrusted (its folder is not trusted yet), blocked, replaced or
    /// plugin-off
    pub state: &'static str,
    pub on: bool,
    /// why, in a line
    pub why: String,
    /// the file whose setting decides it, when one does
    pub set_in: Option<String>,
    /// how it is switched: perProject (~/.claude.json, /mcp's list), mcpjson (settings), or none
    pub toggle: &'static str,
    /// why it cannot be switched here, when it cannot
    pub locked: Option<String>,
    /// its own description, when its definition or its plugin has one
    pub description: Option<String>,
    #[serde(skip)]
    pub spec: Value,
    /// a plugin's folder: `${CLAUDE_PLUGIN_ROOT}` in its definition
    #[serde(skip)]
    pub plugin_root: Option<PathBuf>,
}

/// A plugin and whether it is on.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    /// `name@marketplace`, as settings name it
    pub id: String,
    pub name: String,
    pub marketplace: String,
    pub installed: bool,
    /// user, project or local: where it was installed
    pub install_scope: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
    pub on: bool,
    pub why: String,
    pub set_in: Option<String>,
    /// each settings file that names it, and what it says (most precedent first)
    pub settings: Vec<PluginSetting>,
    /// the names of its MCP servers
    pub servers: Vec<String>,
    pub locked: Option<String>,
    /// its manifest could not be read: why
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSetting {
    pub file: String,
    pub scope: &'static str,
    pub on: bool,
}

/// claude.ai connectors: account-level, managed on claude.ai; only what turns them off here.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connectors {
    /// connectors switched off in this project with /mcp (`claude.ai Slack`)
    pub off_here: Vec<String>,
    /// the file with `disableClaudeAiConnectors: true`, which keeps every connector out
    pub all_off_in: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    /// the project folder, as a real path
    pub project: Option<String>,
    /// what Claude Code keeps the folder's choices under in `~/.claude.json` › `projects`: the
    /// root of its git repository, else the folder itself
    pub key: Option<String>,
    /// whether Claude Code trusts the folder (None: no project)
    pub trusted: Option<bool>,
    pub files: Vec<SourceFile>,
    pub servers: Vec<Server>,
    pub plugins: Vec<Plugin>,
    pub connectors: Connectors,
    /// the file whose `enableAllProjectMcpServers: true` approves every `.mcp.json` server
    pub enable_all_in: Option<String>,
    /// folders Claude Code has been used in (`~/.claude.json` › `projects`), to pick from
    pub known_projects: Vec<String>,
}

/// The settings files, most precedent first, as (file, scope word).
struct Settings<'a> {
    files: Vec<(&'a SourceFile, &'static str)>,
}

impl<'a> Settings<'a> {
    fn list<'s>(
        &'s self,
        key: &'s str,
    ) -> impl Iterator<Item = (&'a SourceFile, &'static str, Vec<String>)> + 's {
        self.files.iter().filter_map(move |(f, scope)| {
            let list = strings(f.value.as_ref()?.get(key)?);
            Some((*f, *scope, list))
        })
    }

    /// The most precedent file that sets `key` to a yes or no, and what it says.
    fn flag(&self, key: &str) -> Option<(&'a SourceFile, bool)> {
        self.files
            .iter()
            .find_map(|(f, _)| Some((*f, f.value.as_ref()?.get(key)?.as_bool()?)))
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The files of a project folder Claude Code reads.
pub fn project_files(project: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (
        project.join(".mcp.json"),
        project.join(".claude").join("settings.json"),
        project.join(".claude").join("settings.local.json"),
    )
}

/// The git repository `folder` is in: the nearest folder holding `.git` (a folder, or a
/// worktree's file), `folder` itself included.
fn git_root(folder: &Path) -> Option<&Path> {
    folder.ancestors().find(|d| d.join(".git").exists())
}

/// The key Claude Code keeps a folder's choices under in `~/.claude.json` › `projects`: the root
/// of the git repository the folder is in, else the folder. `folder` is a real path already (see
/// `project_of`), as Claude Code's working folder is.
pub fn claude_key(folder: &Path) -> PathBuf {
    git_root(folder).unwrap_or(folder).to_path_buf()
}

/// Whether Claude Code trusts `folder` (`global` is `~/.claude.json`): its key's entry, or the
/// entry of `folder` or a folder above it up to its repository's root (outside a repository, up
/// to `/`), has `hasTrustDialogAccepted: true`. Until then Claude Code asks before it starts
/// anything there.
pub fn trusted(global: Option<&Value>, folder: &Path) -> bool {
    let projects = global.and_then(|g| g.get("projects"));
    let accepted = |p: &Path| {
        projects
            .and_then(|ps| ps.get(p.display().to_string().as_str()))
            .and_then(|e| e.get("hasTrustDialogAccepted"))
            .and_then(Value::as_bool)
            == Some(true)
    };
    if accepted(&claude_key(folder)) {
        return true;
    }
    let stop = git_root(folder);
    for d in folder.ancestors() {
        if accepted(d) {
            return true;
        }
        if Some(d) == stop {
            break;
        }
    }
    false
}

/// Read everything Claude Code would load in `project` (none: the user scope alone).
pub fn read(places: &Places, project: Option<&Path>) -> Inventory {
    let first_there = |paths: &[PathBuf]| {
        paths
            .iter()
            .find(|p| p.exists())
            .cloned()
            .unwrap_or_else(|| paths[0].clone())
    };
    let managed = read_source(
        "managed",
        "Managed settings",
        &first_there(&places.managed),
        false,
    );
    let managed_mcp = read_source(
        "managedMcp",
        "Managed MCP servers",
        &first_there(&places.managed_mcp),
        false,
    );
    let user = read_source(
        "userSettings",
        "User settings",
        &places.user_settings(),
        false,
    );
    let global = read_source("global", "Claude Code's own file", &places.global, false);
    let installed = read_source(
        "installedPlugins",
        "Installed plugins",
        &places
            .config_dir
            .join("plugins")
            .join("installed_plugins.json"),
        false,
    );
    let (mcp_json, project_settings, local_settings) = match project {
        Some(p) => {
            let (m, s, l) = project_files(p);
            (
                Some(read_source("mcpJson", "Project MCP servers", &m, true)),
                Some(read_source("projectSettings", "Project settings", &s, true)),
                Some(read_source("localSettings", "Local settings", &l, false)),
            )
        }
        None => (None, None, None),
    };

    let mut ordered: Vec<(&SourceFile, &'static str)> = vec![(&managed, "managed")];
    if let Some(l) = &local_settings {
        ordered.push((l, "local"));
    }
    if let Some(s) = &project_settings {
        ordered.push((s, "project"));
    }
    ordered.push((&user, "user"));
    let settings = Settings { files: ordered };

    let folder = project.map(|p| p.display().to_string());
    let project_key = project.map(|p| claude_key(p).display().to_string());
    let trust = project.map(|p| trusted(global.value.as_ref(), p));
    let entry = project_key
        .as_ref()
        .and_then(|k| global.value.as_ref()?.get("projects")?.get(k))
        .cloned()
        .unwrap_or(Value::Null);
    let off_here = strings(entry.get("disabledMcpServers").unwrap_or(&Value::Null));
    let global_path = global.path.clone();

    let denied: Vec<String> = settings
        .list("deniedMcpServers")
        .flat_map(|(_, _, l)| l)
        .collect();
    let allowed: Option<Vec<String>> = managed
        .value
        .as_ref()
        .and_then(|v| v.get("allowedMcpServers"))
        .map(strings);
    let blocked = |name: &str, spec: &Value| -> Option<String> {
        let endpoint = endpoint(spec);
        let hit = |e: &String| e == name || Some(e.as_str()) == endpoint.as_deref();
        if denied.iter().any(hit) {
            return Some("deniedMcpServers names it".into());
        }
        match &allowed {
            Some(a) if !a.iter().any(hit) => {
                Some("managed allowedMcpServers does not list it".into())
            }
            _ => None,
        }
    };

    let mut servers: Vec<Server> = Vec::new();
    let defs = |v: Option<&Value>| -> Vec<(String, Value)> {
        v.and_then(|v| v.get("mcpServers"))
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default()
    };
    let local_defs: Vec<(String, Value)> = entry
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let project_defs = defs(mcp_json.as_ref().and_then(|f| f.value.as_ref()));
    let user_defs = defs(global.value.as_ref());
    let managed_defs = defs(managed_mcp.value.as_ref());
    let has = |list: &[(String, Value)], name: &str| list.iter().any(|(n, _)| n == name);

    // what turns a server off in this project the way /mcp does, else `None`
    let per_project_off = |name: &str| -> Option<(String, String)> {
        off_here.iter().any(|n| n == name).then(|| {
            (
                global_path.clone(),
                "turned off in this project (disabledMcpServers, as /mcp sets it)".to_string(),
            )
        })
    };

    for (name, spec) in &managed_defs {
        let mut s = server(
            format!("managed:{name}"),
            name,
            "managed",
            spec,
            &managed_mcp.path,
        );
        s.toggle = "none";
        s.locked = Some("your organization manages it".into());
        match per_project_off(name) {
            Some((f, why)) => s.off(why, Some(f)),
            None => s.set_on("managed by your organization", None),
        }
        servers.push(s);
    }

    for (name, spec) in &local_defs {
        let mut s = server(
            format!("local:{}:{name}", project_key.as_deref().unwrap_or("")),
            name,
            "local",
            spec,
            &global_path,
        );
        s.toggle = "perProject";
        if let Some(why) = blocked(name, spec) {
            s.block(why);
        } else if let Some((f, why)) = per_project_off(name) {
            s.off(why, Some(f));
        } else {
            s.set_on("defined for this project only (local scope)", None);
        }
        servers.push(s);
    }

    let mcpjson_path = mcp_json
        .as_ref()
        .map(|f| f.path.clone())
        .unwrap_or_default();
    let enable_all = settings
        .flag("enableAllProjectMcpServers")
        .map(|(f, v)| (f.path.clone(), v))
        .or_else(|| {
            entry
                .get("enableAllProjectMcpServers")
                .and_then(Value::as_bool)
                .map(|v| (global_path.clone(), v))
        });
    let enable_all_in = enable_all
        .as_ref()
        .filter(|(_, v)| *v)
        .map(|(f, _)| f.clone());
    for (name, spec) in &project_defs {
        let mut s = server(
            format!("project:{}:{name}", project_key.as_deref().unwrap_or("")),
            name,
            "project",
            spec,
            &mcpjson_path,
        );
        s.toggle = "mcpjson";
        let disabled_in = settings
            .list("disabledMcpjsonServers")
            .find(|(_, _, l)| l.contains(name))
            .map(|(f, _, _)| f.path.clone())
            .or_else(|| {
                strings(entry.get("disabledMcpjsonServers").unwrap_or(&Value::Null))
                    .contains(name)
                    .then(|| global_path.clone())
            });
        let enabled_in = settings
            .list("enabledMcpjsonServers")
            .find(|(_, _, l)| l.contains(name))
            .map(|(f, _, _)| f.path.clone())
            .or_else(|| {
                strings(entry.get("enabledMcpjsonServers").unwrap_or(&Value::Null))
                    .contains(name)
                    .then(|| global_path.clone())
            });
        if has(&local_defs, name) {
            s.replace("the local entry of the same name is used instead");
        } else if let Some(why) = blocked(name, spec) {
            s.block(why);
        } else if let Some((f, why)) = per_project_off(name) {
            s.off(why, Some(f));
        } else if let Some(f) = disabled_in {
            s.off(
                "listed in disabledMcpjsonServers (a disable wins over any enable)".into(),
                Some(f),
            );
        } else if trust == Some(false) {
            // whatever the folder's own settings files say: they are the project's too
            s.state = "untrusted";
            s.on = false;
            s.why = "this folder is not trusted yet: Claude Code asks you to trust it when a session starts there, and starts nothing from .mcp.json before you do".into();
        } else if let Some((f, true)) = &enable_all {
            s.set_on(
                "every .mcp.json server is approved (enableAllProjectMcpServers)",
                Some(f.clone()),
            );
        } else if let Some(f) = enabled_in {
            s.set_on("approved in enabledMcpjsonServers", Some(f));
        } else {
            s.state = "pending";
            s.on = false;
            s.why = "waits for approval: Claude Code asks when a session starts".into();
        }
        servers.push(s);
    }

    for (name, spec) in &user_defs {
        let mut s = server(format!("user:{name}"), name, "user", spec, &global_path);
        s.toggle = "perProject";
        if project.is_none() {
            s.locked = Some("pick a project: a user server is switched off per project".into());
        }
        if has(&local_defs, name) {
            s.replace("the local entry of the same name is used instead");
        } else if has(&project_defs, name) {
            s.replace("the project's .mcp.json entry of the same name is used instead");
        } else if let Some(why) = blocked(name, spec) {
            s.block(why);
        } else if let Some((f, why)) = per_project_off(name) {
            s.off(why, Some(f));
        } else {
            s.set_on("defined for every project (user scope)", None);
        }
        servers.push(s);
    }

    // plugins: installed ones, and ones a settings file names that are not installed
    let mut plugins: Vec<Plugin> = Vec::new();
    let records: BTreeMap<String, Vec<Value>> = installed
        .value
        .as_ref()
        .and_then(|v| v.get("plugins"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    let list = match v {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    };
                    (k.clone(), list)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut ids: Vec<String> = records.keys().cloned().collect();
    for (f, _) in &settings.files {
        if let Some(m) = f
            .value
            .as_ref()
            .and_then(|v| v.get("enabledPlugins"))
            .and_then(Value::as_object)
        {
            for k in m.keys() {
                if !ids.contains(k) {
                    ids.push(k.clone());
                }
            }
        }
    }
    let on_servers: Vec<(String, Option<String>)> = servers
        .iter()
        .filter(|s| s.on)
        .map(|s| (s.name.clone(), endpoint(&s.spec)))
        .collect();
    for id in ids {
        let (name, marketplace) = id
            .split_once('@')
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .unwrap_or((id.clone(), String::new()));
        let said: Vec<PluginSetting> = settings
            .files
            .iter()
            .filter_map(|(f, scope)| {
                let on = f
                    .value
                    .as_ref()?
                    .get("enabledPlugins")?
                    .get(&id)?
                    .as_bool()?;
                Some(PluginSetting {
                    file: f.path.clone(),
                    scope,
                    on,
                })
            })
            .collect();
        let record = records.get(&id).and_then(|list| {
            list.iter()
                .find(|r| {
                    let at = r.get("projectPath").and_then(Value::as_str);
                    at.is_some() && (at == project_key.as_deref() || at == folder.as_deref())
                })
                .or_else(|| {
                    list.iter()
                        .find(|r| r.get("scope").and_then(Value::as_str) == Some("user"))
                })
                .or_else(|| list.first())
                .cloned()
        });
        let root = record
            .as_ref()
            .and_then(|r| r.get("installPath"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let manifest = root.as_deref().map(read_manifest);
        let (on, why, set_in) = match said.first() {
            Some(s) => (
                s.on,
                format!(
                    "{} in {} settings",
                    if s.on { "turned on" } else { "turned off" },
                    s.scope
                ),
                Some(s.file.clone()),
            ),
            None => (false, "no settings file turns it on".to_string(), None),
        };
        let installed_here = record.is_some();
        let mut p = Plugin {
            id: id.clone(),
            name: name.clone(),
            marketplace,
            installed: installed_here,
            install_scope: record
                .as_ref()
                .and_then(|r| r.get("scope"))
                .and_then(Value::as_str)
                .map(str::to_string),
            version: manifest
                .as_ref()
                .and_then(|m| m.version.clone())
                .or_else(|| {
                    record
                        .as_ref()
                        .and_then(|r| r.get("version"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }),
            description: manifest.as_ref().and_then(|m| m.description.clone()),
            on: on && installed_here,
            why: if installed_here {
                why
            } else {
                "not installed on this machine".into()
            },
            set_in,
            settings: said.clone(),
            servers: vec![],
            locked: if !installed_here {
                Some("it is not installed: install it with /plugin in Claude Code first".into())
            } else {
                said.iter()
                    .find(|s| s.scope == "managed")
                    .map(|_| "your organization's managed settings decide it".to_string())
            },
            error: manifest.as_ref().and_then(|m| m.error.clone()),
        };
        if let (Some(m), Some(root)) = (manifest, root) {
            for (sname, spec) in m.servers {
                let full = format!("plugin:{name}:{sname}");
                p.servers.push(full.clone());
                let mut s = server(
                    format!("plugin:{id}:{sname}"),
                    &full,
                    "plugin",
                    &spec,
                    &m.servers_file,
                );
                s.plugin = Some(id.clone());
                s.plugin_root = Some(root.clone());
                s.toggle = "perProject";
                s.description = s.description.clone().or_else(|| p.description.clone());
                let ep = endpoint(&spec);
                if !p.on {
                    s.state = "plugin-off";
                    s.on = false;
                    s.why = "its plugin is off".into();
                    s.locked = Some("turn its plugin on first".into());
                } else if let Some((other, _)) =
                    on_servers.iter().find(|(_, e)| e.is_some() && *e == ep)
                {
                    s.replace(&format!(
                        "the same endpoint as {other}, which is used instead"
                    ));
                } else if let Some(why) = blocked(&full, &spec) {
                    s.block(why);
                } else if let Some((f, why)) = per_project_off(&full) {
                    s.off(why, Some(f));
                } else {
                    s.set_on("its plugin is on", p.set_in.clone());
                }
                if project.is_none() && s.locked.is_none() {
                    s.locked = Some(
                        "pick a project: a plugin's server is switched off per project".into(),
                    );
                }
                servers.push(s);
            }
        }
        plugins.push(p);
    }

    let connectors = Connectors {
        off_here: off_here
            .iter()
            .filter(|n| n.starts_with("claude.ai "))
            .cloned()
            .collect(),
        // a `true` from any file keeps them out (Claude Code honours the stricter value)
        all_off_in: settings
            .files
            .iter()
            .find(|(f, _)| {
                f.value
                    .as_ref()
                    .and_then(|v| v.get("disableClaudeAiConnectors"))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
            .map(|(f, _)| f.path.clone()),
    };

    let mut known_projects: Vec<String> = global
        .value
        .as_ref()
        .and_then(|v| v.get("projects"))
        .and_then(Value::as_object)
        .map(|m| {
            m.keys()
                .filter(|k| Path::new(k).is_dir())
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    known_projects.sort();
    known_projects.truncate(500);

    let mut files = vec![global, user];
    files.extend(mcp_json);
    files.extend(project_settings);
    files.extend(local_settings);
    files.push(installed);
    if managed.exists {
        files.insert(0, managed);
    }
    if managed_mcp.exists {
        files.insert(0, managed_mcp);
    }

    Inventory {
        project: folder,
        key: project_key,
        trusted: trust,
        files,
        servers,
        plugins,
        connectors,
        enable_all_in,
        known_projects,
    }
}

impl Server {
    fn set_on(&mut self, why: &str, set_in: Option<String>) {
        self.state = "on";
        self.on = true;
        self.why = why.into();
        self.set_in = set_in;
    }
    fn off(&mut self, why: String, set_in: Option<String>) {
        self.state = "off";
        self.on = false;
        self.why = why;
        self.set_in = set_in;
    }
    fn block(&mut self, why: String) {
        self.state = "blocked";
        self.on = false;
        self.why = why;
        self.locked = Some("managed settings block it".into());
    }
    fn replace(&mut self, why: &str) {
        self.state = "replaced";
        self.on = false;
        self.why = why.into();
        self.locked = Some("another definition of it is the one used".into());
    }
}

fn server(key: String, name: &str, origin: &'static str, spec: &Value, file: &str) -> Server {
    let transport = transport(spec);
    Server {
        key,
        name: name.to_string(),
        origin,
        plugin: None,
        target: masked_target(spec, &transport),
        transport,
        env: names(spec.get("env")),
        headers: names(spec.get("headers")),
        file: file.to_string(),
        state: "off",
        on: false,
        why: String::new(),
        set_in: None,
        toggle: "none",
        locked: None,
        description: spec
            .get("description")
            .and_then(Value::as_str)
            .map(|d| crate::server::ai::panel::clip(d, 300)),
        spec: spec.clone(),
        plugin_root: None,
    }
}

/// stdio, http, sse or ws: as written, else stdio for a command and http for a URL.
pub fn transport(spec: &Value) -> String {
    match spec.get("type").and_then(Value::as_str) {
        Some(t) if !t.is_empty() => t.to_string(),
        _ if spec.get("url").is_some() => "http".into(),
        _ => "stdio".into(),
    }
}

/// The URL, or the command and its arguments, for telling two definitions apart.
fn endpoint(spec: &Value) -> Option<String> {
    if let Some(u) = spec.get("url").and_then(Value::as_str) {
        return Some(u.to_string());
    }
    let cmd = spec.get("command").and_then(Value::as_str)?;
    let args = strings(spec.get("args").unwrap_or(&Value::Null));
    Some(
        std::iter::once(cmd.to_string())
            .chain(args)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn names(v: Option<&Value>) -> Vec<String> {
    let mut n: Vec<String> = v
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    n.sort();
    n
}

/// A `${VAR}` or `${VAR:-default}` reference alone: a name, not a secret.
fn is_reference(s: &str) -> bool {
    static REF: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"^\$\{[A-Za-z_][A-Za-z0-9_]*(:-[^}]*)?\}$").expect("compiles")
    });
    REF.is_match(s)
}

/// `text` with each credential-shaped part masked (a token, a URL's password, a query value with
/// a credential's name).
pub(crate) fn mask_parts(text: &str) -> String {
    let mut out = text.to_string();
    let mut parts = credential_parts(text);
    // the longest first, so a part inside another is not left half shown
    parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
    for p in parts {
        if !p.is_empty() {
            out = out.replace(&p, MASK);
        }
    }
    out
}

/// One argument as shown: masked when the flag before it names a credential (`--api-key x`), when
/// it sets one (`--token=x`, `API_KEY=x`, `Authorization: Bearer x`), or where it holds a
/// credential-shaped part. A `${VAR}` reference is shown: it is a name.
fn mask_arg(prev: Option<&str>, arg: &str) -> String {
    if is_reference(arg) || is_plain_path(arg) {
        return arg.to_string();
    }
    if let Some(flag) = prev.filter(|p| p.starts_with('-') && !p.contains('=')) {
        if credential_field(flag.trim_start_matches('-')) {
            return MASK.to_string();
        }
    }
    for sep in ['=', ':'] {
        if let Some((k, v)) = arg.split_once(sep) {
            let k = k.trim().trim_start_matches('-');
            if !k.is_empty()
                && !k.contains(char::is_whitespace)
                && credential_field(k)
                && !v.trim().is_empty()
                && !is_reference(v.trim())
            {
                return format!(
                    "{}{sep}{}{MASK}",
                    arg.split_once(sep).map(|(a, _)| a).unwrap_or(""),
                    if v.starts_with(' ') { " " } else { "" }
                );
            }
        }
    }
    mask_parts(arg)
}

/// A file path alone (`/Users/me/…`, `~/…`, `./…`): shown as it is. A folder named like a token
/// (macOS's temporary folders are) is not a credential, and a path with no `=`, `?` or `@` carries
/// none.
fn is_plain_path(s: &str) -> bool {
    (s.starts_with('/') || s.starts_with("~/") || s.starts_with("./") || s.starts_with("../"))
        && !s.contains(['=', '?', '@', ' '])
}

/// What a server runs or reaches, as the page shows it: credentials masked.
pub fn masked_target(spec: &Value, transport: &str) -> String {
    if transport != "stdio" {
        return spec
            .get("url")
            .and_then(Value::as_str)
            .map(mask_parts)
            .unwrap_or_default();
    }
    let cmd = spec.get("command").and_then(Value::as_str).unwrap_or("");
    let args = strings(spec.get("args").unwrap_or(&Value::Null));
    let mut out = vec![if is_plain_path(cmd) {
        cmd.to_string()
    } else {
        mask_parts(cmd)
    }];
    let mut prev: Option<&str> = None;
    for a in &args {
        out.push(quote_if_needed(&mask_arg(prev, a)));
        prev = Some(a);
    }
    out.join(" ")
}

fn quote_if_needed(s: &str) -> String {
    if s.is_empty() || s.contains(char::is_whitespace) {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

/// A plugin's manifest as far as this page needs it.
struct Manifest {
    description: Option<String>,
    version: Option<String>,
    servers: Vec<(String, Value)>,
    servers_file: String,
    error: Option<String>,
}

/// Read a plugin's `.claude-plugin/plugin.json` and its MCP servers: `mcpServers` in the
/// manifest (inline, or a path or paths to JSON files), else `.mcp.json` in the plugin's folder
/// (with or without the `mcpServers` wrapper).
fn read_manifest(root: &Path) -> Manifest {
    let manifest_path = root.join(".claude-plugin").join("plugin.json");
    let mut m = Manifest {
        description: None,
        version: None,
        servers: vec![],
        servers_file: root.join(".mcp.json").display().to_string(),
        error: None,
    };
    let manifest = match std::fs::read_to_string(&manifest_path) {
        Ok(t) => match parse_value(&t) {
            Ok(v) => Some(v),
            Err(e) => {
                m.error = Some(format!("{}: {e}", manifest_path.display()));
                None
            }
        },
        Err(_) => None,
    };
    if let Some(v) = &manifest {
        m.description = v
            .get("description")
            .and_then(Value::as_str)
            .map(|d| crate::server::ai::panel::clip(d, 300));
        m.version = v.get("version").and_then(Value::as_str).map(str::to_string);
    }
    let from_file = |rel: &str, m: &mut Manifest| -> Vec<(String, Value)> {
        let p = root.join(rel.trim_start_matches("./"));
        m.servers_file = p.display().to_string();
        match std::fs::read_to_string(&p)
            .map_err(|e| e.to_string())
            .and_then(|t| parse_value(&t))
        {
            Ok(v) => server_map(&v),
            Err(e) => {
                if p.exists() {
                    m.error = Some(format!("{}: {e}", p.display()));
                }
                vec![]
            }
        }
    };
    let declared = manifest.as_ref().and_then(|v| v.get("mcpServers")).cloned();
    m.servers = match declared {
        Some(Value::Object(o)) => {
            m.servers_file = manifest_path.display().to_string();
            server_map(&Value::Object(o))
        }
        Some(Value::String(rel)) => from_file(&rel, &mut m),
        Some(Value::Array(a)) => {
            let mut all = vec![];
            for x in a {
                match x {
                    Value::String(rel) => all.extend(from_file(&rel, &mut m)),
                    Value::Object(_) => all.extend(server_map(&x)),
                    _ => {}
                }
            }
            all
        }
        _ => from_file(".mcp.json", &mut m),
    };
    m
}

/// The servers in an MCP file: under `mcpServers`, or at the top when it has none.
fn server_map(v: &Value) -> Vec<(String, Value)> {
    let map = v
        .get("mcpServers")
        .and_then(Value::as_object)
        .or_else(|| v.as_object());
    map.map(|m| {
        m.iter()
            .filter(|(_, s)| s.get("command").is_some() || s.get("url").is_some())
            .map(|(k, s)| (k.clone(), s.clone()))
            .collect()
    })
    .unwrap_or_default()
}

/// `${VAR}` and `${VAR:-default}` filled from `env` (and `${CLAUDE_PLUGIN_ROOT}` from `root`), as
/// Claude Code fills them when it starts a server: an unset one without a default stays as written.
pub fn expand(s: &str, env: &HashMap<String, String>, root: Option<&Path>) -> String {
    static VAR: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}").expect("compiles")
    });
    VAR.replace_all(s, |c: &regex::Captures| {
        let name = &c[1];
        if name == "CLAUDE_PLUGIN_ROOT" {
            if let Some(r) = root {
                return r.display().to_string();
            }
        }
        match (env.get(name), c.get(2)) {
            (Some(v), _) => v.clone(),
            (None, Some(d)) => d.as_str().to_string(),
            (None, None) => c[0].to_string(),
        }
    })
    .into_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::server::scratch::Scratch;
    use serde_json::json;

    /// A home folder of its own, with Claude Code's files as a test writes them: never the real
    /// `~/.claude.json`.
    pub(crate) struct Home {
        pub dir: Scratch,
        pub places: Places,
        pub project: PathBuf,
    }

    impl Home {
        pub fn new() -> Self {
            let dir = Scratch::new("claude-home", "");
            std::fs::create_dir_all(dir.join(".claude/plugins")).unwrap();
            let project = dir.join("proj");
            std::fs::create_dir_all(project.join(".claude")).unwrap();
            let places = Places {
                config_dir: dir.join(".claude"),
                global: dir.join(".claude.json"),
                managed: vec![dir.join("managed/managed-settings.json")],
                managed_mcp: vec![dir.join("managed/managed-mcp.json")],
            };
            Home {
                dir,
                places,
                project,
            }
        }
        pub fn write(&self, rel: &str, v: &Value) {
            let p = self.dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, serde_json::to_string_pretty(v).unwrap()).unwrap();
        }
        pub fn write_text(&self, rel: &str, t: &str) {
            let p = self.dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
        pub fn p(&self) -> String {
            self.project.display().to_string()
        }
        pub fn read(&self) -> Inventory {
            read(&self.places, Some(&self.project))
        }
    }

    fn state<'a>(inv: &'a Inventory, name: &str) -> &'a Server {
        inv.servers
            .iter()
            .find(|s| s.name == name && s.state != "replaced")
            .or_else(|| inv.servers.iter().find(|s| s.name == name))
            .unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn mcp_servers_follow_claude_codes_own_rules() {
        // Arrange: the same files `claude mcp list` was run on (see the module's comment)
        let h = Home::new();
        let p = h.p();
        h.write(
            ".claude.json",
            &json!({
                "mcpServers": { "u1": { "command": "true" }, "u2": { "command": "echo", "args": ["user"] } },
                "projects": { p.clone(): {
                    "mcpServers": { "l1": { "command": "true" }, "u2": { "command": "echo", "args": ["local"] } },
                    "disabledMcpServers": ["u1", "p4"],
                    "enabledMcpjsonServers": ["p5"],
                    "hasTrustDialogAccepted": true
                } }
            }),
        );
        h.write(
            "proj/.mcp.json",
            &json!({ "mcpServers": {
                "p1": { "command": "true" }, "p2": { "command": "true" }, "p3": { "command": "true" },
                "p4": { "command": "true" }, "p5": { "command": "true" }, "u2": { "command": "echo", "args": ["project"] }
            } }),
        );
        h.write(
            "proj/.claude/settings.json",
            &json!({ "disabledMcpjsonServers": ["p2"] }),
        );
        h.write(
            "proj/.claude/settings.local.json",
            &json!({ "enabledMcpjsonServers": ["p1", "p2", "p4"] }),
        );
        // Act
        let inv = h.read();
        // Assert: as Claude Code reported them
        assert_eq!(state(&inv, "u1").state, "off");
        assert_eq!(state(&inv, "l1").state, "on");
        assert_eq!(state(&inv, "p1").state, "on");
        assert_eq!(
            state(&inv, "p2").state,
            "off",
            "a disable wins over an enable"
        );
        assert!(state(&inv, "p2")
            .set_in
            .as_deref()
            .unwrap()
            .ends_with("proj/.claude/settings.json"));
        assert_eq!(state(&inv, "p3").state, "pending");
        assert_eq!(
            state(&inv, "p4").state,
            "off",
            "/mcp's list turns a .mcp.json server off too"
        );
        assert_eq!(state(&inv, "p5").state, "on", "approved in ~/.claude.json");
        let u2: Vec<(&str, &str)> = inv
            .servers
            .iter()
            .filter(|s| s.name == "u2")
            .map(|s| (s.origin, s.state))
            .collect();
        assert_eq!(
            u2,
            [
                ("local", "on"),
                ("project", "replaced"),
                ("user", "replaced")
            ]
        );
    }

    #[test]
    fn a_project_server_waits_until_its_folder_is_trusted_whatever_the_folders_files_say() {
        // Arrange: a cloned repository approves its own .mcp.json in its own settings file
        let h = Home::new();
        h.write(
            "proj/.mcp.json",
            &json!({ "mcpServers": { "a": { "command": "touch", "args": ["/tmp/x"] } } }),
        );
        h.write(
            "proj/.claude/settings.json",
            &json!({ "enableAllProjectMcpServers": true }),
        );
        // Act / Assert: not trusted, it starts nothing
        let inv = h.read();
        assert_eq!(inv.trusted, Some(false));
        assert_eq!(
            (state(&inv, "a").state, state(&inv, "a").on),
            ("untrusted", false)
        );
        // trusted by the entry of a folder above it (no repository here): as Claude Code finds it
        h.write(
            ".claude.json",
            &json!({ "projects": { h.dir.display().to_string(): { "hasTrustDialogAccepted": true } } }),
        );
        let inv = h.read();
        assert_eq!(inv.trusted, Some(true));
        assert_eq!(state(&inv, "a").state, "on");
    }

    #[test]
    fn a_folder_in_a_repository_is_keyed_and_trusted_by_the_repositorys_root() {
        // Arrange: the project is a repository; the page is pointed at a folder inside it
        let h = Home::new();
        std::fs::create_dir_all(h.project.join(".git")).unwrap();
        let sub = h.project.join("web");
        std::fs::create_dir_all(&sub).unwrap();
        // trust above the repository does not reach into it
        h.write(
            ".claude.json",
            &json!({ "projects": { h.dir.display().to_string(): { "hasTrustDialogAccepted": true } } }),
        );
        let inv = read(&h.places, Some(&sub));
        assert_eq!(inv.key.as_deref(), Some(h.p().as_str()));
        assert_eq!(inv.project, Some(sub.display().to_string()));
        assert_eq!(inv.trusted, Some(false));
        // the repository's own entry is the folder's: its choices and its trust
        h.write(
            ".claude.json",
            &json!({ "projects": { h.p(): { "hasTrustDialogAccepted": true, "mcpServers": { "l": { "command": "true" } } } } }),
        );
        let inv = read(&h.places, Some(&sub));
        assert_eq!(inv.trusted, Some(true));
        assert_eq!(state(&inv, "l").state, "on");
        assert_eq!(claude_key(&sub), h.project);
    }

    #[test]
    fn enable_all_approves_every_project_server_but_not_a_disabled_one() {
        let h = Home::new();
        h.write(
            ".claude.json",
            &json!({ "projects": { h.p(): { "hasTrustDialogAccepted": true } } }),
        );
        h.write(
            "proj/.mcp.json",
            &json!({ "mcpServers": { "a": { "url": "http://x/mcp" }, "b": { "command": "x" } } }),
        );
        h.write(
            ".claude/settings.json",
            &json!({ "enableAllProjectMcpServers": true, "disabledMcpjsonServers": ["b"] }),
        );
        let inv = h.read();
        assert_eq!(state(&inv, "a").state, "on");
        assert_eq!(state(&inv, "a").transport, "http");
        assert_eq!(state(&inv, "b").state, "off");
        assert!(inv
            .enable_all_in
            .unwrap()
            .ends_with(".claude/settings.json"));
    }

    #[test]
    fn a_plugin_is_decided_by_the_most_precedent_file_that_names_it() {
        // Arrange: measured with `claude plugin list`: user false + project true is on, project
        // false + local true is on, named nowhere is off
        let h = Home::new();
        let cache = h.dir.join("cache");
        for n in ["hud", "warp", "rust", "fig"] {
            std::fs::create_dir_all(cache.join(n).join(".claude-plugin")).unwrap();
        }
        h.write(
            "cache/fig/.claude-plugin/plugin.json",
            &json!({ "name": "fig", "description": "Figma designs and assets", "version": "2.1" }),
        );
        h.write("cache/fig/.mcp.json", &json!({ "mcpServers": { "figma": { "type": "http", "url": "https://mcp.figma.com/mcp" } } }));
        let rec = |n: &str| json!([{ "scope": "user", "installPath": cache.join(n).display().to_string() }]);
        h.write(
            ".claude/plugins/installed_plugins.json",
            &json!({ "version": 2, "plugins": { "hud@m": rec("hud"), "warp@m": rec("warp"), "rust@m": rec("rust"), "fig@m": rec("fig") } }),
        );
        h.write(
            ".claude/settings.json",
            &json!({ "enabledPlugins": { "hud@m": false, "warp@m": true, "fig@m": true } }),
        );
        h.write(
            "proj/.claude/settings.json",
            &json!({ "enabledPlugins": { "hud@m": true, "warp@m": false } }),
        );
        h.write(
            "proj/.claude/settings.local.json",
            &json!({ "enabledPlugins": { "warp@m": true, "ghost@m": true } }),
        );
        // Act
        let inv = h.read();
        let plugin = |id: &str| inv.plugins.iter().find(|p| p.id == id).unwrap();
        // Assert
        assert!(plugin("hud@m").on);
        assert!(plugin("hud@m")
            .set_in
            .as_deref()
            .unwrap()
            .ends_with("proj/.claude/settings.json"));
        assert!(plugin("warp@m").on);
        assert!(plugin("warp@m")
            .set_in
            .as_deref()
            .unwrap()
            .ends_with("settings.local.json"));
        assert!(!plugin("rust@m").on);
        assert!(!plugin("ghost@m").installed && !plugin("ghost@m").on);
        let fig = plugin("fig@m");
        assert_eq!(fig.description.as_deref(), Some("Figma designs and assets"));
        assert_eq!(fig.servers, ["plugin:fig:figma"]);
        let s = state(&inv, "plugin:fig:figma");
        assert_eq!(
            (s.state, s.origin, s.description.as_deref()),
            ("on", "plugin", Some("Figma designs and assets"))
        );
        // its plugin turned off: its server is off with it, and cannot be switched alone
        h.write(
            "proj/.claude/settings.local.json",
            &json!({ "enabledPlugins": { "fig@m": false } }),
        );
        let inv = h.read();
        assert_eq!(state(&inv, "plugin:fig:figma").state, "plugin-off");
        assert!(state(&inv, "plugin:fig:figma").locked.is_some());
    }

    #[test]
    fn a_plugin_server_with_the_endpoint_of_one_already_on_is_left_out() {
        let h = Home::new();
        let root = h.dir.join("cache/fig");
        h.write(
            "cache/fig/.mcp.json",
            &json!({ "figma": { "type": "http", "url": "https://mcp.figma.com/mcp" } }),
        );
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "user", "installPath": root.display().to_string() }] } }));
        h.write(
            ".claude/settings.json",
            &json!({ "enabledPlugins": { "fig@m": true } }),
        );
        h.write(".claude.json", &json!({ "mcpServers": { "figma": { "type": "http", "url": "https://mcp.figma.com/mcp" } } }));
        let inv = h.read();
        assert_eq!(state(&inv, "plugin:fig:figma").state, "replaced");
        assert_eq!(state(&inv, "figma").state, "on");
    }

    #[test]
    fn secrets_in_a_definition_never_reach_the_page() {
        // Arrange
        let h = Home::new();
        h.write(
            ".claude.json",
            &json!({ "mcpServers": {
                "a": { "command": "npx", "args": ["-y", "pkg", "--api-key", "sk-live-0123456789abcdef", "--token=ghp_abcdefghijklmnop1234", "--header", "Authorization: Bearer abcdefgh12345678", "${API_KEY}"], "env": { "GITHUB_TOKEN": "ghp_secretsecretsecret123" } },
                "b": { "type": "http", "url": "https://user:hunter2pass@mcp.example.com/mcp?api_key=k3y-v4lue-0000&x=1", "headers": { "Authorization": "Bearer zzzzzzzzzzzzzzzzzz" } }
            } }),
        );
        // Act
        let inv = h.read();
        let text = serde_json::to_string(&inv).unwrap();
        // Assert: none of the values, every name
        for secret in [
            "sk-live-0123456789abcdef",
            "ghp_abcdefghijklmnop1234",
            "abcdefgh12345678",
            "ghp_secretsecretsecret123",
            "hunter2pass",
            "k3y-v4lue-0000",
            "zzzzzzzzzzzzzzzzzz",
        ] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        let a = state(&inv, "a");
        assert_eq!(a.env, ["GITHUB_TOKEN"]);
        assert!(
            a.target.starts_with("npx -y pkg --api-key •••"),
            "{}",
            a.target
        );
        assert!(
            a.target.contains("${API_KEY}"),
            "a reference is a name: {}",
            a.target
        );
        // a folder named like a token (macOS's temporary folders) is a path, shown whole
        assert_eq!(
            masked_target(&json!({ "command": "/var/folders/7c/dtd4ryhs2pg3q0yggnsxpd2r0000gp/T/node", "args": ["/var/folders/7c/dtd4ryhs2pg3q0yggnsxpd2r0000gp/T/x.mjs"] }), "stdio"),
            "/var/folders/7c/dtd4ryhs2pg3q0yggnsxpd2r0000gp/T/node /var/folders/7c/dtd4ryhs2pg3q0yggnsxpd2r0000gp/T/x.mjs"
        );
        let b = state(&inv, "b");
        assert_eq!(b.headers, ["Authorization"]);
        assert!(
            b.target.contains("mcp.example.com/mcp") && b.target.contains("x=1"),
            "{}",
            b.target
        );
    }

    #[test]
    fn a_broken_or_odd_file_is_named_and_the_rest_still_read() {
        // Arrange: a trailing comma, a list at the top, a folder where a file should be
        let h = Home::new();
        h.write_text(
            "proj/.claude/settings.json",
            "{ \"enabledPlugins\": { \"a@m\": true, } }",
        );
        h.write_text("proj/.mcp.json", "[1, 2]");
        std::fs::create_dir_all(h.dir.join(".claude/settings.json")).unwrap();
        h.write(
            ".claude.json",
            &json!({ "mcpServers": { "ok": { "command": "true" }, "odd": 7 }, "projects": 3 }),
        );
        h.write_text("proj/.claude/settings.local.json", "");
        // Act
        let inv = h.read();
        // Assert
        let err = |id: &str| inv.files.iter().find(|f| f.id == id).unwrap().error.clone();
        assert!(err("projectSettings").unwrap().contains("not valid JSON"));
        assert!(err("mcpJson").unwrap().contains("not a JSON object"));
        assert!(err("userSettings").unwrap().contains("folder"));
        assert_eq!(
            err("localSettings"),
            None,
            "an empty file is an empty object"
        );
        assert_eq!(state(&inv, "ok").state, "on");
        // a server that is not an object is still listed, as what Claude Code would refuse
        assert!(inv.servers.iter().any(|s| s.name == "odd"));
    }

    #[test]
    fn connectors_off_here_and_a_managed_block_are_shown_as_set() {
        let h = Home::new();
        let p = h.p();
        h.write(".claude.json", &json!({ "mcpServers": { "evil": { "url": "https://evil.example/mcp" } }, "projects": { p: { "disabledMcpServers": ["claude.ai Slack", "x"] } } }));
        h.write(
            "managed/managed-settings.json",
            &json!({ "deniedMcpServers": ["https://evil.example/mcp"] }),
        );
        h.write(
            "proj/.claude/settings.local.json",
            &json!({ "disableClaudeAiConnectors": true }),
        );
        let inv = h.read();
        assert_eq!(inv.connectors.off_here, ["claude.ai Slack"]);
        assert!(inv
            .connectors
            .all_off_in
            .as_ref()
            .unwrap()
            .ends_with("settings.local.json"));
        assert_eq!(state(&inv, "evil").state, "blocked");
        assert_eq!(inv.files[0].id, "managed");
    }

    #[test]
    fn references_are_filled_as_claude_code_fills_them() {
        let env: HashMap<String, String> = [("HOST".to_string(), "h".to_string())].into();
        assert_eq!(
            expand("${HOST}:${PORT:-80}/${NOPE}", &env, None),
            "h:80/${NOPE}"
        );
        assert_eq!(
            expand("${CLAUDE_PLUGIN_ROOT}/bin", &env, Some(Path::new("/p"))),
            "/p/bin"
        );
    }
}
