//! Conversations: what tells apart the assistant's conversations when several share one
//! connection (Claude Desktop, Cursor, Antigravity keep one connection for every chat). Each
//! conversation is a session of its own, named by a short key (`chat`, C12): its first briefing
//! gives one, or its client's hook named the conversation first (by the client's own id) and the
//! hook's answer gives the key. The assistant passes the key back, so its calls land on its own
//! session: its rules, its task, its inbox news.

use rusqlite::{params, OptionalExtension};

use super::db;

/// A conversation as Conduit keeps it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    /// C12
    pub key: String,
    pub token_id: Option<String>,
    /// claude-code, codex, cursor, antigravity; empty when a briefing made it
    pub client: String,
    /// The folder its hook named
    pub folder: Option<String>,
    /// How its hook said it started: startup, resume, clear, compact (empty: not said)
    pub started_by: String,
    /// How its hook said it ended: clear (it goes on under a new key), end
    pub ended: Option<String>,
    /// The session it is
    pub session: Option<String>,
}

const COLUMNS: &str = "key, token_id, client, folder, started_by, ended, session_id";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Conversation> {
    Ok(Conversation {
        key: r.get(0)?,
        token_id: r.get(1)?,
        client: r.get(2)?,
        folder: r.get(3)?,
        started_by: r.get(4)?,
        ended: r.get(5)?,
        session: r.get(6)?,
    })
}

/// A key as the assistant may write it (` c12 `, `"C12"`): `C12`; none when it is no key.
pub fn key_of(given: &str) -> Option<String> {
    let k = given.trim().trim_matches(['"', '\'', '`']).trim();
    let digits = k.strip_prefix(['C', 'c'])?;
    if digits.is_empty() || digits.len() > 12 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = digits.trim_start_matches('0');
    Some(format!("C{}", if n.is_empty() { "0" } else { n }))
}

/// The conversation `key` of the token `token_id` (`None`: the default token): another token's
/// is none of this one's.
pub fn by_key(key: &str, token_id: Option<&str>) -> Option<Conversation> {
    let key = key_of(key)?;
    db::with(|c| {
        c.query_row(
            &format!("SELECT {COLUMNS} FROM conversations WHERE key = ?1 AND token_id IS ?2"),
            params![key, token_id],
            row,
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// The conversation a client's hook names by the client's own id, made the first time it is
/// named (`source`: how it started, as the hook said). The folder is kept as the latest hook
/// named it. Its key, and the session it is when a briefing bound it.
pub fn from_hook(
    token_id: Option<&str>,
    client: &str,
    conversation: &str,
    folder: Option<&str>,
    source: &str,
) -> Result<Conversation, String> {
    db::with(|c| {
        let found = c
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM conversations \
                     WHERE coalesce(token_id, '') = coalesce(?1, '') AND client = ?2 AND conversation = ?3"
                ),
                params![token_id, client, conversation],
                row,
            )
            .optional()?;
        if let Some(found) = found {
            if let Some(f) = folder {
                c.execute(
                    "UPDATE conversations SET folder = ?1 WHERE key = ?2",
                    params![f, found.key],
                )?;
            }
            return Ok(Conversation {
                folder: folder.map(str::to_string).or(found.folder),
                ..found
            });
        }
        let key = format!("C{}", db::next_ref(c, "chat")?);
        c.execute(
            "INSERT INTO conversations (key, token_id, client, conversation, folder, started_by, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![key, token_id, client, conversation, folder, source, db::now()],
        )?;
        Ok(Conversation {
            key,
            token_id: token_id.map(str::to_string),
            client: client.to_string(),
            folder: folder.map(str::to_string),
            started_by: source.to_string(),
            ended: None,
            session: None,
        })
    })
}

/// The conversation a client's hook names by the client's own id, if one was named before.
pub fn find(token_id: Option<&str>, client: &str, conversation: &str) -> Option<Conversation> {
    db::with(|c| {
        c.query_row(
            &format!(
                "SELECT {COLUMNS} FROM conversations \
                 WHERE coalesce(token_id, '') = coalesce(?1, '') AND client = ?2 AND conversation = ?3"
            ),
            params![token_id, client, conversation],
            row,
        )
        .optional()
    })
    .ok()
    .flatten()
}

/// A new conversation for session `session`, made by its briefing (no hook named it): its key.
pub fn start_for(session: &str, token_id: Option<&str>) -> Result<String, String> {
    db::with(|c| {
        let key = format!("C{}", db::next_ref(c, "chat")?);
        c.execute(
            "INSERT INTO conversations (key, token_id, session_id, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![key, token_id, session, db::now()],
        )?;
        c.execute(
            "UPDATE sessions SET chat = ?1 WHERE id = ?2",
            params![key, session],
        )?;
        Ok(key)
    })
}

/// Conversation `key` is session `session` from now on (the session is that conversation now).
pub fn bind(key: &str, session: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE conversations SET session_id = ?1, ended = NULL WHERE key = ?2",
            params![session, key],
        )?;
        c.execute(
            "UPDATE sessions SET chat = ?1 WHERE id = ?2",
            params![key, session],
        )?;
        Ok(())
    })
}

