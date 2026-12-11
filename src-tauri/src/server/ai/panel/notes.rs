//! Notes: what the user and the assistant know and keep, in four kinds, each a tab: knowledge
//! (how a system or the business works, where something is), lessons (a mistake and the rule it
//! became), questions (open until answered) and notes (records, reports, decisions). A topic is a
//! label on any of them. None is given to the assistant every session: the briefing says how many
//! there are, and the few that bear on what it starts are named to it then ([`related`]); it
//! reads one whole when it needs it. What the assistant learns (knowledge, a lesson) waits in the
//! inbox for the user's yes, unless the user lets it write directly.

use axum::{
    extract::{Path, Query},
    routing, Json, Router,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::db::{self, new_id, now};
use super::tasks::{fts_query, topic_id};
use super::{changed, Actor};

pub const KINDS: [&str; 4] = ["knowledge", "lesson", "question", "note"];
const MAX_TITLE: usize = 300;
const MAX_TEXT: usize = 20_000;
const MAX_NOTES: i64 = 20_000;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    /// Its short number, `N12`: what the user calls it
    #[serde(rename = "ref")]
    pub short: String,
    /// `knowledge`, `lesson`, `question` or `note`
    pub kind: String,
    pub title: String,
    pub body: String,
    /// A question's answer, once there is one
    pub answer: String,
    /// A question's: `open` or `answered`; a note's: empty
    pub status: String,
    pub answered_at: Option<String>,
    pub answered_by: Option<String>,
    pub topic: Option<String>,
    /// A question asked of the user: its inbox item
    pub inbox_id: Option<String>,
    /// Whether it waits for the user in the inbox now
    pub asked: bool,
    /// A lesson: how many times it was learned
    pub recurrences: i64,
    /// A knowledge naming a file that is gone: what is no longer there
    pub stale: Option<String>,
    /// The user's alone: the assistant never reads it (nor learns it is there)
    pub hidden: bool,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

/// A change: each field given is applied, each left out kept.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// A question's answer: given, it is answered; emptied, open again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// A question's `open` (its answer kept as a draft) or `answered` (it needs an answer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// A topic's name; a new name makes the topic; empty: no topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Kept from the assistant (the user's alone to set).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
}

/// Which notes to list.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    /// One kind; empty: every kind.
    #[serde(default)]
    pub kind: String,
    /// `open` or `answered` (questions); empty: any.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub topic: String,
    /// Words to find in the title, text or answer.
    #[serde(default)]
    pub q: String,
    /// `newest` (default), `oldest`, `changed` (last changed first) or `title`.
    #[serde(default)]
    pub sort: String,
    pub limit: Option<usize>,
    /// For the assistant: none the user keeps from it.
    #[serde(skip)]
    pub for_assistant: bool,
}

