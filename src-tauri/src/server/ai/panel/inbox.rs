//! The inbox: what waits for the user. Questions the assistant asks (with options, maybe
//! blocking), proposals it makes for changes it may not make itself (approve, reject, or edit then
//! approve), and fields it asks the user to fill. Handled items stay 30 days.

use axum::{
    extract::{Path, Query},
    routing, Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::db::{self, new_id, now};
use super::{changed, tasks, Actor};
use crate::server::answer;

/// How long a handled item is kept.
const KEEP_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub title: String,
    pub body: Value,
    pub blocking: bool,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub answer: Option<Value>,
    pub created_at: String,
    pub handled_at: Option<String>,
    /// For a waiting proposal: the task or note it would change, as it is now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<Value>,
    /// For a waiting proposal: what it would change has been deleted since.
    pub gone: bool,
    /// Where it came from: the session's client and project, and the topic it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Value>,
}

fn item_from_row(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    let body: String = r.get("body")?;
    let answer: Option<String> = r.get("answer")?;
    Ok(Item {
        id: r.get("id")?,
        kind: r.get("kind")?,
        status: r.get("status")?,
        title: r.get("title")?,
        body: serde_json::from_str(&body).unwrap_or(Value::Null),
        blocking: r.get::<_, i64>("blocking")? != 0,
        task_id: r.get("task_id")?,
        session_id: r.get("session_id")?,
        answer: answer.and_then(|a| serde_json::from_str(&a).ok()),
        created_at: r.get("created_at")?,
        handled_at: r.get("handled_at")?,
        now: None,
        gone: false,
        from: None,
    })
}

/// What the user handled of `session`'s questions and proposals after `since` and up to `until`
/// (RFC 3339 times), oldest first: answered, approved, rejected or dismissed (what the assistant took back
/// itself is not news to it).
pub fn handled_for(session: &str, since: &str, until: &str) -> Result<Vec<Item>, String> {
    db::with(|c| {
        let mut st = c.prepare("SELECT * FROM inbox WHERE session_id = ?1 AND status != 'open' AND handled_at > ?2 AND handled_at <= ?3 ORDER BY handled_at")?;
        let rows = st
            .query_map(params![session, since, until], item_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter(|it| it.answer.as_ref().is_none_or(|a| a["withdrawn"] != true))
            .collect())
    })
}

/// One handled item in a line the assistant reads with its next call.
pub fn news_line(it: &Item) -> String {
    let a = it.answer.clone().unwrap_or(Value::Null);
    let what = match it.status.as_str() {
        "answered" if it.kind == "question" => {
            let picked: Vec<String> = a["picked"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_string))
                .collect();
            let text = a["text"].as_str().filter(|t| !t.trim().is_empty());
            format!(
                "answered: {}",
                [picked.join(", ")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .chain(text.map(str::to_string))
                    .collect::<Vec<_>>()
                    .join(" · ")
            )
        }
        "answered" => "filled in".to_string(),
        "approved" => format!(
            "approved{}{}",
            if a["edited"] == true {
                " as the user edited it (read_result gives what was applied)"
            } else {
                ""
            },
            a["ref"]
                .as_str()
                .map(|r| format!(": {r}"))
                .unwrap_or_default()
        ),
        "rejected" => format!(
            "rejected{}",
            a["why"]
                .as_str()
                .filter(|w| !w.is_empty())
                .map(|w| format!(": {w}"))
                .unwrap_or_default()
        ),
        _ => "dismissed".to_string(),
    };
    // a question by its number in Notes (what the user and the assistant call it); a proposal
    // by its id, which read_result takes
    match (it.kind.as_str(), it.body["noteRef"].as_str()) {
        ("question", Some(r)) => format!("- Question {r} \"{}\": {what}", it.title),
        // one asked before questions were kept in Notes: its inbox id, which read_result takes
        ("question", None) => format!("- Question \"{}\" ({}): {what}", it.title, it.id),
        ("proposal", _) => format!("- Proposal \"{}\" ({}): {what}", it.title, it.id),
        _ => format!("- Fields \"{}\": {what}", it.title),
    }
}

fn session_of(by: &Actor) -> Option<String> {
    match by {
        Actor::Assistant { session, .. } => session.clone(),
        Actor::You => None,
    }
}

/// At most this many items wait in the inbox at once: an assistant in a loop fills it no further.
pub const MAX_OPEN: i64 = 200;

/// A blocking question notifies at most once a minute; the inbox shows every one meanwhile.
static LAST_NOTICE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// A waiting proposal changed before the user decides it: its title and what it would do.
pub fn replace_proposal(id: &str, title: &str, body: &Value) -> Result<(), String> {
    let _one = DECIDING.lock().unwrap_or_else(|e| e.into_inner());
    let n = db::with(|c| {
        c.execute("UPDATE inbox SET title = ?1, body = ?2 WHERE id = ?3 AND status = 'open' AND kind = 'proposal'", params![title, body.to_string(), id])
    })?;
    if n == 0 {
        return Err("it has been handled already, or is not in the inbox".into());
    }
    changed("inbox");
    Ok(())
}

/// How many items wait in the inbox now.
pub fn open_count() -> Result<i64, String> {
    db::with(|c| {
        c.query_row(
            "SELECT count(*) FROM inbox WHERE status = 'open'",
            [],
            |r| r.get(0),
        )
    })
}

