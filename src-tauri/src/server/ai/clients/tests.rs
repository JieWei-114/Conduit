//! Connect and Remove for every client, in a home folder of the test's own: what each writes,
//! that twice is the same as once, that the owner's other settings stay byte for byte, and that
//! a broken file or a link is refused with nothing written.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::*;
use crate::server::scratch::Scratch;

struct T {
    _dir: Scratch,
    home: PathBuf,
    homes: Homes,
    setup: Setup,
    backups: PathBuf,
}

fn t() -> T {
    let dir = Scratch::new("clients", "");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let home = std::fs::canonicalize(dir.join("home")).unwrap();
    // the helper: a program that is there
    let helper = home.join("Apps/conduit.app/Contents/MacOS/conduit-app");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::write(&helper, "").unwrap();
    let homes = Homes {
        claude: Places {
            config_dir: home.join(".claude"),
            global: home.join(".claude.json"),
            managed: vec![],
            managed_mcp: vec![],
        },
        codex: home.join(".codex"),
        home: home.clone(),
    };
    T {
        backups: home.join("backups"),
        home,
        homes,
        setup: Setup {
            url: "http://localhost:7788/mcp".into(),
            token: "t0k".into(),
            helper,
        },
        _dir: dir,
    }
}

impl T {
    fn write(&self, rel: &str, text: &str) {
        let p = self.home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.home.join(rel)).unwrap_or_default()
    }
    fn json(&self, rel: &str) -> Value {
        serde_json::from_str(&self.read(rel)).unwrap()
    }
    /// Connect, with Codex's hook list as `codex app-server` gives it: each hook's key, command
    /// and a hash (here, made up from the command)
    fn connect(&self, k: Kind) -> Result<Done, String> {
        connect(k, &self.homes, &self.setup, &self.backups, &|| Some(self.codex_list()))
    }
    fn codex_list(&self) -> HookList {
        let file = self.home.join(".codex/hooks.json").display().to_string();
        let v = self.json(".codex/hooks.json");
        let mut out = vec![];
        for (e, groups) in v["hooks"].as_object().unwrap() {
            for (g, grp) in groups.as_array().unwrap().iter().enumerate() {
                for (h, x) in grp["hooks"].as_array().unwrap().iter().enumerate() {
                    let c = x["command"].as_str().unwrap().to_string();
                    let hash = format!("sha256:{}", c.len());
                    out.push((format!("{file}:{}:{g}:{h}", codex::snake(e)), c, hash));
                }
            }
        }
        out
    }
    fn remove(&self, k: Kind) -> Result<Done, String> {
        remove(k, &self.homes, &self.backups)
    }
    fn state(&self, k: Kind) -> ClientState {
        state(k, &self.homes, &self.setup)
    }
    fn cmd(&self, k: Kind) -> String {
        self.setup.hook_command(k)
    }
}

