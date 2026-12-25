//! Rules: how the user steers the assistant. A pause that stops every tool; tools switched off;
//! what the assistant may change by itself; the user's own instructions (global, per topic, per
//! agent); the lines usage is watched against (it only warns, it never blocks); and tokens, each
//! maybe bound to an agent, whose connections may then use only that agent's tools.

use axum::{extract::Path, routing, Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::changed;
use super::db::{self, new_id, now};
use crate::server::answer;

pub const ENGINES: &str = "web.engines";
pub const HOW: &str = "web.how";
pub const SEARXNG: &str = "web.searxng";

/// Each setting, its default, and what it means. Kept here so the window and the checks agree.
pub const SETTINGS: &[(&str, &str, &str)] = &[
    (
        "paused",
        "false",
        "every tool answers that the user paused the assistant",
    ),
    ("tools.disabled", "[]", "tools switched off"),
    ("code.folders", "[]", "folders of code the assistant may look things up in"),
    (
        "tasks.aiMayEditDefault",
        "true",
        "a new task lets the assistant change it",
    ),
    (
        "notes.aiDirect",
        "false",
        "the assistant keeps the knowledge and lessons it learns without asking",
    ),
    (
        "notes.meaning",
        "false",
        "notes are found by what they mean too, with a model kept on this Mac",
    ),
    (
        "ask.writer",
        "\"claude\"",
        "whose AI answers a question asked of the notes",
    ),
    (
        ENGINES,
        "[\"exa\",\"firecrawl\"]",
        "the search engines the web is searched with, the first one first",
    ),
    (
        HOW,
        "\"two\"",
        "whether they are asked one after the other, two at once, or all together",
    ),
    (SEARXNG, "\"\"", "where the user runs SearXNG; empty: nowhere"),
    ("media.monthLimit", "10", "US dollars a month pictures and video may cost"),
    (
        "usage.callsPerMinute",
        "30",
        "above this many calls a minute, usage shows amber",
    ),
    (
        "usage.kbPerMinute",
        "512",
        "above this much read a minute (KB), usage shows amber",
    ),
    (
        "keep.sessionsDays",
        "30",
        "sessions and their calls are kept this many days",
    ),
    (
        "keep.taskHistoryDays",
        "0",
        "task history older than this many days is deleted (0: kept)",
    ),
    (
        "remind.daily",
        "true",
        "once a day, a notification names the tasks that need a look",
    ),
    (
        "keep.closedTasksDays",
        "30",
        "tasks closed this many days ago are deleted (0: kept)",
    ),
];

pub fn get_all() -> Result<Value, String> {
    db::with(|c| {
        let mut out = Map::new();
        for (k, default, _) in SETTINGS {
            let v: Option<String> = c
                .query_row("SELECT value FROM settings WHERE key = ?1", [k], |r| {
                    r.get(0)
                })
                .optional()?;
            out.insert(
                (*k).into(),
                serde_json::from_str(v.as_deref().unwrap_or(default)).unwrap_or(Value::Null),
            );
        }
        Ok(Value::Object(out))
    })
}

pub fn value(key: &str) -> Value {
    get_all()
        .ok()
        .and_then(|v| v.get(key).cloned())
        .unwrap_or(Value::Null)
}

/// What a setting that is a name may be.
fn names(key: &str) -> &'static [&'static str] {
    if key == HOW { &["one", "two", "all"] } else { super::ask::WRITERS }
}

/// Set some settings; each must be a known one of the right kind.
pub fn set(change: &Map<String, Value>) -> Result<Value, String> {
    for (k, v) in change {
        let Some((_, default, _)) = SETTINGS.iter().find(|(n, _, _)| n == k) else {
            return Err(format!("there is no setting {k}"));
        };
        let want: Value = serde_json::from_str(default).expect("defaults are JSON");
        let fits = match (&want, v) {
            (Value::Bool(_), Value::Bool(_)) => true,
            // every number setting counts something whole (calls, KB, days)
            (Value::Number(_), Value::Number(n)) => n.as_u64().is_some(),
            (Value::Array(_), Value::Array(a)) => a.iter().all(Value::is_string),
            (Value::String(_), Value::String(s)) if k == SEARXNG => s.is_empty() || url::Url::parse(s).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()),
            (Value::String(_), Value::String(s)) => names(k).contains(&s.as_str()),
            _ => false,
        };
        if !fits {
            return Err(format!(
                "{k} takes a {}",
                match want {
                    Value::Bool(_) => "yes or no",
                    Value::Number(_) => "whole number of 0 or more",
                    Value::String(_) if k == SEARXNG => "web address, like http://localhost:8080",
                    Value::String(_) => return Err(format!("{k} takes one of: {}", names(k).join(", "))),
                    _ => "list of names",
                }
            ));
        }
    }
    db::with(|c| {
        for (k, v) in change {
            c.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![k, v.to_string()])?;
        }
        Ok(())
    })?;
    changed("rules");
    // the tools a switched-off one is left out of: connected assistants are told to list again
    if change.contains_key("tools.disabled") {
        super::super::mcp::tools_changed();
    }
    get_all()
}

