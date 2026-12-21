//! Codex's `config.toml`, edited the way a person would: one table or one key changed, every
//! comment, blank line and other table left where it was (`toml_edit`).
//!
//! Conduit keeps two things there: its MCP server (`[mcp_servers.conduit]`: the address and the
//! token as a header) and, for each of its hooks in `hooks.json`, the trust Codex asks for before
//! it runs a new hook (`[hooks.state."<hooks.json>:<event>:<group>:<handler>"] trusted_hash`, as
//! Codex's own `/hooks` review writes it). A trust entry is keyed by the hook's place, so when a
//! hook of Conduit's leaves `hooks.json`, the entries of the hooks after it move with them.

use std::collections::BTreeMap;

use toml_edit::{value, DocumentMut, InlineTable, Item, Table};

/// The text as a document; an empty or missing file is an empty one.
pub fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|e| format!("it is not valid TOML ({})", e.to_string().trim()))
}

/// Conduit's entry as Codex would read it.
#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    pub url: Option<String>,
    /// the Authorization header it sends
    pub auth: Option<String>,
    /// any other key in it (a token from a variable, a helper, a command): set up another way
    pub others: Vec<String>,
}

pub fn entry(doc: &DocumentMut) -> Option<Entry> {
    let t = doc.get("mcp_servers")?.as_table_like()?.get("conduit")?;
    let t = t.as_table_like()?;
    let mut e = Entry::default();
    for (k, v) in t.iter() {
        match k {
            "url" => e.url = v.as_str().map(str::to_string),
            "http_headers" => {
                e.auth = v.as_table_like().and_then(|h| {
                    h.iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .and_then(|(_, v)| v.as_str())
                        .map(str::to_string)
                });
                let more = v.as_table_like().map_or(0, |h| h.len());
                if more > 1 {
                    e.others.push("http_headers".into());
                }
            }
            other => e.others.push(other.to_string()),
        }
    }
    Some(e)
}

/// The text with `[mcp_servers.conduit]` as Conduit writes it: in place of the one there.
pub fn with_entry(text: &str, url: &str, auth: &str) -> Result<String, String> {
    let mut doc = parse(text)?;
    let servers = doc
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_like_mut()
        .ok_or("mcp_servers is not a table")?;
    let mut headers = InlineTable::new();
    headers.insert("Authorization", auth.into());
    match servers.get_mut("conduit").and_then(Item::as_table_like_mut) {
        // changed where it is, only what differs: connecting twice leaves the text as it was
        Some(t) => {
            let others: Vec<String> = t
                .iter()
                .map(|(k, _)| k.to_string())
                .filter(|k| k != "url" && k != "http_headers")
                .collect();
            for k in others {
                t.remove(&k);
            }
            if t.get("url").and_then(Item::as_str) != Some(url) {
                t.insert("url", value(url));
            }
            let same = t
                .get("http_headers")
                .and_then(Item::as_table_like)
                .is_some_and(|h| {
                    h.len() == 1 && h.get("Authorization").and_then(Item::as_str) == Some(auth)
                });
            if !same {
                t.insert("http_headers", value(headers));
            }
        }
        None => {
            let mut t = Table::new();
            t.insert("url", value(url));
            t.insert("http_headers", value(headers));
            servers.insert("conduit", Item::Table(t));
        }
    }
    Ok(doc.to_string())
}

/// The text without `[mcp_servers.conduit]` (unchanged when it has none).
pub fn without_entry(text: &str) -> Result<String, String> {
    let mut doc = parse(text)?;
    let Some(servers) = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
    else {
        return Ok(text.to_string());
    };
    if servers.remove("conduit").is_none() {
        return Ok(text.to_string());
    }
    Ok(doc.to_string())
}

