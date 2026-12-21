//! A client's hooks file, merged: Conduit's own hooks found among everyone else's, added or
//! taken out one item at a time, every other hook (a security tool's, the user's) left as it is.
//!
//! Three layouts, as the clients read them:
//! - nested (Claude Code `settings.json`, Codex `hooks.json`): `hooks › Event › [ { matcher?,
//!   hooks: [ { type, command } ] } ]`. Conduit adds a group of its own per event.
//! - flat (Cursor `hooks.json`): `hooks › event › [ { command } ]`, beside `version: 1`.
//! - keyed (Antigravity `hooks.json`): a top-level key per hook set; Conduit's is `conduit`.
//!
//! A hook is Conduit's when it runs Conduit's helper (`… conduit-app hook`, the development
//! server's `… /target/…/serve hook`) or the script older versions installed (`conduit-hook.sh`).

use serde_json::{json, Value};

use super::Edit;

/// How a client lays its hooks out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Nested,
    Flat,
    Keyed,
}

/// The first word of a command as a shell reads it: a plain word, or one in single quotes
/// (`'…'\''…'`, as `shell_quote` writes a path with a space in it).
fn first_word(cmd: &str) -> (String, &str) {
    let s = cmd.trim_start();
    let mut word = String::new();
    let mut chars = s.char_indices().peekable();
    let mut quoted = false;
    while let Some((i, c)) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => {
                if let Some((_, n)) = chars.next() {
                    word.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => return (word, &s[i..]),
            c => word.push(c),
        }
    }
    (word, "")
}

/// Whether `cmd` runs Conduit's hook helper (any version, from any place).
pub fn is_ours(cmd: &str) -> bool {
    let (program, rest) = first_word(cmd);
    let path = std::path::Path::new(&program);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name == "conduit-hook.sh" {
        return true;
    }
    let args: Vec<&str> = rest.split_whitespace().collect();
    match name {
        "conduit-app" => args.first() == Some(&"hook"),
        // the development server, as Conduit's repository builds it: `src-tauri/target/<profile>/serve`
        "serve" => {
            let built = path
                .parent()
                .and_then(|p| p.parent())
                .is_some_and(|t| t.ends_with("src-tauri/target"));
            built && args.first() == Some(&"hook") && args.contains(&"--client")
        }
        _ => false,
    }
}

/// The program a command of ours runs (its first word), to tell whether it is still there.
pub fn program_of(cmd: &str) -> String {
    first_word(cmd).0
}

/// Conduit's group for one event, running `cmd`.
pub fn group(layout: Layout, cmd: &str) -> Value {
    match layout {
        // the helper answers within 4 s, or says nothing
        Layout::Nested | Layout::Keyed => {
            json!({ "hooks": [{ "type": "command", "command": cmd, "timeout": 10 }] })
        }
        Layout::Flat => json!({ "command": cmd }),
    }
}

