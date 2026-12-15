//! Claude Code's MCP servers and plugins, for the AI panel's "MCP & plugins" page
//! (`/api/claude`): what Claude Code would load in a project and why (`inventory`), switching one
//! on or off in the right file with a copy kept (`write`, by way of `jsonedit`), and whether a
//! server answers (`check`). Every write is the user's, from the window; the assistant has no
//! tool for it.

pub mod check;
pub mod inventory;
pub mod jsonedit;
pub mod write;

use std::path::{Path, PathBuf};

use axum::{
    extract::Query,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use inventory::{Places, Scope};

pub fn routes() -> Router {
    Router::new()
        .route("/inventory", get(inventory_route))
        .route("/toggle", post(toggle_route))
        .route("/check", post(check_route))
}

fn fail(e: impl std::fmt::Display) -> Json<Value> {
    Json(json!({ "ok": false, "error": e.to_string() }))
}

/// The project folder the page works in: an absolute folder (`~/` is the home folder) as a real
/// path, the way Claude Code sees the folder it starts in (`..` and links resolved, no trailing
/// slash). None: the user scope alone.
pub fn project_of(given: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(p) = given.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let p = match p.strip_prefix("~/").or_else(|| (p == "~").then_some("")) {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("there is no home folder to read ~ from")?
            .join(rest),
        None => PathBuf::from(p),
    };
    if !p.is_absolute() {
        return Err(format!(
            "{} is not a full path: start it with / or ~/",
            p.display()
        ));
    }
    let not_there = || format!("{} is not a folder on this machine", p.display());
    let real = std::fs::canonicalize(&p).map_err(|_| not_there())?;
    if !real.is_dir() {
        return Err(not_there());
    }
    Ok(Some(real))
}

#[derive(Deserialize)]
struct ProjectQuery {
    project: Option<String>,
}

/// Whether git keeps `.claude/settings.local.json` out of the project's commits: `None` outside
/// a repository (or when git cannot say). Claude Code adds it to the global excludes when it makes
/// the file; one made by hand, or here, may not be.
async fn local_file_ignored(project: &Path) -> Option<bool> {
    let path = crate::server::operate::commands::login_path().await;
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["check-ignore", "-q", ".claude/settings.local.json"])
        .current_dir(project)
        .env("PATH", path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(std::time::Duration::from_secs(5), cmd.status()).await {
        Ok(Ok(s)) => match s.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

async fn inventory_route(Query(q): Query<ProjectQuery>) -> Json<Value> {
    let project = match project_of(q.project.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let places = match Places::from_env() {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let read = {
        let (places, project) = (places.clone(), project.clone());
        tokio::task::spawn_blocking(move || inventory::read(&places, project.as_deref())).await
    };
    let inv = match read {
        Ok(i) => i,
        Err(e) => return fail(format!("the files could not be read ({e})")),
    };
    let ignored = match &project {
        Some(p) => local_file_ignored(p).await,
        None => None,
    };
    let mut value = serde_json::to_value(&inv).unwrap_or(Value::Null);
    if let Value::Object(m) = &mut value {
        m.insert("localIgnored".into(), json!(ignored));
        // where each scope writes, for the page to say before a click
        let targets = json!({
            "local": project.as_ref().map(|p| inventory::project_files(p).2.display().to_string()),
            "project": project.as_ref().map(|p| inventory::project_files(p).1.display().to_string()),
            "user": places.user_settings().display().to_string(),
            "global": places.global.display().to_string(),
        });
        m.insert("targets".into(), targets);
        // for the page to write paths under it as `~/…`
        m.insert("home".into(), json!(std::env::var("HOME").ok()));
        // the folder as asked for: the page keeps the real path it was answered with instead
        m.insert("asked".into(), json!(q.project));
    }
    Json(json!({ "ok": true, "value": value }))
}

#[derive(Deserialize)]
struct ToggleBody {
    project: Option<String>,
    /// `server` or `plugin`
    kind: String,
    key: String,
    on: bool,
    /// local (the default), project or user
    scope: Option<String>,
}

async fn toggle_route(Json(b): Json<ToggleBody>) -> Json<Value> {
    let project = match project_of(b.project.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let kind = match b.kind.as_str() {
        "server" => write::Kind::Server,
        "plugin" => write::Kind::Plugin,
        other => return fail(format!("there is nothing of kind {other:?} to switch")),
    };
    // never the team's file unless the user picked its scope
    let scope = match b.scope.as_deref().map(Scope::parse).transpose() {
        Ok(s) => s.unwrap_or(Scope::Local),
        Err(e) => return fail(e),
    };
    let places = match Places::from_env() {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let backups = crate::server::settings::data_dir().join("claude-code-backups");
    let done = {
        let project = project.clone();
        tokio::task::spawn_blocking(move || {
            write::toggle(
                &places,
                project.as_deref(),
                kind,
                &b.key,
                b.on,
                scope,
                &backups,
            )
        })
        .await
    };
    match done {
        Ok(Ok(written)) => {
            // a local settings file made here that git would commit: say so
            let made_local = written
                .iter()
                .any(|w| w.created && w.path.ends_with(".claude/settings.local.json"));
            let warning = match (&project, made_local) {
                (Some(p), true) if local_file_ignored(p).await == Some(false) => {
                    Some("git does not ignore .claude/settings.local.json in this project: add it to .gitignore so your choices stay yours")
                }
                _ => None,
            };
            crate::server::ai::panel::changed("claude");
            Json(json!({ "ok": true, "value": { "written": written, "warning": warning } }))
        }
        Ok(Err(e)) => fail(e),
        Err(e) => fail(format!("the change could not be made ({e})")),
    }
}

#[derive(Deserialize)]
struct CheckBody {
    project: Option<String>,
    key: String,
    /// the user said yes to what the check runs or reaches: the fingerprint of what they were
    /// shown (see [`check::Ask`])
    #[serde(default)]
    confirm: Option<String>,
}

/// Check one server: at once when Claude Code would start or reach it itself, else only after
/// the user has seen exactly what runs and said yes (see [`check::gate`]). The answer is what it
/// learned, or what to ask (`ask`).
async fn check_route(Json(b): Json<CheckBody>) -> Json<Value> {
    let project = match project_of(b.project.as_deref()) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let places = match Places::from_env() {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let read = {
        let project = project.clone();
        tokio::task::spawn_blocking(move || inventory::read(&places, project.as_deref())).await
    };
    let Ok(inv) = read else {
        return fail("Claude Code's files could not be read");
    };
    let Some(server) = inv.servers.into_iter().find(|s| s.key == b.key) else {
        return fail("there is no such MCP server here (any more): reload the list");
    };
    // in a folder Claude Code does not trust, a command runs outside it, whoever defined it
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let cwd = match check::run_in(project.as_deref(), inv.trusted, home.as_deref()) {
        Some(c) => c,
        None if inventory::transport(&server.spec) == "stdio" => {
            return fail(format!(
                "{} would run inside this folder, which Claude Code does not trust yet, and there is no folder outside it to run it in: trust the folder in Claude Code first",
                server.name
            ))
        }
        None => PathBuf::from("/"),
    };
    let settings = project.as_deref().map(inventory::project_files);
    let approvals =
        check::Approvals::at(crate::server::settings::data_dir().join("claude-code-checks.json"));
    let plain = check::ask_for(&server, &cwd, String::new(), false);
    let gate = {
        let fingerprint = plain.fingerprint.clone();
        let (server, settings) = (server.clone(), settings.clone());
        let trusted = inv.trusted;
        tokio::task::spawn_blocking(move || {
            check::gate(
                &server,
                trusted,
                settings
                    .as_ref()
                    .map(|(_, s, l)| (s.as_path(), l.as_path())),
                approvals.has(&fingerprint),
            )
        })
        .await
    };
    match gate {
        Ok(check::Gate::Run) => {}
        Ok(check::Gate::Refuse(why)) => {
            eprintln!(
                "claude code: did not check {} ({}): the folder is not trusted",
                server.name, server.key
            );
            return fail(why);
        }
        Ok(check::Gate::Ask(why, remember)) => {
            if b.confirm.as_deref() != Some(plain.fingerprint.as_str()) {
                let changed = b.confirm.is_some();
                let mut ask = check::ask_for(&server, &cwd, why, remember);
                if changed {
                    ask.why = format!(
                        "Its definition changed since it was shown: look again. {}",
                        ask.why
                    );
                }
                return Json(json!({ "ok": true, "value": { "ask": ask } }));
            }
            eprintln!(
                "claude code: the user said yes to checking {} ({})",
                server.name, server.key
            );
            if remember {
                let fingerprint = plain.fingerprint.clone();
                let approvals = check::Approvals::at(
                    crate::server::settings::data_dir().join("claude-code-checks.json"),
                );
                if let Ok(Err(e)) =
                    tokio::task::spawn_blocking(move || approvals.add(&fingerprint)).await
                {
                    // the check still runs: it is asked again next time
                    eprintln!(
                        "claude code: the yes to checking {} could not be kept ({e})",
                        server.name
                    );
                }
            }
        }
        Err(e) => return fail(format!("the check could not be judged ({e})")),
    }
    let env = crate::server::operate::commands::login_env().await;
    let reach = check::check(&server, &cwd, &env).await;
    Json(json!({ "ok": true, "value": reach }))
}

#[cfg(test)]
mod tests {
    use super::project_of;

    #[test]
    fn a_project_is_a_whole_path_to_a_folder_keyed_as_claude_code_keys_it() {
        let dir = crate::server::scratch::Scratch::new("claude-proj", "");
        std::fs::create_dir_all(dir.join("proj/web")).unwrap();
        // the temporary folder is itself behind a link on macOS (/var is /private/var)
        let real = std::fs::canonicalize(dir.join("proj")).unwrap();
        let given = format!("{}/", dir.join("proj").display());
        assert_eq!(project_of(Some(&given)).unwrap().unwrap(), real);
        // `..` and a link resolve to the folder Claude Code would see
        let up = format!("{}/web/../", dir.join("proj").display());
        assert_eq!(project_of(Some(&up)).unwrap().unwrap(), real);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("proj"), dir.join("link")).unwrap();
            let link = dir.join("link").display().to_string();
            assert_eq!(project_of(Some(&link)).unwrap().unwrap(), real);
        }
        assert_eq!(project_of(Some("  ")).unwrap(), None);
        assert!(project_of(Some("relative/dir"))
            .unwrap_err()
            .contains("full path"));
        assert!(project_of(Some("/no/such/folder/conduit"))
            .unwrap_err()
            .contains("not a folder"));
    }

    #[test]
    fn the_routes_need_the_windows_session_key_and_no_assistant_tool_reaches_them() {
        // a page or a program on this machine is refused before a route runs (see `server::guard`)
        for path in [
            "/api/claude/inventory",
            "/api/claude/toggle",
            "/api/claude/check",
        ] {
            assert!(crate::server::needs_session(path), "{path}");
        }
        // the assistant's side (its MCP tools and endpoint): nothing there switches, checks or
        // reads Claude Code's servers
        fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    sources(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs" || x == "json") {
                    out.push((
                        p.display().to_string(),
                        std::fs::read_to_string(&p).unwrap(),
                    ));
                }
            }
        }
        let mut all = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/ai/mcp"),
            &mut all,
        );
        assert!(all.len() > 5);
        for (file, text) in all {
            for used in [
                "claude::check",
                "claude::write",
                "check_route",
                "/api/claude",
            ] {
                assert!(!text.contains(used), "{file} uses {used}");
            }
        }
    }
}