/// `SessionStart` as Codex writes it in a trust key: `session_start`.
pub fn snake(event: &str) -> String {
    let mut out = String::new();
    for (i, c) in event.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// A trust key's parts: the hooks file, the event, the group, the handler.
pub fn split_key(key: &str) -> Option<(&str, &str, usize, usize)> {
    let mut it = key.rsplitn(4, ':');
    let h = it.next()?.parse().ok()?;
    let g = it.next()?.parse().ok()?;
    let event = it.next()?;
    let file = it.next()?;
    Some((file, event, g, h))
}

/// The trust entries there are: key → hash.
pub fn trust(doc: &DocumentMut) -> BTreeMap<String, String> {
    let Some(state) = doc
        .get("hooks")
        .and_then(|h| h.as_table_like())
        .and_then(|h| h.get("state"))
        .and_then(|s| s.as_table_like())
    else {
        return BTreeMap::new();
    };
    state
        .iter()
        .filter_map(|(k, v)| {
            let hash = v.as_table_like()?.get("trusted_hash")?.as_str()?;
            Some((k.to_string(), hash.to_string()))
        })
        .collect()
}

/// A change to the trust entries.
#[derive(Debug, Default)]
pub struct TrustChange {
    /// taken out
    pub drop: Vec<String>,
    /// moved: old key → new key (the hash kept)
    pub moves: Vec<(String, String)>,
    /// set: key → hash
    pub set: Vec<(String, String)>,
}

impl TrustChange {
    pub fn is_empty(&self) -> bool {
        self.drop.is_empty() && self.moves.is_empty() && self.set.is_empty()
    }
}

/// The text with `change` made under `[hooks.state]`.
pub fn change_trust(text: &str, change: &TrustChange) -> Result<String, String> {
    if change.is_empty() {
        return Ok(text.to_string());
    }
    let mut doc = parse(text)?;
    let hooks = doc
        .entry("hooks")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_like_mut()
        .ok_or("hooks is not a table")?;
    let state = hooks
        .entry("state")
        .or_insert_with(|| {
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_like_mut()
        .ok_or("hooks.state is not a table")?;
    for k in &change.drop {
        state.remove(k);
    }
    // all taken out before any is put back: two moves may swap places
    let moving: Vec<(String, Item)> = change
        .moves
        .iter()
        .filter_map(|(from, to)| state.remove(from).map(|item| (to.clone(), item)))
        .collect();
    for (to, item) in moving {
        state.insert(&to, item);
    }
    for (k, hash) in &change.set {
        match state.get_mut(k).and_then(Item::as_table_like_mut) {
            Some(t) => {
                if t.get("trusted_hash").and_then(Item::as_str) != Some(hash.as_str()) {
                    t.insert("trusted_hash", value(hash.as_str()));
                }
            }
            None => {
                let mut t = Table::new();
                t.insert("trusted_hash", value(hash.as_str()));
                state.insert(k, Item::Table(t));
            }
        }
    }
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNERS: &str = "# my settings\nmodel = \"gpt-5\"   # the one I like\n\n[features]\nhooks = true\n\n# BEGIN security hook trust\n[hooks.state.\"/h/.codex/hooks.json:session_start:0:0\"]\ntrusted_hash = \"sha256:aaa\"\n# END security hook trust\n\n[mcp_servers.figma]\nurl = \"https://mcp.figma.com/mcp\"\n";

    #[test]
    fn the_entry_goes_in_and_out_and_every_other_byte_stays() {
        // Act
        let with = with_entry(OWNERS, "http://localhost:7788/mcp", "Bearer t0k").unwrap();
        // Assert: what was there is there, as it was; the entry reads back
        assert!(with.starts_with(OWNERS), "{with}");
        let e = entry(&parse(&with).unwrap()).unwrap();
        assert_eq!(e.url.as_deref(), Some("http://localhost:7788/mcp"));
        assert_eq!(e.auth.as_deref(), Some("Bearer t0k"));
        assert!(e.others.is_empty());
        // twice: the same text
        assert_eq!(
            with_entry(&with, "http://localhost:7788/mcp", "Bearer t0k").unwrap(),
            with
        );
        // a new token replaces the old one where it is
        let renewed = with_entry(&with, "http://localhost:7788/mcp", "Bearer new").unwrap();
        assert_eq!(renewed, with.replace("Bearer t0k", "Bearer new"));
        // out: byte for byte what the owner had
        assert_eq!(without_entry(&with).unwrap(), OWNERS);
        assert_eq!(without_entry(OWNERS).unwrap(), OWNERS);
    }

    #[test]
    fn trust_moves_with_its_hook_and_the_owners_comments_stay() {
        let set = TrustChange {
            set: vec![(
                "/h/.codex/hooks.json:session_start:1:0".into(),
                "sha256:ccc".into(),
            )],
            ..Default::default()
        };
        let with = change_trust(OWNERS, &set).unwrap();
        assert!(with.contains("# BEGIN security hook trust"));
        assert_eq!(trust(&parse(&with).unwrap()).len(), 2);
        // Conduit's goes, the one after it moves down a place
        let out = change_trust(
            &with,
            &TrustChange {
                drop: vec!["/h/.codex/hooks.json:session_start:0:0".into()],
                moves: vec![(
                    "/h/.codex/hooks.json:session_start:1:0".into(),
                    "/h/.codex/hooks.json:session_start:0:0".into(),
                )],
                ..Default::default()
            },
        )
        .unwrap();
        let t = trust(&parse(&out).unwrap());
        assert_eq!(t.len(), 1);
        assert_eq!(t["/h/.codex/hooks.json:session_start:0:0"], "sha256:ccc");
        assert_eq!(snake("SessionStart"), "session_start");
        assert_eq!(snake("PreCompact"), "pre_compact");
        assert_eq!(
            split_key("/a:b/hooks.json:session_end:2:0"),
            Some(("/a:b/hooks.json", "session_end", 2, 0))
        );
    }

    #[test]
    fn a_file_that_is_not_toml_is_refused() {
        let e = with_entry("[mcp_servers\nurl = 1", "u", "a").unwrap_err();
        assert!(e.contains("not valid TOML"), "{e}");
        assert!(without_entry("= broken").is_err());
    }
}