fn note_row(c: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Note> {
    let topic_id: Option<String> = r.get("topic_id")?;
    let topic = match topic_id {
        Some(t) => c
            .query_row("SELECT name FROM topics WHERE id = ?1", [t], |x| x.get(0))
            .optional()?,
        None => None,
    };
    let kind: String = r.get("kind")?;
    let answered_at: Option<String> = r.get("answered_at")?;
    let inbox_id: Option<String> = r.get("inbox_id")?;
    let asked = match &inbox_id {
        Some(i) => c
            .query_row(
                "SELECT status = 'open' FROM inbox WHERE id = ?1",
                [i],
                |x| x.get(0),
            )
            .optional()?
            .unwrap_or(false),
        None => false,
    };
    Ok(Note {
        id: r.get("id")?,
        short: format!("N{}", r.get::<_, i64>("ref")?),
        status: match (kind.as_str(), &answered_at) {
            ("question", Some(_)) => "answered".into(),
            ("question", None) => "open".into(),
            _ => String::new(),
        },
        kind,
        title: r.get("title")?,
        body: r.get("body")?,
        answer: r.get("answer")?,
        answered_at,
        answered_by: r.get("answered_by")?,
        topic,
        inbox_id,
        asked,
        recurrences: r.get("recurrences")?,
        stale: r.get("stale")?,
        hidden: r.get::<_, i64>("hidden")? != 0,
        created_by: r.get("created_by")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

pub(crate) fn get_in(c: &Connection, id: &str) -> rusqlite::Result<Option<Note>> {
    let mut st = c.prepare_cached("SELECT * FROM notes WHERE id = ?1")?;
    let mut rows = st.query([id])?;
    match rows.next()? {
        Some(r) => Ok(Some(note_row(c, r)?)),
        None => Ok(None),
    }
}

pub fn get(id: &str) -> Result<Option<Note>, String> {
    // N12 as the user (and the assistant) says it
    let id = &db::canon("notes", 'N', id)?;
    db::with(|c| get_in(c, id))
}

/// Notes, open questions first (what is still to be found out), then the rest, in the order
/// asked (newest first by default: a note keeps its place while it is edited).
pub fn list(f: &Filter) -> Result<Vec<Note>, String> {
    db::with(|c| {
        let mut sql = String::from("SELECT n.* FROM notes n");
        let mut args: Vec<rusqlite::types::Value> = vec![];
        let mut wh: Vec<String> = vec![];
        if let Some(q) = fts_query(&f.q) {
            sql.push_str(" JOIN notes_fts ON notes_fts.rowid = n.rowid");
            wh.push("notes_fts MATCH ?".into());
            args.push(q.into());
        }
        if KINDS.contains(&f.kind.as_str()) {
            wh.push("n.kind = ?".into());
            args.push(f.kind.clone().into());
        }
        match f.status.as_str() {
            "open" => wh.push("n.kind = 'question' AND n.answered_at IS NULL".into()),
            "answered" => wh.push("n.kind = 'question' AND n.answered_at IS NOT NULL".into()),
            _ => {}
        }
        if f.for_assistant {
            wh.push("n.hidden = 0".into());
        }
        if !f.topic.trim().is_empty() {
            wh.push("n.topic_id = (SELECT id FROM topics WHERE name = ? COLLATE NOCASE)".into());
            args.push(f.topic.trim().to_string().into());
        }
        if !wh.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&wh.join(" AND "));
        }
        sql.push_str(
            " ORDER BY CASE WHEN n.kind = 'question' AND n.answered_at IS NULL THEN 0 ELSE 1 END, ",
        );
        sql.push_str(match f.sort.as_str() {
            "oldest" => "n.ref",
            "changed" => "n.updated_at DESC, n.ref DESC",
            "title" => "n.title COLLATE NOCASE, n.ref DESC",
            _ => "n.ref DESC",
        });
        sql.push_str(&format!(" LIMIT {}", f.limit.unwrap_or(1000).min(5000)));
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args), |r| note_row(c, r))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// How many questions are open in `topic` (every topic when None): the briefing says so, and the
/// assistant reads them when the work calls for it.
pub fn open_questions(topic: Option<&str>) -> Result<i64, String> {
    db::with(|c| {
        match topic.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => c.query_row(
            "SELECT count(*) FROM notes n JOIN topics p ON p.id = n.topic_id WHERE n.kind = 'question' AND n.answered_at IS NULL AND n.hidden = 0 AND p.name = ?1 COLLATE NOCASE",
            [t],
            |r| r.get(0),
        ),
        None => c.query_row(
            "SELECT count(*) FROM notes WHERE kind = 'question' AND answered_at IS NULL AND hidden = 0",
            [],
            |r| r.get(0),
        ),
    }
    })
}

/// How many of each kind there are (of `topic`, when given), and how many questions are open:
/// what the briefing says instead of giving them.
pub fn counts(topic: Option<&str>) -> Result<Value, String> {
    let topic = topic.map(str::trim).filter(|t| !t.is_empty());
    db::with(|c| {
        let mut st = c.prepare_cached(
            "SELECT n.kind, count(*), sum(n.kind = 'question' AND n.answered_at IS NULL) FROM notes n \
             WHERE n.hidden = 0 AND (?1 IS NULL OR n.topic_id = (SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE)) GROUP BY n.kind",
        )?;
        let mut out = serde_json::Map::new();
        let mut open = 0;
        for row in st.query_map([topic], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
            ))
        })? {
            let (kind, n, o) = row?;
            open += o.unwrap_or(0);
            out.insert(kind, json!(n));
        }
        out.insert("openQuestions".into(), json!(open));
        Ok(Value::Object(out))
    })
}

/// Each topic's knowledge and lessons, and its open questions (none the user keeps from the
/// assistant): what a briefing names of the topics it leaves out.
pub fn by_topic() -> Result<Vec<(String, i64, i64)>, String> {
    db::with(|c| {
        c.prepare(
            "SELECT p.name, sum(n.kind IN ('knowledge', 'lesson')), sum(n.kind = 'question' AND n.answered_at IS NULL) \
             FROM notes n JOIN topics p ON p.id = n.topic_id WHERE n.hidden = 0 GROUP BY p.name",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
    })
}

/// The words of a text to match notes by: Latin words of three letters or more (but the
/// commonest), and each two CJK characters side by side (Chinese has no spaces).
fn terms(text: &str) -> std::collections::BTreeSet<String> {
    const COMMON: &[&str] = &[
        "the", "and", "for", "with", "from", "that", "this", "into", "are", "was", "not", "but",
        "its", "how", "what", "when", "which", "who", "why", "all", "any", "one", "new", "fix",
        "add", "use", "can", "has", "have",
    ];
    let is_cjk = |ch: char| matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3040..=0x30FF | 0xAC00..=0xD7AF);
    let mut out = std::collections::BTreeSet::new();
    let mut word = String::new();
    let mut prev_cjk: Option<char> = None;
    for ch in text.chars().flat_map(char::to_lowercase) {
        if is_cjk(ch) {
            if let Some(p) = prev_cjk {
                out.insert(format!("{p}{ch}"));
            }
            prev_cjk = Some(ch);
        } else {
            prev_cjk = None;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' {
            word.push(ch);
        } else {
            if word.chars().count() >= 3 && !COMMON.contains(&word.as_str()) {
                out.insert(std::mem::take(&mut word));
            }
            word.clear();
        }
    }
    if word.chars().count() >= 3 && !COMMON.contains(&word.as_str()) {
        out.insert(word);
    }
    out
}

