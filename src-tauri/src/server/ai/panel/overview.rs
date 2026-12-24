//! The overview: where things stand now (computed, always current) and summaries of recent work
//! (written by the assistant or the user, overall, per topic, per agent), each version kept so
//! the user can see what changed between two.

use axum::{extract::Query, routing, Json, Router};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::db::{self, now};
use super::{changed, Actor};

/// Open work whose due day (`?1` is today) has gone by, and that the user has not put off with
/// "Still on it" (snoozed until today or later).
const OVERDUE: &str =
    "status NOT IN ('done','wont_do') AND due < ?1 AND (snooze_until IS NULL OR snooze_until < ?1)";

/// Where things stand: open work, what is blocked and why, what waits for the user, what is due,
/// which sessions are connected, whether the assistant is paused, and whether usage is above its
/// line.
pub fn status() -> Result<Value, String> {
    let today = chrono::Local::now().date_naive();
    let soon = (today + chrono::Duration::days(3))
        .format("%Y-%m-%d")
        .to_string();
    let today = today.format("%Y-%m-%d").to_string();
    let v = db::with(|c| {
        let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
        let task = |sql: &str, args: &[&str]| -> rusqlite::Result<Vec<Value>> {
            let mut st = c.prepare(sql)?;
            let rows = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok(json!({ "id": r.get::<_, String>(0)?, "ref": format!("T{}", r.get::<_, Option<i64>>(4)?.unwrap_or(0)), "title": r.get::<_, String>(1)?, "extra": r.get::<_, Option<String>>(2)?, "topic": r.get::<_, Option<String>>(3)?, "handoff": r.get::<_, String>(5)? }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        };
        let topic = "(SELECT name FROM topics p WHERE p.id = t.topic_id)";
        let mut st = c.prepare("SELECT s.id, s.client, a.name, s.started_at, s.calls, coalesce(s.last_at, s.started_at), s.project FROM sessions s LEFT JOIN agents a ON a.id = s.agent_id WHERE s.ended_at IS NULL ORDER BY s.started_at DESC")?;
        let sessions = st
            .query_map([], |r| Ok(json!({ "id": r.get::<_, String>(0)?, "client": r.get::<_, String>(1)?, "agent": r.get::<_, Option<String>>(2)?, "startedAt": r.get::<_, String>(3)?, "calls": r.get::<_, i64>(4)?, "lastAt": r.get::<_, String>(5)?, "project": r.get::<_, Option<String>>(6)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({
            "open": count("SELECT count(*) FROM tasks WHERE status = 'open'")?,
            "inProgress": task(&format!("SELECT id, title, NULL, {topic}, ref, handoff FROM tasks t WHERE status = 'in_progress' ORDER BY priority DESC, updated_at DESC LIMIT 20"), &[])?,
            "blocked": task(&format!("SELECT id, title, blocked_reason, {topic}, ref, handoff FROM tasks t WHERE status = 'blocked' ORDER BY priority DESC LIMIT 20"), &[])?,
            // one the user is still on ("Still on it") is not raised as overdue until that day
            "overdue": task(&format!("SELECT id, title, due, {topic}, ref, handoff FROM tasks t WHERE {OVERDUE} ORDER BY due LIMIT 20"), &[&today])?,
            "dueSoon": task(&format!("SELECT id, title, due, {topic}, ref, handoff FROM tasks t WHERE status NOT IN ('done','wont_do') AND due >= ?1 AND due <= ?2 ORDER BY due LIMIT 20"), &[&today, &soon])?,
            // the cards count them all; the lists above stop at 20
            "counts": {
                "inProgress": count("SELECT count(*) FROM tasks WHERE status = 'in_progress'")?,
                "blocked": count("SELECT count(*) FROM tasks WHERE status = 'blocked'")?,
                "overdue": c.query_row(&format!("SELECT count(*) FROM tasks t WHERE {OVERDUE}"), [&today], |r| r.get::<_, i64>(0))?,
            },
            "inbox": count("SELECT count(*) FROM inbox WHERE status = 'open'")?,
            "blocking": count("SELECT count(*) FROM inbox WHERE status = 'open' AND blocking = 1")?,
            "openQuestions": count("SELECT count(*) FROM notes WHERE kind = 'question' AND answered_at IS NULL")?,
            "sessions": sessions,
            "doneThisWeek": count("SELECT count(*) FROM tasks WHERE status = 'done' AND closed_at >= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-7 days')")?,
        }))
    })?;
    let mut v = v;
    // what it may read, panel by panel (nothing at all: the overview says how to open some): read
    // from the saved data, not the database, so not while holding it
    v["readable"] = crate::server::ai::assistant::readable_counts();
    v["paused"] = super::rules::value("paused");
    v["usage"] = super::sessions::usage()
        .map(|u| json!({ "above": u["above"], "now": u["now"], "lines": u["lines"] }))
        .unwrap_or(Value::Null);
    Ok(v)
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: i64,
    /// its number among its scope's versions: 1 for the first ever written
    pub version: i64,
    pub scope: String,
    pub name: Option<String>,
    pub body: String,
    pub created_by: String,
    pub created_at: String,
}

fn scope_ref(
    c: &rusqlite::Connection,
    scope: &str,
    name: &str,
) -> rusqlite::Result<Option<String>> {
    match scope {
        "global" => Ok(Some(String::new())),
        "topic" => c
            .query_row(
                "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
                [name],
                |r| r.get(0),
            )
            .optional(),
        "agent" => c
            .query_row(
                "SELECT id FROM agents WHERE name = ?1 COLLATE NOCASE",
                [name],
                |r| r.get(0),
            )
            .optional(),
        _ => Ok(None),
    }
}

/// A new version of the summary for `scope` (and its topic or agent `name`).
/// Versions of one scope's summary kept: enough to see how the work went, not a growing pile.
const KEEP_VERSIONS: i64 = 50;

pub fn write(scope: &str, name: &str, body: &str, by: &Actor) -> Result<Summary, String> {
    if body.trim().is_empty() || body.chars().count() > 40_000 {
        return Err("a summary is 1 to 40 000 characters".into());
    }
    super::refuse_secret([body], by)?;
    let session = match by {
        Actor::Assistant { session, .. } => session.clone(),
        Actor::You => None,
    };
    let s = db::with(|c| {
        let Some(sref) = scope_ref(c, scope, name)? else {
            return Ok(Err(if matches!(scope, "topic" | "agent") {
                format!("there is no {scope} named {name}")
            } else {
                "scope is global, topic or agent".into()
            }));
        };
        let version: i64 = c.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM summaries WHERE scope = ?1 AND scope_ref = ?2",
            params![scope, sref],
            |r| r.get(0),
        )?;
        c.execute(
            "INSERT INTO summaries (scope, scope_ref, body, created_by, session_id, created_at, version) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![scope, sref, body.trim(), by.word(), session, now(), version],
        )?;
        let id = c.last_insert_rowid();
        // the latest versions of each scope are kept; older ones go
        c.execute(
            "DELETE FROM summaries WHERE scope = ?1 AND scope_ref = ?2 AND id NOT IN (SELECT id FROM summaries WHERE scope = ?1 AND scope_ref = ?2 ORDER BY id DESC LIMIT ?3)",
            params![scope, sref, KEEP_VERSIONS],
        )?;
        Ok(Ok(Summary {
            id,
            version,
            scope: scope.into(),
            name: (!name.is_empty()).then(|| name.to_string()),
            body: body.trim().into(),
            created_by: by.word().into(),
            created_at: now(),
        }))
    })??;
    changed("summaries");
    Ok(s)
}

/// Every version for one scope, newest first; or (no scope) the latest of each.
pub fn versions(scope: Option<&str>, name: &str) -> Result<Vec<Summary>, String> {
    db::with(|c| {
        let row = |r: &rusqlite::Row| -> rusqlite::Result<Summary> {
            Ok(Summary {
                id: r.get(0)?,
                scope: r.get(1)?,
                name: r.get(2)?,
                body: r.get(3)?,
                created_by: r.get(4)?,
                created_at: r.get(5)?,
                version: r.get(6)?,
            })
        };
        let named = "CASE s.scope WHEN 'topic' THEN (SELECT name FROM topics WHERE id = s.scope_ref) WHEN 'agent' THEN (SELECT name FROM agents WHERE id = s.scope_ref) END";
        let rows = match scope {
            Some(scope) => {
                let Some(sref) = scope_ref(c, scope, name)? else {
                    return Ok(vec![]);
                };
                let mut st = c.prepare(&format!("SELECT s.id, s.scope, {named}, s.body, s.created_by, s.created_at, s.version FROM summaries s WHERE s.scope = ?1 AND s.scope_ref = ?2 ORDER BY s.id DESC LIMIT 100"))?;
                let r = st
                    .query_map(params![scope, sref], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                r
            }
            None => {
                let mut st = c.prepare(&format!(
                    "SELECT s.id, s.scope, {named}, s.body, s.created_by, s.created_at, s.version FROM summaries s \
                     WHERE s.id = (SELECT max(id) FROM summaries x WHERE x.scope = s.scope AND x.scope_ref = s.scope_ref) \
                     ORDER BY s.scope = 'global' DESC, s.scope, 3"
                ))?;
                let r = st
                    .query_map([], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                r
            }
        };
        Ok(rows)
    })
}

fn delete_version(id: i64) -> Result<(), String> {
    db::with(|c| c.execute("DELETE FROM summaries WHERE id = ?1", [id]))?;
    changed("summaries");
    Ok(())
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/status", routing::get(status_route))
        .route("/summaries", routing::get(versions_route).post(write_route))
        .route("/summaries/:id", routing::delete(delete_route))
}

fn answer<T: Serialize>(r: Result<T, String>) -> Json<Value> {
    match r {
        Ok(v) => Json(json!({ "ok": true, "value": v })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

/// The status as the window shows it: each task's next step rather than its whole handoff.
async fn status_route() -> Json<Value> {
    answer(status().map(|mut v| {
        for list in ["inProgress", "blocked", "overdue", "dueSoon"] {
            for t in v[list].as_array_mut().into_iter().flatten() {
                let next = match (list, t["id"].as_str()) {
                    ("inProgress", Some(id)) => {
                        super::tasks::get(id).ok().flatten().and_then(|t| t.next)
                    }
                    _ => None,
                };
                if let Some(o) = t.as_object_mut() {
                    o.remove("handoff");
                    o.insert("next".into(), json!(next));
                }
            }
        }
        v
    }))
}

#[derive(Deserialize)]
struct Which {
    scope: Option<String>,
    #[serde(default)]
    name: String,
}
async fn versions_route(Query(w): Query<Which>) -> Json<Value> {
    answer(versions(w.scope.as_deref(), &w.name))
}

#[derive(Deserialize)]
struct Write {
    scope: String,
    #[serde(default)]
    name: String,
    body: String,
}
async fn write_route(Json(w): Json<Write>) -> Json<Value> {
    answer(write(&w.scope, &w.name, &w.body, &Actor::You))
}
async fn delete_route(axum::extract::Path(id): axum::extract::Path<i64>) -> Json<Value> {
    answer(delete_version(id))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn status_says_what_is_blocked_overdue_and_waiting() {
        let _g = fresh();
        let mk = |v: Value| {
            super::super::tasks::create(&serde_json::from_value(v).unwrap(), &Actor::You).unwrap()
        };
        let b = mk(json!({ "title": "b", "status": "blocked", "blockedReason": "waiting on SRE" }));
        mk(json!({ "title": "late", "due": "2020-01-01" }));
        let _ = b;
        let s = status().unwrap();
        assert_eq!(s["blocked"][0]["extra"], "waiting on SRE");
        assert_eq!(s["overdue"][0]["title"], "late");
        assert_eq!(s["open"], 1);
        assert_eq!(s["paused"], false);
        assert_eq!(s["counts"]["overdue"], 1);
        assert_eq!(s["counts"]["blocked"], 1);
    }

    #[test]
    fn a_task_the_user_is_still_on_leaves_the_overdue_card_until_that_day() {
        let _g = fresh();
        let late = super::super::tasks::create(
            &serde_json::from_value(json!({ "title": "late", "due": "2020-01-01" })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let later = (chrono::Local::now().date_naive() + chrono::Duration::days(3))
            .format("%Y-%m-%d")
            .to_string();
        super::super::tasks::update(
            &late.id,
            &serde_json::from_value(json!({ "snoozeUntil": later })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let s = status().unwrap();
        assert_eq!(s["counts"]["overdue"], 0);
        assert!(s["overdue"].as_array().unwrap().is_empty());
    }

    #[test]
    fn each_summary_is_a_version_and_the_latest_of_each_scope_is_shown() {
        let _g = fresh();
        write("global", "", "first", &Actor::You).unwrap();
        write("global", "", "second", &Actor::assistant()).unwrap();
        db::with(|c| {
            c.execute(
                "INSERT INTO topics (id, name, created_at) VALUES ('p', 'Deploy', ?1)",
                [now()],
            )
        })
        .unwrap();
        write("topic", "deploy", "deploy notes", &Actor::You).unwrap();
        assert!(write("topic", "nowhere", "x", &Actor::You).is_err());
        let latest = versions(None, "").unwrap();
        assert_eq!(
            latest.iter().map(|s| s.body.as_str()).collect::<Vec<_>>(),
            ["second", "deploy notes"]
        );
        assert_eq!(latest[1].name.as_deref(), Some("Deploy"));
        assert_eq!(versions(Some("global"), "").unwrap().len(), 2);
    }

    #[test]
    fn a_scope_counts_its_own_versions_and_keeps_counting_past_the_trimmed_ones() {
        let _g = fresh();
        for i in 0..3 {
            write("global", "", &format!("g{i}"), &Actor::You).unwrap();
        }
        db::with(|c| {
            c.execute(
                "INSERT INTO topics (id, name, created_at) VALUES ('t', 'Lessons', ?1)",
                [now()],
            )
        })
        .unwrap();
        // a new topic starts at 1, whatever other scopes wrote
        assert_eq!(
            write("topic", "lessons", "first", &Actor::assistant())
                .unwrap()
                .version,
            1
        );
        assert_eq!(
            write("topic", "lessons", "second", &Actor::assistant())
                .unwrap()
                .version,
            2
        );
        for i in 0..KEEP_VERSIONS {
            write("global", "", &format!("more {i}"), &Actor::You).unwrap();
        }
        let kept = versions(Some("global"), "").unwrap();
        assert_eq!(kept.len() as i64, KEEP_VERSIONS);
        assert_eq!(kept[0].version, 3 + KEEP_VERSIONS);
    }
}
