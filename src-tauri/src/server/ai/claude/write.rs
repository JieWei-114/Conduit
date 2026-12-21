//! Switching an MCP server or a plugin on or off: the one key changed in the one file Claude
//! Code reads it from, a copy of the file kept first.
//!
//! Where a switch is written:
//! - a user, local or plugin MCP server: `~/.claude.json` › `projects` › `<folder>` ›
//!   `disabledMcpServers`, the per-folder list `/mcp` keeps (Claude Code has no other key for it);
//! - a `.mcp.json` server: `enabledMcpjsonServers` / `disabledMcpjsonServers` in the settings file
//!   of the scope picked (local unless the user picks another);
//! - a plugin: `enabledPlugins` in the settings file of the scope picked (local by default).
//!
//! A team-shared file (`.claude/settings.json`) is written only when the user picks the project
//! scope, and a change that another, more precedent file would undo is refused with where that
//! file is, rather than written to no effect.
//!
//! Switches of one file are made one at a time, and `~/.claude.json` is changed under Claude
//! Code's own lock (`~/.claude.json.lock`, a folder, as `proper-lockfile` makes it), read again
//! just before it is written: neither a second switch nor Claude Code saving the file meanwhile is
//! lost.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use super::inventory::{self, project_files, Inventory, Places, Scope};
use super::jsonedit::{apply, Edit};

/// One file written: where, the copy kept of what it held, and whether it was made new.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Written {
    pub path: String,
    pub backup: Option<String>,
    pub created: bool,
}

/// What is switched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Server,
    Plugin,
}

/// One change to make in one file, owning its path (an [`Edit`] borrows).
#[derive(Debug, Clone)]
struct Op {
    path: Vec<String>,
    what: OpKind,
}

#[derive(Debug, Clone)]
enum OpKind {
    Set(Value),
    Add(String),
    Remove(String),
}

impl Op {
    fn add(path: &[&str], item: &str) -> Self {
        Op {
            path: path.iter().map(|s| s.to_string()).collect(),
            what: OpKind::Add(item.into()),
        }
    }
    fn remove(path: &[&str], item: &str) -> Self {
        Op {
            path: path.iter().map(|s| s.to_string()).collect(),
            what: OpKind::Remove(item.into()),
        }
    }
    fn set(path: &[&str], v: Value) -> Self {
        Op {
            path: path.iter().map(|s| s.to_string()).collect(),
            what: OpKind::Set(v),
        }
    }
    fn run(&self, text: &str) -> Result<String, String> {
        let path: Vec<&str> = self.path.iter().map(String::as_str).collect();
        let edit = match &self.what {
            OpKind::Set(v) => Edit::Set {
                path: &path,
                value: v.clone(),
            },
            OpKind::Add(i) => Edit::AddToList {
                path: &path,
                item: i,
            },
            OpKind::Remove(i) => Edit::RemoveFromList {
                path: &path,
                item: i,
            },
        };
        apply(text, &edit)
    }
}

/// The settings file of `scope` for `project`.
fn settings_file(places: &Places, project: Option<&Path>, scope: Scope) -> Result<PathBuf, String> {
    match (scope, project) {
        (Scope::User, _) => Ok(places.user_settings()),
        (_, None) => Err(
            "pick a project first: local and project settings belong to a project folder".into(),
        ),
        (Scope::Local, Some(p)) => Ok(project_files(p).2),
        (Scope::Project, Some(p)) => Ok(project_files(p).1),
    }
}

fn scope_word(s: &str) -> &str {
    match s {
        "managed" => "managed settings (your organization's)",
        "local" => ".claude/settings.local.json (local scope)",
        "project" => ".claude/settings.json (project scope, shared with the team)",
        "user" => "~/.claude/settings.json (user scope)",
        other => other,
    }
}

/// The settings files of `inv` most precedent first, with their scope word.
fn ordered(inv: &Inventory) -> Vec<(&inventory::SourceFile, &'static str)> {
    [
        "managed",
        "localSettings",
        "projectSettings",
        "userSettings",
    ]
    .iter()
    .zip(["managed", "local", "project", "user"])
    .filter_map(|(id, scope)| inv.files.iter().find(|f| f.id == *id).map(|f| (f, scope)))
    .collect()
}