/// The tools that go with every other: what the user saved, by name, which the tools that read
/// or prepare take. Never switched off nor paused (it changes nothing and reads no data); an
/// agent's token has it once that agent may use any tool, and not when it may use none.
const ALWAYS: &[&str] = &["connections"];

/// Whether an [`ALWAYS`] tool goes to this connection: to any but an agent's that may use no tool.
fn always_for(agent_tools: Option<&[String]>) -> bool {
    agent_tools.is_none_or(|a| !a.is_empty())
}

/// Whether a tool is in the list the assistant is given: not switched off, and allowed to its
/// agent's token. One left out costs it no context; one called anyway is still refused.
pub fn listed(tool: &str, agent_tools: Option<&[String]>) -> bool {
    if ALWAYS.contains(&tool) {
        return always_for(agent_tools);
    }
    let off = value("tools.disabled")
        .as_array()
        .is_some_and(|a| a.iter().any(|t| t == tool));
    !off && agent_tools.is_none_or(|allowed| allowed.iter().any(|t| t == tool))
}

/// Why the assistant may not call `tool` now, if it may not: paused, the tool switched off, or
/// the connection's agent token does not allow it.
pub fn refusal(tool: &str, agent_tools: Option<&[String]>) -> Option<String> {
    if ALWAYS.contains(&tool) {
        return (!always_for(agent_tools)).then(|| {
            "this connection's token is for an agent that may use no tool: the user gives it tools in the AI panel's Agents".to_string()
        });
    }
    if value("paused") == Value::Bool(true) {
        return Some("the user has paused the assistant in Conduit (AI panel, Rules). Stop, and tell the user you are waiting for them to resume it.".into());
    }
    if value("tools.disabled")
        .as_array()
        .is_some_and(|a| a.iter().any(|t| t == tool))
    {
        return Some(format!(
            "the user has switched {tool} off in Conduit (AI panel, Rules)"
        ));
    }
    if let Some(allowed) = agent_tools {
        if !allowed.iter().any(|t| t == tool) {
            return Some(format!(
                "this connection's token is for an agent that may not use {tool}"
            ));
        }
    }
    None
}

// ---------- instructions ----------

pub fn instructions() -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT i.scope, i.scope_ref, i.body, i.updated_at, \
                    CASE i.scope WHEN 'topic' THEN (SELECT name FROM topics WHERE id = i.scope_ref) \
                                 WHEN 'agent' THEN (SELECT name FROM agents WHERE id = i.scope_ref) END \
             FROM instructions i ORDER BY i.scope, i.scope_ref",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(json!({ "scope": r.get::<_, String>(0)?, "name": r.get::<_, Option<String>>(4)?, "body": r.get::<_, String>(2)?, "updatedAt": r.get::<_, String>(3)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

#[derive(Deserialize)]
struct InstructionSet {
    pub scope: String,
    /// The topic's or agent's name.
    #[serde(default)]
    pub name: String,
    /// Empty: removed.
    pub body: String,
}

