//! The recycle bin. A note or a task deleted (by the user, or by a proposal they approved) is kept
//! here whole for 30 days: its rows as they were (a task's tags, steps, links, history and handoff
//! log with it), so Restore puts it back with its number, its dates, a lesson's count. Then it is
//! purged. What the assistant may not read (a note the user hides from it) is kept the same way:
//! the bin is the user's page, never the assistant's.

use axum::{extract::Path, routing, Json, Router};
use rusqlite::{params, types::ValueRef, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::changed;
use super::db::{self, new_id, now};

/// How long a deleted note or task can be restored.
pub const KEEP_DAYS: i64 = 30;

/// A task's own rows, besides its row in `tasks`: all go with it and come back with it.
const TASK_TABLES: [&str; 5] = [
    "task_tags",
    "task_steps",
    "task_links",
    "task_history",
    "task_handoffs",
];

/// One thing in the bin, as the page lists it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Binned {
    pub id: String,
    /// `note` or `task`
    pub kind: String,
    /// Its number as it was, `N12` or `T3`: it gets it back
    #[serde(rename = "ref")]
    pub short: String,
    /// A note's kind (knowledge, lesson, question, note); a task's status
    pub of: String,
    pub title: String,
    /// A note's text (a question's answer under it), a task's details
    pub text: String,
    pub topic: Option<String>,
    /// Why it was deleted: the reason the proposal gave, or empty for the user's own delete
    pub reason: String,
    pub deleted_by: String,
    pub deleted_at: String,
    /// When it is purged
    pub purge_at: String,
    /// A task's sub-tasks deleted with it
    pub subtasks: usize,
}

/// The rows of `table` where `col` is `val`, every column, as JSON objects.
fn rows(c: &Connection, table: &str, col: &str, val: &str) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare(&format!("SELECT * FROM {table} WHERE {col} = ?1"))?;
    let names: Vec<String> = st.column_names().map(|s| s.to_string()).collect();
    let mut q = st.query([val])?;
    let mut out = vec![];
    while let Some(r) = q.next()? {
        let mut m = Map::new();
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(x) => json!(x),
                ValueRef::Real(x) => json!(x),
                ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                // no column of these tables holds bytes; kept readable should one ever
                ValueRef::Blob(b) => json!(String::from_utf8_lossy(b)),
            };
            m.insert(n.clone(), v);
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

/// Put `rows` back into `table` as they were.
fn put_back(c: &Connection, table: &str, rows: &[Value]) -> rusqlite::Result<()> {
    for r in rows {
        let Some(m) = r.as_object() else { continue };
        let cols: Vec<&String> = m.keys().collect();
        let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
        let vals: Vec<rusqlite::types::Value> = cols
            .iter()
            .map(|k| match &m[*k] {
                Value::Null => rusqlite::types::Value::Null,
                Value::Number(n) => match n.as_i64() {
                    Some(i) => rusqlite::types::Value::Integer(i),
                    None => rusqlite::types::Value::Real(n.as_f64().unwrap_or_default()),
                },
                Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                other => rusqlite::types::Value::Text(other.to_string()),
            })
            .collect();
        let cols: Vec<&str> = cols.iter().map(|s| s.as_str()).collect();
        c.execute(
            &format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                cols.join(", "),
                marks.join(", ")
            ),
            rusqlite::params_from_iter(vals),
        )?;
    }
    Ok(())
}

/// What a row points to that may be gone by the time it is restored (a topic deleted, a parent
/// task deleted for good): left out rather than refused.
fn unlink_gone(c: &Connection, row: &mut Value) -> rusqlite::Result<()> {
    for (col, table) in [("topic_id", "topics"), ("parent_id", "tasks")] {
        let Some(id) = row[col].as_str().map(str::to_string) else {
            continue;
        };
        let there: bool = c.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1)"),
            [&id],
            |r| r.get(0),
        )?;
        if !there {
            row[col] = Value::Null;
        }
    }
    Ok(())
}

