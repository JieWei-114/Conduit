//! What the AI panel's Connect page uses (`/api/mcp/*`): the endpoint's address, adding it to
//! Claude Code, the token, every tool with how it has been used, and a connection test.

use axum::{
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};

use crate::server::ai::mask::MASK;
use crate::server::ai::panel;
use crate::server::text::shell_quote;

use super::auth::{replace_token, token, token_file};
use super::{slim_tool, Conduit};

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

/// The script Claude Code runs as the `conduit` entry's headers helper (`conduit-hook.sh headers`
/// names its own process on each request of the connection: how a hook finds its session,
/// docs/AI.md) and as its hooks. Conduit ships it, and Add to Claude Code puts it in place.
const HOOK_SCRIPT: &str = include_str!("../../../../../scripts/claude-code/conduit-hook.sh");

/// Where the script goes: `hooks/` of Claude Code's folder.
const HOOK_NAME: &str = "conduit-hook.sh";

/// What putting the script in place did.
#[derive(Debug, PartialEq)]
enum Placed {
    /// already there as shipped
    Same,
    /// written where there was none
    New,
    /// written over a different one, kept first under this name (beside it)
    Replaced(std::path::PathBuf),
}

/// Put the shipped script at `<config_dir>/hooks/conduit-hook.sh`, mode 755, unless it is there
/// as shipped. Written whole to a temporary file beside it, then renamed over it, so Claude Code
/// never runs half a script. A different one (the user's own changes, an older Conduit's) is kept
/// first, beside it. A symbolic link is never followed out of the folder: `hooks` itself being
/// one is refused, and a script that is one is kept as a link and replaced by the file.
fn place_hook(config_dir: &std::path::Path) -> Result<(std::path::PathBuf, Placed), String> {
    use std::io::{Read, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let hooks = config_dir.join("hooks");
    match std::fs::symlink_metadata(&hooks) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!("{} is a symbolic link", hooks.display()))
        }
        Ok(m) if !m.is_dir() => return Err(format!("{} is not a folder", hooks.display())),
        Ok(_) => {}
        Err(_) => std::fs::create_dir_all(&hooks)
            .map_err(|e| format!("{} could not be made ({e})", hooks.display()))?,
    }
    let script = hooks.join(HOOK_NAME);
    let there = match std::fs::symlink_metadata(&script) {
        Ok(m) if m.file_type().is_symlink() => Some(false),
        Ok(m) if m.is_file() => {
            // read without following a link put there since
            let mut now = Vec::new();
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&script)
                .and_then(|mut f| f.read_to_end(&mut now))
                .map_err(|e| format!("{} could not be read ({e})", script.display()))?;
            if now == HOOK_SCRIPT.as_bytes() {
                if m.permissions().mode() & 0o777 == 0o755 {
                    return Ok((script, Placed::Same));
                }
                // as shipped but not runnable as it should be: only the mode is put right
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).map_err(
                    |e| format!("{} could not be made runnable ({e})", script.display()),
                )?;
                return Ok((script, Placed::Same));
            }
            Some(true)
        }
        Ok(_) => return Err(format!("{} is not a file", script.display())),
        Err(_) => None,
    };

    // the whole script beside it first; `create_new` never opens what is already there
    let tmp = hooks.join(format!(".{HOOK_NAME}.{}.tmp", uuid::Uuid::new_v4()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&tmp)
        .and_then(|mut f| {
            f.write_all(HOOK_SCRIPT.as_bytes())?;
            // the umask may have taken bits off
            f.set_permissions(std::fs::Permissions::from_mode(0o755))?;
            f.sync_all()
        });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} could not be written ({e})", script.display()));
    }

    // a different one kept first, under a name not taken: a file by a second name (it stays
    // there whole while the new one goes over it), a link moved as it is
    let mut backup = None;
    if let Some(file) = there {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let mut kept = Err(std::io::Error::other("no name left"));
        for n in 0..100 {
            let name = match n {
                0 => format!("{HOOK_NAME}.{stamp}.bak"),
                n => format!("{HOOK_NAME}.{stamp}-{n}.bak"),
            };
            let to = hooks.join(name);
            if std::fs::symlink_metadata(&to).is_ok() {
                continue;
            }
            kept = if file {
                std::fs::hard_link(&script, &to)
                    .or_else(|_| std::fs::copy(&script, &to).map(|_| ()))
            } else {
                std::fs::rename(&script, &to)
            }
            .map(|()| to);
            break;
        }
        match kept {
            Ok(to) => backup = Some(to),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!(
                    "the one at {} could not be kept first ({e}), so it was left as it is",
                    script.display()
                ));
            }
        }
    }
    if let Err(e) = std::fs::rename(&tmp, &script) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{} could not be written ({e})", script.display()));
    }
    Ok((script, backup.map_or(Placed::New, Placed::Replaced)))
}