fn set_instructions(i: &InstructionSet) -> Result<(), String> {
    if i.body.chars().count() > 20_000 {
        return Err("instructions are at most 20 000 characters".into());
    }
    db::with(|c| {
        let sref = match i.scope.as_str() {
            "global" => String::new(),
            "topic" => c
                .query_row(
                    "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
                    [&i.name],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default(),
            "agent" => c
                .query_row(
                    "SELECT id FROM agents WHERE name = ?1 COLLATE NOCASE",
                    [&i.name],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default(),
            _ => return Ok(Err("scope is global, topic or agent".to_string())),
        };
        if i.scope != "global" && sref.is_empty() {
            return Ok(Err(format!("there is no {} named {}", i.scope, i.name)));
        }
        if i.body.trim().is_empty() {
            c.execute(
                "DELETE FROM instructions WHERE scope = ?1 AND scope_ref = ?2",
                params![i.scope, sref],
            )?;
        } else {
            c.execute(
                "INSERT INTO instructions (scope, scope_ref, body, updated_at) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(scope, scope_ref) DO UPDATE SET body = excluded.body, updated_at = excluded.updated_at",
                params![i.scope, sref, i.body.trim(), now()],
            )?;
        }
        Ok(Ok(()))
    })??;
    changed("rules");
    Ok(())
}

/// The instructions that apply here: global, then the topic's, then the agent's.
pub fn instructions_for(topic: Option<&str>, agent: Option<&str>) -> Vec<Value> {
    instructions()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| match i["scope"].as_str() {
            Some("global") => true,
            Some("topic") => topic.is_some_and(|t| {
                i["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(t))
            }),
            Some("agent") => agent.is_some_and(|a| {
                i["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(a))
            }),
            _ => false,
        })
        .map(|i| json!({ "scope": i["scope"], "name": i["name"], "body": i["body"] }))
        .collect()
}

// ---------- tokens ----------

/// Who a connection's token says it is: a token made here (maybe for an agent), or the default
/// token (neither).
#[derive(Debug, Clone, Default)]
pub struct TokenIdentity {
    pub token_id: Option<String>,
    pub agent: Option<String>,
}

fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A new token: shown once to the user; only its hash is kept.
fn make_token(name: &str, agent: Option<&str>) -> Result<Value, String> {
    let made = db::with(|c| make_token_in(c, name, agent))??;
    changed("rules");
    Ok(made)
}

/// A new token named `name` (for `agent`, if one) on `c`: shown once, only its hash kept.
fn make_token_in(
    c: &Connection,
    name: &str,
    agent: Option<&str>,
) -> rusqlite::Result<Result<Value, String>> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Ok(Err("a token's name is 1 to 80 characters".into()));
    }
    let mut raw = [0u8; 32];
    if let Err(e) = getrandom(&mut raw) {
        return Ok(Err(e));
    }
    let token = format!("cdt_{}", hex::encode(raw));
    let id = new_id();
    let agent_id: Option<String> = match agent.map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => match c
            .query_row(
                "SELECT id FROM agents WHERE name = ?1 COLLATE NOCASE",
                [a],
                |r| r.get(0),
            )
            .optional()?
        {
            Some(id) => Some(id),
            None => return Ok(Err(format!("there is no agent named {a}"))),
        },
        None => None,
    };
    c.execute(
        "INSERT INTO tokens (id, name, agent_id, hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, name, agent_id, hash(&token), now()],
    )?;
    Ok(Ok(json!({ "id": id, "name": name, "token": token })))
}

fn getrandom(buf: &mut [u8]) -> Result<(), String> {
    use rand::RngCore;
    rand::rngs::OsRng
        .try_fill_bytes(buf)
        .map_err(|e| e.to_string())
}

pub fn tokens() -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT t.id, t.name, a.name, t.created_at, t.last_used, t.revoked_at FROM tokens t LEFT JOIN agents a ON a.id = t.agent_id ORDER BY t.created_at",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "agent": r.get::<_, Option<String>>(2)?, "createdAt": r.get::<_, String>(3)?, "lastUsed": r.get::<_, Option<String>>(4)?, "revokedAt": r.get::<_, Option<String>>(5)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn revoke_token(id: &str) -> Result<(), String> {
    let n = db::with(|c| {
        c.execute(
            "UPDATE tokens SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![now(), id],
        )
    })?;
    if n == 0 {
        return Err("no such token, or revoked already".into());
    }
    // its sessions are refused from now on: ended, not shown working
    super::sessions::end_of_token(Some(id));
    changed("rules");
    Ok(())
}