/// One row in the bin: what it was (`kind`, its id, number and title), its rows, why and by whom.
#[allow(clippy::too_many_arguments)]
fn keep(
    c: &Connection,
    kind: &str,
    item: &str,
    short: &str,
    title: &str,
    data: &Value,
    reason: &str,
    by: &str,
) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO recycle_bin (id, kind, item_id, ref, title, data, reason, deleted_by, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![new_id(), kind, item, short, title, data.to_string(), reason, by, now()],
    )?;
    Ok(())
}

/// Move note `id` (as stored) to the bin, inside the caller's transaction. False when there is
/// no such note.
pub(crate) fn bin_note_in(
    c: &Connection,
    id: &str,
    reason: &str,
    by: &str,
) -> rusqlite::Result<bool> {
    let notes = rows(c, "notes", "id", id)?;
    let Some(n) = notes.first() else {
        return Ok(false);
    };
    let short = format!("N{}", n["ref"].as_i64().unwrap_or_default());
    let title = n["title"].as_str().unwrap_or_default().to_string();
    keep(
        c,
        "note",
        id,
        &short,
        &title,
        &json!({ "tables": [{ "table": "notes", "rows": notes }] }),
        reason,
        by,
    )?;
    c.execute("DELETE FROM notes WHERE id = ?1", [id])?;
    Ok(true)
}

/// Move task `id` (as stored) to the bin, inside the caller's transaction: with its sub-tasks
/// (`subtasks`), or else those become tasks of their own and are put back under it on restore
/// (`detached`, as long as they still are). False when there is no such task.
pub(crate) fn bin_task_in(
    c: &Connection,
    id: &str,
    subtasks: bool,
    detached: &[String],
    reason: &str,
    by: &str,
) -> rusqlite::Result<bool> {
    let mut ids = vec![id.to_string()];
    if subtasks {
        let mut st = c.prepare("SELECT id FROM tasks WHERE parent_id = ?1")?;
        let subs = st
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.extend(subs);
    }
    // the task first, then its sub-tasks: they point to it
    let mut task_rows = vec![];
    for t in &ids {
        task_rows.extend(rows(c, "tasks", "id", t)?);
    }
    let Some(t) = task_rows.first().cloned() else {
        return Ok(false);
    };
    let mut tables = vec![json!({ "table": "tasks", "rows": task_rows })];
    for table in TASK_TABLES {
        let mut all = vec![];
        for t in &ids {
            all.extend(rows(c, table, "task_id", t)?);
        }
        if !all.is_empty() {
            tables.push(json!({ "table": table, "rows": all }));
        }
    }
    let short = format!("T{}", t["ref"].as_i64().unwrap_or_default());
    keep(
        c,
        "task",
        id,
        &short,
        t["title"].as_str().unwrap_or_default(),
        &json!({ "tables": tables, "detached": detached }),
        reason,
        by,
    )?;
    Ok(true)
}

/// Purge what has been in the bin longer than [`KEEP_DAYS`] (`days` in a test).
fn purge_older_than(days: i64) -> Result<usize, String> {
    let before = (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let n = db::with(|c| c.execute("DELETE FROM recycle_bin WHERE deleted_at < ?1", [before]))?;
    if n > 0 {
        changed("bin");
    }
    Ok(n)
}

/// Purge what has been in the bin 30 days: at start, every hour, and as the bin is read.
pub fn purge_expired() -> Result<usize, String> {
    purge_older_than(KEEP_DAYS)
}

fn purge_at(deleted_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(deleted_at)
        .map(|d| {
            (d.with_timezone(&chrono::Utc) + chrono::Duration::days(KEEP_DAYS))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        })
        .unwrap_or_default()
}

/// What is in the bin, latest deleted first.
pub fn list() -> Result<Vec<Binned>, String> {
    purge_expired()?;
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT id, kind, ref, title, data, reason, deleted_by, deleted_at FROM recycle_bin ORDER BY deleted_at DESC, rowid DESC",
        )?;
        let raw = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = vec![];
        for (id, kind, short, title, data, reason, by, at) in raw {
            let data: Value = serde_json::from_str(&data).unwrap_or_default();
            let first = data["tables"][0]["rows"][0].clone();
            let topic = match first["topic_id"].as_str() {
                Some(t) => c
                    .query_row("SELECT name FROM topics WHERE id = ?1", [t], |r| r.get(0))
                    .optional()?,
                None => None,
            };
            let s = |k: &str| first[k].as_str().unwrap_or_default().to_string();
            let (of, text) = if kind == "note" {
                let answer = s("answer");
                let text = if answer.trim().is_empty() {
                    s("body")
                } else {
                    format!("{}\n\n**Answer:** {answer}", s("body").trim_end())
                };
                (s("kind"), text.trim().to_string())
            } else {
                (s("status"), s("details"))
            };
            let subtasks = data["tables"][0]["rows"]
                .as_array()
                .map_or(0, |r| r.len().saturating_sub(1));
            out.push(Binned {
                purge_at: purge_at(&at),
                id,
                kind,
                short,
                of,
                title,
                text,
                topic,
                reason,
                deleted_by: by,
                deleted_at: at,
                subtasks,
            });
        }
        Ok(out)
    })
}