/// The handlers of a group: their commands.
fn handlers(layout: Layout, group: &Value) -> Vec<Option<&str>> {
    match layout {
        Layout::Flat => vec![group.get("command").and_then(Value::as_str)],
        _ => group
            .get("hooks")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|h| h.get("command").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The hooks object a layout keeps events in (`hooks`, or Antigravity's `conduit`).
fn events_of(layout: Layout, root: &Value) -> Option<&serde_json::Map<String, Value>> {
    match layout {
        Layout::Keyed => root.get("conduit")?.as_object(),
        _ => root.get("hooks")?.as_object(),
    }
}

/// Where one of Conduit's hooks is: its event, its group, and (in a group shared with others'
/// hooks) its place in that group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub event: String,
    pub group: usize,
    /// None: the whole group is Conduit's
    pub handler: Option<usize>,
    pub command: String,
}

/// Every one of Conduit's hooks in the file.
pub fn find(layout: Layout, root: &Value) -> Vec<Found> {
    let mut out = vec![];
    let Some(events) = events_of(layout, root) else {
        return out;
    };
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else {
            continue;
        };
        for (gi, g) in groups.iter().enumerate() {
            let hs = handlers(layout, g);
            let ours: Vec<usize> = hs
                .iter()
                .enumerate()
                .filter(|(_, c)| c.is_some_and(is_ours))
                .map(|(i, _)| i)
                .collect();
            let whole = !ours.is_empty() && ours.len() == hs.len();
            for hi in ours {
                out.push(Found {
                    event: event.clone(),
                    group: gi,
                    handler: (!whole).then_some(hi),
                    command: hs[hi].unwrap_or_default().to_string(),
                });
            }
        }
    }
    out
}

/// Whether the file holds exactly Conduit's hooks for `events`, running `cmd`, and no other of
/// Conduit's.
pub fn in_place(layout: Layout, root: &Value, events: &[&str], cmd: &str) -> bool {
    if layout == Layout::Keyed {
        let want: serde_json::Map<String, Value> = events
            .iter()
            .map(|e| (e.to_string(), json!([group(layout, cmd)])))
            .collect();
        return root.get("conduit") == Some(&Value::Object(want));
    }
    let found = find(layout, root);
    let groups = events_of(layout, root);
    found.len() == events.len()
        && events.iter().all(|e| {
            found.iter().any(|f| {
                f.event == *e
                    && f.handler.is_none()
                    && groups
                        .and_then(|g| g.get(*e))
                        .and_then(|a| a.get(f.group))
                        == Some(&group(layout, cmd))
            })
        })
        && (layout != Layout::Flat || root.get("version").is_some())
}

/// The edits that take Conduit's hooks out, deepest and last first so each place still points
/// where it did, all but the groups in `keep` (event, group); an event's list, and the hooks
/// object, go too when only Conduit's were in them.
fn removing(layout: Layout, root: &Value, keep: &[(String, usize)]) -> Vec<Edit> {
    let mut found: Vec<Found> = find(layout, root)
        .into_iter()
        .filter(|f| !(f.handler.is_none() && keep.contains(&(f.event.clone(), f.group))))
        .collect();
    if found.is_empty() {
        return vec![];
    }
    // last first: a group's place, then a handler's in it
    found.sort_by(|a, b| {
        (b.event.as_str(), b.group, b.handler).cmp(&(a.event.as_str(), a.group, a.handler))
    });
    let events = events_of(layout, root).cloned().unwrap_or_default();
    let mut edits = vec![];
    let mut emptied = 0;
    for (event, groups) in &events {
        let n = groups.as_array().map_or(0, Vec::len);
        let whole = found
            .iter()
            .filter(|f| &f.event == event && f.handler.is_none())
            .count();
        if n > 0 && whole == n {
            // only Conduit's: the event goes
            edits.push(Edit::Remove(vec!["hooks".into(), event.clone()]));
            emptied += 1;
            continue;
        }
        for f in found.iter().filter(|f| &f.event == event) {
            let mut path = vec!["hooks".to_string(), event.clone(), f.group.to_string()];
            if let Some(h) = f.handler {
                path.extend(["hooks".to_string(), h.to_string()]);
            }
            edits.push(Edit::Remove(path));
        }
    }
    if emptied == events.len() {
        edits.push(Edit::Remove(vec!["hooks".into()]));
    }
    edits
}

/// The edits that take every one of Conduit's hooks out.
pub fn removal(layout: Layout, root: &Value) -> Vec<Edit> {
    if layout == Layout::Keyed {
        return if root.get("conduit").is_some() {
            vec![Edit::Remove(vec!["conduit".into()])]
        } else {
            vec![]
        };
    }
    removing(layout, root, &[])
}

/// The edits that leave exactly Conduit's hooks for `events` running `cmd`: none when they are
/// in place. A group of Conduit's already in an event is changed where it is (the hooks around
/// it keep their places, and Codex's trust in them its keys); any other of Conduit's goes; an
/// event without one gets Conduit's at the end of its list.
pub fn connect(layout: Layout, root: &Value, events: &[&str], cmd: &str) -> Vec<Edit> {
    if in_place(layout, root, events, cmd) {
        return vec![];
    }
    if layout == Layout::Keyed {
        let want: serde_json::Map<String, Value> = events
            .iter()
            .map(|e| (e.to_string(), json!([group(layout, cmd)])))
            .collect();
        return vec![Edit::Set(vec!["conduit".into()], Value::Object(want))];
    }
    let found = find(layout, root);
    // the first whole group of Conduit's in each of its events stays, changed in place
    let keep: Vec<(String, usize)> = events
        .iter()
        .filter_map(|e| {
            found
                .iter()
                .find(|f| f.event == *e && f.handler.is_none())
                .map(|f| (f.event.clone(), f.group))
        })
        .collect();
    let mut edits: Vec<Edit> = removing(layout, root, &keep)
        .into_iter()
        // never the hooks object or a kept event's list: Conduit's go straight back in
        .filter(|e| !matches!(e, Edit::Remove(p) if p.len() == 1 || (p.len() == 2 && keep.iter().any(|(k, _)| *k == p[1]))))
        .collect();
    for e in events {
        match keep.iter().find(|(k, _)| k == e) {
            Some((_, g)) => {
                // its place once Conduit's other groups before it in this event are gone
                let before = found
                    .iter()
                    .filter(|f| f.event == *e && f.handler.is_none() && f.group < *g)
                    .count();
                let at = vec!["hooks".into(), e.to_string(), (g - before).to_string()];
                if root.pointer(&format!("/hooks/{e}/{g}")) != Some(&group(layout, cmd)) {
                    edits.push(Edit::Set(at, group(layout, cmd)));
                }
            }
            None => edits.push(Edit::Push(
                vec!["hooks".into(), e.to_string()],
                group(layout, cmd),
            )),
        }
    }
    if layout == Layout::Flat && root.get("version").is_none() {
        edits.push(Edit::Set(vec!["version".into()], json!(1)));
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conduits_hooks_are_told_apart_from_everyone_elses() {
        for ours in [
            "/Applications/conduit.app/Contents/MacOS/conduit-app hook --client codex",
            "'/Volumes/My Apps/conduit.app/Contents/MacOS/conduit-app' hook --client cursor",
            "/Users/me/Conduit/src-tauri/target/debug/serve hook --client claude-code",
            "/Users/me/.claude/hooks/conduit-hook.sh",
            "/Users/me/.claude/hooks/conduit-hook.sh",
            "~/.claude/hooks/conduit-hook.sh compact",
        ] {
            assert!(is_ours(ours), "{ours}");
        }
        for theirs in [
            "/usr/local/bin/aliyun-agent-security hook session-start",
            "/Applications/conduit.app/Contents/MacOS/conduit-app headers",
            "/usr/bin/serve hook",
            "/home/me/proj/target/release/serve hook --client x",
            "/usr/local/bin/backup-conduit-hook.sh-runner",
            "echo conduit-hook.sh",
            "conduit-app-lookalike hook",
            "",
        ] {
            assert!(!is_ours(theirs), "{theirs}");
        }
        assert_eq!(
            program_of("'/a b/conduit-app' hook --client x"),
            "/a b/conduit-app"
        );
    }

    #[test]
    fn a_group_shared_with_anothers_hook_loses_only_conduits() {
        let root = json!({ "hooks": {
            "SessionStart": [
                { "hooks": [{ "type": "command", "command": "security start" }] },
                { "hooks": [{ "type": "command", "command": "security two" }, { "type": "command", "command": "/x/conduit-hook.sh" }] },
                { "hooks": [{ "type": "command", "command": "/A/conduit-app hook --client codex" }] }
            ],
            "Stop": [{ "hooks": [{ "type": "command", "command": "security stop" }] }],
            "PreCompact": [{ "hooks": [{ "type": "command", "command": "/A/conduit-app hook --client codex" }] }]
        }});
        let edits = removal(Layout::Nested, &root);
        assert_eq!(
            edits,
            vec![
                Edit::Remove(vec!["hooks".into(), "SessionStart".into(), "2".into()]),
                Edit::Remove(vec![
                    "hooks".into(),
                    "SessionStart".into(),
                    "1".into(),
                    "hooks".into(),
                    "1".into()
                ]),
                Edit::Remove(vec!["hooks".into(), "PreCompact".into()]),
            ]
        );
    }
}