/// A new token in place of one, shown once: the same row (name, agent, when it was made) with a
/// new secret, so replacing leaves no revoked rows behind. The old secret stops working, and the
/// sessions made with it end (their client connects again with the new one).
pub fn replace_token(id: &str) -> Result<Value, String> {
    let mut raw = [0u8; 32];
    getrandom(&mut raw)?;
    let token = format!("cdt_{}", hex::encode(raw));
    let found = db::with(|c| {
        c.query_row(
            "UPDATE tokens SET hash = ?1, last_used = NULL WHERE id = ?2 AND revoked_at IS NULL RETURNING name",
            params![hash(&token), id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    })?;
    let Some(name) = found else {
        return Err("no such token, or revoked already".into());
    };
    super::sessions::end_of_token(Some(id));
    changed("rules");
    Ok(json!({ "id": id, "name": name, "token": token }))
}

/// A token's id, its agent's name, when it was last used, when it was revoked.
type TokenRow = (String, Option<String>, Option<String>, Option<String>);

/// The token a request carries, if it is one made here and not revoked: who it is for. Its last
/// use is kept (once a minute at most, so a busy session does not write on every call).
pub fn identify(token: &str) -> Option<TokenIdentity> {
    if !token.starts_with("cdt_") {
        return None;
    }
    db::with(|c| {
        let row: Option<TokenRow> = c
            .query_row(
                "SELECT t.id, a.name, t.last_used, t.revoked_at FROM tokens t LEFT JOIN agents a ON a.id = t.agent_id WHERE t.hash = ?1",
                [hash(token)],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, agent, last, revoked)) = row else { return Ok(None) };
        if revoked.is_some() {
            return Ok(None);
        }
        let minute_ago = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if last.as_deref().is_none_or(|l| l < minute_ago.as_str()) {
            c.execute("UPDATE tokens SET last_used = ?1 WHERE id = ?2", params![now(), id])?;
        }
        Ok(Some(TokenIdentity { token_id: Some(id), agent }))
    })
    .ok()
    .flatten()
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(get_route).patch(set_route))
        .route(
            "/instructions",
            routing::get(instructions_route).post(set_instructions_route),
        )
        .route("/tokens", routing::get(tokens_route).post(make_token_route))
        .route("/tokens/:id/revoke", routing::post(revoke_route))
        .route("/tokens/:id/replace", routing::post(replace_route))
}

async fn get_route() -> Json<Value> {
    answer(get_all().map(|v| json!({ "values": v, "about": SETTINGS.iter().map(|(k, _, a)| json!({ "key": k, "about": a })).collect::<Vec<_>>() })))
}
async fn set_route(Json(change): Json<Map<String, Value>>) -> Json<Value> {
    answer(set(&change))
}
async fn instructions_route() -> Json<Value> {
    answer(instructions())
}
async fn set_instructions_route(Json(i): Json<InstructionSet>) -> Json<Value> {
    answer(set_instructions(&i))
}
async fn tokens_route() -> Json<Value> {
    answer(tokens())
}