/// The key of the conversation session `session` is now, if it has one.
pub fn chat_of(session: &str) -> Option<String> {
    db::with(|c| {
        c.query_row("SELECT chat FROM sessions WHERE id = ?1", [session], |r| {
            r.get::<_, Option<String>>(0)
        })
        .optional()
    })
    .ok()
    .flatten()
    .flatten()
}

/// The hook said conversation `key` ended: `clear` (it goes on under the key its next start
/// gives) or `end`.
pub fn set_ended(key: &str, how: &str) {
    if let Err(e) = db::with(|c| {
        c.execute(
            "UPDATE conversations SET ended = ?1 WHERE key = ?2",
            params![how, key],
        )
    }) {
        eprintln!("ai panel: conversation {key} could not be marked ended ({e})");
    }
}

/// Conversations past `days` old whose session is gone or ended: no assistant names them again.
pub fn trim(days: i64) -> Result<usize, String> {
    if days <= 0 {
        return Ok(0);
    }
    let before = (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    db::with(|c| {
        c.execute(
            "DELETE FROM conversations WHERE created_at < ?1 AND (session_id IS NULL OR \
             session_id IN (SELECT id FROM sessions WHERE ended_at IS NOT NULL))",
            [&before],
        )
    })
}

#[cfg(test)]
mod tests {
    use super::super::sessions;
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn a_key_is_read_as_the_assistant_may_write_it_and_nothing_else_is_one() {
        for (given, want) in [
            ("C12", Some("C12")),
            (" c12 ", Some("C12")),
            ("\"C7\"", Some("C7")),
            ("C007", Some("C7")),
            ("C0", Some("C0")),
        ] {
            assert_eq!(key_of(given).as_deref(), want, "{given}");
        }
        for bad in ["", "C", "12", "T12", "C1x", "C12345678901234", "C-1"] {
            assert_eq!(key_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_hook_names_its_conversation_once_and_another_token_never_sees_it() {
        let _g = fresh();
        let a = from_hook(None, "cursor", "conv-a", Some("/w/app"), "startup").unwrap();
        assert!(a.key.starts_with('C'), "{a:?}");
        // named again (a later hook of the same conversation): the same key, the folder kept new
        let again = from_hook(None, "cursor", "conv-a", Some("/w/app2"), "compact").unwrap();
        assert_eq!(again.key, a.key);
        assert_eq!(again.folder.as_deref(), Some("/w/app2"));
        assert_eq!(again.started_by, "startup");
        // another client's id that happens to be the same is another conversation
        let b = from_hook(None, "codex", "conv-a", None, "startup").unwrap();
        assert_ne!(b.key, a.key);
        // another token's: its own, and the key of one is not the other's
        let t = from_hook(Some("tok-2"), "cursor", "conv-a", None, "startup").unwrap();
        assert_ne!(t.key, a.key);
        assert!(by_key(&a.key, Some("tok-2")).is_none());
        assert_eq!(by_key(&t.key, Some("tok-2")).unwrap().key, t.key);
        // bound to a session: found with it, and the session says its key
        let s = sessions::start("Cursor 1.0.0", None, None).unwrap();
        bind(&a.key, &s).unwrap();
        assert_eq!(by_key(&a.key, None).unwrap().session.as_deref(), Some(s.as_str()));
        assert_eq!(chat_of(&s).as_deref(), Some(a.key.as_str()));
        // a briefing's own conversation
        let s2 = sessions::start("Claude 1", None, None).unwrap();
        let k = start_for(&s2, None).unwrap();
        assert_eq!(chat_of(&s2), Some(k.clone()));
        assert_ne!(k, a.key);
        set_ended(&k, "clear");
        assert_eq!(by_key(&k, None).unwrap().ended.as_deref(), Some("clear"));
    }
}