/// What switching `key` on or off writes, file by file, or why it is refused.
fn plan(
    places: &Places,
    inv: &Inventory,
    project: Option<&Path>,
    kind: Kind,
    key: &str,
    on: bool,
    scope: Scope,
) -> Result<Vec<(PathBuf, Vec<Op>)>, String> {
    let project_key = project.map(|p| inventory::claude_key(p).display().to_string());
    match kind {
        Kind::Server => {
            let s = inv
                .servers
                .iter()
                .find(|s| s.key == key)
                .ok_or("there is no such MCP server here (any more): reload the list")?;
            if let Some(why) = &s.locked {
                return Err(format!("{} cannot be switched here: {why}", s.name));
            }
            match s.toggle {
                "perProject" => {
                    let p = project_key
                        .as_deref()
                        .ok_or("pick a project first: this server is switched off per project")?;
                    let path = ["projects", p, "disabledMcpServers"];
                    let op = if on {
                        Op::remove(&path, &s.name)
                    } else {
                        Op::add(&path, &s.name)
                    };
                    Ok(vec![(places.global.clone(), vec![op])])
                }
                "mcpjson" => {
                    let file = settings_file(places, project, scope)?;
                    let file_s = file.display().to_string();
                    let mut plan = Vec::new();
                    if on {
                        // a disable anywhere else wins over this enable: say where, write nothing
                        for (f, sc) in ordered(inv) {
                            if f.path == file_s {
                                continue;
                            }
                            let lists = f
                                .value
                                .as_ref()
                                .and_then(|v| v.get("disabledMcpjsonServers"))
                                .and_then(Value::as_array);
                            if lists.is_some_and(|a| a.iter().any(|x| x.as_str() == Some(&s.name)))
                            {
                                return Err(format!(
                                    "{} would stay off: {} lists it in disabledMcpjsonServers, and a disable wins over an enable. {}",
                                    s.name,
                                    scope_word(sc),
                                    if sc == "managed" { "Your organization decides it.".to_string() } else { format!("Pick the {sc} scope to change that file.") }
                                ));
                            }
                        }
                        plan.push((
                            file,
                            vec![
                                Op::remove(&["disabledMcpjsonServers"], &s.name),
                                Op::add(&["enabledMcpjsonServers"], &s.name),
                            ],
                        ));
                        // /mcp's own choices for this folder, in ~/.claude.json, would keep it off too
                        if let Some(p) = project_key.as_deref() {
                            let entry = inv
                                .files
                                .iter()
                                .find(|f| f.id == "global")
                                .and_then(|f| f.value.as_ref())
                                .and_then(|v| v.get("projects"))
                                .and_then(|v| v.get(p));
                            let listed = |k: &str| {
                                entry
                                    .and_then(|e| e.get(k))
                                    .and_then(Value::as_array)
                                    .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(&s.name)))
                            };
                            let mut ops = Vec::new();
                            for k in ["disabledMcpServers", "disabledMcpjsonServers"] {
                                if listed(k) {
                                    ops.push(Op::remove(&["projects", p, k], &s.name));
                                }
                            }
                            if !ops.is_empty() {
                                plan.push((places.global.clone(), ops));
                            }
                        }
                    } else {
                        plan.push((
                            file,
                            vec![
                                Op::add(&["disabledMcpjsonServers"], &s.name),
                                Op::remove(&["enabledMcpjsonServers"], &s.name),
                            ],
                        ));
                    }
                    Ok(plan)
                }
                _ => Err(format!("{} cannot be switched here", s.name)),
            }
        }
        Kind::Plugin => {
            let p = inv
                .plugins
                .iter()
                .find(|p| p.id == key)
                .ok_or("there is no such plugin here (any more): reload the list")?;
            if let Some(why) = &p.locked {
                return Err(format!("{} cannot be switched here: {why}", p.id));
            }
            let file = settings_file(places, project, scope)?;
            let target = match scope {
                Scope::Local => "local",
                Scope::Project => "project",
                Scope::User => "user",
            };
            // a more precedent file that says otherwise would undo it
            let rank = |s: &str| {
                ["managed", "local", "project", "user"]
                    .iter()
                    .position(|x| *x == s)
                    .unwrap_or(4)
            };
            for st in p.settings.iter().filter(|st| rank(st.scope) < rank(target)) {
                if st.on != on {
                    return Err(format!(
                        "{} would stay {}: {} turns it {}, and that file wins over {}. Pick the {} scope to change that file.",
                        p.id,
                        if on { "off" } else { "on" },
                        scope_word(st.scope),
                        if st.on { "on" } else { "off" },
                        scope_word(target),
                        st.scope
                    ));
                }
            }
            Ok(vec![(
                file,
                vec![Op::set(&["enabledPlugins", &p.id], Value::Bool(on))],
            )])
        }
    }
}