/// The owner's settings files as they were before any Connect: other servers, other hooks (a
/// security tool's in Codex's), comments in TOML, odd spacing.
const OWN: &[(&str, &str)] = &[
    (".claude.json", "{\n  \"numStartups\": 3,\n  \"mcpServers\": {\n    \"grafana\": { \"type\": \"http\", \"url\": \"http://g/mcp\" }\n  },\n  \"projects\": { \"/x\": { \"allowedTools\": [] } }\n}\n"),
    (".claude/settings.json", "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [{ \"hooks\": [{ \"type\": \"command\", \"command\": \"say done\" }] }]\n  }\n}\n"),
    (".codex/config.toml", "# mine\nmodel = \"gpt-5\"\n\n[features]\nhooks = true\n\n# BEGIN security hook trust\n[hooks.state.\"HOOKS:session_start:0:0\"]\ntrusted_hash = \"sha256:sec\"\n# END security hook trust\n"),
    (".codex/hooks.json", "{\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": [\n          { \"type\": \"command\", \"command\": \"/usr/local/bin/security-agent hook session-start\" }\n        ]\n      }\n    ],\n    \"PreToolUse\": [{ \"matcher\": \"*\", \"hooks\": [{ \"type\": \"command\", \"command\": \"/usr/local/bin/security-agent hook pre-tool\" }] }]\n  }\n}\n"),
    (".cursor/mcp.json", "{ \"mcpServers\": { \"linear\": { \"url\": \"https://mcp.linear.app/mcp\" } } }\n"),
    (".cursor/hooks.json", "{\n  \"version\": 1,\n  \"hooks\": {\n    \"stop\": [{ \"command\": \"./audit.sh\" }]\n  }\n}\n"),
    ("Library/Application Support/Claude/claude_desktop_config.json", "{\n  \"preferences\": { \"menuBarEnabled\": false },\n  \"mcpServers\": { \"fs\": { \"command\": \"npx\", \"args\": [\"-y\", \"fs\"] } }\n}\n"),
    (".gemini/config/mcp_config.json", "{\n  \"mcpServers\": {\n    \"maps\": { \"url\": \"https://maps/mcp\" }\n  }\n}\n"),
    (".gemini/config/hooks.json", "{\n  \"lint-checker\": {\n    \"PostToolUse\": [{ \"matcher\": \"run_command\", \"hooks\": [{ \"type\": \"command\", \"command\": \"./lint.sh\" }] }]\n  }\n}\n"),
];

fn lay_out(t: &T) {
    for (rel, text) in OWN {
        let text = text.replace("HOOKS", &t.home.join(".codex/hooks.json").display().to_string());
        t.write(rel, &text);
    }
}

fn own(t: &T, rel: &str) -> String {
    OWN.iter()
        .find(|(r, _)| *r == rel)
        .unwrap()
        .1
        .replace("HOOKS", &t.home.join(".codex/hooks.json").display().to_string())
}

#[test]
fn every_client_connects_once_twice_the_same_and_removes_to_the_owners_bytes() {
    for k in ALL {
        // Arrange
        let t = t();
        lay_out(&t);
        let files: Vec<PathBuf> = [Some(t.homes.mcp_file(k)), t.homes.hooks_file(k)]
            .into_iter()
            .flatten()
            .collect();
        let rel = |p: &Path| p.strip_prefix(&t.home).unwrap().display().to_string();
        assert_eq!(t.state(k).state, "off", "{}", k.name());

        // Act: connect
        let done = t.connect(k).unwrap();

        // Assert: every file written once, a copy of each kept, the state connected
        assert_eq!(done.written.len(), files.len(), "{}: {:?}", k.name(), done.written);
        for w in &done.written {
            let copy = std::fs::read_to_string(w.backup.as_ref().unwrap()).unwrap();
            assert_eq!(copy, own(&t, &rel(Path::new(&w.path))), "{}", k.name());
        }
        let s = t.state(k);
        assert_eq!((s.state, &s.changes), ("on", &vec![]), "{}", k.name());

        // twice: nothing written, nothing changed
        let snapshot: Vec<String> = files.iter().map(|f| t.read(&rel(f))).collect();
        let again = t.connect(k).unwrap();
        assert!(again.written.is_empty(), "{}: {:?}", k.name(), again.written);
        assert_eq!(files.iter().map(|f| t.read(&rel(f))).collect::<Vec<_>>(), snapshot);

        // Remove: what the owner had, byte for byte
        t.remove(k).unwrap();
        for f in &files {
            assert_eq!(t.read(&rel(f)), own(&t, &rel(f)), "{} {}", k.name(), rel(f));
        }
        assert_eq!(t.state(k).state, "off", "{}", k.name());
        // and again: nothing to take out
        assert!(t.remove(k).unwrap().written.is_empty(), "{}", k.name());
    }
}

#[test]
fn each_client_gets_its_own_shape() {
    let t = t();
    for k in ALL {
        t.connect(k).unwrap();
    }
    let auth = "Bearer t0k";
    // Claude Code: the whole entry, headers helper included; its three hooks
    assert_eq!(
        t.json(".claude.json")["mcpServers"]["conduit"],
        json!({ "type": "http", "url": t.setup.url, "headers": { "Authorization": auth }, "headersHelper": t.setup.command("headers") })
    );
    let cc = t.json(".claude/settings.json");
    for e in ["SessionStart", "PreCompact", "SessionEnd"] {
        assert_eq!(cc["hooks"][e][0]["hooks"][0]["command"], t.cmd(Kind::ClaudeCode));
    }
    // Codex: TOML, a fixed header (no variable to set in a shell profile)
    let toml: toml::Value = toml::from_str(&t.read(".codex/config.toml")).unwrap();
    assert_eq!(toml["mcp_servers"]["conduit"]["url"].as_str(), Some(t.setup.url.as_str()));
    assert_eq!(toml["mcp_servers"]["conduit"]["http_headers"]["Authorization"].as_str(), Some(auth));
    assert_eq!(t.json(".codex/hooks.json")["hooks"]["PreCompact"][0]["hooks"][0]["command"], t.cmd(Kind::Codex));
    // Cursor: flat hooks beside version 1
    let cu = t.json(".cursor/hooks.json");
    assert_eq!(cu["version"], 1);
    assert_eq!(cu["hooks"]["sessionStart"], json!([{ "command": t.cmd(Kind::Cursor) }]));
    assert_eq!(t.json(".cursor/mcp.json")["mcpServers"]["conduit"]["headers"]["Authorization"], auth);
    // Claude Desktop: a command, the bridge; the token in its environment
    let d = &t.json("Library/Application Support/Claude/claude_desktop_config.json")["mcpServers"]["conduit"];
    assert_eq!(d["command"], t.setup.helper.display().to_string());
    assert_eq!(d["args"], json!(["stdio"]));
    assert_eq!(d["env"]["CONDUIT_MCP_TOKEN"], auth);
    // Antigravity: its own key in hooks.json, SessionStart only
    assert_eq!(
        t.json(".gemini/config/hooks.json"),
        json!({ "conduit": { "SessionStart": [{ "hooks": [{ "type": "command", "command": t.cmd(Kind::Antigravity), "timeout": 10 }] }] } })
    );
    assert_eq!(t.json(".gemini/config/mcp_config.json")["mcpServers"]["conduit"]["url"], t.setup.url);
    // new files are the owner's alone: they hold the token
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(t.home.join(".cursor/mcp.json")).unwrap().permissions().mode() & 0o077;
        assert_eq!(mode, 0);
    }
}

#[test]
fn a_broken_file_or_a_link_is_refused_and_nothing_is_written() {
    for k in ALL {
        let t = t();
        let mcp = t.homes.mcp_file(k);
        let rel = mcp.strip_prefix(&t.home).unwrap().display().to_string();
        let broken = if k == Kind::Codex { "[mcp_servers\nurl =" } else { "{ \"mcpServers\": { }, }" };
        t.write(&rel, broken);
        let e = t.connect(k).unwrap_err();
        assert!(e.contains("nothing was written"), "{}: {e}", k.name());
        assert_eq!(t.read(&rel), broken);
        assert!(t.remove(k).is_err());
        // the hooks file broken, the MCP file fine: still nothing written anywhere
        if let Some(h) = t.homes.hooks_file(k) {
            std::fs::remove_file(&mcp).unwrap();
            let hrel = h.strip_prefix(&t.home).unwrap().display().to_string();
            t.write(&hrel, "{ broken");
            assert!(t.connect(k).is_err(), "{}", k.name());
            assert!(!mcp.exists(), "{}: the MCP file was written", k.name());
            assert_eq!(t.read(&hrel), "{ broken");
            std::fs::remove_file(&h).unwrap();
        }
        // a link: not written through, and left a link
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&mcp);
            t.write("dotfiles/mine", if k == Kind::Codex { "model = \"x\"\n" } else { "{}\n" });
            std::os::unix::fs::symlink(t.home.join("dotfiles/mine"), &mcp).unwrap();
            let e = t.connect(k).unwrap_err();
            assert!(e.contains("symbolic link"), "{}: {e}", k.name());
            assert!(std::fs::symlink_metadata(&mcp).unwrap().file_type().is_symlink());
            assert_eq!(t.read("dotfiles/mine"), if k == Kind::Codex { "model = \"x\"\n" } else { "{}\n" });
        }
    }
}