/// The knowledge and lessons that bear on `text` (a task's title and details, a topic), most
/// first, at most `n`: named to the assistant as it starts the work, so it reads what it needs
/// without every note in its context. Those of `topic` count for more; a match in the title more
/// than one in the text.
pub fn related(text: &str, topic: Option<&str>, n: usize) -> Result<Vec<Value>, String> {
    let want = terms(text);
    if want.is_empty() && topic.is_none() {
        return Ok(vec![]);
    }
    let topic = topic
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty());
    let all = list(&Filter {
        for_assistant: true,
        ..Default::default()
    })?;
    let mut scored: Vec<(i64, &Note)> = all
        .iter()
        .filter(|x| matches!(x.kind.as_str(), "knowledge" | "lesson"))
        .filter_map(|x| {
            let title = terms(&x.title);
            let body = terms(&x.body);
            let mut score: i64 = want
                .iter()
                .map(|w| {
                    if title.contains(w) {
                        3
                    } else if body.contains(w) {
                        1
                    } else {
                        0
                    }
                })
                .sum();
            let same_topic = topic.is_some() && x.topic.as_deref().map(str::to_lowercase) == topic;
            if same_topic {
                score += 2;
            }
            (score >= 3).then_some((score, x))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.short.cmp(&a.1.short)));
    Ok(scored
        .into_iter()
        .take(n)
        .map(|(_, x)| json!({ "ref": x.short, "kind": x.kind, "title": x.title }))
        .collect())
}

fn check(ch: &Change) -> Result<(), String> {
    if let Some(k) = &ch.kind {
        if !KINDS.contains(&k.as_str()) {
            return Err("kind is knowledge, lesson, question or note".into());
        }
    }
    if let Some(s) = &ch.status {
        if !matches!(s.as_str(), "open" | "answered") {
            return Err("a question's status is open or answered".into());
        }
    }
    if ch
        .title
        .as_deref()
        .is_some_and(|t| t.trim().is_empty() || t.chars().count() > MAX_TITLE)
    {
        return Err(format!("a title is 1 to {MAX_TITLE} characters"));
    }
    for (what, v) in [("the text", &ch.body), ("the answer", &ch.answer)] {
        if v.as_deref().is_some_and(|b| b.chars().count() > MAX_TEXT) {
            return Err(format!("{what} is at most {MAX_TEXT} characters"));
        }
    }
    if ch.topic.as_deref().is_some_and(|t| t.chars().count() > 80) {
        return Err("a topic's name is at most 80 characters".into());
    }
    Ok(())
}

/// The assistant writes no secret into a note: it says where the user keeps it instead.
fn refuse_secret(ch: &Change, by: &Actor) -> Result<(), String> {
    if by.is_you() {
        return Ok(());
    }
    if ch.hidden.is_some() {
        return Err("whether a note is kept from you is the user's to set".into());
    }
    for text in [&ch.title, &ch.body, &ch.answer].into_iter().flatten() {
        if let Some(part) = crate::server::ai::mask::secret_in_note(text) {
            return Err(format!("this part looks like it holds a secret (a password, a token, a key): {part:?}. Notes never keep those: leave the value out, and write where the user keeps it instead"));
        }
    }
    Ok(())
}

/// Apply `ch` to note `id` as `by` (in the caller's transaction).
fn apply_in(
    c: &Connection,
    id: &str,
    ch: &Change,
    by: &str,
) -> rusqlite::Result<Result<(), String>> {
    let Some(before) = get_in(c, id)? else {
        return Ok(Err(format!("there is no note {id}")));
    };
    let kind = ch.kind.clone().unwrap_or_else(|| before.kind.clone());
    let answer = ch.answer.clone().unwrap_or_else(|| before.answer.clone());
    // answered: when an answer is written, or said so (which needs one); open when it is emptied
    // or reopened; a note is neither
    let answered = if kind != "question" {
        false
    } else {
        match (ch.status.as_deref(), &ch.answer) {
            (Some("answered"), _) if answer.trim().is_empty() => {
                return Ok(Err(
                    "a question is answered with its answer: write it".into()
                ))
            }
            (Some("answered"), _) => true,
            (Some(_), _) => false,
            (None, Some(a)) => !a.trim().is_empty(),
            (None, None) => before.answered_at.is_some() && !answer.trim().is_empty(),
        }
    };
    let was = before.answered_at.is_some();
    if let Some(t) = &ch.title {
        c.execute(
            "UPDATE notes SET title = ?1 WHERE id = ?2",
            params![t.trim(), id],
        )?;
    }
    if let Some(b) = &ch.body {
        c.execute("UPDATE notes SET body = ?1 WHERE id = ?2", params![b, id])?;
    }
    c.execute(
        "UPDATE notes SET kind = ?1, answer = ?2 WHERE id = ?3",
        params![kind, answer, id],
    )?;
    if answered != was || (answered && ch.answer.as_ref().is_some_and(|a| *a != before.answer)) {
        c.execute(
            "UPDATE notes SET answered_at = ?1, answered_by = ?2 WHERE id = ?3",
            params![answered.then(now), answered.then_some(by), id],
        )?;
    }
    if let Some(h) = ch.hidden {
        c.execute(
            "UPDATE notes SET hidden = ?1 WHERE id = ?2",
            params![h as i64, id],
        )?;
    }
    if let Some(t) = &ch.topic {
        let tid = topic_id(c, t)?;
        c.execute(
            "UPDATE notes SET topic_id = ?1 WHERE id = ?2",
            params![tid, id],
        )?;
    }
    c.execute(
        "UPDATE notes SET updated_at = ?1 WHERE id = ?2",
        params![now(), id],
    )?;
    Ok(Ok(()))
}