/// The headers helper for the entry, with the script in place (its absolute path: a `~` is
/// expanded only where Claude Code runs it through a shell), and what to tell the user: that
/// their own copy was kept, or why the entry goes without it.
fn hook_for_entry(config_dir: &std::path::Path) -> (Option<String>, Option<String>) {
    match place_hook(config_dir) {
        Ok((script, placed)) => {
            let path = script.to_string_lossy();
            // quoted only where a shell would split or expand it
            let plain = path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-+@%,:".contains(c));
            let helper = if plain {
                path.to_string()
            } else {
                shell_quote(&path)
            };
            let note = match placed {
                Placed::Same => None,
                Placed::New => {
                    eprintln!("mcp: installed {}", script.display());
                    None
                }
                Placed::Replaced(kept) => {
                    eprintln!(
                        "mcp: replaced {} (the one there kept as {})",
                        script.display(),
                        kept.display()
                    );
                    Some(format!(
                        "{} was not Conduit's: it is kept as {}, and Conduit's is in its place.",
                        script.display(),
                        kept.display()
                    ))
                }
            };
            (Some(format!("{helper} headers")), note)
        }
        Err(e) => {
            eprintln!("mcp: headers helper not installed: {e}");
            (
                None,
                Some(format!(
                    "Added without the headers helper: {e}. Conduit's hooks then tell Claude Code sessions apart only when one runs per folder (docs/AI.md, \"Claude Code hooks\")."
                )),
            )
        }
    }
}

/// The whole `conduit` entry Claude Code keeps: the address, the token in the header, and the
/// headers helper when its script is in place (`claude mcp add` has no flag for that one, so the
/// entry goes in as JSON).
fn claude_entry(url: &str, token: &str, helper: Option<&str>) -> Value {
    let mut entry = json!({
        "type": "http",
        "url": url,
        "headers": { "Authorization": format!("Bearer {token}") },
    });
    if let Some(h) = helper {
        entry["headersHelper"] = json!(h);
    }
    entry
}

/// The command to run by hand where the token is in a file (`read` prints it): the same entry
/// as [`claude_add`] makes, the token read as the command runs, but without the headers helper.
/// A command that also wrote the script would have to do in a shell what Add to Claude Code does
/// with care (keep a changed copy, refuse a link, write it whole), and would be a long paste to
/// check before running it; an entry naming a script that is not there is the failure this
/// avoids. The helper matters only to the hooks, which the user sets up by hand anyway: the page
/// says so, and docs/AI.md gives the two steps.
fn by_hand(url: &str, read: &str) -> String {
    // the JSON in single quotes, as written; the token's place (`\u0000` in it) is left for
    // the command that prints it, in double quotes
    let entry = claude_entry(url, "\u{0}", None)
        .to_string()
        .replace("\\u0000", &format!("'\"$({read})\"'"));
    format!("claude mcp add-json -s user conduit '{entry}'")
}

/// The `claude` arguments that add Conduit to Claude Code for every project (an older entry of
/// that name removed first, else `add-json` refuses), the token in the header.
fn claude_add_args(url: &str, token: &str, helper: Option<&str>) -> [Vec<String>; 2] {
    let remove = ["mcp", "remove", "conduit", "-s", "user"];
    let add = ["mcp", "add-json", "-s", "user", "conduit"];
    [
        remove.iter().map(|s| s.to_string()).collect(),
        add.iter()
            .map(|s| s.to_string())
            .chain([claude_entry(url, token, helper).to_string()])
            .collect(),
    ]
}