#[test]
fn a_changed_setup_is_named_and_connect_puts_it_right() {
    let t = t();
    lay_out(&t);
    t.connect(Kind::Cursor).unwrap();
    t.connect(Kind::ClaudeCode).unwrap();
    // a new token, Conduit on another port, the app moved
    let moved = Setup {
        url: "http://localhost:7799/mcp".into(),
        token: "new".into(),
        helper: t.home.join("Elsewhere/conduit-app"),
    };
    std::fs::create_dir_all(moved.helper.parent().unwrap()).unwrap();
    std::fs::write(&moved.helper, "").unwrap();
    let s = state(Kind::Cursor, &t.homes, &moved);
    assert_eq!(s.state, "changed");
    let said = s.changes.join(" | ");
    assert!(said.contains("7788") && said.contains("older token") && said.contains("hooks"), "{said}");
    // the helper gone
    std::fs::remove_file(&t.setup.helper).unwrap();
    let s = state(Kind::ClaudeCode, &t.homes, &moved);
    assert!(s.changes.join(" ").contains("is gone"), "{:?}", s.changes);
    // Connect again, with what Conduit is now: on, the owner's hooks still there
    connect(Kind::Cursor, &t.homes, &moved, &t.backups, &|| None).unwrap();
    assert_eq!(state(Kind::Cursor, &t.homes, &moved).state, "on");
    assert_eq!(t.json(".cursor/hooks.json")["hooks"]["stop"], json!([{ "command": "./audit.sh" }]));
    assert_eq!(t.json(".cursor/hooks.json")["hooks"]["sessionStart"].as_array().unwrap().len(), 1);
}