/// What a write by the assistant came to: done, or waiting in the inbox for the user's yes.
// made once per write and matched at once: not worth a box
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Outcome {
    Done(Note),
    Proposed { inbox_id: String },
}

impl Outcome {
    /// The note, for a write that is never a proposal (the user's, an approved one, a question).
    pub fn done(self) -> Result<Note, String> {
        match self {
            Outcome::Done(n) => Ok(n),
            Outcome::Proposed { .. } => Err("it waits in the inbox".into()),
        }
    }
}

/// Whether what the assistant learns (knowledge, a lesson) is written at once rather than
/// proposed: the user's to allow (Rules).
pub fn assistant_writes_directly() -> bool {
    db::with(|c| super::tasks::setting_bool(c, "notes.aiDirect", false)).unwrap_or(false)
}

/// What the assistant writes that waits for the user: knowledge and lessons (a question or a
/// note it was asked to write is made at once).
fn proposed_kind(kind: &str, by: &Actor) -> bool {
    !by.is_you() && matches!(kind, "knowledge" | "lesson") && !assistant_writes_directly()
}

fn title_of(kind: &str, title: &str) -> String {
    let what = match kind {
        "knowledge" => "Keep knowledge",
        "lesson" => "Keep lesson",
        _ => "Keep note",
    };
    format!("{what}: {title}")
}

pub fn create(ch: &Change, by: &Actor) -> Result<Outcome, String> {
    create_as(ch, by, false)
}

/// Write a note of any kind. The assistant's is first looked for among those there: one like it
/// (the same kind and topic, the title in other words) is changed, not added again, unless
/// `allow_new` says it is a different thing; a lesson learned again counts instead. What it
/// learns waits in the inbox unless the user lets it write directly.
pub fn create_as(ch: &Change, by: &Actor, allow_new: bool) -> Result<Outcome, String> {
    check(ch)?;
    refuse_secret(ch, by)?;
    let title = ch.title.as_deref().map(str::trim).unwrap_or_default();
    if title.is_empty() {
        return Err("a note needs a title".into());
    }
    let kind = ch.kind.clone().unwrap_or_else(|| "note".into());
    let topic = ch.topic.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let there = list(&Filter {
        kind: kind.clone(),
        for_assistant: !by.is_you(),
        ..Default::default()
    })?;
    let alike = there.iter().find(|n| {
        (kind == "lesson"
            || n.topic.as_deref().map(str::to_lowercase) == topic.map(str::to_lowercase))
            && super::alike::alike(title, &n.title)
    });
    // the same lesson again: learned once more, not kept twice
    if let (Some(n), "lesson") = (alike, kind.as_str()) {
        let id = n.id.clone();
        let again = db::with(|c| {
            c.execute(
                "UPDATE notes SET recurrences = recurrences + 1, updated_at = ?1 WHERE id = ?2",
                params![now(), id],
            )?;
            get_in(c, &id)
        })?
        .ok_or("it was not kept")?;
        changed("notes");
        return Ok(Outcome::Done(again));
    }
    if !by.is_you() && !allow_new {
        if let Some(n) = alike {
            return Err(format!(
                "a {kind} like this is there already: {} \"{}\". Change that one (note_update with id {}) rather than adding another; if this is a different thing, pass new: true",
                n.short, n.title, n.short
            ));
        }
        // one like it waiting for the user's yes already
        if let Some(it) = waiting_alike(&kind, title)? {
            return Err(format!(
                "a {kind} like this waits for the user's yes already ({}): change it with note_update and that id, or take it back with inbox_withdraw",
                it
            ));
        }
    }
    if proposed_kind(&kind, by) {
        let mut draft = serde_json::to_value(ch).map_err(|e| e.to_string())?;
        draft["kind"] = json!(kind);
        let inbox_id = super::inbox::propose(
            &title_of(&kind, title),
            json!({ "type": "note.create", "draft": draft }),
            None,
            by,
        )?;
        return Ok(Outcome::Proposed { inbox_id });
    }
    let note = db::with(|c| made_alone(c, ch, &kind, title, by.word()))??;
    changed("notes");
    Ok(Outcome::Done(note))
}

/// A proposal of a note like this waiting in the inbox, by its id.
fn waiting_alike(kind: &str, title: &str) -> Result<Option<String>, String> {
    Ok(super::inbox::list(&Default::default())?
        .into_iter()
        .filter(|it| it.kind == "proposal" && it.body["type"] == "note.create")
        .find(|it| {
            it.body["draft"]["kind"].as_str() == Some(kind)
                && it.body["draft"]["title"]
                    .as_str()
                    .is_some_and(|t| super::alike::alike(title, t))
        })
        .map(|it| it.id))
}