/// Add Conduit to Claude Code: the headers helper's script put in place first (the entry names
/// it only once it is there), then `claude` run with the user's own PATH, the token passed as an
/// argument (never through a shell, so never in a history). Claude Code keeps it in its own
/// settings (`~/.claude.json`). Only the script: the hooks in `settings.json` stay the user's.
async fn claude_add() -> Json<Value> {
    let Some(token) = token() else {
        return Json(
            json!({ "ok": false, "error": "no token: it could not be kept (see Conduit's log)" }),
        );
    };
    let url = format!("http://localhost:{}/mcp", crate::server::port());
    // Claude Code's folder as it finds it (`$CLAUDE_CONFIG_DIR`, else `~/.claude`)
    let (helper, note) = match crate::server::ai::claude::inventory::Places::from_env() {
        Ok(places) => hook_for_entry(&places.config_dir),
        Err(e) => {
            eprintln!("mcp: headers helper not installed: {e}");
            (
                None,
                Some(format!("Added without the headers helper: {e}.")),
            )
        }
    };
    let path = crate::server::operate::commands::login_path().await;
    let [remove, add] = claude_add_args(&url, &token, helper.as_deref());
    let run = |args: Vec<String>| {
        let path = path.clone();
        async move {
            let mut cmd = tokio::process::Command::new("claude");
            cmd.args(&args)
                .env("PATH", path)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            // set but empty, Claude Code would take it as a folder (the one it runs in); Conduit
            // reads it as not set (`claude::inventory`), so Claude Code is given it the same way
            if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|v| v.is_empty()) {
                cmd.env_remove("CLAUDE_CONFIG_DIR");
            }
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
        text.replace(token.as_str(), MASK).trim().to_string()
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
            eprintln!(
                "mcp: added to Claude Code ({url}, headers helper {})",
                if helper.is_some() {
                    "with it"
                } else {
                    "without it"
                }
            );
            Json(json!({ "ok": true, "said": said(&o), "helper": helper, "note": note }))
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
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;

    use crate::server::scratch::Scratch;

    /// The entry `claude_add` would give Claude Code, with what the user is told.
    fn entry_for(config_dir: &Path) -> (Value, Option<String>) {
        let (helper, note) = super::hook_for_entry(config_dir);
        let [_, add] =
            super::claude_add_args("http://localhost:7788/mcp", "tok-1", helper.as_deref());
        (serde_json::from_str(&add[5]).unwrap(), note)
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn claude_code_gets_the_whole_entry_for_every_project_replacing_an_older_one() {
        // Arrange / Act
        let [remove, add] = super::claude_add_args(
            "http://localhost:7788/mcp",
            "tok-1",
            Some("/h/x.sh headers"),
        );
        // Assert: removed first, then added whole, the headers helper with it
        assert_eq!(remove, ["mcp", "remove", "conduit", "-s", "user"]);
        assert_eq!(&add[..5], ["mcp", "add-json", "-s", "user", "conduit"]);
        assert_eq!(add.len(), 6);
        let entry: Value = serde_json::from_str(&add[5]).unwrap();
        assert_eq!(
            entry,
            json!({
                "type": "http",
                "url": "http://localhost:7788/mcp",
                "headers": { "Authorization": "Bearer tok-1" },
                "headersHelper": "/h/x.sh headers",
            })
        );
    }

    #[test]
    fn a_missing_script_is_installed_runnable_and_the_entry_names_it_by_its_whole_path() {
        // Arrange: a fresh machine, not even Claude Code's folder there
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        // Act
        let (entry, note) = entry_for(&dir);
        // Assert
        let script = dir.join("hooks/conduit-hook.sh");
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            super::HOOK_SCRIPT
        );
        assert_eq!(mode(&script), 0o755);
        assert_eq!(
            entry["headersHelper"],
            json!(format!("{} headers", script.display()))
        );
        assert_eq!(note, None);
        // nothing else left in the folder (no temporary file)
        assert_eq!(std::fs::read_dir(dir.join("hooks")).unwrap().count(), 1);
    }

    #[test]
    fn a_path_a_shell_would_split_is_quoted() {
        // Arrange: CLAUDE_CONFIG_DIR with a space in it
        let home = Scratch::new("home", "");
        let dir = home.join("Claude Code");
        // Act
        let (entry, _) = entry_for(&dir);
        // Assert
        let script = dir.join("hooks/conduit-hook.sh");
        assert_eq!(
            entry["headersHelper"],
            json!(format!("'{}' headers", script.display()))
        );
    }

    #[test]
    fn the_script_as_shipped_is_left_untouched() {
        // Arrange
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        super::place_hook(&dir).unwrap();
        let script = dir.join("hooks/conduit-hook.sh");
        let before = std::fs::metadata(&script).unwrap();
        // Act
        let (placed, again) = (super::place_hook(&dir).unwrap().1, entry_for(&dir));
        // Assert: the same file, not rewritten
        assert_eq!(placed, super::Placed::Same);
        let after = std::fs::metadata(&script).unwrap();
        assert_eq!(
            (after.ino(), after.mtime_nsec(), after.mtime()),
            (before.ino(), before.mtime_nsec(), before.mtime())
        );
        assert!(again.0["headersHelper"].is_string());
        assert_eq!(again.1, None);
    }

    #[test]
    fn a_changed_script_is_kept_first_then_replaced() {
        // Arrange: the user's own version
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        let script = dir.join("hooks/conduit-hook.sh");
        std::fs::write(&script, "#!/bin/sh\necho mine\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Act
        let (entry, note) = entry_for(&dir);
        // Assert: Conduit's in place, theirs beside it as it was, and the user told where
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            super::HOOK_SCRIPT
        );
        assert_eq!(mode(&script), 0o755);
        let kept: Vec<_> = std::fs::read_dir(dir.join("hooks"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p != &script)
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept[0].to_string_lossy().ends_with(".bak"), "{kept:?}");
        assert_eq!(
            std::fs::read_to_string(&kept[0]).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        assert!(entry["headersHelper"].is_string());
        assert!(note.unwrap().contains(&*kept[0].to_string_lossy()));
    }

    #[test]
    fn a_link_is_never_written_through() {
        // Arrange: the script a link to a file outside the folder
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        let outside = home.join("elsewhere.sh");
        std::fs::write(&outside, "outside\n").unwrap();
        let script = dir.join("hooks/conduit-hook.sh");
        std::os::unix::fs::symlink(&outside, &script).unwrap();
        // Act
        let (entry, note) = entry_for(&dir);
        // Assert: the file outside unchanged, the link kept, Conduit's a file of its own
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
        assert!(!std::fs::symlink_metadata(&script)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(&script).unwrap(),
            super::HOOK_SCRIPT
        );
        assert!(entry["headersHelper"].is_string());
        assert!(note.is_some());

        // Arrange: `hooks` itself a link out of the folder
        let other = Scratch::new("home", "");
        let dir = other.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        let away = other.join("away");
        std::fs::create_dir_all(&away).unwrap();
        std::os::unix::fs::symlink(&away, dir.join("hooks")).unwrap();
        // Act
        let (entry, note) = entry_for(&dir);
        // Assert: nothing written there, the entry without the helper
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
        assert!(entry.get("headersHelper").is_none());
        assert!(note.unwrap().contains("symbolic link"));
    }

    #[test]
    fn a_folder_it_cannot_write_gives_the_entry_without_the_helper_and_says_why() {
        // Arrange
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        std::fs::create_dir_all(dir.join("hooks")).unwrap();
        std::fs::set_permissions(dir.join("hooks"), std::fs::Permissions::from_mode(0o555))
            .unwrap();
        // Act
        let (entry, note) = entry_for(&dir);
        std::fs::set_permissions(dir.join("hooks"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        // Assert
        assert_eq!(
            entry,
            json!({
                "type": "http",
                "url": "http://localhost:7788/mcp",
                "headers": { "Authorization": "Bearer tok-1" },
            })
        );
        let note = note.unwrap();
        assert!(
            note.starts_with("Added without the headers helper:"),
            "{note}"
        );
        assert!(!dir.join("hooks/conduit-hook.sh").exists());
    }

    #[test]
    fn the_installed_script_names_its_caller_in_headers_mode() {
        // Arrange
        let home = Scratch::new("home", "");
        let dir = home.join(".claude");
        let (entry, _) = entry_for(&dir);
        let helper = entry["headersHelper"].as_str().unwrap();
        // Act: run as Claude Code runs it, through a shell; the shell's parent is this process
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(helper)
            .env("HOME", &*home)
            .output()
            .unwrap();
        // Assert
        let named: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            named,
            json!({ "X-Conduit-Client-Pid": std::process::id().to_string() })
        );
    }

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