/// Put `id` back where it was, with its number. Gives what came back (`N12`, `T3`) and its kind.
pub fn restore(id: &str) -> Result<Value, String> {
    let back = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let Some((kind, short, data)) = tx
            .query_row(
                "SELECT kind, ref, data FROM recycle_bin WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(Err(
                "it is no longer in the recycle bin (restored, or purged after 30 days)"
                    .to_string(),
            ));
        };
        let data: Value = serde_json::from_str(&data).unwrap_or_default();
        let tables = data["tables"].as_array().cloned().unwrap_or_default();
        // one there with its id already (put back some other way): nothing is restored twice
        let main = if kind == "note" { "notes" } else { "tasks" };
        let first_id = tables
            .first()
            .and_then(|t| t["rows"][0]["id"].as_str())
            .unwrap_or_default()
            .to_string();
        let there: bool = tx.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {main} WHERE id = ?1)"),
            [&first_id],
            |r| r.get(0),
        )?;
        if there {
            return Ok(Err(format!("{short} is there already")));
        }
        for t in &tables {
            let table = t["table"].as_str().unwrap_or_default();
            // only the tables a note or a task is made of, whatever the row says
            if !(table == "notes" || table == "tasks" || TASK_TABLES.contains(&table)) {
                continue;
            }
            let mut rs = t["rows"].as_array().cloned().unwrap_or_default();
            if table == "notes" || table == "tasks" {
                for r in rs.iter_mut() {
                    unlink_gone(&tx, r)?;
                }
            }
            put_back(&tx, table, &rs)?;
        }
        // sub-tasks that became tasks of their own as it went: under it again, if still on their own
        for s in data["detached"].as_array().cloned().unwrap_or_default() {
            if let Some(s) = s.as_str() {
                tx.execute(
                    "UPDATE tasks SET parent_id = ?1 WHERE id = ?2 AND parent_id IS NULL",
                    params![first_id, s],
                )?;
            }
        }
        tx.execute("DELETE FROM recycle_bin WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(Ok(json!({ "kind": kind, "ref": short, "id": first_id })))
    })??;
    changed("bin");
    changed(if back["kind"] == "note" {
        "notes"
    } else {
        "tasks"
    });
    Ok(back)
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route))
        .route("/:id/restore", routing::post(restore_route))
}