/// Make a note on `c`, a transaction the caller commits (several made together, or one), checked
/// already.
pub fn make_in(
    c: &Connection,
    ch: &Change,
    kind: &str,
    title: &str,
    by: &str,
) -> rusqlite::Result<Result<Note, String>> {
    let n: i64 = c.query_row("SELECT count(*) FROM notes", [], |r| r.get(0))?;
    if n >= MAX_NOTES {
        return Ok(Err(format!(
            "the store holds at most {MAX_NOTES} notes; delete some first"
        )));
    }
    let id = new_id();
    let at = now();
    let short = db::next_ref(c, "note")?;
    c.execute(
        "INSERT INTO notes (id, ref, kind, title, created_by, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![id, short, kind, title, by, at],
    )?;
    let rest = Change {
        title: None,
        kind: None,
        ..ch.clone()
    };
    if let Err(e) = apply_in(c, &id, &rest, by)? {
        return Ok(Err(e));
    }
    Ok(get_in(c, &id)?.ok_or_else(|| "it was not kept".to_string()))
}

/// [`make_in`], all of it or none, on its own.
fn made_alone(
    c: &Connection,
    ch: &Change,
    kind: &str,
    title: &str,
    by: &str,
) -> rusqlite::Result<Result<Note, String>> {
    let tx = c.unchecked_transaction()?;
    let n = make_in(&tx, ch, kind, title, by)?;
    if n.is_ok() {
        tx.commit()?;
    }
    Ok(n)
}

/// Make a note the user approved (from the assistant's proposal or its look back on a session).
pub fn create_approved(ch: &Change) -> Result<Note, String> {
    check(ch)?;
    let title = ch.title.as_deref().map(str::trim).unwrap_or_default();
    if title.is_empty() {
        return Err("a note needs a title".into());
    }
    let kind = ch.kind.clone().unwrap_or_else(|| "note".into());
    let n = db::with(|c| made_alone(c, ch, &kind, title, "assistant, approved by you"))??;
    changed("notes");
    Ok(n)
}

/// Change a note. The assistant's change to knowledge or a lesson waits in the inbox, unless the
/// user lets it write directly; a question's answer, a note's text, it writes itself.
pub fn update(id: &str, ch: &Change, by: &Actor) -> Result<Outcome, String> {
    let id = &db::canon("notes", 'N', id)?;
    check(ch)?;
    refuse_secret(ch, by)?;
    let before = get(id)?
        .filter(|n| by.is_you() || !n.hidden)
        .ok_or_else(|| format!("there is no note {id}"))?;
    if proposed_kind(&before.kind, by) {
        let inbox_id = super::inbox::propose(
            &format!("Change {}: {}", before.kind, before.title),
            json!({ "type": "note.update", "note": id, "change": ch, "before": before }),
            None,
            by,
        )?;
        return Ok(Outcome::Proposed { inbox_id });
    }
    let n = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        if let Err(e) = apply_in(&tx, id, ch, by.word())? {
            return Ok(Err(e));
        }
        tx.commit()?;
        Ok(get_in(c, id)?.ok_or_else(|| format!("there is no note {id}")))
    })??;
    // answered here while it waited in the inbox: it waits there no longer
    if let (true, Some(i)) = (n.status == "answered" && n.asked, &n.inbox_id) {
        super::inbox::answered_elsewhere(i, &n.answer);
    }
    changed("notes");
    Ok(Outcome::Done(
        get(&n.id)?.ok_or_else(|| format!("there is no note {id}"))?,
    ))
}

/// Make a change the user approved in the inbox.
pub fn apply_approved(id: &str, ch: &Change) -> Result<Note, String> {
    let id = &db::canon("notes", 'N', id)?;
    check(ch)?;
    let n = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        if let Err(e) = apply_in(&tx, id, ch, "assistant, approved by you")? {
            return Ok(Err(e));
        }
        tx.commit()?;
        Ok(get_in(c, id)?.ok_or_else(|| format!("there is no note {id}")))
    })??;
    changed("notes");
    Ok(n)
}

/// The assistant changes what it proposed while it still waits: `id` is the inbox item's. None
/// when it is no waiting proposal of a note.
pub fn amend_proposal(id: &str, change: &Change, by: &Actor) -> Result<Option<String>, String> {
    let Some(it) = super::inbox::get(id)? else {
        return Ok(None);
    };
    if it.status != "open" || it.body["type"] != "note.create" {
        return Ok(None);
    }
    check(change)?;
    refuse_secret(change, by)?;
    let mut draft = it.body["draft"].clone();
    if let (Value::Object(d), Ok(Value::Object(ch))) = (&mut draft, serde_json::to_value(change)) {
        d.extend(ch);
    }
    let kind = draft["kind"].as_str().unwrap_or("note").to_string();
    let title = draft["title"].as_str().unwrap_or_default().to_string();
    super::inbox::replace_proposal(
        id,
        &title_of(&kind, &title),
        &json!({ "type": "note.create", "draft": draft }),
    )?;
    Ok(Some(it.id))
}