fn room(c: &rusqlite::Connection) -> rusqlite::Result<Result<(), String>> {
    let open: i64 = c.query_row(
        "SELECT count(*) FROM inbox WHERE status = 'open'",
        [],
        |r| r.get(0),
    )?;
    Ok(if open >= MAX_OPEN {
        Err(format!("{MAX_OPEN} items already wait in the user's inbox, the most there may be: take back what is out of date (inbox_list, inbox_withdraw), or wait for the user to go through them"))
    } else {
        Ok(())
    })
}

/// A question from the assistant: what it needs to know, maybe options (and the one it
/// recommends), whether it is stuck until answered. A blocking question also shows a macOS
/// notification.
#[allow(clippy::too_many_arguments)]
pub fn ask(
    title: &str,
    question: &str,
    options: &[String],
    recommended: Option<usize>,
    multiple: bool,
    blocking: bool,
    task: Option<&str>,
    by: &Actor,
) -> Result<String, String> {
    if title.trim().is_empty() || title.chars().count() > 200 {
        return Err("a question needs a title of 1 to 200 characters".into());
    }
    if question.chars().count() > 20_000
        || options.len() > 12
        || options
            .iter()
            .any(|o| o.trim().is_empty() || o.chars().count() > 500)
    {
        return Err("a question is at most 20 000 characters, with at most 12 options of 1 to 500 characters".into());
    }
    if recommended.is_some_and(|r| r >= options.len()) {
        return Err("the recommended option is not one of the options".into());
    }
    super::refuse_secret(
        [title, question]
            .into_iter()
            .chain(options.iter().map(String::as_str)),
        by,
    )?;
    let id = new_id();
    let body = json!({ "question": question, "options": options, "recommended": recommended, "multiple": multiple });
    db::with(|c| {
        if let Err(e) = room(c)? {
            return Ok(Err(e));
        }
        c.execute(
            "INSERT INTO inbox (id, kind, status, title, body, blocking, task_id, session_id, created_at) VALUES (?1, 'question', 'open', ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, title.trim(), body.to_string(), blocking as i64, task, session_of(by), now()],
        )?;
        Ok(Ok(()))
    })??;
    if blocking {
        let mut last = LAST_NOTICE.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60)) {
            *last = Some(std::time::Instant::now());
            crate::server::notify::send("The AI assistant is waiting for you", title.trim());
        }
    }
    changed("inbox");
    Ok(id)
}

/// The user's answer to a question: the options picked (by index) and any words.
fn answer_question(id: &str, picked: &[usize], text: &str) -> Result<(), String> {
    let it = get(id)?.ok_or("there is no such item")?;
    if it.kind != "question" {
        return Err("only a question is answered".into());
    }
    let options: Vec<String> =
        serde_json::from_value(it.body["options"].clone()).unwrap_or_default();
    if picked.iter().any(|p| *p >= options.len()) {
        return Err("that is not one of its options".into());
    }
    if picked.len() > 1 && it.body["multiple"] != true {
        return Err("this question takes one option".into());
    }
    if picked.is_empty() && text.trim().is_empty() {
        return Err("pick an option, or write an answer".into());
    }
    // in the order the question lists them, whatever order they were clicked in, each once
    let mut picked = picked.to_vec();
    picked.sort_unstable();
    picked.dedup();
    let picked: Vec<&String> = picked.iter().map(|p| &options[*p]).collect();
    close(
        id,
        "answered",
        json!({ "picked": picked, "text": text.trim() }),
    )?;
    // kept in Notes: the answer is written in there too
    if let Some(note) = it.body["note"].as_str() {
        let words = picked
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let answer = match (words.is_empty(), text.trim().is_empty()) {
            (false, false) => format!("{words}: {}", text.trim()),
            (false, true) => words,
            _ => text.trim().to_string(),
        };
        if let Err(e) = super::notes::answered_in_inbox(note, &answer) {
            eprintln!("ai panel: the answer to {id} was not written into its note ({e})");
        }
    }
    Ok(())
}

/// A question answered where it is kept (Notes): no longer waiting here.
pub fn answered_elsewhere(id: &str, answer: &str) {
    if get(id).ok().flatten().is_some_and(|it| it.status == "open") {
        if let Err(e) = close(id, "answered", json!({ "text": answer, "inNotes": true })) {
            eprintln!("ai panel: inbox question {id} was not closed with its note's answer ({e})");
        }
    }
}

/// A question kept in Notes as `note` (`N12`): its inbox item says so.
pub fn link_note(id: &str, note: &str, note_ref: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE inbox SET body = json_set(body, '$.note', ?1, '$.noteRef', ?2) WHERE id = ?3",
            params![note, note_ref, id],
        )
    })?;
    Ok(())
}

/// Fields the assistant asked the user to fill in a panel, kept in the inbox until the user is
/// done with them.
pub fn fields(panel: &str, fields: &[(String, String)], by: &Actor) -> Result<String, String> {
    let id = new_id();
    let body = json!({ "panel": panel, "fields": fields.iter().map(|(f, n)| json!({ "field": f, "note": n })).collect::<Vec<_>>() });
    let title = format!(
        "Fill in {} field{} in {panel}",
        fields.len(),
        if fields.len() == 1 { "" } else { "s" }
    );
    db::with(|c| {
        if let Err(e) = room(c)? {
            return Ok(Err(e));
        }
        c.execute("INSERT INTO inbox (id, kind, status, title, body, session_id, created_at) VALUES (?1, 'field', 'open', ?2, ?3, ?4, ?5)", params![id, title, body.to_string(), session_of(by), now()])?;
        Ok(Ok(()))
    })??;
    changed("inbox");
    Ok(id)
}

