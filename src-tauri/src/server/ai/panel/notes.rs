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
use super::tasks::{cjk_filter, fts_query, topic_id};
use super::{changed, Actor};

const KINDS: [&str; 4] = ["knowledge", "lesson", "question", "note"];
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
    /// `open`, `answered` or `withdrawn` (questions); empty: any.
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
            .prepare_cached("SELECT name FROM topics WHERE id = ?1")?
            .query_row([t], |x| x.get(0))
            .optional()?,
        None => None,
    };
    let kind: String = r.get("kind")?;
    let answered_at: Option<String> = r.get("answered_at")?;
    let inbox_id: Option<String> = r.get("inbox_id")?;
    let asked = match &inbox_id {
        Some(i) => c
            .prepare_cached("SELECT status = 'open' FROM inbox WHERE id = ?1")?
            .query_row([i], |x| x.get(0))
            .optional()?
            .unwrap_or(false),
        None => false,
    };
    Ok(Note {
        id: r.get("id")?,
        short: format!("N{}", r.get::<_, i64>("ref")?),
        status: match (kind.as_str(), &answered_at) {
            // taken back by the assistant: closed, with no answer needed
            ("question", Some(_))
                if r.get::<_, Option<String>>("answered_by")?.as_deref() == Some(WITHDRAWN) =>
            {
                "withdrawn".into()
            }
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
        if let Some((cond, words)) = cjk_filter(&f.q, &["n.title", "n.body", "n.answer"]) {
            wh.push(cond);
            args.extend(words.into_iter().map(Into::into));
        }
        if KINDS.contains(&f.kind.as_str()) {
            wh.push("n.kind = ?".into());
            args.push(f.kind.clone().into());
        }
        match f.status.as_str() {
            "open" => wh.push("n.kind = 'question' AND n.answered_at IS NULL".into()),
            // taken back is no answer
            "answered" => wh.push("n.kind = 'question' AND n.answered_at IS NOT NULL AND coalesce(n.answered_by, '') != 'withdrawn'".into()),
            "withdrawn" => wh.push("n.kind = 'question' AND n.answered_by = 'withdrawn'".into()),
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
    let is_cjk = super::alike::is_cjk;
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
/// without every note in its context. A match in the title counts more than one in the text.
/// Those of `topic` come first, and need less in common (two words in the text, or one in the
/// title); one of another topic or none needs more (a title word and another, or four in the
/// text): a word or two shared by chance is no reason to read a note.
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
    // (of the topic, words in common): the topic's first, then the most in common
    let mut scored: Vec<((bool, i64), &Note)> = all
        .iter()
        .filter(|x| matches!(x.kind.as_str(), "knowledge" | "lesson"))
        .filter_map(|x| {
            let title = terms(&x.title);
            let body = terms(&x.body);
            let words: i64 = want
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
            let enough = if same_topic { 2 } else { 4 };
            (words >= enough).then_some(((same_topic, words), x))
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
    super::refuse_secret(
        [&ch.title, &ch.body, &ch.answer]
            .into_iter()
            .flatten()
            .map(String::as_str),
        by,
    )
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
fn assistant_writes_directly() -> bool {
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
    let alike = titled_alike(&kind, topic, title, !by.is_you())?;
    let alike = alike.as_ref();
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

/// The newest note of a kind and topic (a lesson: of any) with this title in other words. Looks
/// at the titles only, of all there are: it is asked with every note written.
fn titled_alike(
    kind: &str,
    topic: Option<&str>,
    title: &str,
    for_assistant: bool,
) -> Result<Option<Note>, String> {
    let mut vocabulary = super::alike::Vocabulary::default();
    let wanted = vocabulary.read(title);
    let topic = topic.map(str::to_lowercase);
    db::with(|c| {
        let mut st = c.prepare_cached(
            "SELECT n.id, n.title, t.name FROM notes n LEFT JOIN topics t ON t.id = n.topic_id \
             WHERE n.kind = ?1 AND (n.hidden = 0 OR NOT ?2) \
             ORDER BY n.kind = 'question' AND n.answered_at IS NULL DESC, n.ref DESC",
        )?;
        let mut rows = st.query(params![kind, for_assistant])?;
        while let Some(r) = rows.next()? {
            let there: Option<String> = r.get(2)?;
            if (kind == "lesson" || there.map(|t| t.to_lowercase()) == topic)
                && wanted.alike(&vocabulary.read(&r.get::<_, String>(1)?))
            {
                return get_in(c, &r.get::<_, String>(0)?);
            }
        }
        Ok(None)
    })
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
    update_with(id, ch, None, by)
}

/// [`update`], with the text changed a part at a time (`edit`: one section replaced or added
/// to, or a part added at the end) rather than sent whole. The part is made on the text as it is
/// when written, under the store's write lock: two writers changing two sections at once both
/// land, neither puts back the other's old text.
pub fn update_with(
    id: &str,
    ch: &Change,
    edit: Option<&super::sections::Edit>,
    by: &Actor,
) -> Result<Outcome, String> {
    let given = id;
    let id = &db::canon("notes", 'N', id)?;
    if let Some(e) = edit {
        if let Some(p) = e.problem() {
            return Err(p.into());
        }
        if ch.body.is_some() {
            return Err(
                "give the whole text (`body`) or a part of it (`section`, `append`), not both"
                    .into(),
            );
        }
    }
    check(ch)?;
    refuse_secret(ch, by)?;
    // what is written is checked, not the rest of the text the user wrote
    if let Some(e) = edit {
        if !by.is_you() {
            super::refuse_secret(
                [&e.replace, &e.append]
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
                by,
            )?;
        }
    }
    let before = get(id)?
        .filter(|n| by.is_you() || !n.hidden)
        .ok_or_else(|| no_such_note(given))?;
    // the assistant's "" opens a question again with the user's answer kept as a draft, as the
    // user's "Open again" does: emptying it would wipe what the user wrote. Its own answer (a
    // wrong one it takes back) is emptied as asked; a note that is no question has no answer
    let reopened;
    let theirs = before.answered_by.as_deref() != Some(by.word());
    let ch = if !by.is_you()
        && before.kind == "question"
        && theirs
        && ch.answer.as_deref().is_some_and(|a| a.trim().is_empty())
    {
        reopened = Change {
            answer: None,
            status: Some("open".into()),
            ..ch.clone()
        };
        &reopened
    } else {
        ch
    };
    // knowledge and lessons wait for the user's yes, so a note does not become one by a change
    // of kind either
    let becomes = ch.kind.as_deref().filter(|k| *k != before.kind);
    if proposed_kind(&before.kind, by) || becomes.is_some_and(|k| proposed_kind(k, by)) {
        // what waits for the user's yes is the whole text the part makes
        let edited;
        let ch = match edit {
            Some(e) => {
                edited = Change {
                    body: Some(e.apply(&before.body)?),
                    ..ch.clone()
                };
                check(&edited)?;
                &edited
            }
            None => ch,
        };
        let title = match becomes {
            Some(k) => format!("Make {} {k}: {}", before.kind, before.title),
            None => format!("Change {}: {}", before.kind, before.title),
        };
        let inbox_id = super::inbox::propose(
            &title,
            json!({ "type": "note.update", "note": id, "change": ch, "before": before }),
            None,
            by,
        )?;
        return Ok(Outcome::Proposed { inbox_id });
    }
    let n = db::with(|c| {
        // immediate: another Conduit on the same store cannot write between the read of the
        // text a part is made on and the write
        let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
        let edited;
        let ch = match edit {
            Some(e) => {
                let now = get_in(&tx, id)?.map(|n| n.body).unwrap_or_default();
                let made = match e.apply(&now) {
                    Ok(b) => Change {
                        body: Some(b),
                        ..ch.clone()
                    },
                    Err(why) => return Ok(Err(why)),
                };
                if let Err(why) = check(&made) {
                    return Ok(Err(why));
                }
                edited = made;
                &edited
            }
            None => ch,
        };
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

/// What the assistant is told of a note it cannot have, missing or kept from it alike, in the
/// words [`db::canon`] uses for a number that is not there: never the note's id.
fn no_such_note(given: &str) -> String {
    let g = given.trim().trim_start_matches('#');
    match g.strip_prefix(['N', 'n']).unwrap_or(g).parse::<i64>() {
        Ok(n) => format!("there is no N{n}"),
        Err(_) => format!("there is no note {g}"),
    }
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
    // one the user keeps from it is, to it, not there: told as one that never was
    let n = get(id)?
        .filter(|n| !n.hidden)
        .ok_or_else(|| no_such_note(id))?;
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

/// Who "answered" a question the assistant took back: its status reads `withdrawn`, and it is no
/// longer counted open. Opening it again (or writing an answer in) makes it a question as before.
pub const WITHDRAWN: &str = "withdrawn";

/// The assistant took back the question it asked in the inbox: closed here too, unless it was
/// answered meanwhile.
pub fn withdrawn_in_inbox(note: &str) -> Result<(), String> {
    db::with(|c| {
        c.execute(
            "UPDATE notes SET answered_at = ?1, answered_by = ?2, updated_at = ?1 WHERE id = ?3 AND answered_at IS NULL",
            params![now(), WITHDRAWN, note],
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

/// Notes of a kind that may say the same thing in other words (their titles, or their texts,
/// [`similar`](super::alike::similar)): what the user may merge, so Notes stays as long as what is
/// known, not as long as the sessions. Questions are left out (each is its own); for the
/// assistant (the tidy prompt), so are those the user keeps from it.
pub fn duplicates(for_assistant: bool) -> Result<Vec<Vec<Note>>, String> {
    let all = list(&Filter {
        sort: "oldest".into(),
        for_assistant,
        ..Default::default()
    })?;
    let notes: Vec<Note> = all.into_iter().filter(|n| n.kind != "question").collect();
    Ok(same_notes(&notes))
}

/// Those that may say the same: grouped, not paired: ten notes alike are one group of ten to look
/// at, not 45 pairs. Each text is taken apart once: a thousand notes are half a million pairs.
fn same_notes(notes: &[Note]) -> Vec<Vec<Note>> {
    let mut vocabulary = super::alike::Vocabulary::default();
    let read: Vec<(&Note, NoteWords)> = notes
        .iter()
        .map(|n| (n, NoteWords::read(n, &mut vocabulary)))
        .collect();
    super::alike::groups(&read, |a, b| a.0.kind == b.0.kind && a.1.same(&b.1))
        .into_iter()
        .map(|g| g.into_iter().map(|(n, _)| (*n).clone()).collect())
        .collect()
}

/// Notes that look stale, for the assistant to propose tidying: knowledge naming a file that is
/// gone (as last read), and questions the assistant took back. None the user keeps from it.
pub fn looks_stale() -> Result<Vec<Note>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT * FROM notes WHERE hidden = 0 AND ((kind = 'knowledge' AND stale IS NOT NULL) OR (kind = 'question' AND answered_by = ?1)) ORDER BY ref LIMIT 200",
        )?;
        let mut q = st.query([WITHDRAWN])?;
        let mut out = vec![];
        while let Some(r) = q.next()? {
            out.push(note_row(c, r)?);
        }
        Ok(out)
    })
}

/// What a note is compared by.
struct NoteWords {
    title: super::alike::Words,
    /// None when the text is too short to say anything.
    body: Option<super::alike::Words>,
}

impl NoteWords {
    fn read(n: &Note, vocabulary: &mut super::alike::Vocabulary) -> Self {
        let long = n.body.split_whitespace().nth(3).is_some();
        NoteWords {
            title: vocabulary.read(&n.title),
            body: long.then(|| vocabulary.read(&n.body)),
        }
    }

    /// Whether two notes of a kind may say the same: their titles similar, or texts of some length
    /// alike (two notes titled apart that hold the same text).
    fn same(&self, other: &Self) -> bool {
        self.title.similar(&other.title)
            || matches!((&self.body, &other.body), (Some(a), Some(b)) if a.alike(b))
    }
}

/// A note's row as JSON, every column, kept by a merge so taking it back restores the note as it
/// was (its number, its dates, who wrote it).
const NOTE_ROW_JSON: &str = "json_object('id', id, 'ref', ref, 'kind', kind, 'title', title, 'body', body, 'answer', answer, 'answered_at', answered_at, 'answered_by', answered_by, 'topic_id', topic_id, 'inbox_id', inbox_id, 'recurrences', recurrences, 'stale', stale, 'hidden', hidden, 'created_by', created_by, 'created_at', created_at, 'updated_at', updated_at)";
/// What a merge changes in the note kept, before and after, to take it back.
const KEPT_JSON: &str = "json_object('ref', ref, 'title', title, 'body', body, 'recurrences', recurrences, 'topic_id', topic_id, 'hidden', hidden)";
/// How many merges are kept to be taken back.
const MERGES_KEPT: i64 = 300;

/// Merge the notes `from` into `into` (the user's to do, with the notes they chose): each one's
/// text is added below, under its title when that says something else; a lesson's count is
/// added; the topic and whether it is hidden carry over when `into` has none. The notes merged
/// leave the lists but are kept, with what `into` held before, so the merge can be taken back
/// ([`unmerge`]). Gives the note kept and the merge's id.
pub fn merge(from: &[String], into: &str) -> Result<(Note, String), String> {
    let into = db::canon("notes", 'N', into)?;
    let mut ids: Vec<String> = vec![];
    for f in from {
        let f = db::canon("notes", 'N', f)?;
        if f == into {
            return Err("a note is not merged into itself".into());
        }
        if !ids.contains(&f) {
            ids.push(f);
        }
    }
    if ids.is_empty() {
        return Err("choose the notes to merge".into());
    }
    let merge_id = new_id();
    let kept_json = |c: &Connection, id: &str| -> rusqlite::Result<String> {
        c.query_row(
            &format!("SELECT {KEPT_JSON} FROM notes WHERE id = ?1"),
            [id],
            |r| r.get(0),
        )
    };
    let n = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let Some(b) = get_in(&tx, &into)? else {
            return Ok(Err(format!("there is no note {into}")));
        };
        let before = kept_json(&tx, &into)?;
        let (mut body, mut count, mut rows) = (b.body.clone(), 0, vec![]);
        for id in &ids {
            let Some(a) = get_in(&tx, id)? else {
                return Ok(Err(format!("there is no note {id}")));
            };
            rows.push(tx.query_row(
                &format!("SELECT {NOTE_ROW_JSON} FROM notes WHERE id = ?1"),
                [id],
                |r| r.get::<_, String>(0),
            )?);
            let mut added = String::new();
            if a.title.trim() != b.title.trim() {
                added.push_str(&format!("**{}**\n", a.title.trim()));
            }
            added.push_str(a.body.trim());
            body = match (body.trim().is_empty(), added.trim().is_empty()) {
                (_, true) => body,
                (true, false) => added,
                (false, false) => format!("{}\n\n{added}", body.trim_end()),
            };
            if a.kind == "lesson" {
                count += a.recurrences;
            }
            tx.execute(
                "UPDATE notes SET topic_id = coalesce(topic_id, (SELECT topic_id FROM notes WHERE id = ?1)), hidden = max(hidden, (SELECT hidden FROM notes WHERE id = ?1)) WHERE id = ?2",
                params![id, into],
            )?;
            tx.execute("DELETE FROM notes WHERE id = ?1", [id])?;
        }
        tx.execute(
            "UPDATE notes SET body = ?1, recurrences = recurrences + ?2, updated_at = ?3 WHERE id = ?4",
            params![body, count, now(), into],
        )?;
        let after = kept_json(&tx, &into)?;
        tx.execute(
            "INSERT INTO note_merges (id, into_id, notes, before, after, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![merge_id, into, format!("[{}]", rows.join(",")), before, after, now()],
        )?;
        tx.execute(
            "DELETE FROM note_merges WHERE rowid <= (SELECT max(rowid) FROM note_merges) - ?1",
            [MERGES_KEPT],
        )?;
        tx.commit()?;
        Ok(get_in(c, &into)?.ok_or_else(|| "it was not kept".to_string()))
    })??;
    changed("notes");
    Ok((n, merge_id))
}

/// A note as a merge names it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MergedNote {
    pub short: String,
    pub title: String,
    pub kind: String,
}

/// A merge the user can take back: the notes merged and the note they went into (as it was
/// named then; it may have been changed or deleted since).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Merge {
    pub id: String,
    pub at: String,
    pub into: MergedNote,
    pub notes: Vec<MergedNote>,
}

/// The latest merges, newest first.
pub fn merges(limit: usize) -> Result<Vec<Merge>, String> {
    let rows: Vec<(String, String, String, String)> = db::with(|c| {
        let mut st =
            c.prepare("SELECT id, at, notes, after FROM note_merges ORDER BY rowid DESC LIMIT ?1")?;
        let rows = st.query_map([limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        rows.collect()
    })?;
    let named = |v: &Value, kind: &str| MergedNote {
        short: format!("N{}", v["ref"].as_i64().unwrap_or_default()),
        title: v["title"].as_str().unwrap_or_default().to_string(),
        kind: v["kind"].as_str().unwrap_or(kind).to_string(),
    };
    Ok(rows
        .into_iter()
        .map(|(id, at, notes, after)| {
            let notes: Vec<Value> = serde_json::from_str(&notes).unwrap_or_default();
            let after: Value = serde_json::from_str(&after).unwrap_or_default();
            let kind = notes.first().and_then(|n| n["kind"].as_str()).unwrap_or("");
            Merge {
                id,
                at,
                into: named(&after, kind),
                notes: notes.iter().map(|n| named(n, "")).collect(),
            }
        })
        .collect())
}

/// A merge taken back: the notes it merged, back as they were, and the note they went into.
/// `whole` is false when that note was changed since in a way that left the merged text no
/// longer findable in it (or it is gone): the notes are back, but their text stays there too.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Unmerged {
    pub restored: Vec<Note>,
    pub into: Option<Note>,
    pub whole: bool,
}

/// Take merge `id` back: the notes merged come back with their numbers, and what the merge added
/// to the note kept is taken out of it again (its text, a lesson's count, the topic and whether
/// it is hidden when they came with the merge), keeping whatever was changed in it since.
pub fn unmerge(id: &str) -> Result<Unmerged, String> {
    let out = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let Some((into_id, notes, before, after)) = tx
            .query_row(
                "SELECT into_id, notes, before, after FROM note_merges WHERE id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(Err("that merge is no longer kept".to_string()));
        };
        let notes: Vec<Value> = serde_json::from_str(&notes).unwrap_or_default();
        let before: Value = serde_json::from_str(&before).unwrap_or_default();
        let after: Value = serde_json::from_str(&after).unwrap_or_default();
        let mut whole = true;
        let now_kept: Option<(String, i64, Option<String>, i64)> = tx
            .query_row(
                "SELECT body, recurrences, topic_id, hidden FROM notes WHERE id = ?1",
                [&into_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((body, count, topic, hidden)) = now_kept {
            let (was, then) = (
                before["body"].as_str().unwrap_or_default(),
                after["body"].as_str().unwrap_or_default(),
            );
            // as the merge left it: as it was before; changed since: only the merged text out
            let body = if body == then {
                was.to_string()
            } else {
                let added = then.strip_prefix(was.trim_end()).unwrap_or_default();
                if !added.trim().is_empty() && body.contains(added) {
                    body.replacen(added, "", 1)
                } else {
                    whole = added.trim().is_empty();
                    body
                }
            };
            let added_count = after["recurrences"].as_i64().unwrap_or_default()
                - before["recurrences"].as_i64().unwrap_or_default();
            let carried = |k: &str| before[k].is_null() || before[k] == json!(0);
            let topic = if carried("topic_id")
                && topic.as_deref() == after["topic_id"].as_str()
                && topic.is_some()
            {
                None
            } else {
                topic
            };
            let hidden = if carried("hidden") && after["hidden"] == json!(1) {
                0
            } else {
                hidden
            };
            tx.execute(
                "UPDATE notes SET body = ?1, recurrences = max(1, ?2), topic_id = ?3, hidden = ?4, updated_at = ?5 WHERE id = ?6",
                params![body, count - added_count, topic, hidden, now(), into_id],
            )?;
        } else {
            whole = false;
        }
        let mut restored = vec![];
        for n in &notes {
            let row = n.to_string();
            tx.execute(
                "INSERT INTO notes (id, ref, kind, title, body, answer, answered_at, answered_by, topic_id, inbox_id, recurrences, stale, hidden, created_by, created_at, updated_at)
                 SELECT json_extract(?1, '$.id'), json_extract(?1, '$.ref'), json_extract(?1, '$.kind'), json_extract(?1, '$.title'), json_extract(?1, '$.body'), json_extract(?1, '$.answer'), json_extract(?1, '$.answered_at'), json_extract(?1, '$.answered_by'),
                        (SELECT id FROM topics WHERE id = json_extract(?1, '$.topic_id')),
                        json_extract(?1, '$.inbox_id'), json_extract(?1, '$.recurrences'), json_extract(?1, '$.stale'), json_extract(?1, '$.hidden'), json_extract(?1, '$.created_by'), json_extract(?1, '$.created_at'), json_extract(?1, '$.updated_at')",
                [&row],
            )?;
            if let Some(back) = get_in(&tx, n["id"].as_str().unwrap_or_default())? {
                restored.push(back);
            }
        }
        tx.execute("DELETE FROM note_merges WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(Ok(Unmerged {
            restored,
            into: get_in(c, &into_id)?,
            whole,
        }))
    })??;
    changed("notes");
    Ok(out)
}

/// Delete a note for good, with no trace: a question kept in Notes that was not asked after all.
/// Anything the user or a proposal deletes goes to the recycle bin instead ([`recycle`]).
pub fn delete(id: &str) -> Result<(), String> {
    let id = &db::canon("notes", 'N', id)?;
    let n = db::with(|c| c.execute("DELETE FROM notes WHERE id = ?1", [id]))?;
    if n == 0 {
        return Err(format!("there is no note {id}"));
    }
    changed("notes");
    Ok(())
}

/// Delete note `id` into the recycle bin (restorable for 30 days), `reason` and `by` kept with it.
pub fn recycle(id: &str, reason: &str, by: &str) -> Result<(), String> {
    let id = &db::canon("notes", 'N', id)?;
    let found = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let found = super::recycle::bin_note_in(&tx, id, reason, by)?;
        tx.commit()?;
        Ok(found)
    })?;
    if !found {
        return Err(format!("there is no note {id}"));
    }
    changed("notes");
    changed("bin");
    Ok(())
}

/// Why the assistant may ask to delete a note: it says the same as another (`of`), it no longer
/// holds, it went into another (`of`), or (a question) it was answered.
pub const DELETE_REASONS: [&str; 4] = ["duplicate", "stale", "merged", "answered"];

/// One note the assistant asks to delete, and why.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct DeleteAsk {
    pub id: String,
    pub reason: String,
    /// The note it duplicates or went into (duplicate, merged)
    #[serde(default)]
    pub of: Option<String>,
    /// More, in a line
    #[serde(default)]
    pub why: Option<String>,
}

/// The most notes one proposal asks to delete.
const MAX_DELETE: usize = 50;

/// The reason as the user reads it, in the inbox and the recycle bin.
fn reason_words(item: &Value) -> String {
    let of = item["of"].as_str().unwrap_or_default();
    let mut r = match item["reason"].as_str().unwrap_or_default() {
        "duplicate" => format!("Duplicate of {of}"),
        "merged" => format!("Merged into {of}"),
        "stale" => "Stale: no longer holds".to_string(),
        "answered" => "Answered".to_string(),
        other => other.to_string(),
    };
    if let Some(w) = item["why"].as_str().filter(|w| !w.trim().is_empty()) {
        r.push_str(&format!(" — {}", w.trim()));
    }
    r
}

/// Ask the user to delete several notes at once, each with its reason: one inbox proposal they
/// approve in one go (or with some left out). A note the user keeps from the assistant is, to it,
/// not there; so is one it names as the note another duplicates.
pub fn propose_delete(asks: &[DeleteAsk], by: &Actor) -> Result<String, String> {
    if asks.is_empty() || asks.len() > MAX_DELETE {
        return Err(format!(
            "name 1 to {MAX_DELETE} notes, each with its reason"
        ));
    }
    let visible = |given: &str| -> Result<Note, String> {
        get(given)
            .ok()
            .flatten()
            .filter(|n| !n.hidden)
            .ok_or_else(|| no_such_note(given))
    };
    let mut found: Vec<(Note, &DeleteAsk)> = vec![];
    for a in asks {
        let n = visible(&a.id)?;
        if found.iter().any(|(x, _)| x.id == n.id) {
            return Err(format!("{} is named twice", n.short));
        }
        found.push((n, a));
    }
    let open = super::inbox::list(&super::inbox::Filter::default())?;
    let mut items = vec![];
    for (n, a) in &found {
        let reason = a.reason.trim().to_lowercase();
        if !DELETE_REASONS.contains(&reason.as_str()) {
            return Err(format!(
                "the reason for {} is duplicate (of: the note it repeats), stale, merged (of: the note it went into) or answered, not {:?}",
                n.short, a.reason
            ));
        }
        let of = match reason.as_str() {
            "duplicate" | "merged" => {
                let Some(o) = a.of.as_deref().map(str::trim).filter(|o| !o.is_empty()) else {
                    return Err(format!(
                        "{} is {reason}: say which note in `of` (N12)",
                        n.short
                    ));
                };
                let o = visible(o)?;
                if o.id == n.id {
                    return Err(format!("{} cannot be a {reason} of itself", n.short));
                }
                if found.iter().any(|(x, _)| x.id == o.id) {
                    return Err(format!(
                        "{} is to be deleted too: the note {} is a {reason} of has to stay",
                        o.short, n.short
                    ));
                }
                Some(o)
            }
            _ => None,
        };
        if reason == "answered" && n.kind != "question" {
            return Err(format!(
                "{} is {}, not a question: answered is a question's reason",
                n.short,
                if n.kind == "knowledge" {
                    "knowledge".to_string()
                } else {
                    format!("a {}", n.kind)
                }
            ));
        }
        let why = a.why.as_deref().map(str::trim).filter(|w| !w.is_empty());
        if why.is_some_and(|w| w.chars().count() > 300) {
            return Err(format!(
                "the why for {} is one line (300 characters at most)",
                n.short
            ));
        }
        super::refuse_secret(why, by)?;
        if let Some(w) = open.iter().find(|it| {
            it.kind == "proposal"
                && it.body["type"] == "note.delete"
                && it.body["notes"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|x| x["note"] == n.id.as_str()))
        }) {
            return Err(format!(
                "{} waits to be deleted already (proposal {}): withdraw that one to ask again",
                n.short, w.id
            ));
        }
        items.push(json!({
            "note": n.id,
            "ref": n.short,
            "kind": n.kind,
            "title": n.title,
            // the whole text, so the user sees what goes (knowledge and lessons above all)
            "body": n.body,
            "answer": n.answer,
            "recurrences": n.recurrences,
            "topic": n.topic,
            "reason": reason,
            "of": of.as_ref().map(|o| o.short.clone()),
            "ofTitle": of.as_ref().map(|o| o.title.clone()),
            "why": why,
        }));
    }
    let title = match found.as_slice() {
        [(n, _)] => format!("Delete {} \"{}\"", n.short, n.title),
        many => format!(
            "Delete {} notes: {}",
            many.len(),
            many.iter()
                .map(|(n, _)| n.short.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    // one topic for all of them: the inbox says it
    let topics: std::collections::BTreeSet<Option<&str>> =
        found.iter().map(|(n, _)| n.topic.as_deref()).collect();
    let topic = (topics.len() == 1)
        .then(|| topics.into_iter().next().flatten())
        .flatten();
    super::inbox::propose(
        &title,
        json!({ "type": "note.delete", "notes": items, "topic": topic }),
        None,
        by,
    )
}

/// Apply a delete proposal the user approved: each note it names (only those in `keep` when the
/// user left some out: their ids or numbers) goes to the recycle bin with its reason, all in one
/// go. Gives the numbers deleted and those already gone.
pub fn delete_approved(items: &Value, keep: Option<&[String]>) -> Result<Value, String> {
    let all = items.as_array().cloned().unwrap_or_default();
    let chosen: Vec<&Value> = all
        .iter()
        .filter(|x| {
            keep.is_none_or(|k| {
                k.iter()
                    .any(|id| x["note"] == id.as_str() || x["ref"] == id.as_str())
            })
        })
        .collect();
    if chosen.is_empty() {
        return Err("keep at least one note to delete, or reject the proposal".into());
    }
    let (deleted, gone) = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let (mut deleted, mut gone) = (vec![], vec![]);
        for x in &chosen {
            let short = x["ref"].as_str().unwrap_or_default().to_string();
            let id = x["note"].as_str().unwrap_or_default();
            if super::recycle::bin_note_in(&tx, id, &reason_words(x), "assistant, approved by you")?
            {
                deleted.push(short);
            } else {
                gone.push(short);
            }
        }
        tx.commit()?;
        Ok((deleted, gone))
    })?;
    changed("notes");
    changed("bin");
    Ok(json!({ "deleted": deleted, "gone": gone }))
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route).post(create_route))
        .route("/duplicates", routing::get(duplicates_route))
        .route("/near", routing::get(near_route))
        .route("/meaning", routing::get(meaning_route).post(set_meaning_route))
        .route("/ask", routing::post(ask_route))
        .route("/draft", routing::post(draft_route))
        .route("/map", routing::get(map_route))
        .route("/:id/related", routing::get(related_route))
        .route("/merge", routing::post(merge_route))
        .route("/merges", routing::get(merges_route))
        .route("/merges/:id/undo", routing::post(unmerge_route))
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
/// What is close in meaning, asked beside the list: the first search after a while waits for the
/// model, and the notes with the words themselves should not wait with it.
async fn near_route(Query(f): Query<Filter>) -> Json<Value> {
    let most = f.limit.unwrap_or(8).min(50);
    answer(
        tokio::task::spawn_blocking(move || super::meaning::near(&f, most))
            .await
            .unwrap_or_else(|e| Err(e.to_string())),
    )
}
async fn ask_route(Json(q): Json<super::ask::Question>) -> Json<Value> {
    answer(super::ask::ask(q).await)
}
/// An answer the user wants kept: written by the AI, so it waits in the inbox as anything it
/// learns does, to be read, changed and approved.
async fn draft_route(Json(ch): Json<Change>) -> Json<Value> {
    answer(create(&ch, &Actor::assistant()).map(|o| match o {
        Outcome::Done(n) => json!({ "note": n.id }),
        Outcome::Proposed { inbox_id } => json!({ "inbox": inbox_id }),
    }))
}
async fn map_route() -> Json<Value> {
    answer(tokio::task::spawn_blocking(super::meaning::map).await.unwrap_or_else(|e| Err(e.to_string())))
}
async fn related_route(Path(id): Path<String>) -> Json<Value> {
    answer(tokio::task::spawn_blocking(move || super::meaning::related(&id)).await.unwrap_or_else(|e| Err(e.to_string())))
}
async fn meaning_route() -> Json<Value> {
    answer(Ok(super::meaning::state()))
}
#[derive(Deserialize)]
struct MeaningArgs {
    on: bool,
}
async fn set_meaning_route(Json(m): Json<MeaningArgs>) -> Json<Value> {
    answer(super::meaning::set(m.on))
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
    answer(duplicates(false))
}
#[derive(Deserialize)]
struct MergeArgs {
    /// the notes the user chose to merge
    from: Vec<String>,
    into: String,
}
async fn merge_route(Json(m): Json<MergeArgs>) -> Json<Value> {
    answer(merge(&m.from, &m.into).map(|(note, merge)| json!({ "note": note, "merge": merge })))
}
async fn merges_route() -> Json<Value> {
    answer(merges(20))
}
async fn unmerge_route(Path(id): Path<String>) -> Json<Value> {
    answer(unmerge(&id))
}
#[derive(Deserialize)]
struct DeleteWhy {
    /// What became of it, for the recycle bin (moved to the instructions, made a skill)
    #[serde(default)]
    reason: String,
}
async fn delete_route(Path(id): Path<String>, Query(w): Query<DeleteWhy>) -> Json<Value> {
    let reason: String = w.reason.trim().chars().take(300).collect();
    answer(recycle(&id, &reason, "you").map(|_| json!({ "deleted": id, "recycled": true })))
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

    fn edit(
        section: Option<&str>,
        text: Option<&str>,
        append: Option<&str>,
    ) -> super::super::sections::Edit {
        super::super::sections::Edit {
            section: section.map(str::to_string),
            nth: None,
            replace: text.map(str::to_string),
            append: append.map(str::to_string),
        }
    }

    // two sessions each changing their own section at once: had each sent the whole text back,
    // the later one would put back the other's old section
    #[test]
    fn writers_changing_two_sections_at_once_both_land() {
        let _g = fresh();
        let heads: Vec<String> = (0..6).map(|i| format!("Part {i}")).collect();
        let body = heads
            .iter()
            .map(|h| format!("## {h}\nold"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let n = made(json!({ "title": "Runbook", "body": body }), &Actor::You);
        let writers: Vec<_> = heads
            .iter()
            .cloned()
            .map(|h| {
                let id = n.id.clone();
                std::thread::spawn(move || {
                    for i in 0..5 {
                        let e = edit(Some(&h), None, Some(&format!("{h} line {i}")));
                        update_with(&id, &Change::default(), Some(&e), &Actor::assistant())
                            .unwrap();
                    }
                    let e = edit(Some(&h), Some(&format!("{h} rewritten")), None);
                    update_with(&id, &Change::default(), Some(&e), &Actor::assistant()).unwrap();
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let after = get(&n.id).unwrap().unwrap().body;
        for h in &heads {
            let s = super::super::sections::find(&after, h, None).unwrap();
            assert_eq!(
                super::super::sections::body(&after, &s),
                format!("{h} rewritten"),
                "{after}"
            );
        }
    }

    #[test]
    fn a_part_of_a_note_is_changed_as_a_whole_change_would_be() {
        let _g = fresh();
        let n = made(
            json!({ "title": "支付回调", "body": "## 背景\n重试三次。\n\n## 决定\n五次。" }),
            &Actor::You,
        );
        // the assistant's change to a note: written directly
        let e = edit(Some("决定"), Some("三次。"), None);
        let Outcome::Done(d) = update_with(
            &n.short,
            &ch(json!({ "title": "支付回调重试" })),
            Some(&e),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!("a note is the assistant's to change")
        };
        assert_eq!(d.body, "## 背景\n重试三次。\n\n## 决定\n三次。");
        assert_eq!(d.title, "支付回调重试");
        // a missing heading changes nothing
        let gone = edit(Some("没有"), Some("x"), None);
        let why = update_with(
            &n.short,
            &Change::default(),
            Some(&gone),
            &Actor::assistant(),
        )
        .unwrap_err();
        assert!(
            why.contains("no section headed \"没有\"") && why.contains("## 背景"),
            "{why}"
        );
        assert_eq!(get(&n.id).unwrap().unwrap().body, d.body);
        // the whole text and a part of it at once: which one is meant?
        assert!(update_with(
            &n.short,
            &ch(json!({ "body": "x" })),
            Some(&e),
            &Actor::assistant()
        )
        .is_err());
        // a secret in the part is refused; one already in the user's text does not block a change
        let secret = edit(None, None, Some("password: Xk9$mPq2wZ!vB7"));
        assert!(update_with(
            &n.short,
            &Change::default(),
            Some(&secret),
            &Actor::assistant()
        )
        .is_err());
        // knowledge: the whole text the part makes waits for the user's yes, the note unchanged
        let k = made(
            json!({ "kind": "knowledge", "title": "Retries", "body": "## A\n1\n\n## B\n2" }),
            &Actor::You,
        );
        let e = edit(Some("B"), None, Some("3"));
        match update_with(&k.short, &Change::default(), Some(&e), &Actor::assistant()).unwrap() {
            Outcome::Proposed { inbox_id } => {
                let item = super::super::inbox::get(&inbox_id).unwrap().unwrap();
                assert_eq!(
                    item.body["change"]["body"],
                    json!("## A\n1\n\n## B\n2\n\n3"),
                    "{:?}",
                    item.body
                );
            }
            o => panic!("knowledge waits for a yes: {o:?}"),
        }
        assert_eq!(get(&k.id).unwrap().unwrap().body, "## A\n1\n\n## B\n2");
    }

    #[test]
    fn a_question_is_answered_by_its_answer_and_open_again_when_reopened() {
        let _g = fresh();
        let q = made(
            json!({ "kind": "question", "title": "Why does the pod restart?", "topic": "Deploy" }),
            &Actor::You,
        );
        assert_eq!((q.short.as_str(), q.status.as_str()), ("N1", "open"));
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
    fn the_assistant_reopening_a_question_keeps_the_answer_and_a_note_becomes_knowledge_only_on_a_yes(
    ) {
        let _g = fresh();
        let ai = Actor::assistant();
        let q = made(
            json!({ "kind": "question", "title": "Which region?" }),
            &Actor::You,
        );
        update(
            &q.short,
            &ch(json!({ "answer": "ap-southeast-1" })),
            &Actor::You,
        )
        .unwrap();
        // "" opens it again; the user's answer stays, as a draft (it used to be wiped)
        let r = update(&q.short, &ch(json!({ "answer": "" })), &ai)
            .unwrap()
            .done()
            .unwrap();
        assert_eq!(
            (r.status.as_str(), r.answer.as_str()),
            ("open", "ap-southeast-1")
        );
        // its own wrong answer, taken back with "": emptied, not kept as a draft
        update(&q.short, &ch(json!({ "answer": "eu-west-1" })), &ai).unwrap();
        let r = update(&q.short, &ch(json!({ "answer": "" })), &ai)
            .unwrap()
            .done()
            .unwrap();
        assert_eq!((r.status.as_str(), r.answer.as_str()), ("open", ""));
        // a question taken back is no answered one, and is found as withdrawn
        let w = made(
            json!({ "kind": "question", "title": "Which zone?" }),
            &Actor::You,
        );
        withdrawn_in_inbox(&w.id).unwrap();
        let by = |status: &str| -> Vec<String> {
            list(&Filter {
                status: status.into(),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .map(|n| n.short)
            .collect()
        };
        assert!(!by("answered").contains(&w.short));
        assert_eq!(by("withdrawn"), std::slice::from_ref(&w.short));
        // a note made knowledge (or a lesson) by a change of kind waits like knowledge added
        let n = made(json!({ "title": "UAT resets every Monday" }), &Actor::You);
        for kind in ["knowledge", "lesson"] {
            let o = update(&n.short, &ch(json!({ "kind": kind })), &ai).unwrap();
            assert!(matches!(o, Outcome::Proposed { .. }), "{kind}: {o:?}");
            assert_eq!(
                get(&n.id).unwrap().unwrap().kind,
                "note",
                "unchanged until approved"
            );
        }
        // its title and text, and a note kept a note, it still writes itself
        let o = update(
            &n.short,
            &ch(json!({ "kind": "note", "body": "at 02:00" })),
            &ai,
        )
        .unwrap();
        assert!(matches!(o, Outcome::Done(_)));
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
        // told exactly as of a number that is not there: neither that it is, nor its id
        let missing = "there is no N99";
        assert_eq!(read_for_assistant("N99").unwrap_err(), missing);
        let hid = format!("there is no {}", secret.short);
        assert_eq!(read_for_assistant(&secret.short).unwrap_err(), hid);
        assert_eq!(counts(None).unwrap()["knowledge"], 1);
        let r = related("payment team callbacks", None, 5).unwrap();
        assert_eq!(r.len(), 1);
        let e = update(
            &secret.short,
            &ch(json!({ "title": "x" })),
            &Actor::assistant(),
        )
        .unwrap_err();
        assert_eq!(e, hid);
        assert!(!e.contains(&secret.id));
        assert_eq!(
            update("N99", &ch(json!({ "title": "x" })), &Actor::assistant()).unwrap_err(),
            missing
        );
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

    // only the newest thousand were looked at, so an older one was added again
    #[test]
    fn a_note_like_a_very_old_one_is_still_found() {
        let _g = fresh();
        made(json!({ "kind": "note", "title": "Deploys go through Argo CD" }), &Actor::You);
        db::with(|c| {
            c.execute(
                "WITH RECURSIVE k(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM k WHERE i < 1100) \
                 INSERT INTO notes (id, ref, kind, title, body, created_by, created_at, updated_at) \
                 SELECT 'n' || i, 1000 + i, 'note', 'subject ' || i, '', 'you', '2026', '2026' FROM k",
                [],
            )
        })
        .unwrap();
        let ch: Change = serde_json::from_value(
            json!({ "kind": "note", "title": "deploys go through argo-cd." }),
        )
        .unwrap();
        let e = create_as(&ch, &Actor::assistant(), false).unwrap_err();
        assert!(e.contains("is there already"), "{e}");
    }

    // a session's first briefing asks for these: with a thousand notes it took minutes
    #[test]
    fn a_thousand_long_notes_are_compared_in_no_time() {
        let _g = fresh();
        let one = made(json!({ "kind": "note", "title": "x" }), &Actor::You);
        let words = |i: usize| (0..120).map(move |w| format!("w{} ", (i * 7919 + w * w) % 5000));
        let mut notes: Vec<Note> = (0..1000)
            .map(|i| Note {
                title: format!("subject {i} a{} b{}", i * 3, i * 5),
                body: words(i).collect(),
                ..one.clone()
            })
            .collect();
        notes[900].body = notes[3].body.to_uppercase();
        let started = std::time::Instant::now();
        let groups = same_notes(&notes);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0][1].title, notes[900].title);
        // well under this; minutes when the texts are taken apart for each pair
        assert!(started.elapsed().as_secs() < 15, "{:?}", started.elapsed());
    }

    // twenty notes named alike were 190 pairs to set aside one by one
    #[test]
    fn notes_alike_come_as_one_group_not_every_pair() {
        let _g = fresh();
        for i in 1..=20 {
            made(
                json!({ "kind": "knowledge", "title": format!("Retry policy of service {i}") }),
                &Actor::You,
            );
        }
        let groups = duplicates(false).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].len(), 20);
        assert_eq!(
            groups[0][0].title, "Retry policy of service 1",
            "oldest first"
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
        let groups = duplicates(false).unwrap();
        assert_eq!(groups.len(), 1, "of one kind only");
        assert_eq!(groups[0].len(), 2);
        let (kept, _) = merge(std::slice::from_ref(&a.short), &b.short).unwrap();
        assert_eq!(kept.id, b.id);
        assert_eq!(
            kept.body,
            "**Back up the DB before a migration**\nlost a table once"
        );
        assert_eq!(kept.topic.as_deref(), Some("UAT"), "the topic carried over");
        assert!(get(&a.id).unwrap().is_none());
        assert!(duplicates(false).unwrap().is_empty());
        assert!(merge(std::slice::from_ref(&b.short), &b.short).is_err());
        assert!(merge(&[], &b.short).is_err());
        // two lessons: their counts add up
        let l = made(
            json!({ "kind": "lesson", "title": "Read the events first" }),
            &Actor::You,
        );
        db::with(|c| c.execute("INSERT INTO notes (id, ref, kind, title, recurrences, created_by, created_at, updated_at) VALUES ('l2', 99, 'lesson', 'Read the events before restarting', 2, 'you', ?1, ?1)", [now()])).unwrap();
        let (kept, m) = merge(&["N99".to_string()], &l.short).unwrap();
        assert_eq!(kept.recurrences, 3);
        // taken back: the count it brought goes with it
        unmerge(&m).unwrap();
        assert_eq!(get(&l.id).unwrap().unwrap().recurrences, 1);
        assert_eq!(get("l2").unwrap().unwrap().recurrences, 2);
    }

    // one click merged and deleted a whole group with no way back
    #[test]
    fn only_the_notes_chosen_are_merged_and_a_merge_can_be_taken_back() {
        let _g = fresh();
        let a = made(
            json!({ "kind": "knowledge", "title": "Read the pod events first", "body": "OOMKilled shows there", "topic": "UAT", "hidden": true }),
            &Actor::You,
        );
        let b = made(
            json!({ "kind": "knowledge", "title": "Read the pod events first!", "body": "" }),
            &Actor::You,
        );
        let c = made(
            json!({ "kind": "knowledge", "title": "Read the pod events first, always", "body": "before a restart" }),
            &Actor::You,
        );
        assert_eq!(duplicates(false).unwrap()[0].len(), 3);
        // the user picks two of the three
        let (kept, merge_id) = merge(std::slice::from_ref(&a.short), &c.short).unwrap();
        assert_eq!(
            kept.body,
            "before a restart\n\n**Read the pod events first**\nOOMKilled shows there"
        );
        assert_eq!(kept.topic.as_deref(), Some("UAT"));
        assert!(kept.hidden);
        assert!(get(&b.id).unwrap().is_some(), "not chosen: kept as it is");
        assert!(get(&a.id).unwrap().is_none());
        let listed = merges(10).unwrap();
        assert_eq!(listed[0].id, merge_id);
        assert_eq!(listed[0].into.short, c.short);
        assert_eq!(listed[0].notes[0].short, a.short);
        // taken back: the note as it was, the kept one as it was
        let back = unmerge(&merge_id).unwrap();
        assert!(back.whole);
        assert_eq!(back.restored, vec![get(&a.id).unwrap().unwrap()]);
        let a2 = get(&a.id).unwrap().unwrap();
        assert_eq!(
            (
                a2.short.as_str(),
                a2.body.as_str(),
                a2.created_at.as_str(),
                a2.hidden
            ),
            (
                a.short.as_str(),
                a.body.as_str(),
                a.created_at.as_str(),
                true
            )
        );
        assert_eq!(a2.topic.as_deref(), Some("UAT"));
        let c2 = get(&c.id).unwrap().unwrap();
        assert_eq!(
            (
                c2.body.as_str(),
                c2.recurrences,
                c2.topic.clone(),
                c2.hidden
            ),
            ("before a restart", 1, None, false)
        );
        assert!(merges(10).unwrap().is_empty());
        assert!(unmerge(&merge_id).is_err(), "taken back once");
        // the kept note changed after the merge: only the merged text comes out of it
        let (_, m2) = merge(&[b.short.clone(), a.short.clone()], &c.short).unwrap();
        update(
            &c.id,
            &ch(json!({ "title": "Read the pod events before restarting" })),
            &Actor::You,
        )
        .unwrap();
        let mut now_body = get(&c.id).unwrap().unwrap().body;
        now_body.push_str("\n\nadded later");
        update(&c.id, &ch(json!({ "body": now_body })), &Actor::You).unwrap();
        let back = unmerge(&m2).unwrap();
        assert!(back.whole);
        assert_eq!(back.restored.len(), 2);
        assert_eq!(
            get(&c.id).unwrap().unwrap().body,
            "before a restart\n\nadded later"
        );
        // the merged text edited away: the notes come back, and it is said that the text stays
        let (_, m3) = merge(std::slice::from_ref(&b.short), &a.short).unwrap();
        let (_, m4) = merge(std::slice::from_ref(&a.short), &c.short).unwrap();
        let back = unmerge(&m3).unwrap();
        assert!(!back.whole, "its note went on into another");
        assert!(back.into.is_none());
        assert!(get(&b.id).unwrap().is_some());
        update(&c.id, &ch(json!({ "body": "rewritten" })), &Actor::You).unwrap();
        let back = unmerge(&m4).unwrap();
        assert!(!back.whole);
        assert_eq!(get(&c.id).unwrap().unwrap().body, "rewritten");
        assert!(get(&a.id).unwrap().is_some());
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