/// The paths a note names (`/Users/…`, `~/…`), for the staleness check.
fn paths_in(text: &str) -> Vec<String> {
    static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r#"(?:^|[\s(`'"])((?:~/|/(?:Users|home|opt|etc|var|tmp)/)[^\s`'")\]]+)"#)
            .expect("compiles")
    });
    RE.captures_iter(text)
        .map(|c| c[1].trim_end_matches(['.', ',', ':', ';']).to_string())
        .collect()
}

/// Read a note for the assistant: knowledge the user wrote is checked first, that the files it
/// names are still there; one that is gone marks it "may be stale" for the user, and the
/// assistant is told.
pub fn read_for_assistant(id: &str) -> Result<Note, String> {
    // one the user keeps from it is, to it, not there
    let n = get(id)?
        .filter(|n| !n.hidden)
        .ok_or_else(|| format!("there is no note {id}"))?;
    // only what the user wrote: a path the assistant wrote would tell it whether any file exists
    if n.kind != "knowledge" || n.created_by != "you" {
        return Ok(n);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let gone: Vec<String> = paths_in(&n.body)
        .into_iter()
        .filter(|p| {
            let full = p
                .strip_prefix("~/")
                .map(|r| format!("{home}/{r}"))
                .unwrap_or_else(|| p.clone());
            !std::path::Path::new(&full).exists()
        })
        .collect();
    let stale =
        (!gone.is_empty()).then(|| format!("names what is no longer there: {}", gone.join(", ")));
    if stale != n.stale {
        db::with(|c| {
            c.execute(
                "UPDATE notes SET stale = ?1 WHERE id = ?2",
                params![stale, n.id],
            )
        })?;
        changed("notes");
    }
    Ok(Note { stale, ..n })
}

/// A question asked of the user, kept here as `note`, waiting in the inbox as `inbox`.
pub fn link_inbox(note: &str, inbox: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE notes SET inbox_id = ?1 WHERE id = ?2",
            params![inbox, note],
        )
    })?;
    changed("notes");
    Ok(())
}

/// The user answered it in the inbox: written in here, theirs.
pub fn answered_in_inbox(note: &str, answer: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE notes SET answer = ?1, answered_at = ?2, answered_by = 'you', updated_at = ?2 WHERE id = ?3",
            params![answer, now(), note],
        )
    })?;
    changed("notes");
    Ok(())
}

/// Notes of a kind that say the same thing in other words (their titles alike): what the user
/// may merge, so Notes stays as long as what is known, not as long as the sessions. Questions
/// are left out (each is its own).
pub fn duplicates() -> Result<Vec<(Note, Note)>, String> {
    let all = list(&Filter {
        sort: "oldest".into(),
        ..Default::default()
    })?;
    let mut pairs = vec![];
    for (i, a) in all.iter().enumerate() {
        if a.kind == "question" {
            continue;
        }
        for b in all.iter().skip(i + 1) {
            if b.kind == a.kind && super::alike::alike(&a.title, &b.title) {
                pairs.push((a.clone(), b.clone()));
            }
        }
    }
    Ok(pairs)
}

/// Merge note `from` into `into` (the user's to do): its text is added below, under its title
/// when that says something else; a lesson's count is added; the topic and whether it is
/// hidden carry over when `into` has none; then `from` goes.
pub fn merge(from: &str, into: &str) -> Result<Note, String> {
    let (from, into) = (
        db::canon("notes", 'N', from)?,
        db::canon("notes", 'N', into)?,
    );
    if from == into {
        return Err("a note is not merged into itself".into());
    }
    let n = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let (Some(a), Some(b)) = (get_in(&tx, &from)?, get_in(&tx, &into)?) else {
            return Ok(Err("there is no such note".to_string()));
        };
        let mut added = String::new();
        if a.title.trim() != b.title.trim() {
            added.push_str(&format!("**{}**\n", a.title.trim()));
        }
        added.push_str(a.body.trim());
        let body = match (b.body.trim().is_empty(), added.trim().is_empty()) {
            (_, true) => b.body.clone(),
            (true, false) => added,
            (false, false) => format!("{}\n\n{added}", b.body.trim_end()),
        };
        tx.execute(
            "UPDATE notes SET body = ?1, recurrences = recurrences + ?2, topic_id = coalesce(topic_id, (SELECT topic_id FROM notes WHERE id = ?3)), hidden = max(hidden, ?4), updated_at = ?5 WHERE id = ?6",
            params![body, if a.kind == "lesson" { a.recurrences } else { 0 }, from, a.hidden as i64, now(), into],
        )?;
        tx.execute("DELETE FROM notes WHERE id = ?1", [&from])?;
        tx.commit()?;
        Ok(get_in(c, &into)?.ok_or_else(|| "it was not kept".to_string()))
    })??;
    changed("notes");
    Ok(n)
}

/// Delete a note: the user's to do, in the panel.
pub fn delete(id: &str) -> Result<(), String> {
    let id = &db::canon("notes", 'N', id)?;
    let n = db::with(|c| c.execute("DELETE FROM notes WHERE id = ?1", [id]))?;
    if n == 0 {
        return Err(format!("there is no note {id}"));
    }
    changed("notes");
    Ok(())
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route).post(create_route))
        .route("/duplicates", routing::get(duplicates_route))
        .route("/merge", routing::post(merge_route))
        .route(
            "/:id",
            routing::get(get_route)
                .patch(update_route)
                .delete(delete_route),
        )
}