/// Done with something: fields filled, or an item the user drops.
fn dismiss(id: &str) -> Result<(), String> {
    let _one = DECIDING.lock().unwrap_or_else(|e| e.into_inner());
    let it = get(id)?.ok_or("there is no such item")?;
    close(
        id,
        if it.kind == "field" {
            "answered"
        } else {
            "dropped"
        },
        json!({ "dismissed": true }),
    )
}

/// The assistant takes back a question or proposal of its own that the user has not handled:
/// dropped, with why, so the user's inbox holds only what still stands.
pub fn withdraw(id: &str, why: Option<&str>) -> Result<(), String> {
    let _one = DECIDING.lock().unwrap_or_else(|e| e.into_inner());
    close(id, "dropped", json!({ "withdrawn": true, "why": why }))?;
    // a question is kept in Notes: taken back there too, so it is not counted open
    if let Some(note) = get(id)?.and_then(|it| it.body["note"].as_str().map(str::to_string)) {
        super::notes::withdrawn_in_inbox(&note)?;
    }
    Ok(())
}

/// A proposal from the assistant: `body.type` says what applying it does.
pub fn propose(title: &str, body: Value, task: Option<&str>, by: &Actor) -> Result<String, String> {
    let id = new_id();
    db::with(|c| {
        if let Err(e) = room(c)? {
            return Ok(Err(e));
        }
        c.execute(
            "INSERT INTO inbox (id, kind, status, title, body, task_id, session_id, created_at) VALUES (?1, 'proposal', 'open', ?2, ?3, ?4, ?5, ?6)",
            params![id, title, body.to_string(), task, session_of(by), now()],
        )?;
        Ok(Ok(()))
    })??;
    changed("inbox");
    Ok(id)
}

pub fn get(id: &str) -> Result<Option<Item>, String> {
    db::with(|c| {
        c.query_row("SELECT * FROM inbox WHERE id = ?1", [id], item_from_row)
            .optional()
    })
}

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    /// `open` (the default) or `handled`.
    #[serde(default)]
    pub show: String,
}