fn answer<T: Serialize>(r: Result<T, String>) -> Json<Value> {
    match r {
        Ok(v) => Json(json!({ "ok": true, "value": v })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}
async fn list_route() -> Json<Value> {
    answer(list())
}
async fn restore_route(Path(id): Path<String>) -> Json<Value> {
    answer(restore(&id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::panel::{inbox, notes, tasks, tasks::tests::fresh, Actor};

    fn note(v: Value) -> notes::Note {
        notes::create(&serde_json::from_value(v).unwrap(), &Actor::You)
            .unwrap()
            .done()
            .unwrap()
    }

    fn ask(id: &str, reason: &str, of: Option<&str>) -> notes::DeleteAsk {
        notes::DeleteAsk {
            id: id.into(),
            reason: reason.into(),
            of: of.map(str::to_string),
            why: None,
        }
    }

    #[test]
    fn notes_proposed_for_deletion_go_to_the_bin_on_approval_come_back_whole_and_are_purged_after_30_days(
    ) {
        let _g = fresh();
        // Arrange: knowledge, a duplicate of it, and a lesson learned three times
        let kept = note(
            json!({ "kind": "knowledge", "title": "Refunds settle at 02:00", "body": "The batch runs nightly." }),
        );
        let dup = note(
            json!({ "kind": "knowledge", "title": "Refund batch time", "body": "## When\nNightly, 02:00 UTC." }),
        );
        let lesson = note(
            json!({ "kind": "lesson", "title": "Check the lag before restarting", "body": "Restarting hid the cause." }),
        );
        db::with(|c| {
            c.execute(
                "UPDATE notes SET recurrences = 3 WHERE id = ?1",
                [&lesson.id],
            )
        })
        .unwrap();

        // Act: one proposal for both, approved in one go
        let id = notes::propose_delete(
            &[
                ask(&dup.short, "duplicate", Some(&kept.short)),
                ask(&lesson.short, "stale", None),
            ],
            &Actor::assistant(),
        )
        .unwrap();
        let it = inbox::get(&id).unwrap().unwrap();
        // the inbox shows each note's whole text and its reason
        assert_eq!(it.body["notes"][0]["body"], "## When\nNightly, 02:00 UTC.");
        assert_eq!(it.body["notes"][0]["of"], json!(kept.short));
        let r = inbox::approve(&id, None).unwrap();

        // Assert: gone from Notes, in the bin with why and who
        assert_eq!(r["deleted"], json!([dup.short, lesson.short]));
        assert!(notes::get(&dup.id).unwrap().is_none());
        assert!(notes::get(&lesson.id).unwrap().is_none());
        let bin = list().unwrap();
        assert_eq!(bin.len(), 2);
        let b = bin.iter().find(|b| b.short == dup.short).unwrap();
        assert_eq!(b.reason, format!("Duplicate of {}", kept.short));
        assert_eq!(b.deleted_by, "assistant, approved by you");
        assert_eq!(b.of, "knowledge");

        // restored: the same number, text and dates, the lesson's count with it, found again
        for b in &bin {
            restore(&b.id).unwrap();
        }
        let back = notes::get(&dup.short).unwrap().unwrap();
        assert_eq!(
            (
                back.id.as_str(),
                back.body.as_str(),
                back.created_at.as_str()
            ),
            (dup.id.as_str(), dup.body.as_str(), dup.created_at.as_str())
        );
        assert_eq!(notes::get(&lesson.short).unwrap().unwrap().recurrences, 3);
        let found = notes::list(&notes::Filter {
            q: "batch".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            found.iter().any(|n| n.id == dup.id),
            "restored notes are searchable"
        );
        assert!(list().unwrap().is_empty());
        assert!(restore(&b.id).is_err(), "a restore happens once");

        // purged after 30 days, not before
        notes::recycle(&dup.short, "", "you").unwrap();
        purge_expired().unwrap();
        assert_eq!(list().unwrap().len(), 1);
        let old = (chrono::Utc::now() - chrono::Duration::days(KEEP_DAYS + 1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        db::with(|c| c.execute("UPDATE recycle_bin SET deleted_at = ?1", [old])).unwrap();
        assert_eq!(purge_expired().unwrap(), 1);
        assert!(list().unwrap().is_empty());
    }

    #[test]
    fn a_delete_proposal_needs_a_reason_for_each_note_and_never_reaches_a_hidden_one() {
        let _g = fresh();
        let a = note(json!({ "kind": "note", "title": "Release checklist" }));
        let b = note(json!({ "kind": "note", "title": "Release steps" }));
        let q = note(json!({ "kind": "question", "title": "Who owns the cron?" }));
        let hidden = note(json!({ "kind": "knowledge", "title": "Private", "hidden": true }));
        let me = Actor::assistant();
        let refused = |asks: &[notes::DeleteAsk]| notes::propose_delete(asks, &me).unwrap_err();
        // a reason, one of the four
        assert!(refused(&[ask(&a.short, "", None)]).contains("duplicate"));
        assert!(refused(&[ask(&a.short, "old", None)]).contains("not \"old\""));
        // duplicate and merged say of which; never itself, never one going too
        assert!(refused(&[ask(&a.short, "duplicate", None)]).contains("`of`"));
        assert!(refused(&[ask(&a.short, "merged", Some(&a.short))]).contains("itself"));
        assert!(refused(&[
            ask(&a.short, "duplicate", Some(&b.short)),
            ask(&b.short, "stale", None)
        ])
        .contains("has to stay"));
        // answered is a question's
        assert!(refused(&[ask(&a.short, "answered", None)]).contains("not a question"));
        // a hidden note is no note to the assistant: as one that does not exist, either way
        let gone = refused(&[ask(&hidden.short, "stale", None)]);
        assert_eq!(gone, format!("there is no {}", hidden.short));
        assert_eq!(
            refused(&[ask(&a.short, "duplicate", Some(&hidden.short))]),
            format!("there is no {}", hidden.short)
        );
        // named twice, or waiting already
        assert!(
            refused(&[ask(&a.short, "stale", None), ask(&a.short, "stale", None)])
                .contains("twice")
        );
        notes::propose_delete(&[ask(&q.short, "answered", None)], &me).unwrap();
        assert!(refused(&[ask(&q.short, "answered", None)]).contains("waits to be deleted already"));
        // the user leaves one out: only the other goes
        let id = notes::propose_delete(
            &[
                ask(&a.short, "duplicate", Some(&b.short)),
                ask(&hidden.short, "stale", None),
            ],
            &me,
        );
        assert!(
            id.is_err(),
            "the hidden one spoils the proposal: nothing is proposed"
        );
        let id = notes::propose_delete(
            &[ask(&a.short, "stale", None), ask(&b.short, "stale", None)],
            &me,
        )
        .unwrap();
        let r = inbox::approve(&id, Some(json!({ "notes": [b.short] }))).unwrap();
        assert_eq!(r["deleted"], json!([b.short]));
        assert!(notes::get(&a.short).unwrap().is_some());
        assert!(notes::get(&hidden.short).unwrap().is_some());
    }

    #[test]
    fn a_task_deleted_goes_to_the_bin_with_its_steps_and_comes_back_over_its_sub_tasks() {
        let _g = fresh();
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": "Move the consumer", "topic": "payments", "steps": [{ "text": "drain", "done": true }] })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let sub = tasks::create(
            &serde_json::from_value(json!({ "title": "Check the lag", "parent": t.short }))
                .unwrap(),
            &Actor::You,
        )
        .unwrap();
        tasks::delete(&t.short, false, "", "you").unwrap();
        assert!(tasks::get(&t.id).unwrap().is_none());
        assert_eq!(tasks::get(&sub.id).unwrap().unwrap().parent, None);
        let bin = list().unwrap();
        assert_eq!(
            (
                bin[0].kind.as_str(),
                bin[0].short.as_str(),
                bin[0].topic.as_deref()
            ),
            ("task", t.short.as_str(), Some("payments"))
        );
        restore(&bin[0].id).unwrap();
        let back = tasks::get(&t.short).unwrap().unwrap();
        assert_eq!(
            (back.title.as_str(), back.steps.len(), back.steps[0].done),
            ("Move the consumer", 1, true)
        );
        assert_eq!(
            tasks::get(&sub.id).unwrap().unwrap().parent.as_deref(),
            Some(t.short.as_str())
        );
        // deleted with its sub-tasks: all come back
        tasks::delete(&t.short, true, "", "you").unwrap();
        assert!(tasks::get(&sub.id).unwrap().is_none());
        let bin = list().unwrap();
        assert_eq!(bin[0].subtasks, 1);
        restore(&bin[0].id).unwrap();
        assert!(tasks::get(&sub.id).unwrap().is_some());
    }
}