/// Switch `key` on or off in `project`, writing to `scope` where the scope is a choice. Copies
/// of the files written go to `backups`. All the files are checked before any is written.
pub fn toggle(
    places: &Places,
    project: Option<&Path>,
    kind: Kind,
    key: &str,
    on: bool,
    scope: Scope,
    backups: &Path,
) -> Result<Vec<Written>, String> {
    let first = plan(
        places,
        &inventory::read(places, project),
        project,
        kind,
        key,
        on,
        scope,
    )?;
    let mut files: Vec<&PathBuf> = first.iter().map(|(path, _)| path).collect();
    files.sort();
    files.dedup();
    // Conduit's own switches of `~/.claude.json` take their turn here first, and only the one
    // whose turn it is waits for Claude Code's lock (Claude Code saves that file under it; its
    // settings files it writes without one). Two of Conduit's switches so never race each other
    // for the lock, nor run out the wait while the other holds it; and a switch waiting for
    // Claude Code holds only that file's turn, so switches of other files go on
    let global_turn = files
        .iter()
        .any(|f| **f == places.global)
        .then(|| turn(&places.global));
    let _global_turn = global_turn
        .as_ref()
        .map(|t| t.lock().unwrap_or_else(|e| e.into_inner()));
    let _claude_codes = match global_turn {
        Some(_) => Some(ConfigLock::take(&places.global)?),
        None => None,
    };
    // the other files' turns, always after `~/.claude.json`'s and in one order, so two switches
    // never wait for each other's turn; held from reading the files to writing them: two quick
    // clicks on two servers both land
    let other_turns: Vec<_> = files
        .iter()
        .filter(|f| ***f != places.global)
        .map(|f| turn(f))
        .collect();
    let _other_turns: Vec<_> = other_turns
        .iter()
        .map(|t| t.lock().unwrap_or_else(|e| e.into_inner()))
        .collect();
    let inv = inventory::read(places, project);
    let plan = plan(places, &inv, project, kind, key, on, scope)?;
    if let Some((path, _)) = plan.iter().find(|(path, _)| !files.contains(&path)) {
        return Err(format!(
            "{} changed while this switch waited: nothing was written, try again",
            path.display()
        ));
    }
    // a file that cannot be read is never written over
    for (path, ops) in &plan {
        let shown = path.display().to_string();
        if let Some(f) = inv.files.iter().find(|f| f.path == shown) {
            if let Some(e) = &f.error {
                return Err(format!("{shown}: {e}. Fix it first; nothing was written"));
            }
        }
        let text = read_or_empty(path)?;
        let mut t = text;
        for op in ops {
            t = op.run(&t).map_err(|e| format!("{shown}: {e}"))?;
        }
    }
    let mut written = Vec::new();
    for (path, ops) in plan {
        if let Some(w) = write_one(&path, &ops, backups)? {
            written.push(w);
        }
    }
    Ok(written)
}

/// Conduit's turn at `file`: its switches of one file are made one at a time.
pub(crate) fn turn(file: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    static TURNS: std::sync::Mutex<
        std::collections::BTreeMap<PathBuf, std::sync::Arc<std::sync::Mutex<()>>>,
    > = std::sync::Mutex::new(std::collections::BTreeMap::new());
    TURNS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(file.to_path_buf())
        .or_default()
        .clone()
}

/// Claude Code's lock on a file it saves (`<file>.lock`, a folder, as `proper-lockfile` makes
/// it): taken by making the folder, given back by removing it. One older than [`STALE`] is left
/// over from a process that ended, and is taken over, as `proper-lockfile` does; one that cannot
/// be removed (a file, a folder with something in it) is named in the error, never retried.
pub(crate) struct ConfigLock(PathBuf);

/// `proper-lockfile`'s default: a holder refreshes its lock more often than this.
const STALE: std::time::Duration = std::time::Duration::from_secs(10);
/// The longest a switch waits for Claude Code to finish saving.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl ConfigLock {
    fn path(file: &Path) -> PathBuf {
        let mut name = file.as_os_str().to_owned();
        name.push(".lock");
        PathBuf::from(name)
    }

    /// Taken within [`LOCK_WAIT`], waiting longer each time it is held (20 ms up to a quarter
    /// of a second), or an error naming the lock.
    pub(crate) fn take(file: &Path) -> Result<Self, String> {
        let lock = Self::path(file);
        let began = std::time::Instant::now();
        let mut pause = std::time::Duration::from_millis(20);
        let mut taken_over = false;
        loop {
            match std::fs::create_dir(&lock) {
                Ok(()) => return Ok(ConfigLock(lock)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let waited = began.elapsed();
                    if waited >= LOCK_WAIT {
                        return Err(format!(
                            "Claude Code is saving {} (it holds {}): nothing was written, try again in a moment",
                            file.display(),
                            lock.display()
                        ));
                    }
                    let age = std::fs::metadata(&lock)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok());
                    if !taken_over && age.is_some_and(|a| a > STALE) {
                        taken_over = true;
                        eprintln!(
                            "claude code: {} was left by a process that ended; taking it over",
                            lock.display()
                        );
                        if let Err(e) = std::fs::remove_dir(&lock) {
                            if e.kind() != std::io::ErrorKind::NotFound {
                                return Err(format!(
                                    "{} is left from a Claude Code that ended, and could not be removed ({e}): if no Claude Code is saving now, remove it by hand. Nothing was written",
                                    lock.display()
                                ));
                            }
                        }
                        continue;
                    }
                    std::thread::sleep(pause.min(LOCK_WAIT - waited));
                    pause = (pause * 2).min(std::time::Duration::from_millis(250));
                }
                // a folder it cannot be made in: Claude Code could not lock it either
                Err(e) => {
                    return Err(format!(
                        "{} could not be locked ({e}): nothing was written",
                        file.display()
                    ))
                }
            }
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir(&self.0) {
            eprintln!(
                "claude code: {} could not be given back ({e}); Claude Code takes it over once it is 10 s old",
                self.0.display()
            );
        }
    }
}