#[test]
fn an_older_conduits_hooks_are_replaced_and_others_in_their_group_kept() {
    let t = t();
    t.write(
        ".claude/settings.json",
        "{\n  \"hooks\": {\n    \"SessionStart\": [\n      { \"hooks\": [{ \"type\": \"command\", \"command\": \"echo hi\" }, { \"type\": \"command\", \"command\": \"~/.claude/hooks/conduit-hook.sh\" }] }\n    ],\n    \"PostCompact\": [{ \"hooks\": [{ \"type\": \"command\", \"command\": \"~/.claude/hooks/conduit-hook.sh\" }] }]\n  }\n}\n",
    );
    t.connect(Kind::ClaudeCode).unwrap();
    let v = t.json(".claude/settings.json");
    assert_eq!(v["hooks"]["SessionStart"][0]["hooks"], json!([{ "type": "command", "command": "echo hi" }]));
    assert_eq!(v["hooks"]["SessionStart"][1]["hooks"][0]["command"], t.cmd(Kind::ClaudeCode));
    assert!(v["hooks"].get("PostCompact").is_none(), "{v}");
}

#[test]
fn codex_trust_is_written_for_conduits_hooks_and_follows_the_owners_when_they_move() {
    // Arrange: the security tool's hook is trusted; a hook of the owner's comes after Conduit's
    let t = t();
    lay_out(&t);
    let file = t.home.join(".codex/hooks.json").display().to_string();
    let cmd = t.cmd(Kind::Codex);
    // Act
    t.connect(Kind::Codex).unwrap();
    // Assert: each of Conduit's hooks trusted, the owner's trust untouched
    let doc = codex::parse(&t.read(".codex/config.toml")).unwrap();
    let trust = codex::trust(&doc);
    assert_eq!(trust[&format!("{file}:session_start:0:0")], "sha256:sec");
    for key in ["session_start:1:0", "pre_compact:0:0", "session_end:0:0"] {
        assert_eq!(trust[&format!("{file}:{key}")], format!("sha256:{}", cmd.len()), "{key}");
    }
    assert!(t.read(".codex/config.toml").contains("# BEGIN security hook trust"));
    assert_eq!(t.state(Kind::Codex).state, "on");
    // the owner adds a hook after Conduit's, trusted; then Remove: theirs moves up a place
    let mut v = t.json(".codex/hooks.json");
    v["hooks"]["SessionStart"].as_array_mut().unwrap().push(json!({ "hooks": [{ "type": "command", "command": "later" }] }));
    t.write(".codex/hooks.json", &serde_json::to_string_pretty(&v).unwrap());
    let with_later = codex::change_trust(&t.read(".codex/config.toml"), &codex::TrustChange { set: vec![(format!("{file}:session_start:2:0"), "sha256:later".into())], ..Default::default() }).unwrap();
    t.write(".codex/config.toml", &with_later);
    t.remove(Kind::Codex).unwrap();
    let trust = codex::trust(&codex::parse(&t.read(".codex/config.toml")).unwrap());
    assert_eq!(trust.len(), 2, "{trust:?}");
    assert_eq!(trust[&format!("{file}:session_start:0:0")], "sha256:sec");
    assert_eq!(trust[&format!("{file}:session_start:1:0")], "sha256:later");
    // without Codex to ask: connected, and the page says Codex will ask
    let done = connect(Kind::Codex, &t.homes, &t.setup, &t.backups, &|| None).unwrap();
    assert!(done.notes.join(" ").contains("trust"), "{:?}", done.notes);
    assert!(t.state(Kind::Codex).changes.join(" ").contains("not trusted"));
}