pub fn list(f: &Filter) -> Result<Vec<Item>, String> {
    let keep_from = (chrono::Utc::now() - chrono::Duration::days(KEEP_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    db::with(|c| {
        c.execute(
            "DELETE FROM inbox WHERE status != 'open' AND handled_at < ?1",
            [&keep_from],
        )?;
        let sql = if f.show == "handled" {
            "SELECT * FROM inbox WHERE status != 'open' ORDER BY handled_at DESC LIMIT 500"
        } else {
            "SELECT * FROM inbox WHERE status = 'open' ORDER BY blocking DESC, created_at"
        };
        let mut st = c.prepare(sql)?;
        let mut rows = st
            .query_map([], item_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // a waiting proposal is shown against what it would change as that is now
        for it in rows
            .iter_mut()
            .filter(|it| it.kind == "proposal" && it.status == "open")
        {
            let now = if let Some(t) = it.body["task"].as_str() {
                Some(tasks::get_in(c, t)?.map(|t| json!(t)))
            } else if let Some(n) = it.body["note"]
                .as_str()
                .filter(|_| it.body["type"] == "note.update")
            {
                Some(super::notes::get_in(c, n)?.map(|n| json!(n)))
            } else {
                None
            };
            if let Some(now) = now {
                it.gone = now.is_none();
                it.now = now;
            }
            // notes asked to be deleted: each as it is now (null: gone since), gone when all are
            if it.body["type"] == "note.delete" {
                let mut each = vec![];
                for x in it.body["notes"].as_array().cloned().unwrap_or_default() {
                    let n = super::notes::get_in(c, x["note"].as_str().unwrap_or_default())?;
                    each.push(n.map(|n| json!(n)).unwrap_or(Value::Null));
                }
                it.gone = each.iter().all(Value::is_null);
                it.now = Some(json!(each));
            }
        }
        // where each came from: a session's client and project, and the topic it is about (its
        // task's, else its own, else its question note's, else the session's)
        for it in rows.iter_mut() {
            let session: Option<(String, Option<String>, Option<String>)> =
                match it.session_id.as_deref() {
                    Some(s) => c
                        .query_row(
                            "SELECT client, project, topic FROM sessions WHERE id = ?1",
                            [s],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional()?,
                    None => None,
                };
            let task = it
                .task_id
                .clone()
                .or_else(|| it.body["task"].as_str().map(str::to_string));
            // the item's own topic: what a draft or a change names, a review's, or (a change to a
            // note) that note's
            let text = |v: &Value| {
                v.as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string)
            };
            let own = text(&it.body["draft"]["topic"])
                .or_else(|| {
                    (it.body["draft"]["scope"] == "topic")
                        .then(|| text(&it.body["draft"]["scopeName"]))
                        .flatten()
                })
                .or_else(|| text(&it.body["change"]["topic"]))
                .or_else(|| text(&it.body["topic"]))
                .or_else(|| text(&it.body["before"]["topic"]));
            // a question kept in Notes: its note's
            let question = match it.body["note"].as_str().filter(|_| it.kind == "question") {
                Some(n) => super::notes::get_in(c, n)?.and_then(|n| n.topic),
                None => None,
            };
            let topic = match task {
                Some(t) => tasks::get_in(c, &t)?.and_then(|t| t.topic),
                None => None,
            }
            .or(own)
            .or(question)
            .or_else(|| session.as_ref().and_then(|s| s.2.clone()));
            if session.is_some() || topic.is_some() {
                it.from = Some(json!({
                    "client": session.as_ref().map(|s| s.0.clone()),
                    "project": session.as_ref().and_then(|s| s.1.clone()),
                    "topic": topic,
                }));
            }
        }
        Ok(rows)
    })
}

/// The open item `id` closed as `status`, or why it cannot be.
fn close_in(
    c: &Connection,
    id: &str,
    status: &str,
    answer: &Value,
) -> rusqlite::Result<Result<(), String>> {
    let n = c.execute(
        "UPDATE inbox SET status = ?1, answer = ?2, handled_at = ?3 WHERE id = ?4 AND status = 'open'",
        params![status, answer.to_string(), now(), id],
    )?;
    Ok(if n == 0 {
        Err("it has been handled already, or is not in the inbox".into())
    } else {
        Ok(())
    })
}

fn close(id: &str, status: &str, answer: Value) -> Result<(), String> {
    db::with(|c| close_in(c, id, status, &answer))??;
    changed("inbox");
    Ok(())
}

/// Deciding a proposal (reading it open, applying it, closing it) is one step at a time: a
/// second click, or a reject meanwhile, finds it handled instead of applying it twice.
static DECIDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Approve a proposal, as the assistant proposed it or as the user edited it (`edited`).
pub fn approve(id: &str, edited: Option<Value>) -> Result<Value, String> {
    let _one = DECIDING.lock().unwrap_or_else(|e| e.into_inner());
    let it = get(id)?.ok_or("there is no such item")?;
    if it.kind != "proposal" || it.status != "open" {
        return Err("only an open proposal can be approved".into());
    }
    // closed in the transaction that applies it: a proposal is never applied and still open.
    // What the assistant reads back: whether the user edited it, the fields as applied when they
    // did (what was proposed otherwise), and what it made or changed (`made`: the number the
    // assistant calls it by, T12, N14, or a skill's name)
    let closing = |c: &Connection, made: Option<String>| {
        let mut answer = json!({ "edited": edited.is_some() });
        if let Some(e) = &edited {
            answer["applied"] = e.clone();
        }
        if let Some(r) = made {
            answer["ref"] = json!(r);
        }
        close_in(c, id, "approved", &answer)
    };
    let result = match it.body["type"].as_str() {
        Some("task.update") => {
            let change: tasks::Change =
                serde_json::from_value(edited.clone().unwrap_or_else(|| it.body["change"].clone()))
                    .map_err(|e| e.to_string())?;
            let task = it.body["task"]
                .as_str()
                .ok_or("the proposal names no task")?;
            json!(tasks::apply_approved(task, &change, &|c, t| {
                closing(c, Some(t.short.clone()))
            })?)
        }
        Some("skill.create") => {
            let d: super::agents::SkillDraft =
                serde_json::from_value(edited.clone().unwrap_or_else(|| it.body["draft"].clone()))
                    .map_err(|e| e.to_string())?;
            json!(super::agents::save_skill_and(None, &d, &|c, s| {
                closing(c, Some(s.name.clone()))
            })?)
        }
        Some("note.create") => {
            let mut ch: super::notes::Change =
                serde_json::from_value(edited.clone().unwrap_or_else(|| it.body["draft"].clone()))
                    .map_err(|e| e.to_string())?;
            ch.title = ch
                .title
                .or_else(|| it.title.split_once(": ").map(|(_, t)| t.to_string()));
            json!(super::notes::create_approved(&ch, &|c, n| {
                closing(c, Some(n.short.clone()))
            })?)
        }
        Some("note.update") => {
            let ch: super::notes::Change =
                serde_json::from_value(edited.clone().unwrap_or_else(|| it.body["change"].clone()))
                    .map_err(|e| e.to_string())?;
            let n = super::notes::apply_approved(
                it.body["note"]
                    .as_str()
                    .ok_or("the proposal names no note")?,
                &ch,
                &|c, n| closing(c, Some(n.short.clone())),
            )?;
            json!(n)
        }
        Some("session.review") => {
            // the items the user keeps (edited, maybe): knowledge, a lesson or a note kept in
            // Notes, a rule added to the instructions, or one of the agent's standards. All kept,
            // and the item closed, together, or none of it
            let items = edited
                .clone()
                .and_then(|e| e.get("items").cloned())
                .unwrap_or_else(|| it.body["items"].clone());
            let topic = it.body["topic"].as_str().map(str::to_string);
            let agent = it.body["agent"].as_str().map(str::to_string);
            let mut drafts: Vec<(String, super::notes::Change)> = vec![];
            let mut rules = vec![];
            let mut standards = vec![];
            for i in items.as_array().cloned().unwrap_or_default() {
                let title = i["title"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                let body = i["body"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string();
                match i["kind"].as_str().unwrap_or("knowledge") {
                    "standard" => {
                        if !title.is_empty() {
                            standards.push(title);
                        }
                    }
                    "rule" => {
                        if !title.is_empty() {
                            rules.push(if body.is_empty() {
                                title
                            } else {
                                format!("{title}\n{body}")
                            });
                        }
                    }
                    k => {
                        // the kinds memory had: what each is now
                        let kind = match k {
                            "lesson" => "lesson",
                            "note" | "decision" => "note",
                            _ => "knowledge",
                        };
                        drafts.push((
                            kind.to_string(),
                            super::notes::Change {
                                title: Some(title),
                                body: Some(body),
                                topic: i["topic"].as_str().map(str::to_string).or(topic.clone()),
                                ..Default::default()
                            },
                        ));
                    }
                }
            }
            if !standards.is_empty() && agent.is_none() {
                return Err(
                    "the session worked as no agent: keep these as knowledge or lessons instead"
                        .into(),
                );
            }
            let made = db::with(|c| {
                let tx = c.transaction()?;
                let mut made = vec![];
                for (kind, d) in &drafts {
                    let title = d.title.clone().unwrap_or_default();
                    if title.is_empty() {
                        return Ok(Err("an item has no title (nothing was kept)".to_string()));
                    }
                    match super::notes::make_in(&tx, d, kind, &title, "assistant, approved by you")?
                    {
                        Ok(n) => made.push(n.short),
                        Err(e) => return Ok(Err(format!("{e} (nothing was kept)"))),
                    }
                }
                // rules: followed every time, so in the instructions (the topic's, when it had one)
                if !rules.is_empty() {
                    let (scope, sref) =
                        match topic.as_deref().map(|t| super::tasks::topic_id(&tx, t)) {
                            Some(r) => match r? {
                                Some(id) => ("topic", id),
                                None => ("global", String::new()),
                            },
                            None => ("global", String::new()),
                        };
                    tx.execute(
                        "INSERT INTO instructions (scope, scope_ref, body, updated_at) VALUES (?1, ?2, ?3, ?4) \
                         ON CONFLICT(scope, scope_ref) DO UPDATE SET body = CASE WHEN trim(body) = '' THEN excluded.body ELSE body || char(10) || char(10) || excluded.body END, updated_at = excluded.updated_at",
                        params![scope, sref, rules.join("\n\n"), now()],
                    )?;
                }
                if let Some(a) = agent.as_deref().filter(|_| !standards.is_empty()) {
                    if let Err(e) = super::agents::add_standards_in(&tx, a, &standards)? {
                        return Ok(Err(format!("{e} (nothing was kept)")));
                    }
                }
                let n = tx.execute(
                    "UPDATE inbox SET status = 'approved', answer = ?1, handled_at = ?2 WHERE id = ?3 AND status = 'open'",
                    params![json!({ "edited": edited.is_some(), "kept": made, "rules": rules.len(), "standards": standards.len() }).to_string(), now(), id],
                )?;
                if n == 0 {
                    return Ok(Err(
                        "it has been handled already, or is not in the inbox".to_string()
                    ));
                }
                tx.commit()?;
                Ok(Ok(made))
            })??;
            for kind in ["notes", "rules", "agents", "inbox"] {
                changed(kind);
            }
            return Ok(json!({ "kept": made, "rules": rules.len(), "standards": standards.len() }));
        }
        Some("task.delete") => {
            let task = it.body["task"]
                .as_str()
                .ok_or("the proposal names no task")?;
            tasks::delete_and(task, false, "", "assistant, approved by you", &|c, ()| {
                closing(c, it.body["before"]["ref"].as_str().map(str::to_string))
            })?;
            json!({ "deleted": task, "recycled": true })
        }
        Some("note.delete") => {
            // the user may leave some out: the ids (or numbers) of those still to go
            let keep: Option<Vec<String>> = edited
                .as_ref()
                .and_then(|e| e.get("notes"))
                .and_then(Value::as_array)
                .map(|l| {
                    l.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                });
            super::notes::delete_approved(&it.body["notes"], keep.as_deref(), &|c, r| {
                let gone = r["deleted"].as_array().filter(|d| !d.is_empty());
                let names = |d: &Vec<Value>| {
                    d.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                closing(c, gone.map(names))
            })?
        }
        other => {
            return Err(format!(
                "a proposal of type {other:?} cannot be applied here"
            ))
        }
    };
    changed("inbox");
    Ok(result)
}

fn reject(id: &str, why: &str) -> Result<(), String> {
    let _one = DECIDING.lock().unwrap_or_else(|e| e.into_inner());
    close(id, "rejected", json!({ "why": why }))
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route))
        .route("/:id/approve", routing::post(approve_route))
        .route("/:id/reject", routing::post(reject_route))
        .route("/:id/answer", routing::post(answer_route))
        .route("/:id/dismiss", routing::post(dismiss_route))
        .route("/batch", routing::post(batch_route))
}

#[derive(Deserialize)]
struct Batch {
    ids: Vec<String>,
    /// approve (each as proposed) or reject
    action: String,
    #[serde(default)]
    why: String,
}

/// Many proposals decided at once, each on its own as if decided one by one: one that cannot be
/// applied (handled already, gone) says why, and the others still go through.
fn decide_many(ids: &[String], action: &str, why: &str) -> Result<Vec<Value>, String> {
    if ids.is_empty() || ids.len() > 500 {
        return Err("choose 1 to 500 items".into());
    }
    if !["approve", "reject", "dismiss", "recommended"].contains(&action) {
        return Err("approve, reject, dismiss or recommended".into());
    }
    Ok(ids
        .iter()
        .map(|id| {
            let r = match get(id) {
                Ok(Some(_)) if action == "dismiss" => dismiss(id),
                // a question answered with the option the assistant recommended
                Ok(Some(it)) if action == "recommended" => {
                    match (it.kind.as_str(), it.body["recommended"].as_u64()) {
                        ("question", Some(n)) => answer_question(id, &[n as usize], ""),
                        ("question", None) => Err("it recommends no option".to_string()),
                        _ => Err("only a question is answered this way".to_string()),
                    }
                }
                Ok(Some(it)) if it.kind != "proposal" => {
                    Err("only a proposal is approved or rejected this way".to_string())
                }
                Ok(Some(_)) if action == "approve" => approve(id, None).map(|_| ()),
                Ok(Some(_)) => reject(id, why),
                Ok(None) => Err("there is no such item".into()),
                Err(e) => Err(e),
            };
            match r {
                Ok(()) => json!({ "id": id, "ok": true }),
                Err(e) => json!({ "id": id, "ok": false, "error": e }),
            }
        })
        .collect())
}

async fn batch_route(Json(b): Json<Batch>) -> Json<Value> {
    answer(decide_many(&b.ids, &b.action, &b.why).map(|r| {
        let done = r.iter().filter(|x| x["ok"] == true).count();
        json!({ "done": done, "items": r })
    }))
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    picked: Vec<usize>,
    #[serde(default)]
    text: String,
}
async fn answer_route(Path(id): Path<String>, Json(a): Json<Answer>) -> Json<Value> {
    answer(answer_question(&id, &a.picked, &a.text))
}
async fn dismiss_route(Path(id): Path<String>) -> Json<Value> {
    answer(dismiss(&id))
}

async fn list_route(Query(f): Query<Filter>) -> Json<Value> {
    answer(list(&f))
}

#[derive(Deserialize, Default)]
struct Approve {
    edited: Option<Value>,
}
async fn approve_route(Path(id): Path<String>, body: Option<Json<Approve>>) -> Json<Value> {
    answer(approve(&id, body.and_then(|b| b.0.edited)))
}

#[derive(Deserialize, Default)]
struct Reject {
    #[serde(default)]
    why: String,
}
async fn reject_route(Path(id): Path<String>, body: Option<Json<Reject>>) -> Json<Value> {
    answer(reject(&id, &body.map(|b| b.0.why).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn a_question_is_answered_once_by_its_options() {
        let _g = fresh();
        let q = ask(
            "Which environment?",
            "Deploy where?",
            &["staging".into(), "production".into()],
            Some(0),
            false,
            false,
            None,
            &Actor::assistant(),
        )
        .unwrap();
        assert!(
            answer_question(&q, &[0, 1], "").is_err(),
            "two picked on a one-option question"
        );
        assert!(answer_question(&q, &[5], "").is_err());
        assert!(answer_question(&q, &[], " ").is_err());
        answer_question(&q, &[1], "carefully").unwrap();
        let it = get(&q).unwrap().unwrap();
        assert_eq!(it.status, "answered");
        assert_eq!(
            it.answer.unwrap(),
            json!({ "picked": ["production"], "text": "carefully" })
        );
        assert!(answer_question(&q, &[0], "").is_err(), "answered twice");
        // several picked: kept in the options' order, not the order they were clicked in
        let m = ask(
            "Which checks?",
            "Run which?",
            &["lint".into(), "unit".into(), "e2e".into()],
            None,
            true,
            false,
            None,
            &Actor::assistant(),
        )
        .unwrap();
        answer_question(&m, &[2, 0, 2], "").unwrap();
        assert_eq!(
            get(&m).unwrap().unwrap().answer.unwrap()["picked"],
            json!(["lint", "e2e"])
        );
        assert!(ask(
            "t",
            "q",
            &["a".into()],
            Some(3),
            false,
            false,
            None,
            &Actor::assistant()
        )
        .is_err());
    }

    #[test]
    fn what_the_user_handled_since_is_said_in_a_line_and_what_the_assistant_took_back_is_not() {
        let _g = fresh();
        db::with(|c| {
            c.execute(
                "INSERT INTO sessions (id, started_at) VALUES ('s1', ?1)",
                [now()],
            )
        })
        .unwrap();
        let me = Actor::Assistant {
            session: Some("s1".into()),
            agent: None,
        };
        let before = now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let q = ask(
            "Which region?",
            "Both are ready.",
            &["ap-southeast-1".into(), "eu-west-1".into()],
            Some(0),
            false,
            false,
            None,
            &me,
        )
        .unwrap();
        let other = ask("Ignore me", "x", &[], None, false, false, None, &me).unwrap();
        // kept in Notes as N7: the news names it so, not by the inbox's id
        link_note(&q, "a-note", "N7").unwrap();
        answer_question(&q, &[1], "after lunch").unwrap();
        withdraw(&other, Some("no longer needed")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let news = handled_for("s1", &before, &now()).unwrap();
        assert_eq!(news.len(), 1, "the one taken back is not news");
        assert_eq!(
            news_line(&news[0]),
            "- Question N7 \"Which region?\": answered: eu-west-1 · after lunch"
        );
        assert!(
            !news_line(&news[0]).contains(&q),
            "no inbox id for a question"
        );
        assert!(
            handled_for("s2", &before, &now()).unwrap().is_empty(),
            "another session's"
        );
    }

    // the change was kept and the item then closed on its own: stopped in between, a proposal
    // applied stayed open, to be applied again
    #[test]
    fn a_proposal_is_applied_and_closed_together_or_not_at_all() {
        // Arrange: a change to a task, a note and a skill, each proposed; the inbox takes no change
        let _g = fresh();
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": "old", "aiMayEdit": false })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let body = |v: Value| propose("x: new", v, None, &Actor::assistant()).unwrap();
        let all = [
            body(json!({ "type": "task.update", "task": t.id, "change": { "title": "new" } })),
            body(json!({ "type": "note.create", "draft": { "title": "new", "kind": "note" } })),
            body(json!({ "type": "skill.create", "draft": { "name": "new", "body": "do" } })),
            body(json!({ "type": "task.delete", "task": t.id, "before": { "ref": "T1" } })),
        ];
        let sql = |q: &str| db::with(|c| c.execute_batch(q)).unwrap();
        let count = |q: &str| db::with(|c| c.query_row(q, [], |r| r.get::<_, i64>(0))).unwrap();
        sql("CREATE TRIGGER full BEFORE UPDATE ON inbox BEGIN SELECT RAISE(ABORT, 'disk full'); END");
        // Act, Assert: nothing is applied, and each still waits
        for id in &all {
            assert!(approve(id, None).unwrap_err().contains("disk full"));
            assert_eq!(get(id).unwrap().unwrap().status, "open");
        }
        assert_eq!(tasks::get(&t.id).unwrap().unwrap().title, "old");
        assert_eq!(
            count("SELECT (SELECT count(*) FROM notes) + (SELECT count(*) FROM skills)"),
            0
        );
        // and once it can be, each is applied, once
        sql("DROP TRIGGER full");
        for id in &all {
            approve(id, None).unwrap();
            assert!(approve(id, None).is_err());
        }
        assert_eq!(
            count("SELECT (SELECT count(*) FROM notes) * 10 + (SELECT count(*) FROM skills)"),
            11
        );
        assert!(tasks::get(&t.id).unwrap().is_none());
    }

    #[test]
    fn many_proposals_are_decided_at_once_each_on_its_own_and_the_assistant_can_take_its_own_back()
    {
        let _g = fresh();
        let mk = |title: &str| {
            let t = tasks::create(
                &serde_json::from_value(json!({ "title": title, "aiMayEdit": false })).unwrap(),
                &Actor::You,
            )
            .unwrap();
            let tasks::Outcome::Proposed { inbox_id, .. } = tasks::update(
                &t.id,
                &serde_json::from_value(json!({ "title": format!("{title} 改") })).unwrap(),
                &Actor::assistant(),
            )
            .unwrap() else {
                panic!()
            };
            (t.id, inbox_id)
        };
        let (a, pa) = mk("a");
        let (_, pb) = mk("b");
        let (c, pc) = mk("c");
        let q = ask(
            "which?",
            "which?",
            &[],
            None,
            false,
            false,
            None,
            &Actor::assistant(),
        )
        .unwrap();
        // approved together; a question is not decided this way, the rest still go through
        let r = decide_many(&[pa.clone(), q.clone(), pb.clone()], "approve", "").unwrap();
        assert_eq!(
            r.iter().map(|x| x["ok"] == true).collect::<Vec<_>>(),
            [true, false, true]
        );
        assert_eq!(tasks::get(&a).unwrap().unwrap().title, "a 改");
        // handled already: said so, not applied twice
        assert_eq!(decide_many(&[pa], "approve", "").unwrap()[0]["ok"], false);
        // the assistant takes its own back: dropped, with why
        withdraw(&pc, Some("rewritten")).unwrap();
        let it = get(&pc).unwrap().unwrap();
        assert_eq!(
            (it.status.as_str(), it.answer.unwrap()["why"].as_str()),
            ("dropped", Some("rewritten"))
        );
        assert_eq!(tasks::get(&c).unwrap().unwrap().title, "c");
        assert!(withdraw(&pc, None).is_err(), "taken back twice");
    }

    #[test]
    fn an_approved_proposal_is_made_once_and_a_rejected_one_never() {
        let _g = fresh();
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": "mine", "aiMayEdit": false })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let tasks::Outcome::Proposed { inbox_id, .. } = tasks::update(
            &t.id,
            &serde_json::from_value(json!({ "title": "theirs" })).unwrap(),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(list(&Filter::default()).unwrap().len(), 1);
        // edited before approval: the edit is what is made
        approve(&inbox_id, Some(json!({ "title": "ours" }))).unwrap();
        assert_eq!(tasks::get(&t.id).unwrap().unwrap().title, "ours");
        assert!(approve(&inbox_id, None).is_err(), "approved twice");
        assert_eq!(
            tasks::history(&t.id).unwrap()[0]["by"],
            "assistant, approved by you"
        );
        let tasks::Outcome::Proposed { inbox_id: no, .. } = tasks::update(
            &t.id,
            &serde_json::from_value(json!({ "title": "nope" })).unwrap(),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        reject(&no, "keep mine").unwrap();
        assert_eq!(tasks::get(&t.id).unwrap().unwrap().title, "ours");
        assert!(approve(&no, None).is_err());
        assert_eq!(
            list(&Filter {
                show: "handled".into()
            })
            .unwrap()
            .len(),
            2
        );
        assert!(list(&Filter::default()).unwrap().is_empty());
    }

    #[test]
    fn a_review_keeps_what_the_user_picks_once_lessons_as_notes_and_standards_with_the_agent() {
        let _g = fresh();
        db::with(|c| c.execute("INSERT INTO agents (id, name, standards, created_at, updated_at) VALUES ('a1', 'Reviewer', 'Report every finding.', ?1, ?1)", [now()])).unwrap();
        let body = json!({ "type": "session.review", "agent": "Reviewer", "items": [
            { "part": "mistake", "kind": "lesson", "title": "Read the events before restarting", "body": "" },
            { "part": "improvement", "kind": "standard", "title": "Say which tests you ran", "body": "" },
        ] });
        let id = propose("Session review", body, None, &Actor::assistant()).unwrap();
        // a second approval, while or after the first, finds it handled and makes nothing twice
        approve(&id, None).unwrap();
        assert!(approve(&id, None).is_err());
        assert_eq!(
            super::super::notes::list(&Default::default())
                .unwrap()
                .len(),
            1
        );
        let a = super::super::agents::agent("Reviewer").unwrap().unwrap();
        assert_eq!(
            a.standards,
            "Report every finding.\nSay which tests you ran"
        );
        // with no agent, a standard has nowhere to go: it says so, and nothing is kept
        let none = propose("Session review", json!({ "type": "session.review", "items": [{ "kind": "fact", "title": "y" }, { "kind": "standard", "title": "x" }] }), None, &Actor::assistant()).unwrap();
        assert!(approve(&none, None).is_err());
        assert_eq!(
            super::super::notes::list(&Default::default())
                .unwrap()
                .len(),
            1,
            "nothing kept half way"
        );
        assert_eq!(get(&none).unwrap().unwrap().status, "open");
        // one item that cannot be kept (no title) keeps none of the others, and stays to retry
        let bad = propose("Session review", json!({ "type": "session.review", "agent": "Reviewer", "items": [{ "kind": "fact", "title": "z" }, { "kind": "standard", "title": "w" }, { "kind": "fact", "title": " " }] }), None, &Actor::assistant()).unwrap();
        assert!(approve(&bad, None).is_err());
        assert_eq!(
            super::super::notes::list(&Default::default())
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            super::super::agents::agent("Reviewer")
                .unwrap()
                .unwrap()
                .standards,
            "Report every finding.\nSay which tests you ran"
        );
        assert_eq!(get(&bad).unwrap().unwrap().status, "open");
    }

    /// Approved as the user edited it, the assistant reads back what was applied and what it
    /// made, not only that it was edited; the news says it in a line with that number.
    #[test]
    fn an_approval_says_what_was_applied_and_what_it_made() {
        let _g = fresh();
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": "mine", "aiMayEdit": false })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        let tasks::Outcome::Proposed { inbox_id, .. } = tasks::update(
            &t.id,
            &serde_json::from_value(json!({ "title": "theirs", "priority": 2 })).unwrap(),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        approve(&inbox_id, Some(json!({ "title": "ours" }))).unwrap();
        let it = get(&inbox_id).unwrap().unwrap();
        assert_eq!(
            it.answer.clone().unwrap(),
            json!({ "edited": true, "applied": { "title": "ours" }, "ref": t.short })
        );
        assert_eq!(
            news_line(&it),
            format!("- Proposal \"Change task: mine\" ({inbox_id}): approved as the user edited it (read_result gives what was applied): {}", t.short)
        );
        // as proposed: not called edited (it read "as the user edited it" every time)
        let k = propose(
            "Keep knowledge: Deploys go through Argo CD",
            json!({ "type": "note.create", "draft": { "kind": "knowledge", "title": "Deploys go through Argo CD", "topic": "deploy" } }),
            None,
            &Actor::assistant(),
        )
        .unwrap();
        // waiting, it is filed under the topic it names
        let waiting = list(&Filter::default()).unwrap();
        let w = waiting.iter().find(|x| x.id == k).unwrap();
        assert_eq!(w.from.as_ref().unwrap()["topic"], json!("deploy"));
        approve(&k, None).unwrap();
        let a = get(&k).unwrap().unwrap().answer.unwrap();
        assert_eq!(a, json!({ "edited": false, "ref": "N1" }));
        assert!(news_line(&get(&k).unwrap().unwrap()).ends_with("approved: N1"));
    }

    /// A question kept in Notes is filed under its note's topic when it names no task.
    #[test]
    fn a_question_is_filed_under_its_notes_topic() {
        let _g = fresh();
        let n = super::super::notes::create(
            &serde_json::from_value(
                json!({ "kind": "question", "title": "Which region?", "topic": "deploy" }),
            )
            .unwrap(),
            &Actor::You,
        )
        .unwrap()
        .done()
        .unwrap();
        let q = ask(
            "Which region?",
            "x",
            &[],
            None,
            false,
            false,
            None,
            &Actor::assistant(),
        )
        .unwrap();
        link_note(&q, &n.id, &n.short).unwrap();
        let it = list(&Filter::default())
            .unwrap()
            .into_iter()
            .find(|x| x.id == q)
            .unwrap();
        assert_eq!(it.from.unwrap()["topic"], json!("deploy"));
    }
}