pub(crate) fn read_or_empty(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{} could not be read ({e})", path.display())),
    }
}

/// Make `ops` in `path` (see [`write_with`]).
fn write_one(path: &Path, ops: &[Op], backups: &Path) -> Result<Option<Written>, String> {
    let shown = path.display().to_string();
    write_with(
        path,
        &|before: &str| {
            let mut after = before.to_string();
            for op in ops {
                after = op.run(&after).map_err(|e| format!("{shown}: {e}"))?;
            }
            Ok(after)
        },
        backups,
    )
}

/// Change `path` by `change` (its text, empty when there is no file, to the new text): read,
/// change, and replace it only if nobody wrote it meanwhile (Claude Code writes `~/.claude.json`
/// often), keeping a copy of what it held. `None`: nothing to change.
pub(crate) fn write_with(
    path: &Path,
    change: &dyn Fn(&str) -> Result<String, String>,
    backups: &Path,
) -> Result<Option<Written>, String> {
    let shown = path.display().to_string();
    for _ in 0..5 {
        let existed = path.exists();
        let before = read_or_empty(path)?;
        let after = change(&before)?;
        if after == before {
            return Ok(None);
        }
        let backup = if existed {
            Some(back_up(path, &before, backups)?)
        } else {
            None
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("{} could not be made ({e})", dir.display()))?;
        }
        // a linked file is written where it lives, the link kept
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        // read again just before writing: a change made meanwhile (by Claude Code, in a file it
        // writes without a lock) is kept, and this one made on top of it
        if read_or_empty(path)? != before {
            if let Some(b) = &backup {
                let _ = std::fs::remove_file(b);
            }
            continue;
        }
        crate::server::store::write_atomic(&target, after.as_bytes())
            .map_err(|e| format!("{shown} could not be written ({e})"))?;
        eprintln!(
            "ai panel: {} {shown}",
            if existed { "changed" } else { "made" }
        );
        return Ok(Some(Written {
            path: shown,
            backup: backup.map(|b| b.display().to_string()),
            created: !existed,
        }));
    }
    Err(format!(
        "{shown} kept changing while it was being written (its program writes it often): try again"
    ))
}

/// How many copies of one file are kept.
const COPIES_KEPT: usize = 20;