fn answer<T: Serialize>(r: Result<T, String>) -> Json<Value> {
    match r {
        Ok(v) => Json(json!({ "ok": true, "value": v })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn list_route(Query(f): Query<Filter>) -> Json<Value> {
    answer(list(&f))
}
async fn get_route(Path(id): Path<String>) -> Json<Value> {
    answer(get(&id).and_then(|n| n.ok_or_else(|| format!("there is no note {id}"))))
}
async fn create_route(Json(ch): Json<Change>) -> Json<Value> {
    answer(create(&ch, &Actor::You).and_then(Outcome::done))
}
async fn update_route(Path(id): Path<String>, Json(ch): Json<Change>) -> Json<Value> {
    answer(update(&id, &ch, &Actor::You).and_then(Outcome::done))
}
async fn duplicates_route() -> Json<Value> {
    answer(duplicates().map(|ps| {
        ps.into_iter()
            .map(|(a, b)| json!({ "a": a, "b": b }))
            .collect::<Vec<_>>()
    }))
}
#[derive(Deserialize)]
struct MergeArgs {
    from: String,
    into: String,
}
async fn merge_route(Json(m): Json<MergeArgs>) -> Json<Value> {
    answer(merge(&m.from, &m.into))
}
async fn delete_route(Path(id): Path<String>) -> Json<Value> {
    answer(delete(&id).map(|_| json!({ "deleted": id })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::panel::tasks::tests::fresh;

    fn ch(v: Value) -> Change {
        serde_json::from_value(v).unwrap()
    }

    fn made(v: Value, by: &Actor) -> Note {
        create(&ch(v), by).unwrap().done().unwrap()
    }

    #[test]
    fn a_question_is_answered_by_its_answer_and_open_again_when_reopened() {
        let _g = fresh();
        let q = made(
            json!({ "kind": "question", "title": "Why does the pod restart?", "topic": "Deploy" }),
            &Actor::You,
        );
        assert_eq!((q.short.as_str(), q.status.as_str()), ("N1", "open"));
        assert_eq!(open_questions(Some("deploy")).unwrap(), 1);
        assert!(
            update(&q.short, &ch(json!({ "status": "answered" })), &Actor::You)
                .unwrap_err()
                .contains("its answer")
        );
        let a = update(
            "n1",
            &ch(json!({ "answer": "OOM: the limit was 256Mi" })),
            &Actor::assistant(),
        )
        .unwrap()
        .done()
        .unwrap();
        assert_eq!(
            (a.status.as_str(), a.answered_by.as_deref()),
            ("answered", Some("assistant"))
        );
        let r = update(&q.id, &ch(json!({ "status": "open" })), &Actor::You)
            .unwrap()
            .done()
            .unwrap();
        assert_eq!(
            (r.status.as_str(), r.answer.as_str()),
            ("open", "OOM: the limit was 256Mi"),
            "its answer kept as a draft"
        );
        let n = made(json!({ "title": "UAT resets every Monday" }), &Actor::You);
        assert_eq!((n.kind.as_str(), n.status.as_str()), ("note", ""));
        // open questions first; then as asked
        let order = |sort: &str| {
            list(&Filter {
                sort: sort.into(),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|n| n.short)
            .collect::<Vec<_>>()
        };
        assert_eq!(order(""), ["N1", "N2"]);
        update(&q.id, &ch(json!({ "answer": "OOM" })), &Actor::You).unwrap();
        assert_eq!(order("newest"), ["N2", "N1"]);
        assert_eq!(order("oldest"), ["N1", "N2"]);
        assert_eq!(order("title"), ["N2", "N1"]);
        assert_eq!(
            list(&Filter {
                q: "OOM".into(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn what_the_assistant_learns_waits_for_the_user_and_a_lesson_learned_again_counts() {
        let _g = fresh();
        let ai = Actor::assistant();
        let p = create(&ch(json!({ "kind": "knowledge", "title": "Prod Redis has 18 shards", "topic": "orders-service" })), &ai).unwrap();
        let Outcome::Proposed { inbox_id } = p else {
            panic!("{p:?}")
        };
        assert_eq!(
            list(&Filter::default()).unwrap().len(),
            0,
            "kept only on the user's yes"
        );
        // one like it while it waits: refused, naming the waiting one
        let e = create(
            &ch(json!({ "kind": "knowledge", "title": "prod redis has 18 shards." })),
            &ai,
        )
        .unwrap_err();
        assert!(e.contains(&inbox_id), "{e}");
        let kept = super::super::inbox::approve(&inbox_id, None).unwrap();
        assert_eq!(kept["kind"], "knowledge");
        assert_eq!(kept["topic"], "orders-service");
        // the user's own: kept at once; a lesson again: counted, not kept twice
        let l = made(
            json!({ "kind": "lesson", "title": "Back up before a migration" }),
            &Actor::You,
        );
        let again = create(
            &ch(json!({ "kind": "lesson", "title": "back up before a migration" })),
            &ai,
        )
        .unwrap()
        .done()
        .unwrap();
        assert_eq!((again.id.as_str(), again.recurrences), (l.id.as_str(), 2));
        // a change to knowledge waits too; a question's answer the assistant writes itself
        let k = list(&Filter {
            kind: "knowledge".into(),
            ..Default::default()
        })
        .unwrap()
        .remove(0);
        assert!(matches!(
            update(&k.short, &ch(json!({ "body": "18 primaries" })), &ai).unwrap(),
            Outcome::Proposed { .. }
        ));
        // with the user's leave it writes directly
        db::with(|c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES ('notes.aiDirect', 'true')",
                [],
            )
        })
        .unwrap();
        assert!(matches!(
            create(
                &ch(json!({ "kind": "knowledge", "title": "UAT resets every Monday" })),
                &ai
            )
            .unwrap(),
            Outcome::Done(_)
        ));
        let e = create(
            &ch(json!({ "title": "db login", "body": "password=Sup3rS3cretValue99" })),
            &ai,
        )
        .unwrap_err();
        assert!(e.contains("secret"), "{e}");
        assert!(create(&ch(json!({ "title": "x", "kind": "idea" })), &Actor::You).is_err());
    }

    #[test]
    fn a_note_kept_from_the_assistant_is_not_there_for_it_at_all() {
        let _g = fresh();
        let secret = made(
            json!({ "kind": "knowledge", "title": "Salary review notes for the payment team", "hidden": true }),
            &Actor::You,
        );
        made(
            json!({ "kind": "knowledge", "title": "Payment callbacks retry three times" }),
            &Actor::You,
        );
        let mine = list(&Filter {
            for_assistant: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(mine.len(), 1);
        assert!(read_for_assistant(&secret.short).is_err());
        assert_eq!(counts(None).unwrap()["knowledge"], 1);
        let r = related("payment team callbacks", None, 5).unwrap();
        assert_eq!(r.len(), 1);
        assert!(update(
            &secret.short,
            &ch(json!({ "title": "x" })),
            &Actor::assistant()
        )
        .is_err());
        assert!(create(
            &ch(json!({ "kind": "note", "title": "x", "hidden": false })),
            &Actor::assistant()
        )
        .unwrap_err()
        .contains("user's to set"));
        // the user sees it, and lets the assistant see it again
        assert_eq!(list(&Filter::default()).unwrap().len(), 2);
        update(&secret.short, &ch(json!({ "hidden": false })), &Actor::You).unwrap();
        assert_eq!(
            list(&Filter {
                for_assistant: true,
                ..Default::default()
            })
            .unwrap()
            .len(),
            2
        );
    }

    #[test]
    fn notes_saying_the_same_are_found_and_merged_into_one() {
        let _g = fresh();
        let a = made(
            json!({ "kind": "knowledge", "title": "Back up the DB before a migration", "body": "lost a table once", "topic": "UAT" }),
            &Actor::You,
        );
        let b = made(
            json!({ "kind": "knowledge", "title": "back up the db before migration", "body": "" }),
            &Actor::You,
        );
        made(
            json!({ "kind": "note", "title": "Back up the DB before a migration" }),
            &Actor::You,
        );
        let pairs = duplicates().unwrap();
        assert_eq!(pairs.len(), 1, "of one kind only");
        let kept = merge(&a.short, &b.short).unwrap();
        assert_eq!(kept.id, b.id);
        assert_eq!(
            kept.body,
            "**Back up the DB before a migration**\nlost a table once"
        );
        assert_eq!(kept.topic.as_deref(), Some("UAT"), "the topic carried over");
        assert!(get(&a.id).unwrap().is_none());
        assert!(duplicates().unwrap().is_empty());
        assert!(merge(&b.short, &b.short).is_err());
        // two lessons: their counts add up
        let l = made(
            json!({ "kind": "lesson", "title": "Read the events first" }),
            &Actor::You,
        );
        db::with(|c| c.execute("INSERT INTO notes (id, ref, kind, title, recurrences, created_by, created_at, updated_at) VALUES ('l2', 99, 'lesson', 'Read the events before restarting', 2, 'you', ?1, ?1)", [now()])).unwrap();
        assert_eq!(merge("N99", &l.short).unwrap().recurrences, 3);
    }

    #[test]
    fn what_bears_on_a_task_is_found_by_its_words_in_any_language() {
        let _g = fresh();
        made(
            json!({ "kind": "knowledge", "title": "Prod Redis has 18 shards", "body": "REDIS.PROMOTION in Vault" }),
            &Actor::You,
        );
        made(
            json!({ "kind": "lesson", "title": "迁移前先备份数据库", "topic": "promotion-decoupling" }),
            &Actor::You,
        );
        made(
            json!({ "kind": "note", "title": "Redis shards meeting notes" }),
            &Actor::You,
        );
        let r = related("Scale the redis shards for promotion", None, 5).unwrap();
        assert_eq!(
            r.iter()
                .map(|x| x["title"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Prod Redis has 18 shards"],
            "notes are records, not what to keep in mind"
        );
        let r = related("数据库迁移", Some("promotion-decoupling"), 5).unwrap();
        assert_eq!(r[0]["title"], "迁移前先备份数据库");
        assert!(related("the and for", None, 5).unwrap().is_empty());
    }
}