#[derive(Deserialize)]
struct NewToken {
    name: String,
    agent: Option<String>,
}
async fn make_token_route(Json(t): Json<NewToken>) -> Json<Value> {
    answer(make_token(&t.name, t.agent.as_deref()))
}
async fn replace_route(Path(id): Path<String>) -> Json<Value> {
    answer(replace_token(&id))
}
async fn revoke_route(Path(id): Path<String>) -> Json<Value> {
    answer(revoke_token(&id))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn a_pause_or_a_tool_switched_off_stops_it_and_says_why() {
        let _g = fresh();
        assert_eq!(refusal("task_list", None), None);
        set(json!({ "tools.disabled": ["db_read"] })
            .as_object()
            .unwrap())
        .unwrap();
        assert!(refusal("db_read", None)
            .unwrap()
            .contains("switched db_read off"));
        set(json!({ "paused": true }).as_object().unwrap()).unwrap();
        assert!(refusal("task_list", None).unwrap().contains("paused"));
        // what tells the assistant where it stands stays open
        assert_eq!(refusal("connections", None), None);
        assert!(set(json!({ "paused": "yes" }).as_object().unwrap()).is_err());
        assert!(set(json!({ "nope": true }).as_object().unwrap()).is_err());
    }

    #[test]
    fn an_agent_token_is_known_by_its_hash_and_stops_working_when_revoked() {
        let _g = fresh();
        db::with(|c| c.execute("INSERT INTO agents (id, name, tools, created_at, updated_at) VALUES ('a1', 'Reviewer', '[\"task_list\"]', ?1, ?1)", [now()])).unwrap();
        let t = make_token("review laptop", Some("reviewer")).unwrap();
        let raw = t["token"].as_str().unwrap();
        let who = identify(raw).unwrap();
        assert_eq!(who.agent.as_deref(), Some("Reviewer"));
        // only the hash is kept
        let stored: String =
            db::with(|c| c.query_row("SELECT hash FROM tokens", [], |r| r.get(0))).unwrap();
        assert_ne!(stored, raw);
        assert!(identify("cdt_0000").is_none());
        revoke_token(t["id"].as_str().unwrap()).unwrap();
        assert!(identify(raw).is_none());
        assert!(make_token("x", Some("nobody")).is_err());
        // replaced: a new secret on the same row (no revoked row left behind), the old one stops
        // working, and the session it made ends
        let t3 = make_token("laptop", Some("Reviewer")).unwrap();
        let rows = || {
            db::with(|c| c.query_row("SELECT count(*) FROM tokens", [], |r| r.get::<_, i64>(0)))
                .unwrap()
        };
        let before = rows();
        let s =
            super::super::sessions::start("Claude Code 2.1", t3["id"].as_str(), Some("Reviewer"))
                .unwrap();
        let new = replace_token(t3["id"].as_str().unwrap()).unwrap();
        assert_eq!(new["id"], t3["id"]);
        assert_eq!(rows(), before, "replacing added a row");
        assert!(
            super::super::sessions::ended(&s),
            "the session of the replaced token still runs"
        );
        assert!(identify(t3["token"].as_str().unwrap()).is_none());
        assert_eq!(
            identify(new["token"].as_str().unwrap())
                .unwrap()
                .agent
                .as_deref(),
            Some("Reviewer")
        );
        // deleting the agent revokes its tokens (never a token for every tool) and takes what
        // was the agent's with it
        let t2 = make_token("ci", Some("Reviewer")).unwrap();
        let raw2 = t2["token"].as_str().unwrap().to_string();
        set_instructions(&InstructionSet {
            scope: "agent".into(),
            name: "Reviewer".into(),
            body: "Be strict.".into(),
        })
        .unwrap();
        super::super::agents::delete_agent("a1").unwrap();
        assert!(identify(&raw2).is_none());
        let left: i64 =
            db::with(|c| c.query_row("SELECT count(*) FROM instructions", [], |r| r.get(0)))
                .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn instructions_apply_where_they_are_for() {
        let _g = fresh();
        set_instructions(&InstructionSet {
            scope: "global".into(),
            name: String::new(),
            body: "Answer in English.".into(),
        })
        .unwrap();
        db::with(|c| {
            c.execute(
                "INSERT INTO topics (id, name, created_at) VALUES ('p1', 'Deploy', ?1)",
                [now()],
            )
        })
        .unwrap();
        set_instructions(&InstructionSet {
            scope: "topic".into(),
            name: "deploy".into(),
            body: "Never touch prod.".into(),
        })
        .unwrap();
        assert_eq!(instructions_for(None, None).len(), 1);
        assert_eq!(instructions_for(Some("Deploy"), None).len(), 2);
        set_instructions(&InstructionSet {
            scope: "global".into(),
            name: String::new(),
            body: " ".into(),
        })
        .unwrap();
        assert_eq!(instructions_for(Some("Deploy"), None).len(), 1);
        assert!(set_instructions(&InstructionSet {
            scope: "topic".into(),
            name: "none".into(),
            body: "x".into()
        })
        .is_err());
    }
    #[test]
    fn a_token_replaced_twice_leaves_one_working_token() {
        let _g = fresh();
        let t = make_token("laptop", None).unwrap();
        let id = t["id"].as_str().unwrap();
        let first = replace_token(id).unwrap();
        let second = replace_token(id).unwrap();
        // one row, and only the latest secret opens it
        let rows: i64 =
            db::with(|c| c.query_row("SELECT count(*) FROM tokens", [], |r| r.get(0))).unwrap();
        assert_eq!(rows, 1);
        assert!(identify(t["token"].as_str().unwrap()).is_none());
        assert!(identify(first["token"].as_str().unwrap()).is_none());
        assert!(identify(second["token"].as_str().unwrap()).is_some());
        revoke_token(id).unwrap();
        assert!(replace_token(id).is_err(), "a revoked token is replaced");
    }
}