/// A copy of `text` (what `path` held) in `backups`, owner-only: `~/.claude.json` holds Claude
/// Code's tokens. Named by time and by the file, the newest [`COPIES_KEPT`] of each file kept.
pub(crate) fn back_up(path: &Path, text: &str, backups: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(backups)
        .map_err(|e| format!("{} could not be made ({e})", backups.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(backups, std::fs::Permissions::from_mode(0o700));
    }
    let flat: String = path
        .display()
        .to_string()
        .trim_start_matches('/')
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == ':' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    let file = backups.join(format!("{stamp}-{flat}"));
    crate::server::store::write_atomic(&file, text.as_bytes()).map_err(|e| {
        format!(
            "the copy of {} could not be kept ({e}); nothing was written",
            path.display()
        )
    })?;
    let mut mine: Vec<PathBuf> = std::fs::read_dir(backups)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        // `<stamp>-<flat>`: the stamp is 19 characters
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.get(20..))
                == Some(flat.as_str())
        })
        .collect();
    mine.sort();
    let extra = mine.len().saturating_sub(COPIES_KEPT);
    for old in mine.into_iter().take(extra) {
        let _ = std::fs::remove_file(old);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::claude::inventory::tests::Home;
    use serde_json::json;

    fn text(h: &Home, rel: &str) -> String {
        std::fs::read_to_string(h.dir.join(rel)).unwrap_or_default()
    }

    fn backups(h: &Home) -> PathBuf {
        h.dir.join("conduit-data/claude-code-backups")
    }

    fn off_here(h: &Home, key: &str) -> Vec<String> {
        let g: Value = serde_json::from_str(&text(h, ".claude.json")).unwrap();
        let mut v: Vec<String> =
            serde_json::from_value(g["projects"][key]["disabledMcpServers"].clone())
                .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn switches_made_at_once_all_land() {
        // Arrange: eight servers, switched off together from eight threads
        let h = Home::new();
        let names: Vec<String> = (0..8).map(|i| format!("s{i}")).collect();
        let defs: serde_json::Map<String, Value> = names
            .iter()
            .map(|n| (n.clone(), json!({ "command": "true" })))
            .collect();
        h.write(".claude.json", &json!({ "mcpServers": defs }));
        // Act
        std::thread::scope(|t| {
            for n in &names {
                let h = &h;
                t.spawn(move || {
                    toggle(
                        &h.places,
                        Some(&h.project),
                        Kind::Server,
                        &format!("user:{n}"),
                        false,
                        Scope::Local,
                        &backups(h),
                    )
                    .unwrap()
                });
            }
        });
        // Assert: not one lost
        assert_eq!(off_here(&h, &h.p()), names);
    }

    #[test]
    fn switches_of_overlapping_files_made_at_once_neither_deadlock_nor_get_lost() {
        // Arrange: project servers (the local file and ~/.claude.json), user servers
        // (~/.claude.json only) and a plugin (the local file only), all switched together
        let h = Home::new();
        let project: Vec<String> = (0..4).map(|i| format!("g{i}")).collect();
        let user: Vec<String> = (0..4).map(|i| format!("u{i}")).collect();
        let defs = |names: &[String]| -> serde_json::Map<String, Value> {
            names
                .iter()
                .map(|n| (n.clone(), json!({ "command": "true" })))
                .collect()
        };
        h.write("proj/.mcp.json", &json!({ "mcpServers": defs(&project) }));
        h.write(
            ".claude.json",
            &json!({ "mcpServers": defs(&user), "projects": { h.p(): { "disabledMcpServers": project, "hasTrustDialogAccepted": true } } }),
        );
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "project", "installPath": "/nowhere" }] } }));
        let mut switches: Vec<(Kind, String, bool)> = Vec::new();
        for n in &project {
            switches.push((Kind::Server, format!("project:{}:{n}", h.p()), true));
        }
        for n in &user {
            switches.push((Kind::Server, format!("user:{n}"), false));
        }
        for _ in 0..4 {
            switches.push((Kind::Plugin, "fig@m".into(), false));
        }
        // Act: on a thread of its own, so a deadlock fails the test rather than hanging it
        let (done, finished) = std::sync::mpsc::channel();
        let home = std::sync::Arc::new(h);
        {
            let h = home.clone();
            std::thread::spawn(move || {
                let results: Vec<Result<Vec<Written>, String>> = std::thread::scope(|t| {
                    let running: Vec<_> = switches
                        .iter()
                        .map(|(kind, key, on)| {
                            let h = &h;
                            t.spawn(move || {
                                toggle(
                                    &h.places,
                                    Some(&h.project),
                                    *kind,
                                    key,
                                    *on,
                                    Scope::Local,
                                    &backups(h),
                                )
                            })
                        })
                        .collect();
                    running.into_iter().map(|r| r.join().unwrap()).collect()
                });
                let _ = done.send(results);
            });
        }
        let results = finished
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("switches of overlapping files deadlocked");
        // Assert: every one landed
        let h = &*home;
        for r in results {
            r.unwrap();
        }
        assert_eq!(off_here(h, &h.p()), user);
        let local: Value =
            serde_json::from_str(&text(h, "proj/.claude/settings.local.json")).unwrap();
        let mut on: Vec<String> =
            serde_json::from_value(local["enabledMcpjsonServers"].clone()).unwrap();
        on.sort();
        assert_eq!(on, project);
        assert_eq!(local["enabledPlugins"]["fig@m"], false);
    }

    #[test]
    fn claude_codes_lock_on_its_file_is_waited_for_and_its_save_kept() {
        // Arrange: Claude Code holds ~/.claude.json's lock and saves the file meanwhile
        let h = Home::new();
        h.write(
            ".claude.json",
            &json!({ "mcpServers": { "a": { "command": "true" } } }),
        );
        let lock = h.dir.join(".claude.json.lock");
        std::fs::create_dir(&lock).unwrap();
        let saver = {
            let (file, lock) = (h.dir.join(".claude.json"), lock.clone());
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(400));
                std::fs::write(
                    &file,
                    serde_json::to_string_pretty(
                        &json!({ "numStartups": 9, "mcpServers": { "a": { "command": "true" } } }),
                    )
                    .unwrap(),
                )
                .unwrap();
                std::fs::remove_dir(&lock).unwrap();
            })
        };
        // Act
        let began = std::time::Instant::now();
        toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:a",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        saver.join().unwrap();
        // Assert: it waited, and both changes are there
        assert!(began.elapsed() >= std::time::Duration::from_millis(350));
        let g: Value = serde_json::from_str(&text(&h, ".claude.json")).unwrap();
        assert_eq!(g["numStartups"], 9, "Claude Code's save was lost");
        assert_eq!(off_here(&h, &h.p()), ["a"]);
        assert!(!lock.exists(), "the lock was left behind");
        // a lock left by a process that ended is taken over at once
        std::fs::create_dir(&lock).unwrap();
        std::fs::File::open(&lock)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60))
            .unwrap();
        let began = std::time::Instant::now();
        toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:a",
            true,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        assert!(began.elapsed() < std::time::Duration::from_secs(2));
        assert!(off_here(&h, &h.p()).is_empty());
        assert!(!lock.exists());
    }

    #[test]
    fn a_lock_that_cannot_be_taken_over_is_named_and_a_held_one_keeps_no_other_switch_waiting() {
        // Arrange: an old `.claude.json.lock` that is a file, which no folder removal takes away
        let h = Home::new();
        h.write(
            ".claude.json",
            &json!({ "mcpServers": { "a": { "command": "true" } } }),
        );
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "project", "installPath": "/nowhere" }] } }));
        h.write_text("proj/.claude/settings.json", "{}\n");
        let before = text(&h, ".claude.json");
        let lock = h.dir.join(".claude.json.lock");
        std::fs::write(&lock, "").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
            .unwrap();
        let switch_a = |on: bool| {
            toggle(
                &h.places,
                Some(&h.project),
                Kind::Server,
                "user:a",
                on,
                Scope::Local,
                &backups(&h),
            )
        };
        // Act
        let began = std::time::Instant::now();
        let e = switch_a(false).unwrap_err();
        // Assert: at once, naming the lock, nothing written, the lock left for the user
        assert!(began.elapsed() < std::time::Duration::from_secs(1));
        assert!(
            e.contains(&lock.display().to_string()) && e.contains("could not be removed"),
            "{e}"
        );
        assert_eq!(text(&h, ".claude.json"), before);
        assert!(lock.is_file());
        // a lock Claude Code holds now: waited for a bounded time, then named; meanwhile a switch
        // of another file goes through at once
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        std::thread::scope(|s| {
            let waiting = s.spawn(|| {
                let began = std::time::Instant::now();
                (switch_a(false), began.elapsed())
            });
            std::thread::sleep(std::time::Duration::from_millis(300));
            toggle(
                &h.places,
                Some(&h.project),
                Kind::Plugin,
                "fig@m",
                false,
                Scope::Local,
                &backups(&h),
            )
            .unwrap();
            // done while the other still waits (the lock is held until it gives up): a time limit
            // here would measure the disk's flush under load, not waiting
            assert!(
                !waiting.is_finished(),
                "it waited behind a switch waiting for Claude Code"
            );
            let (r, took) = waiting.join().unwrap();
            let e = r.unwrap_err();
            assert!(e.contains(&lock.display().to_string()), "{e}");
            assert!(took >= LOCK_WAIT && took < LOCK_WAIT + std::time::Duration::from_secs(1));
        });
        assert_eq!(text(&h, ".claude.json"), before);
        assert!(lock.is_dir(), "a lock held by Claude Code was taken away");
    }

    #[test]
    fn a_folder_inside_a_repository_is_switched_under_the_repositorys_key() {
        // Arrange
        let h = Home::new();
        std::fs::create_dir_all(h.project.join(".git")).unwrap();
        let sub = h.project.join("web");
        std::fs::create_dir_all(&sub).unwrap();
        h.write(
            ".claude.json",
            &json!({ "mcpServers": { "a": { "command": "true" } } }),
        );
        // Act
        toggle(
            &h.places,
            Some(&sub),
            Kind::Server,
            "user:a",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        // Assert: where Claude Code reads it, and no entry it would never read
        assert_eq!(off_here(&h, &h.p()), ["a"]);
        let g: Value = serde_json::from_str(&text(&h, ".claude.json")).unwrap();
        assert!(
            g["projects"].get(sub.display().to_string()).is_none(),
            "{g}"
        );
    }

    #[test]
    fn a_plugin_is_switched_in_local_settings_by_default_and_the_team_file_is_left_alone() {
        // Arrange: a team file and a local file laid out by hand
        let h = Home::new();
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "project", "installPath": "/nowhere" }] } }));
        let team = "{\n    \"enabledPlugins\": { \"fig@m\": true },\n    \"permissions\": { \"allow\": [\"Bash(ls)\"] }\n}\n";
        h.write_text("proj/.claude/settings.json", team);
        let local = "{\n  \"permissions\": {\n    \"allow\": [\"Bash(pnpm test)\"]\n  }\n}\n";
        h.write_text("proj/.claude/settings.local.json", local);
        // Act
        let w = toggle(
            &h.places,
            Some(&h.project),
            Kind::Plugin,
            "fig@m",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        // Assert: only the local file, one key added, the team file byte for byte
        assert_eq!(w.len(), 1);
        assert!(w[0].path.ends_with("settings.local.json"));
        assert_eq!(text(&h, "proj/.claude/settings.json"), team);
        assert_eq!(
            text(&h, "proj/.claude/settings.local.json"),
            "{\n  \"permissions\": {\n    \"allow\": [\"Bash(pnpm test)\"]\n  },\n  \"enabledPlugins\": {\n    \"fig@m\": false\n  }\n}\n"
        );
        // the copy holds what the file held before
        assert_eq!(
            std::fs::read_to_string(w[0].backup.as_ref().unwrap()).unwrap(),
            local
        );
        assert!(!h.read().plugins[0].on);
    }

    #[test]
    fn the_team_file_is_written_only_when_its_scope_is_picked() {
        let h = Home::new();
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "project", "installPath": "/nowhere" }] } }));
        h.write(
            "proj/.claude/settings.json",
            &json!({ "enabledPlugins": { "fig@m": false } }),
        );
        let w = toggle(
            &h.places,
            Some(&h.project),
            Kind::Plugin,
            "fig@m",
            true,
            Scope::Project,
            &backups(&h),
        )
        .unwrap();
        assert!(w[0].path.ends_with("proj/.claude/settings.json"));
        assert_eq!(
            serde_json::from_str::<Value>(&text(&h, "proj/.claude/settings.json")).unwrap(),
            json!({ "enabledPlugins": { "fig@m": true } })
        );
        assert!(!h.dir.join("proj/.claude/settings.local.json").exists());
    }

    #[test]
    fn a_change_a_more_precedent_file_would_undo_is_refused_and_nothing_is_written() {
        // Arrange: local turns it on; switching it off in user settings would do nothing
        let h = Home::new();
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "user", "installPath": "/nowhere" }] } }));
        h.write(
            "proj/.claude/settings.local.json",
            &json!({ "enabledPlugins": { "fig@m": true } }),
        );
        h.write(
            ".claude/settings.json",
            &json!({ "enabledPlugins": { "fig@m": true } }),
        );
        let user_before = text(&h, ".claude/settings.json");
        // Act
        let e = toggle(
            &h.places,
            Some(&h.project),
            Kind::Plugin,
            "fig@m",
            false,
            Scope::User,
            &backups(&h),
        )
        .unwrap_err();
        // Assert
        assert!(
            e.contains("settings.local.json") && e.contains("local scope"),
            "{e}"
        );
        assert_eq!(text(&h, ".claude/settings.json"), user_before);
        assert!(!backups(&h).exists());
    }

    #[test]
    fn a_project_server_turned_on_locally_is_refused_while_the_team_file_disables_it() {
        let h = Home::new();
        h.write(
            "proj/.mcp.json",
            &json!({ "mcpServers": { "g": { "url": "http://g/mcp" } } }),
        );
        h.write(
            "proj/.claude/settings.json",
            &json!({ "disabledMcpjsonServers": ["g"] }),
        );
        let key = format!("project:{}:g", h.p());
        let e = toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            &key,
            true,
            Scope::Local,
            &backups(&h),
        )
        .unwrap_err();
        assert!(
            e.contains("disable wins") && e.contains("project scope"),
            "{e}"
        );
        assert!(!h.dir.join("proj/.claude/settings.local.json").exists());
        // off, locally: written to the local file only
        h.write("proj/.claude/settings.json", &json!({}));
        h.write(
            ".claude.json",
            &json!({ "projects": { h.p(): { "disabledMcpServers": ["g"], "hasTrustDialogAccepted": true } } }),
        );
        toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            &key,
            true,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text(&h, "proj/.claude/settings.local.json")).unwrap(),
            json!({ "enabledMcpjsonServers": ["g"] })
        );
        // /mcp's own "off" for this folder was taken away too, or it would stay off
        let g: Value = serde_json::from_str(&text(&h, ".claude.json")).unwrap();
        assert_eq!(g["projects"][h.p()]["disabledMcpServers"], json!([]));
        assert_eq!(h.read().servers[0].state, "on");
        toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            &key,
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&text(&h, "proj/.claude/settings.local.json")).unwrap(),
            json!({ "enabledMcpjsonServers": [], "disabledMcpjsonServers": ["g"] })
        );
        assert_eq!(h.read().servers[0].state, "off");
    }

    #[test]
    fn a_user_server_is_switched_off_for_one_project_in_claude_json_keeping_every_other_key() {
        // Arrange: tokens and other projects in ~/.claude.json that must not move
        let h = Home::new();
        let original = format!(
            "{{\n  \"oauthAccount\": {{ \"emailAddress\": \"me@x\" }},\n  \"mcpServers\": {{\n    \"conduit\": {{ \"type\": \"http\", \"url\": \"http://localhost:7788/mcp\", \"headers\": {{ \"Authorization\": \"Bearer t0k3n\" }} }}\n  }},\n  \"projects\": {{\n    \"/elsewhere\": {{ \"disabledMcpServers\": [] }},\n    {}: {{\n      \"hasTrustDialogAccepted\": true\n    }}\n  }}\n}}\n",
            Value::String(h.p())
        );
        h.write_text(".claude.json", &original);
        // Act
        let w = toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:conduit",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        // Assert
        let now = text(&h, ".claude.json");
        let mut want: Value = serde_json::from_str(&original).unwrap();
        want["projects"][h.p()]["disabledMcpServers"] = json!(["conduit"]);
        assert_eq!(serde_json::from_str::<Value>(&now).unwrap(), want);
        assert!(now.contains("\"conduit\": { \"type\": \"http\", \"url\": \"http://localhost:7788/mcp\", \"headers\": { \"Authorization\": \"Bearer t0k3n\" } }"));
        assert_eq!(
            h.read()
                .servers
                .iter()
                .find(|s| s.name == "conduit")
                .unwrap()
                .state,
            "off"
        );
        // the copy is owner-only: it holds Claude Code's tokens
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(w[0].backup.as_ref().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        // and back on
        toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:conduit",
            true,
            Scope::Local,
            &backups(&h),
        )
        .unwrap();
        assert_eq!(
            h.read()
                .servers
                .iter()
                .find(|s| s.name == "conduit")
                .unwrap()
                .state,
            "on"
        );
    }

    #[test]
    fn a_broken_file_is_never_written_over() {
        let h = Home::new();
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "user", "installPath": "/nowhere" }] } }));
        h.write_text(
            "proj/.claude/settings.local.json",
            "{ \"enabledPlugins\": { }, }",
        );
        let e = toggle(
            &h.places,
            Some(&h.project),
            Kind::Plugin,
            "fig@m",
            true,
            Scope::Local,
            &backups(&h),
        )
        .unwrap_err();
        assert!(
            e.contains("not valid JSON") && e.contains("nothing was written"),
            "{e}"
        );
        assert_eq!(
            text(&h, "proj/.claude/settings.local.json"),
            "{ \"enabledPlugins\": { }, }"
        );
    }

    #[test]
    fn a_linked_settings_file_is_written_where_it_lives_and_stays_a_link() {
        let h = Home::new();
        h.write(".claude/plugins/installed_plugins.json", &json!({ "version": 2, "plugins": { "fig@m": [{ "scope": "user", "installPath": "/nowhere" }] } }));
        h.write("dotfiles/settings.json", &json!({ "model": "opus" }));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                h.dir.join("dotfiles/settings.json"),
                h.dir.join(".claude/settings.json"),
            )
            .unwrap();
            toggle(
                &h.places,
                None,
                Kind::Plugin,
                "fig@m",
                true,
                Scope::User,
                &backups(&h),
            )
            .unwrap();
            assert!(
                std::fs::symlink_metadata(h.dir.join(".claude/settings.json"))
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                serde_json::from_str::<Value>(&text(&h, "dotfiles/settings.json")).unwrap(),
                json!({ "model": "opus", "enabledPlugins": { "fig@m": true } })
            );
        }
    }

    #[test]
    fn locked_rows_and_a_missing_project_are_refused() {
        let h = Home::new();
        h.write(".claude.json", &json!({ "mcpServers": { "a": { "command": "x" } }, "projects": { h.p(): { "mcpServers": { "a": { "command": "y" } } } } }));
        let e = toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:a",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap_err();
        assert!(e.contains("cannot be switched"), "{e}");
        let e = toggle(
            &h.places,
            None,
            Kind::Server,
            "user:a",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap_err();
        assert!(e.contains("pick a project"), "{e}");
        let e = toggle(
            &h.places,
            Some(&h.project),
            Kind::Server,
            "user:nope",
            false,
            Scope::Local,
            &backups(&h),
        )
        .unwrap_err();
        assert!(e.contains("no such"), "{e}");
    }

    #[test]
    fn only_the_newest_copies_of_a_file_are_kept() {
        let h = Home::new();
        let dir = backups(&h);
        let f = h.dir.join("a.json");
        for i in 0..(COPIES_KEPT + 5) {
            back_up(&f, &format!("{i}"), &dir).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let other = h.dir.join("b.json");
        back_up(&other, "b", &dir).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            names.iter().filter(|n| n.ends_with("a.json")).count(),
            COPIES_KEPT
        );
        assert_eq!(names.iter().filter(|n| n.ends_with("b.json")).count(), 1);
    }
}
