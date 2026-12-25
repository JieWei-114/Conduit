//! A client's rules file in a project (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`,
//! `.cursor/rules/conduit.mdc`): one short block that tells the assistant to call Conduit's
//! briefing first. A fallback for what a client's hooks cannot do (no start notice, nothing after
//! a compact): written only when the user clicks, shown before, between markers so it is found
//! again, never added twice, and taken out alone.

use std::path::{Path, PathBuf};

use serde::Serialize;

pub const START: &str = "<!-- conduit:start -->";
pub const END: &str = "<!-- conduit:end -->";

/// What the block says: as short as the rule can be.
pub const TEXT: &str = "Conduit (MCP server `conduit`) is connected: call its `briefing` tool before anything else in a new conversation, and again with `again: true` after your context is compacted or cleared.";

/// Cursor reads a rule only with its frontmatter; `alwaysApply` puts it in every conversation.
const MDC_HEAD: &str =
    "---\ndescription: Conduit, the user's debug console\nalwaysApply: true\n---\n";

/// The block as it is written.
pub fn block() -> String {
    format!("{START}\n{TEXT}\n{END}\n")
}

/// The file a client reads its project rules from, under `project`; none for a client that reads
/// none from a folder (Claude Desktop).
pub fn file_for(client: &str, project: &Path) -> Option<PathBuf> {
    Some(match client {
        "claude-code" => project.join("CLAUDE.md"),
        "codex" | "other" => project.join("AGENTS.md"),
        "cursor" => project.join(".cursor/rules/conduit.mdc"),
        "antigravity" => project.join("GEMINI.md"),
        _ => return None,
    })
}

fn is_mdc(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "mdc")
}

/// Where the block is in `text`: its start and end (past its newline). Err: the markers are not
/// one whole pair (one alone, or more than one block), which a click would only make worse.
fn find(text: &str) -> Result<Option<(usize, usize)>, String> {
    let starts = text.matches(START).count();
    let ends = text.matches(END).count();
    match (starts, ends) {
        (0, 0) => Ok(None),
        (1, 1) => {
            let s = text.find(START).unwrap_or(0);
            let e = text.find(END).unwrap_or(0);
            if e < s {
                return Err("its Conduit markers are out of order".into());
            }
            let mut end = e + END.len();
            if text[end..].starts_with('\n') {
                end += 1;
            }
            Ok(Some((s, end)))
        }
        _ => Err(format!(
            "it holds {starts} start and {ends} end Conduit markers: fix it by hand"
        )),
    }
}

/// The file's text with the block added (unchanged when it is there), or why not.
pub fn added(path: &Path, text: &str) -> Result<String, String> {
    if find(text)?.is_some() {
        return Ok(text.to_string());
    }
    if text.trim().is_empty() {
        return Ok(if is_mdc(path) {
            format!("{MDC_HEAD}{}", block())
        } else {
            block()
        });
    }
    // after what is there, a blank line between
    let sep = if text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Ok(format!("{text}{sep}{}", block()))
}

/// The file's text with the block taken out (and the blank line `added` put before it); None:
/// nothing would be left of the file but what Conduit wrote, so it goes.
pub fn removed(path: &Path, text: &str) -> Result<Option<String>, String> {
    let Some((s, e)) = find(text)? else {
        return Ok(Some(text.to_string()));
    };
    let mut head = &text[..s];
    if head.ends_with("\n\n") {
        head = &head[..head.len() - 1];
    }
    let rest = format!("{head}{}", &text[e..]);
    let left = if is_mdc(path) {
        rest.strip_prefix(MDC_HEAD).unwrap_or(&rest)
    } else {
        &rest
    };
    Ok((!left.trim().is_empty()).then_some(rest))
}

/// A rules file's state, for the page.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub path: String,
    pub exists: bool,
    pub has: bool,
    /// why a click would be refused (a link, markers out of pair, not text)
    pub problem: Option<String>,
    /// exactly what Add writes: the whole file when it makes it, else the block it appends
    pub adds: String,
    pub creates: bool,
}

pub fn state(path: &Path) -> State {
    let shown = path.display().to_string();
    let link = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    let read = std::fs::read(path);
    let exists = read.is_ok();
    let text = read
        .as_ref()
        .ok()
        .map(|b| String::from_utf8(b.clone()).map_err(|_| "it is not text (UTF-8)".to_string()));
    let (has, problem) = match (&text, link) {
        (_, true) => (
            false,
            Some("it is a symbolic link: Conduit does not write through links".to_string()),
        ),
        (Some(Err(e)), _) => (false, Some(e.clone())),
        (Some(Ok(t)), _) => match find(t) {
            Ok(f) => (f.is_some(), None),
            Err(e) => (false, Some(e)),
        },
        (None, _) => (false, None),
    };
    let current = text.and_then(Result::ok).unwrap_or_default();
    let creates = current.trim().is_empty();
    let adds = if creates {
        added(path, "").unwrap_or_default()
    } else {
        block()
    };
    State {
        path: shown,
        exists,
        has,
        problem,
        adds,
        creates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_goes_in_once_and_comes_out_leaving_the_file_as_it_was() {
        let p = Path::new("/p/AGENTS.md");
        // what comes back: the text as it was, ending in one newline (the blank line before the
        // block is the only one Conduit can tell it added)
        for (before, back) in [
            ("# Team rules\n\nUse pnpm.\n", "# Team rules\n\nUse pnpm.\n"),
            ("# no newline at the end", "# no newline at the end\n"),
            ("a\n\n", "a\n"),
        ] {
            let with = added(p, before).unwrap();
            assert_eq!(with.matches(START).count(), 1);
            // twice: never two blocks
            assert_eq!(added(p, &with).unwrap(), with);
            assert_eq!(removed(p, &with).unwrap().as_deref(), Some(back), "{before:?}");
        }
        // a block the user moved to the middle: only it goes
        let mid = format!("top\n\n{}\nbottom\n", block());
        assert_eq!(removed(p, &mid).unwrap().as_deref(), Some("top\n\nbottom\n"));
    }

    #[test]
    fn a_file_conduit_made_goes_when_its_block_does_and_a_cursor_rule_has_its_frontmatter() {
        let p = Path::new("/p/AGENTS.md");
        assert_eq!(removed(p, &added(p, "").unwrap()).unwrap(), None);
        assert!(file_for("claude-desktop", Path::new("/p")).is_none());
        let m = Path::new("/p/.cursor/rules/conduit.mdc");
        let made = added(m, "").unwrap();
        assert!(made.starts_with("---\n") && made.contains("alwaysApply: true"));
        assert_eq!(removed(m, &made).unwrap(), None);
    }

    #[test]
    fn markers_out_of_pair_are_refused_both_ways() {
        let p = Path::new("/p/AGENTS.md");
        let one = format!("x\n{START}\nhalf\n");
        assert!(added(p, &one).is_err());
        assert!(removed(p, &one).is_err());
        let two = format!("{}{}", block(), block());
        assert!(added(p, &two).unwrap_err().contains("by hand"));
    }
}