#[test]
fn the_rules_block_is_added_once_shown_first_and_removed_leaving_the_file() {
    let t = t();
    let proj = t.home.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join("AGENTS.md"), "# Team\n").unwrap();
    let f = rules::file_for("codex", &proj).unwrap();
    let s = rules::state(&f);
    assert!(!s.has && !s.creates && s.adds == rules::block());
    write_rules(&f, true, &t.backups).unwrap();
    assert!(write_rules(&f, true, &t.backups).unwrap().is_none(), "added twice");
    assert!(rules::state(&f).has);
    write_rules(&f, false, &t.backups).unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "# Team\n");
    // a Cursor rule Conduit makes goes whole
    let m = rules::file_for("cursor", &proj).unwrap();
    assert!(rules::state(&m).creates);
    write_rules(&m, true, &t.backups).unwrap();
    assert!(std::fs::read_to_string(&m).unwrap().contains("alwaysApply: true"));
    write_rules(&m, false, &t.backups).unwrap();
    assert!(!m.exists());
    assert!(rules::file_for("claude-desktop", &proj).is_none());
}

#[test]
fn the_routes_need_the_windows_session_key_and_no_assistant_tool_reaches_them() {
    for path in ["/api/clients", "/api/clients/connect", "/api/clients/remove", "/api/clients/rules"] {
        assert!(crate::server::needs_session(path), "{path}");
    }
    // the assistant's side (its MCP tools and endpoint) never writes a client's settings
    fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push((p.display().to_string(), std::fs::read_to_string(&p).unwrap()));
            }
        }
    }
    let mut all = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server/ai/mcp"), &mut all);
    assert!(all.len() > 5);
    for (file, text) in all {
        for used in ["clients::", "/api/clients"] {
            assert!(!text.contains(used), "{file} uses {used}");
        }
    }
}

#[test]
fn a_hook_of_conduits_from_elsewhere_is_changed_in_place_and_the_owners_keep_their_places_and_trust() {
    // Arrange: an older Conduit's hook first, the security tool's after it, trusted at 1:0
    let t = t();
    let file = t.home.join(".codex/hooks.json").display().to_string();
    t.write(".codex/hooks.json", "{\n  \"hooks\": {\n    \"SessionStart\": [\n      { \"hooks\": [{ \"type\": \"command\", \"command\": \"/Old/conduit.app/Contents/MacOS/conduit-app hook --client codex\" }] },\n      { \"hooks\": [{ \"type\": \"command\", \"command\": \"security start\" }] }\n    ]\n  }\n}\n");
    t.write(".codex/config.toml", &format!("[hooks.state.\"{file}:session_start:1:0\"]\ntrusted_hash = \"sha256:sec\"\n"));
    // Act
    t.connect(Kind::Codex).unwrap();
    // Assert: Conduit's at 0, theirs still at 1 with its trust
    let v = t.json(".codex/hooks.json");
    assert_eq!(v["hooks"]["SessionStart"][0]["hooks"][0]["command"], t.cmd(Kind::Codex));
    assert_eq!(v["hooks"]["SessionStart"][1]["hooks"][0]["command"], "security start");
    let trust = codex::trust(&codex::parse(&t.read(".codex/config.toml")).unwrap());
    assert_eq!(trust[&format!("{file}:session_start:1:0")], "sha256:sec");
    assert_eq!(t.state(Kind::Codex).state, "on");
}

#[test]
fn a_file_others_could_read_is_made_the_owners_once_it_holds_the_token() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let t = t();
        t.write(".cursor/mcp.json", "{}\n");
        let p = t.home.join(".cursor/mcp.json");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        let done = t.connect(Kind::Cursor).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(done.notes.join(" ").contains("readable by you alone"), "{:?}", done.notes);
    }
}

#[test]
fn a_folder_further_up_that_is_a_link_is_refused_too() {
    #[cfg(unix)]
    {
        // ~/.gemini a link into a dotfiles repository; ~/.gemini/config a real folder in it
        let t = t();
        std::fs::create_dir_all(t.home.join("dotfiles/gemini/config")).unwrap();
        std::os::unix::fs::symlink(t.home.join("dotfiles/gemini"), t.home.join(".gemini")).unwrap();
        let e = t.connect(Kind::Antigravity).unwrap_err();
        assert!(e.contains("symbolic link"), "{e}");
        assert!(std::fs::read_dir(t.home.join("dotfiles/gemini/config")).unwrap().next().is_none());
        // a project's .cursor that is a link: no rule written through it
        let proj = t.home.join("proj");
        std::fs::create_dir_all(t.home.join("elsewhere/rules")).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::os::unix::fs::symlink(t.home.join("elsewhere"), proj.join(".cursor")).unwrap();
        let m = rules::file_for("cursor", &proj).unwrap();
        assert!(write_rules(&m, true, &t.backups).unwrap_err().contains("symbolic link"));
        assert!(!t.home.join("elsewhere/rules/conduit.mdc").exists());
    }
}
