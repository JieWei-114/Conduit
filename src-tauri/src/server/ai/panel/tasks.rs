//! Tasks: work items by topic, with a status, priority, due date, steps, links and how each was
//! resolved. The user changes anything; the assistant changes a task only while that task lets it
//! ("AI may edit"), and never reopens one, or rewrites a resolution, the user closed: such a change
//! becomes a proposal in the inbox. Every change is kept in the task's history, which the user
//! sees and may delete; the assistant never reads it.

use axum::{
    extract::{Path, Query},
    routing, Json, Router,
};
use once_cell::sync::Lazy;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::db::{self, new_id, now};
use super::{changed, inbox, Actor};
use crate::server::answer;

const STATUSES: &[&str] = &["open", "in_progress", "blocked", "done", "wont_do"];
const MAX_TITLE: usize = 300;
const MAX_DETAILS: usize = 20_000;
const MAX_TEXT: usize = 2_000;
const MAX_TAGS: usize = 10;
const MAX_TAG: usize = 40;
const MAX_STEPS: usize = 100;
const MAX_LINKS: usize = 20;
/// The most tasks kept, so a client stuck in a loop cannot grow the store without bound.
const MAX_TASKS: i64 = 10_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    #[serde(default)]
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    #[serde(default)]
    pub id: String,
    /// What it points at: `http` (a saved request), `logs`, `deploy`, `url`, …
    pub kind: String,
    #[serde(rename = "ref")]
    pub target: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    /// Its short number, `T12`: what the user calls it
    #[serde(rename = "ref")]
    pub short: String,
    pub title: String,
    pub details: String,
    pub status: String,
    pub blocked_reason: String,
    pub topic: Option<String>,
    /// The task it is part of, by number (T12): a sub-task
    pub parent: Option<String>,
    /// Its sub-tasks still open, and all of them
    pub sub_open: i64,
    pub sub_total: i64,
    pub priority: i64,
    pub due: Option<String>,
    pub resolution: String,
    pub resolution_by: Option<String>,
    /// Where it stands, for whoever picks it up next: done, the next step, files, branch
    pub handoff: String,
    pub handoff_at: Option<String>,
    pub handoff_by: Option<String>,
    /// The latest lines of its handoff log, newest first: what writers appended (`handoffAdd`)
    /// and what Conduit noted itself when a session was cut off, compacted or ended
    pub handoff_log: Vec<HandoffEntry>,
    /// How many lines the log holds in all
    pub handoff_lines: i64,
    /// The next step: from the lines appended since the whole handoff was written, else from it
    pub next: Option<String>,
    /// When the whole handoff was last written (the log's lines are newer or older than it)
    #[serde(skip)]
    pub handoff_set_at: Option<String>,
    /// Not asked about until this day (YYYY-MM-DD): "still on it"
    pub snooze_until: Option<String>,
    pub ai_may_edit: bool,
    pub tags: Vec<String>,
    pub steps: Vec<Step>,
    pub links: Vec<Link>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub closed_by: Option<String>,
}

/// A change: each field given is applied, each left out kept. `due: null` clears the date.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Change {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    /// A topic's name; a new name makes the topic; empty: no topic.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// The task it is part of (T12 or its id), which it then shares the topic of; empty: a task
    /// of its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub due: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    /// Where it stands now (replaces what was there).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<String>,
    /// A dated line added to its handoff log, beside the whole text: several writers each add
    /// theirs, none overwrites another's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff_add: Option<String>,
    /// Not asked about until this day (YYYY-MM-DD); null: asked about again when it needs it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "double_option"
    )]
    pub snooze_until: Option<Option<String>>,
    /// The user's alone to change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_may_edit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<Step>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<Link>>,
}

/// `Option<Option<T>>` from JSON: absent is `None`, `null` is `Some(None)`.
pub(crate) mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Ok(Some(Option::deserialize(d)?))
    }
    pub fn serialize<S: Serializer, T: Serialize>(
        v: &Option<Option<T>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }
}

/// What a change by the assistant came to: done, or waiting in the inbox as a proposal.
// made once per change and matched at once: not worth a box
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done(Task),
    Proposed { inbox_id: String, why: String },
}

// ---------- the handoff log ----------

/// One line of a task's handoff log.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HandoffEntry {
    pub id: i64,
    pub at: String,
    /// `you`, `assistant`, or `conduit` (a line Conduit noted itself)
    pub by: String,
    /// The session's project or client as it was then (`claude_code`, `Claude Code`)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub who: Option<String>,
    /// `note` (written), `interrupted`, `compact`, `cleared` or `ended` (noted by Conduit)
    pub kind: String,
    pub text: String,
}

/// How many of its latest lines a task carries (the rest: `handoff_lines` says how many).
pub const HANDOFF_SHOWN: usize = 5;

/// How many lines a task's log keeps: a long-running task does not grow without end.
const HANDOFF_KEPT: i64 = 100;

/// The latest `n` lines of task `id`'s log, newest first, and how many it holds.
pub fn handoff_log_in(
    c: &Connection,
    id: &str,
    n: usize,
) -> rusqlite::Result<(Vec<HandoffEntry>, i64)> {
    let total: i64 = c
        .prepare_cached("SELECT count(*) FROM task_handoffs WHERE task_id = ?1")?
        .query_row([id], |r| r.get(0))?;
    if total == 0 {
        return Ok((vec![], 0));
    }
    let rows = c
        .prepare_cached(
            "SELECT id, at, by, who, kind, text FROM task_handoffs WHERE task_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?
        .query_map(params![id, n as i64], |r| {
            Ok(HandoffEntry {
                id: r.get(0)?,
                at: r.get(1)?,
                by: r.get(2)?,
                who: r.get(3)?,
                kind: r.get(4)?,
                text: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((rows, total))
}

/// The latest `n` lines of a task's log (T12 or its id), newest first, and how many it holds.
pub fn handoff_log(id: &str, n: usize) -> Result<(Vec<HandoffEntry>, i64), String> {
    let id = &db::canon("tasks", 'T', id)?;
    db::with(|c| handoff_log_in(c, id, n))
}

/// Add a line to task `id`'s log in one statement (no read before the write, so two writers at
/// once both land), dropping the oldest past [`HANDOFF_KEPT`]. A line someone wrote (`note`)
/// counts as the handoff being brought up to date; one Conduit noted does not, so a task left
/// alone is still raised as having a stale handoff.
pub(crate) fn add_handoff_in(
    c: &Connection,
    id: &str,
    kind: &str,
    text: &str,
    by: &str,
    session: Option<&str>,
) -> rusqlite::Result<i64> {
    let at = now();
    // what the session goes by, kept with the line: the session may be deleted later
    let who: Option<String> = match session {
        Some(s) => c
            .query_row(
                "SELECT coalesce(nullif(project, ''), client) FROM sessions WHERE id = ?1",
                [s],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .map(|w| super::sessions::client_name(&w).to_string())
            .filter(|w| !w.is_empty()),
        None => None,
    };
    c.execute(
        "INSERT INTO task_handoffs (task_id, at, by, who, kind, text, session_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, at, by, who, kind, text.trim(), session],
    )?;
    let line = c.last_insert_rowid();
    c.execute(
        "DELETE FROM task_handoffs WHERE task_id = ?1 AND id <= (SELECT id FROM task_handoffs WHERE task_id = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![id, HANDOFF_KEPT],
    )?;
    if kind == "note" {
        c.execute(
            "UPDATE tasks SET handoff_at = ?1, handoff_by = ?2 WHERE id = ?3",
            params![at, by, id],
        )?;
    }
    Ok(line)
}

/// Add a line Conduit noted itself (`kind`: interrupted, compact, cleared, ended) to task `id`.
pub(crate) fn note_handoff_in(
    c: &Connection,
    id: &str,
    kind: &str,
    text: &str,
    session: Option<&str>,
) -> rusqlite::Result<()> {
    add_handoff_in(c, id, kind, text, "conduit", session).map(|_| ())
}

/// What a handoff says comes next: the rest of its first line with a "Next:" (or 下一步：) at its
/// start or after a sentence ("Done: the schema. Next: run it"), without the label.
fn labelled_next(handoff: &str) -> Option<String> {
    static LABEL: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)(?:^|[\s.;,。；，])(?:next(?:\s+step)?|下一步)\s*[:：]\s*")
            .expect("compiles")
    });
    handoff.lines().map(bare_line).find_map(|l| {
        let m = LABEL.find(&l)?;
        let step = l[m.end()..].trim();
        (!step.is_empty()).then(|| super::clip(step, 160))
    })
}

/// A handoff line without its Markdown dress (a bullet, a heading's #, bold).
fn bare_line(l: &str) -> String {
    l.trim()
        .trim_start_matches(['#', '-', '*', '>', ' '])
        .replace("**", "")
}

/// The next step a handoff names: its line saying "Next" (or 下一步), else its first line.
pub fn next_step(handoff: &str) -> Option<String> {
    labelled_next(handoff).or_else(|| {
        handoff
            .lines()
            .map(bare_line)
            .find(|l| !l.trim().is_empty())
            .map(|l| super::clip(&l, 160))
    })
}

/// The next step of a task: a "Next" in the lines written since its whole handoff (newest
/// first), else its whole handoff's, else the newest such line's first line.
fn next_of(handoff: &str, set_at: Option<&str>, log: &[HandoffEntry]) -> Option<String> {
    let newer: Vec<&HandoffEntry> = log
        .iter()
        .filter(|e| e.kind == "note" && set_at.is_none_or(|s| e.at.as_str() > s))
        .collect();
    newer
        .iter()
        .find_map(|e| labelled_next(&e.text))
        .or_else(|| next_step(handoff))
        .or_else(|| newer.first().and_then(|e| next_step(&e.text)))
}

// ---------- reading ----------

fn task_from_row(c: &Connection, r: &rusqlite::Row) -> rusqlite::Result<Task> {
    let id: String = r.get("id")?;
    let topic_id: Option<String> = r.get("topic_id")?;
    let topic = match topic_id {
        Some(t) => c
            .query_row("SELECT name FROM topics WHERE id = ?1", [t], |x| x.get(0))
            .optional()?,
        None => None,
    };
    let mut tags = c.prepare_cached("SELECT tag FROM task_tags WHERE task_id = ?1 ORDER BY tag")?;
    let tags = tags
        .query_map([&id], |x| x.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let mut steps =
        c.prepare_cached("SELECT id, text, done FROM task_steps WHERE task_id = ?1 ORDER BY pos")?;
    let steps = steps
        .query_map([&id], |x| {
            Ok(Step {
                id: x.get(0)?,
                text: x.get(1)?,
                done: x.get::<_, i64>(2)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut links = c.prepare_cached(
        "SELECT id, kind, ref, label FROM task_links WHERE task_id = ?1 ORDER BY rowid",
    )?;
    let links = links
        .query_map([&id], |x| {
            Ok(Link {
                id: x.get(0)?,
                kind: x.get(1)?,
                target: x.get(2)?,
                label: x.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let parent_id: Option<String> = r.get("parent_id")?;
    let parent = match parent_id {
        Some(p) => c
            .query_row("SELECT ref FROM tasks WHERE id = ?1", [p], |x| {
                x.get::<_, Option<i64>>(0)
            })
            .optional()?
            .map(|n| format!("T{}", n.unwrap_or(0))),
        None => None,
    };
    let (sub_total, sub_open): (i64, i64) = c
        .prepare_cached("SELECT count(*), coalesce(sum(status NOT IN ('done','wont_do')), 0) FROM tasks WHERE parent_id = ?1")?
        .query_row([&id], |x| Ok((x.get(0)?, x.get(1)?)))?;
    let handoff: String = r.get("handoff")?;
    let handoff_set_at: Option<String> = r.get("handoff_set_at")?;
    let (handoff_log, handoff_lines) = handoff_log_in(c, &id, HANDOFF_SHOWN)?;
    let next = next_of(&handoff, handoff_set_at.as_deref(), &handoff_log);
    Ok(Task {
        short: format!("T{}", r.get::<_, Option<i64>>("ref")?.unwrap_or(0)),
        id,
        title: r.get("title")?,
        details: r.get("details")?,
        status: r.get("status")?,
        blocked_reason: r.get("blocked_reason")?,
        topic,
        parent,
        sub_open,
        sub_total,
        priority: r.get("priority")?,
        due: r.get("due")?,
        resolution: r.get("resolution")?,
        resolution_by: r.get("resolution_by")?,
        handoff,
        handoff_at: r.get("handoff_at")?,
        handoff_by: r.get("handoff_by")?,
        handoff_log,
        handoff_lines,
        next,
        handoff_set_at,
        snooze_until: r.get("snooze_until")?,
        ai_may_edit: r.get::<_, i64>("ai_may_edit")? != 0,
        tags,
        steps,
        links,
        created_by: r.get("created_by")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        closed_at: r.get("closed_at")?,
        closed_by: r.get("closed_by")?,
    })
}

pub fn get_in(c: &Connection, id: &str) -> rusqlite::Result<Option<Task>> {
    let mut st = c.prepare_cached("SELECT * FROM tasks WHERE id = ?1")?;
    let mut rows = st.query([id])?;
    match rows.next()? {
        Some(r) => Ok(Some(task_from_row(c, r)?)),
        None => Ok(None),
    }
}

pub fn get(id: &str) -> Result<Option<Task>, String> {
    // T12 as the user (and the assistant) says it
    let id = &db::canon("tasks", 'T', id)?;
    db::with(|c| get_in(c, id))
}

/// Which tasks to list.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    /// Comma-separated statuses; empty: all.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub tag: String,
    /// Words to find in the title, details or resolution.
    #[serde(default)]
    pub q: String,
    /// Only the sub-tasks of this task (its id).
    #[serde(default)]
    pub parent: String,
    pub limit: Option<usize>,
}

/// Words as an FTS5 query: each a quoted prefix, all required. Quoting means nothing the user
/// types is read as FTS5 syntax. A word with Chinese, Japanese or Korean in it is left to
/// [`cjk_words`]: FTS5 reads a whole CJK run as one word, so only its start could be found.
pub fn fts_query(words: &str) -> Option<String> {
    let parts: Vec<String> = words
        .split_whitespace()
        // a word with no letter or digit (a dash between words) matches nothing: left out
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .filter(|w| !w.chars().any(super::alike::is_cjk))
        .map(|w| w.replace('"', "\"\""))
        .map(|w| format!("\"{w}\"*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// The words of a search with Chinese, Japanese or Korean in them, lower-cased in every script:
/// each is looked for as a substring of the text (`支付` finds `检查支付回调`), all required. The
/// punctuation in such a word parts it, as a space would (`“支付”` is `支付`, `支付，回调` is `支付`
/// and `回调`): written without spaces, CJK text puts its punctuation where Latin puts a space. A
/// plain scan rather than a custom index, so the store needs nothing only Conduit has (see
/// migration 15).
pub fn cjk_words(words: &str) -> Vec<String> {
    words
        .split_whitespace()
        .filter(|w| w.chars().any(super::alike::is_cjk))
        .flat_map(|w| w.split(|c: char| !c.is_alphanumeric()))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The SQL that requires each of [`cjk_words`] in one of `columns` (one `?` per word), and its
/// arguments: the columns joined with a line break, so a word is never found across two of them.
pub fn cjk_filter(words: &str, columns: &[&str]) -> Option<(String, Vec<String>)> {
    let words = cjk_words(words);
    if words.is_empty() {
        return None;
    }
    let text = columns
        .iter()
        .map(|c| format!("coalesce({c}, '')"))
        .collect::<Vec<_>>()
        .join(" || char(10) || ");
    // a word with no letter that has a case (Chinese alone) is looked for as it is: folding
    // every row's text costs most of the scan, and only Latin, Greek, full-width letters need it
    let cond = words
        .iter()
        .map(|w| {
            if w.chars().any(|c| c.is_lowercase() || c.is_uppercase()) {
                format!("instr(conduit_fold({text}), ?) > 0")
            } else {
                format!("instr({text}, ?) > 0")
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    Some((cond, words))
}

/// Tasks, most urgent first: open work by priority and due date, then the rest by last change.
pub fn list(f: &Filter) -> Result<Vec<Task>, String> {
    list_counted(f).map(|(tasks, _)| tasks)
}

/// [`list`], and how many tasks the filter matches in all, so a list cut at its limit can say so.
pub fn list_counted(f: &Filter) -> Result<(Vec<Task>, usize), String> {
    db::with(|c| {
        let mut sql = String::from("SELECT t.id FROM tasks t");
        let mut args: Vec<rusqlite::types::Value> = vec![];
        let mut wh: Vec<String> = vec![];
        if let Some(q) = fts_query(&f.q) {
            sql.push_str(" JOIN tasks_fts ON tasks_fts.rowid = t.rowid");
            wh.push("tasks_fts MATCH ?".into());
            args.push(q.into());
        }
        if let Some((cond, words)) = cjk_filter(&f.q, &["t.title", "t.details", "t.resolution"]) {
            wh.push(cond);
            args.extend(words.into_iter().map(Into::into));
        }
        let statuses: Vec<&str> = f
            .status
            .split(',')
            .map(str::trim)
            .filter(|s| STATUSES.contains(s))
            .collect();
        if !statuses.is_empty() {
            wh.push(format!(
                "t.status IN ({})",
                vec!["?"; statuses.len()].join(",")
            ));
            args.extend(
                statuses
                    .iter()
                    .map(|s| rusqlite::types::Value::from(s.to_string())),
            );
        }
        if !f.topic.trim().is_empty() {
            wh.push("t.topic_id = (SELECT id FROM topics WHERE name = ? COLLATE NOCASE)".into());
            args.push(f.topic.trim().to_string().into());
        }
        if !f.tag.trim().is_empty() {
            wh.push(
                "EXISTS (SELECT 1 FROM task_tags g WHERE g.task_id = t.id AND g.tag = ?)".into(),
            );
            args.push(f.tag.trim().to_string().into());
        }
        if !f.parent.trim().is_empty() {
            wh.push("t.parent_id = ?".into());
            args.push(f.parent.trim().to_string().into());
        }
        if !wh.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&wh.join(" AND "));
        }
        // a place that holds while the work goes on: open work by priority, then due date, then
        // the order it was added (T12 before T13), so editing a task does not move it; closed
        // work after it, the latest closed first
        sql.push_str(
            " ORDER BY CASE WHEN t.status IN ('done','wont_do') THEN 1 ELSE 0 END, \
             CASE WHEN t.status IN ('done','wont_do') THEN NULL ELSE t.priority END DESC, \
             CASE WHEN t.status IN ('done','wont_do') OR t.due IS NULL THEN 1 ELSE 0 END, t.due, \
             CASE WHEN t.status IN ('done','wont_do') THEN t.closed_at END DESC, t.ref",
        );
        // every match's id is counted (cheap); only those within the limit are read whole
        let mut st = c.prepare(&sql)?;
        let ids: Vec<String> = st
            .query_map(rusqlite::params_from_iter(args), |r| r.get("id"))?
            .collect::<rusqlite::Result<_>>()?;
        let total = ids.len();
        let tasks = ids
            .iter()
            .take(f.limit.unwrap_or(1000).min(5000))
            .filter_map(|id| get_in(c, id).transpose())
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((tasks, total))
    })
}

pub fn topics() -> Result<Vec<Value>, String> {
    db::with(|c| {
        let mut st = c.prepare(
            "SELECT p.name, \
                    (SELECT count(*) FROM tasks t WHERE t.topic_id = p.id AND t.status NOT IN ('done','wont_do')), \
                    (SELECT count(*) FROM tasks t WHERE t.topic_id = p.id), \
                    (SELECT count(*) FROM notes n WHERE n.topic_id = p.id AND n.kind IN ('knowledge', 'lesson')), \
                    (SELECT count(*) FROM notes n WHERE n.topic_id = p.id AND n.kind IN ('question', 'note')), \
                    (SELECT count(*) FROM summaries s WHERE s.scope = 'topic' AND s.scope_ref = p.id) \
             FROM topics p ORDER BY p.name COLLATE NOCASE",
        )?;
        // what each holds besides tasks, so one with notes only reads as such
        let rows = st
            .query_map([], |r| Ok(json!({ "name": r.get::<_, String>(0)?, "open": r.get::<_, i64>(1)?, "total": r.get::<_, i64>(2)?, "knowledge": r.get::<_, i64>(3)?, "notes": r.get::<_, i64>(4)?, "summaries": r.get::<_, i64>(5)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn history(id: &str) -> Result<Vec<Value>, String> {
    // T12 as the user (and the assistant) says it
    let id = &db::canon("tasks", 'T', id)?;
    db::with(|c| {
        let mut st = c.prepare("SELECT id, at, by, field, before, after FROM task_history WHERE task_id = ?1 ORDER BY id DESC")?;
        let rows = st
            .query_map([id], |r| {
                Ok(json!({
                    "id": r.get::<_, i64>(0)?, "at": r.get::<_, String>(1)?, "by": r.get::<_, String>(2)?,
                    "field": r.get::<_, String>(3)?, "before": r.get::<_, Option<String>>(4)?, "after": r.get::<_, Option<String>>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

// ---------- checking a change ----------

fn clean_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = vec![];
    for t in tags {
        let t = t.trim().trim_start_matches('#').to_lowercase();
        if t.is_empty() {
            continue;
        }
        if t.chars().count() > MAX_TAG {
            return Err(format!("a tag is at most {MAX_TAG} characters"));
        }
        if !out.contains(&t) {
            out.push(t);
        }
    }
    if out.len() > MAX_TAGS {
        return Err(format!("at most {MAX_TAGS} tags"));
    }
    Ok(out)
}

/// `ch` with an empty date read as no date: `due: ""` clears the due date as `null` does (a
/// cleared date field sends either), and so does `snoozeUntil: ""`.
fn cleared(ch: &Change) -> Change {
    let none_if_empty = |d: &Option<Option<String>>| match d {
        Some(Some(s)) if s.trim().is_empty() => Some(None),
        Some(Some(s)) => Some(Some(s.trim().to_string())),
        other => other.clone(),
    };
    Change {
        due: none_if_empty(&ch.due),
        snooze_until: none_if_empty(&ch.snooze_until),
        ..ch.clone()
    }
}

fn check(ch: &Change) -> Result<(), String> {
    let long = |v: &Option<String>, max: usize, what: &str| match v {
        Some(s) if s.chars().count() > max => Err(format!("{what} is at most {max} characters")),
        _ => Ok(()),
    };
    long(&ch.title, MAX_TITLE, "the title")?;
    long(&ch.details, MAX_DETAILS, "the details")?;
    long(&ch.resolution, MAX_DETAILS, "the resolution")?;
    long(&ch.blocked_reason, MAX_TEXT, "the reason it is blocked")?;
    long(&ch.handoff, MAX_DETAILS, "the handoff")?;
    long(&ch.handoff_add, MAX_TEXT, "a handoff line")?;
    long(&ch.topic, 80, "a topic's name")?;
    if ch.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return Err("a task needs a title".into());
    }
    if let Some(s) = &ch.status {
        if !STATUSES.contains(&s.as_str()) {
            return Err(format!("status is one of {}", STATUSES.join(", ")));
        }
    }
    if ch.priority.is_some_and(|p| !(0..=4).contains(&p)) {
        return Err("priority is 0 (none) to 4 (urgent)".into());
    }
    if let Some(Some(d)) = &ch.due {
        if chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err() {
            return Err("a due date is written YYYY-MM-DD".into());
        }
    }
    if let Some(Some(d)) = &ch.snooze_until {
        if chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err() {
            return Err("a snooze is until a day written YYYY-MM-DD".into());
        }
        // a day gone by would put nothing off: said, not kept as if it did
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        if d.as_str() < today.as_str() {
            return Err(format!(
                "a snooze is until today ({today}) or a later day, not one gone by"
            ));
        }
    }
    if let Some(t) = &ch.tags {
        clean_tags(t)?;
    }
    if ch.steps.as_ref().is_some_and(|s| {
        s.len() > MAX_STEPS
            || s.iter()
                .any(|x| x.text.trim().is_empty() || x.text.chars().count() > MAX_TEXT)
    }) {
        return Err(format!(
            "at most {MAX_STEPS} steps, each of 1 to {MAX_TEXT} characters"
        ));
    }
    if ch.links.as_ref().is_some_and(|l| {
        l.len() > MAX_LINKS
            || l.iter().any(|x| {
                x.target.trim().is_empty()
                    || x.target.chars().count() > MAX_TEXT
                    || x.kind.trim().is_empty()
                    || x.kind.chars().count() > 40
                    || x.label.chars().count() > 200
            })
    }) {
        return Err(format!(
            "at most {MAX_LINKS} links, each with a kind (up to 40 characters), a target (up to {MAX_TEXT}) and a label of up to 200"
        ));
    }
    Ok(())
}

/// Every text of a change, for the secret check: what the assistant writes into a task is shown
/// in Tasks and read by every later session.
fn texts(ch: &Change) -> Vec<&str> {
    let mut out: Vec<&str> = [
        &ch.title,
        &ch.details,
        &ch.blocked_reason,
        &ch.resolution,
        &ch.handoff,
        &ch.handoff_add,
    ]
    .into_iter()
    .flatten()
    .map(String::as_str)
    .collect();
    out.extend(ch.tags.iter().flatten().map(String::as_str));
    out.extend(ch.steps.iter().flatten().map(|s| s.text.as_str()));
    out.extend(
        ch.links
            .iter()
            .flatten()
            .flat_map(|l| [l.target.as_str(), l.label.as_str()]),
    );
    out
}

/// Whether the user did it: themselves, or by approving the assistant's proposal.
fn by_user(who: &Option<String>) -> bool {
    who.as_deref()
        .is_some_and(|w| w == "you" || w.ends_with("approved by you"))
}

/// Why the assistant may not make this change itself, if it may not.
fn needs_approval(t: &Task, ch: &Change) -> Option<String> {
    // the handoff is the assistant's account of where the work stands: written whatever the
    // task allows, so a session may end at any time
    let only_handoff = Change {
        handoff: None,
        handoff_add: None,
        snooze_until: None,
        ..ch.clone()
    } == Change::default();
    if only_handoff {
        return None;
    }
    if ch.ai_may_edit.is_some() {
        return Some("whether the assistant may edit a task is the user's to set".into());
    }
    if !t.ai_may_edit {
        return Some("the user has not let the assistant edit this task".into());
    }
    // a task the user closed stays as they left it: no field, no reopening, no other way of closing
    let closed = matches!(t.status.as_str(), "done" | "wont_do");
    if closed && by_user(&t.closed_by) {
        return Some("the user closed this task".into());
    }
    if ch.resolution.is_some() && by_user(&t.resolution_by) && !t.resolution.is_empty() {
        return Some("the user wrote this task's resolution".into());
    }
    None
}

// ---------- sub-tasks ----------

/// `ch` with its parent as an id (T12 as the user says it); an empty parent stays empty.
fn with_parent_id(ch: &Change) -> Result<Change, String> {
    match ch.parent.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => Ok(Change {
            parent: Some(db::canon("tasks", 'T', p)?),
            ..ch.clone()
        }),
        _ => Ok(ch.clone()),
    }
}

/// Why `ch` would break the tree, if it would: a task is part of a task of its own (topic, task,
/// sub-task: no deeper), not of itself, and a sub-task is in its parent's topic. `id` None: a
/// task being made.
fn tree_problem(c: &Connection, id: Option<&str>, ch: &Change) -> rusqlite::Result<Option<String>> {
    let me = match id {
        Some(id) => get_in(c, id)?,
        None => None,
    };
    let name = |t: &Option<Task>| {
        t.as_ref()
            .map(|t| t.short.clone())
            .unwrap_or_else(|| "this task".into())
    };
    let same = |a: Option<&str>, b: Option<&str>| {
        a.map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_lowercase)
            == b.map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_lowercase)
    };
    match ch.parent.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => {
            if Some(p) == id {
                return Ok(Some("a task cannot be part of itself".into()));
            }
            let Some(parent) = get_in(c, p)? else {
                return Ok(Some(format!("there is no task {p}")));
            };
            if let Some(gp) = &parent.parent {
                return Ok(Some(format!(
                    "{} is itself part of {gp}: sub-tasks go one level deep (topic, task, sub-task); make it part of {gp}, or use steps",
                    parent.short
                )));
            }
            if me.as_ref().is_some_and(|t| t.sub_total > 0) {
                return Ok(Some(format!(
                    "{} has sub-tasks of its own, so it cannot be one (topic, task, sub-task: no deeper)",
                    name(&me)
                )));
            }
            if ch.topic.is_some() && !same(ch.topic.as_deref(), parent.topic.as_deref()) {
                return Ok(Some(format!(
                    "a sub-task is in its task's topic: leave the topic out ({} is in {})",
                    parent.short,
                    parent.topic.as_deref().unwrap_or("no topic")
                )));
            }
        }
        // its topic changed while it stays part of a task: it goes with its task
        None if ch.topic.is_some() => {
            if let Some(gp) = me.as_ref().and_then(|t| t.parent.clone()) {
                let parent_topic: Option<String> = c
                    .query_row(
                        "SELECT p.name FROM tasks t JOIN tasks pt ON pt.id = t.parent_id LEFT JOIN topics p ON p.id = pt.topic_id WHERE t.id = ?1",
                        [id.unwrap_or_default()],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if !same(ch.topic.as_deref(), parent_topic.as_deref()) {
                    return Ok(Some(format!(
                        "{} is part of {gp} and in its topic: change {gp}'s topic, or make {} a task of its own (parent: \"\")",
                        name(&me),
                        name(&me)
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(None)
}

/// The open sub-tasks of `t` by number, when there are any.
fn open_subtasks(c: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    c.prepare_cached("SELECT ref FROM tasks WHERE parent_id = ?1 AND status NOT IN ('done','wont_do') ORDER BY ref")?
        .query_map([id], |r| Ok(format!("T{}", r.get::<_, Option<i64>>(0)?.unwrap_or(0))))?
        .collect()
}

// ---------- writing ----------

pub(crate) fn topic_id(c: &Connection, name: &str) -> rusqlite::Result<Option<String>> {
    let name = name.trim();
    if name.is_empty() {
        return Ok(None);
    }
    if let Some(id) = c
        .query_row(
            "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
            [name],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(Some(id));
    }
    let id = new_id();
    c.execute(
        "INSERT INTO topics (id, name, created_at) VALUES (?1, ?2, ?3)",
        params![id, name, now()],
    )?;
    changed("topics");
    Ok(Some(id))
}

fn log(
    c: &Connection,
    task: &str,
    by: &str,
    field: &str,
    before: Option<String>,
    after: Option<String>,
) -> rusqlite::Result<()> {
    if before == after {
        return Ok(());
    }
    c.execute(
        "INSERT INTO task_history (task_id, at, by, field, before, after) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![task, now(), by, field, before, after],
    )?;
    Ok(())
}

/// Apply `ch` to task `id` as `by` (already allowed), keeping each field's change in history: many
/// statements, inside the caller's transaction ([`db::begin`]).
fn apply_in(c: &Connection, id: &str, ch: &Change, by: &str) -> rusqlite::Result<Option<Task>> {
    let Some(before) = get_in(c, id)? else {
        return Ok(None);
    };
    let at = now();
    let set_text =
        |col: &str, field: &str, old: &str, new: &Option<String>| -> rusqlite::Result<()> {
            if let Some(v) = new {
                if v != old {
                    c.execute(
                        &format!("UPDATE tasks SET {col} = ?1 WHERE id = ?2"),
                        params![v, id],
                    )?;
                    log(c, id, by, field, Some(old.to_string()), Some(v.clone()))?;
                }
            }
            Ok(())
        };
    set_text(
        "title",
        "title",
        &before.title,
        &ch.title.as_ref().map(|t| t.trim().to_string()),
    )?;
    set_text("details", "details", &before.details, &ch.details)?;
    set_text(
        "blocked_reason",
        "blocked reason",
        &before.blocked_reason,
        &ch.blocked_reason,
    )?;
    if let Some(r) = &ch.resolution {
        if *r != before.resolution {
            c.execute(
                "UPDATE tasks SET resolution = ?1, resolution_by = ?2 WHERE id = ?3",
                params![r, by, id],
            )?;
            log(
                c,
                id,
                by,
                "resolution",
                Some(before.resolution.clone()),
                Some(r.clone()),
            )?;
        }
    }
    if let Some(s) = &ch.status {
        if *s != before.status {
            let closes = matches!(s.as_str(), "done" | "wont_do");
            let was_closed = matches!(before.status.as_str(), "done" | "wont_do");
            if closes && was_closed {
                // done ↔ won't do: still closed when it was; the user moving it makes the close
                // theirs, the assistant moving it does not make it the assistant's
                c.execute(
                    "UPDATE tasks SET status = ?1, closed_by = CASE WHEN ?2 = 'you' THEN 'you' ELSE closed_by END WHERE id = ?3",
                    params![s, by, id],
                )?;
            } else {
                c.execute(
                    "UPDATE tasks SET status = ?1, closed_at = ?2, closed_by = ?3 WHERE id = ?4",
                    params![s, closes.then(|| at.clone()), closes.then_some(by), id],
                )?;
            }
            log(
                c,
                id,
                by,
                "status",
                Some(before.status.clone()),
                Some(s.clone()),
            )?;
        }
    }
    if let Some(p) = &ch.parent {
        let new = Some(p.trim().to_string()).filter(|p| !p.is_empty());
        let old: Option<String> =
            c.query_row("SELECT parent_id FROM tasks WHERE id = ?1", [id], |r| {
                r.get(0)
            })?;
        if new != old {
            c.execute(
                "UPDATE tasks SET parent_id = ?1 WHERE id = ?2",
                params![new, id],
            )?;
            let after = match &new {
                Some(pid) => Some(c.query_row(
                    "SELECT 'T' || coalesce(ref, 0), topic_id FROM tasks WHERE id = ?1",
                    [pid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )?),
                None => None,
            };
            log(
                c,
                id,
                by,
                "part of",
                before.parent.clone(),
                after.as_ref().map(|a| a.0.clone()),
            )?;
            // a sub-task is in its task's topic
            if let Some((_, topic)) = after {
                let mine: Option<String> =
                    c.query_row("SELECT topic_id FROM tasks WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?;
                if topic != mine {
                    c.execute(
                        "UPDATE tasks SET topic_id = ?1 WHERE id = ?2",
                        params![topic, id],
                    )?;
                    let name: Option<String> = match &topic {
                        Some(t) => c
                            .query_row("SELECT name FROM topics WHERE id = ?1", [t], |r| r.get(0))
                            .optional()?,
                        None => None,
                    };
                    log(c, id, by, "topic", before.topic.clone(), name)?;
                }
            }
        }
    }
    // the topic it already has (in any case) is no change
    let same_topic = ch.topic.as_deref().is_some_and(|n| {
        let n = n.trim();
        match &before.topic {
            Some(b) => b.eq_ignore_ascii_case(n),
            None => n.is_empty(),
        }
    });
    if let Some(name) = ch.topic.as_ref().filter(|_| !same_topic) {
        let new = topic_id(c, name)?;
        c.execute(
            "UPDATE tasks SET topic_id = ?1 WHERE id = ?2",
            params![new, id],
        )?;
        let after = (!name.trim().is_empty()).then(|| name.trim().to_string());
        log(c, id, by, "topic", before.topic.clone(), after.clone())?;
        // its sub-tasks go with it
        let subs: Vec<String> = c
            .prepare("SELECT id FROM tasks WHERE parent_id = ?1")?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for s in subs {
            c.execute(
                "UPDATE tasks SET topic_id = ?1 WHERE id = ?2",
                params![new, s],
            )?;
            log(c, &s, by, "topic", before.topic.clone(), after.clone())?;
        }
    }
    if let Some(p) = ch.priority {
        if p != before.priority {
            c.execute(
                "UPDATE tasks SET priority = ?1 WHERE id = ?2",
                params![p, id],
            )?;
            log(
                c,
                id,
                by,
                "priority",
                Some(before.priority.to_string()),
                Some(p.to_string()),
            )?;
        }
    }
    if let Some(d) = &ch.due {
        if *d != before.due {
            c.execute("UPDATE tasks SET due = ?1 WHERE id = ?2", params![d, id])?;
            log(c, id, by, "due", before.due.clone(), d.clone())?;
        }
    }
    if let Some(sn) = &ch.snooze_until {
        c.execute(
            "UPDATE tasks SET snooze_until = ?1 WHERE id = ?2",
            params![sn, id],
        )?;
    }
    // not kept in the history: it is rewritten as the work goes; when and by whom is kept
    if let Some(h) = &ch.handoff {
        if *h != before.handoff {
            c.execute(
                "UPDATE tasks SET handoff = ?1, handoff_at = ?2, handoff_by = ?3, handoff_set_at = ?2 WHERE id = ?4",
                params![h, at, by, id],
            )?;
        }
    }
    // a line of its own beside the whole text, by the session writing it
    if let Some(line) = ch.handoff_add.as_deref().filter(|l| !l.trim().is_empty()) {
        let session = match super::current() {
            Actor::Assistant { session, .. } => session,
            Actor::You => None,
        };
        add_handoff_in(c, id, "note", line, by, session.as_deref())?;
    }
    if let Some(m) = ch.ai_may_edit {
        if m != before.ai_may_edit {
            c.execute(
                "UPDATE tasks SET ai_may_edit = ?1 WHERE id = ?2",
                params![m as i64, id],
            )?;
            log(
                c,
                id,
                by,
                "AI may edit",
                Some(before.ai_may_edit.to_string()),
                Some(m.to_string()),
            )?;
        }
    }
    if let Some(tags) = &ch.tags {
        let tags = clean_tags(tags).unwrap_or_default();
        if tags != before.tags {
            c.execute("DELETE FROM task_tags WHERE task_id = ?1", [id])?;
            for t in &tags {
                c.execute(
                    "INSERT INTO task_tags (task_id, tag) VALUES (?1, ?2)",
                    params![id, t],
                )?;
            }
            log(
                c,
                id,
                by,
                "tags",
                Some(before.tags.join(", ")),
                Some(tags.join(", ")),
            )?;
        }
    }
    if let Some(steps) = &ch.steps {
        c.execute("DELETE FROM task_steps WHERE task_id = ?1", [id])?;
        // a step keeps its id when it is one of this task's, once; any other gets a new one
        let mut ids = before
            .steps
            .iter()
            .map(|s| s.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for (i, s) in steps.iter().enumerate() {
            let sid = if ids.remove(s.id.as_str()) {
                s.id.clone()
            } else {
                new_id()
            };
            c.execute(
                "INSERT INTO task_steps (id, task_id, pos, text, done) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![sid, id, i as i64, s.text.trim(), s.done as i64],
            )?;
        }
        let shown = |v: &[Step]| {
            v.iter()
                .map(|s| format!("[{}] {}", if s.done { "x" } else { " " }, s.text.trim()))
                .collect::<Vec<_>>()
                .join("\n")
        };
        log(
            c,
            id,
            by,
            "steps",
            Some(shown(&before.steps)),
            Some(shown(steps)),
        )?;
    }
    if let Some(links) = &ch.links {
        c.execute("DELETE FROM task_links WHERE task_id = ?1", [id])?;
        let mut ids = before
            .links
            .iter()
            .map(|l| l.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for l in links {
            let lid = if ids.remove(l.id.as_str()) {
                l.id.clone()
            } else {
                new_id()
            };
            c.execute(
                "INSERT INTO task_links (id, task_id, kind, ref, label) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![lid, id, l.kind, l.target, l.label],
            )?;
        }
        let shown = |v: &[Link]| {
            v.iter()
                .map(|l| format!("{}: {}", l.kind, l.target))
                .collect::<Vec<_>>()
                .join("\n")
        };
        log(
            c,
            id,
            by,
            "links",
            Some(shown(&before.links)),
            Some(shown(links)),
        )?;
    }
    c.execute(
        "UPDATE tasks SET updated_at = ?1 WHERE id = ?2",
        params![at, id],
    )?;
    get_in(c, id)
}

/// A new task, as `by`. `ch.title` is needed; the rest as given.
pub fn create(ch: &Change, by: &Actor) -> Result<Task, String> {
    create_as(ch, by, false)
}

/// [`create`], where the assistant's task is first looked for among the open ones of its topic:
/// one like it is to be changed (task_update), not added again, unless `allow_new` says this is
/// a different thing.
pub fn create_as(ch: &Change, by: &Actor, allow_new: bool) -> Result<Task, String> {
    let ch = &cleared(ch);
    check(ch)?;
    super::refuse_secret(texts(ch), by)?;
    let ch = &with_parent_id(ch)?;
    if ch.title.as_deref().map(str::trim).unwrap_or("").is_empty() {
        return Err("a task needs a title".into());
    }
    // a sub-task is in its task's topic
    let parent_topic = match ch.parent.as_deref().filter(|p| !p.trim().is_empty()) {
        Some(p) => get(p)?.and_then(|t| t.topic),
        None => None,
    };
    if !by.is_you() && !allow_new {
        let title = ch.title.as_deref().unwrap_or_default();
        let topic = match &parent_topic {
            Some(t) => Some(t.as_str()),
            None => ch.topic.as_deref().map(str::trim).filter(|t| !t.is_empty()),
        };
        let open = list(&Filter {
            status: "open,in_progress,blocked".into(),
            ..Default::default()
        })?;
        if let Some(t) = open.iter().find(|t| {
            t.topic
                .as_deref()
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_lowercase)
                == topic.map(str::to_lowercase)
                && super::alike::alike(title, &t.title)
        }) {
            return Err(format!(
                "an open task like this is there already: {} \"{}\" ({}). Change that one (task_update with id {}) rather than adding another; if this is a different thing, pass new: true",
                t.short, t.title, t.status, t.short
            ));
        }
    }
    if !by.is_you() && ch.ai_may_edit.is_some() {
        return Err("whether the assistant may edit a task is the user's to set".into());
    }
    if !by.is_you()
        && matches!(ch.status.as_deref(), Some("done" | "wont_do"))
        && ch
            .resolution
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
    {
        return Err(
            "closing a task needs its resolution: how it was solved, or why it will not be done"
                .into(),
        );
    }
    let default_edit =
        super::db::with(|c| setting_bool(c, "tasks.aiMayEditDefault", true)).unwrap_or(true);
    let task = db::with(|c| {
        // its row, its fields and its number: all of it or none
        let tx = db::begin(c)?;
        let c = &*tx;
        if let Some(why) = tree_problem(c, None, ch)? {
            return Ok(Err(why));
        }
        let n: i64 = c.query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?;
        if n >= MAX_TASKS {
            return Ok(Err(format!(
                "the store holds at most {MAX_TASKS} tasks; delete closed ones first"
            )));
        }
        let id = new_id();
        let at = now();
        let short = db::next_ref(c, "task")?;
        c.execute(
            "INSERT INTO tasks (id, title, status, ai_may_edit, created_by, created_at, updated_at, ref) VALUES (?1, ?2, 'open', ?3, ?4, ?5, ?5, ?6)",
            params![id, ch.title.as_deref().unwrap_or_default().trim(), ch.ai_may_edit.unwrap_or(default_edit) as i64, by.word(), at, short],
        )?;
        let rest = Change {
            title: None,
            ai_may_edit: None,
            ..ch.clone()
        };
        let t = apply_in(c, &id, &rest, by.word())?.expect("just made");
        // a new task's history starts at its making, not at each field it was made with
        c.execute("DELETE FROM task_history WHERE task_id = ?1", [&id])?;
        log(c, &id, by.word(), "created", None, Some(t.title.clone()))?;
        tx.commit()?;
        Ok(Ok(t))
    })??;
    changed("tasks");
    Ok(task)
}

/// Change task `id` as `by`: the user's change is made; the assistant's is made when the task
/// lets it, else becomes a proposal the user approves or rejects in the inbox.
pub fn update(id: &str, ch: &Change, by: &Actor) -> Result<Outcome, String> {
    // T12 as the user (and the assistant) says it
    let id = &db::canon("tasks", 'T', id)?;
    let ch = &cleared(ch);
    check(ch)?;
    super::refuse_secret(texts(ch), by)?;
    let ch = &with_parent_id(ch)?;
    // what the task allows is read and acted on under one lock: a lock the user sets meanwhile
    // is not slipped past
    let decided = db::with(|c| {
        let tx = db::begin(c)?;
        let c = &*tx;
        let Some(t) = get_in(c, id)? else {
            return Ok(Err(format!("there is no task {id}")));
        };
        if let Some(why) = tree_problem(c, Some(id), ch)? {
            return Ok(Err(why));
        }
        if !by.is_you() {
            let closing = ch
                .status
                .as_deref()
                .is_some_and(|s| matches!(s, "done" | "wont_do"))
                && !matches!(t.status.as_str(), "done" | "wont_do");
            let resolution = ch.resolution.as_deref().unwrap_or(&t.resolution);
            if closing && resolution.trim().is_empty() {
                return Ok(Err("closing a task needs its resolution: how it was solved, or why it will not be done".into()));
            }
            // blocked says by what, or the user cannot tell what would unblock it
            let reason = ch.blocked_reason.as_deref().unwrap_or(&t.blocked_reason);
            if ch.status.as_deref() == Some("blocked") && reason.trim().is_empty() {
                return Ok(Err(
                    "a blocked task says by what: give blockedReason with the status".into(),
                ));
            }
            // the user is asked in the panel; the assistant closes the parts first
            let open = if closing {
                open_subtasks(c, id)?
            } else {
                vec![]
            };
            if !open.is_empty() {
                return Ok(Err(format!(
                    "{} still has open sub-tasks ({}): close them first, or make them tasks of their own (parent: \"\")",
                    t.short,
                    open.join(", ")
                )));
            }
            if let Some(why) = needs_approval(&t, ch) {
                return Ok(Ok(Err((t, why))));
            }
        }
        let done = apply_in(c, id, ch, by.word())?.expect("read under the same lock");
        tx.commit()?;
        Ok(Ok(Ok(done)))
    })??;
    match decided {
        Ok(done) => {
            changed("tasks");
            Ok(Outcome::Done(done))
        }
        Err((t, why)) => {
            let inbox_id = inbox::propose(
                &format!("Change task: {}", t.title),
                json!({ "type": "task.update", "task": id, "change": ch, "before": t }),
                Some(id),
                by,
            )?;
            Ok(Outcome::Proposed { inbox_id, why })
        }
    }
}

/// Make a change the user approved in the inbox: kept in history as the assistant's, approved.
pub fn apply_approved(id: &str, ch: &Change, and: db::AndThen<Task>) -> Result<Task, String> {
    // T12 as the user (and the assistant) says it
    let id = &db::canon("tasks", 'T', id)?;
    let ch = &cleared(ch);
    check(ch)?;
    let ch = &with_parent_id(ch)?;
    let t = db::with(|c| {
        let tx = db::begin(c)?;
        if let Some(why) = tree_problem(&tx, Some(id), ch)? {
            return Ok(Err(why));
        }
        let Some(t) = apply_in(&tx, id, ch, "assistant, approved by you")? else {
            return Ok(Err(format!("there is no task {id}")));
        };
        if let Err(e) = and(&tx, &t)? {
            return Ok(Err(e));
        }
        tx.commit()?;
        Ok(Ok(t))
    })??;
    changed("tasks");
    Ok(t)
}

/// Delete task `id` into the recycle bin (restorable for 30 days), `reason` and `by` kept with
/// it; its sub-tasks with it (`subtasks`), or else kept as tasks of their own.
pub fn delete(id: &str, subtasks: bool, reason: &str, by: &str) -> Result<(), String> {
    delete_and(id, subtasks, reason, by, &db::no_more)
}

/// [`delete`], and with it what `and` does.
pub fn delete_and(
    id: &str,
    subtasks: bool,
    reason: &str,
    by: &str,
    and: db::AndThen<()>,
) -> Result<(), String> {
    // T12 as the user (and the assistant) says it
    let id = &db::canon("tasks", 'T', id)?;
    db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let Some(t) = get_in(&tx, id)? else {
            return Ok(Err(format!("there is no task {id}")));
        };
        let mut detached = vec![];
        if !subtasks {
            let subs: Vec<String> = tx
                .prepare("SELECT id FROM tasks WHERE parent_id = ?1")?
                .query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for s in subs {
                tx.execute("UPDATE tasks SET parent_id = NULL WHERE id = ?1", [&s])?;
                log(&tx, &s, "you", "part of", Some(t.short.clone()), None)?;
                detached.push(s);
            }
        }
        super::recycle::bin_task_in(&tx, id, subtasks, &detached, reason, by)?;
        if subtasks {
            tx.execute("DELETE FROM tasks WHERE parent_id = ?1", [id])?;
        }
        tx.execute("DELETE FROM tasks WHERE id = ?1", [id])?;
        if let Err(e) = and(&tx, &())? {
            return Ok(Err(e));
        }
        tx.commit()?;
        Ok(Ok(()))
    })??;
    changed("tasks");
    Ok(())
}

/// Delete one history entry, or (`entry` None) all of a task's history.
fn delete_history(task: &str, entry: Option<i64>) -> Result<usize, String> {
    let task = &db::canon("tasks", 'T', task)?;
    let n = db::with(|c| match entry {
        Some(e) => c.execute(
            "DELETE FROM task_history WHERE task_id = ?1 AND id = ?2",
            params![task, e],
        ),
        None => c.execute("DELETE FROM task_history WHERE task_id = ?1", [task]),
    })?;
    changed("tasks");
    Ok(n)
}

/// History older than `days` deleted (the user's "keep N days").
pub fn trim_history(days: i64) -> Result<usize, String> {
    let before = (chrono::Utc::now() - chrono::Duration::days(days.max(1)))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    db::with(|c| c.execute("DELETE FROM task_history WHERE at < ?1", [before]))
}

/// An open task that needs a look, and why: overdue; urgent and untouched for 3 days, or high
/// for 7; in progress with its handoff 7 days old. One the user said they are still on
/// (snoozed) is left alone until that day. Overdue first, then the most urgent; at most `n`.
pub fn attention(n: usize) -> Result<Vec<(Task, String)>, String> {
    let now = chrono::Utc::now();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let ago = |d: i64| {
        (now - chrono::Duration::days(d)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let (three, seven) = (ago(3), ago(7));
    let open = list(&Filter {
        status: "open,in_progress,blocked".into(),
        ..Default::default()
    })?;
    let mut out: Vec<(u8, Task, String)> = open
        .into_iter()
        .filter(|t| t.snooze_until.as_deref().is_none_or(|s| s < today.as_str()))
        .filter_map(|t| {
            let days_since = |at: &str| {
                chrono::DateTime::parse_from_rfc3339(at)
                    .map(|d| (now - d.with_timezone(&chrono::Utc)).num_days())
                    .unwrap_or(0)
            };
            let why = if let Some(d) = t.due.as_deref().filter(|d| *d < today.as_str()) {
                Some((0, format!("overdue since {d}")))
            } else if t.priority >= 4 && t.updated_at < three {
                Some((
                    1,
                    format!("urgent, untouched for {} days", days_since(&t.updated_at)),
                ))
            } else if t.priority == 3 && t.updated_at < seven {
                Some((
                    2,
                    format!(
                        "high priority, untouched for {} days",
                        days_since(&t.updated_at)
                    ),
                ))
            } else if t.status == "in_progress"
                && t.handoff_at.as_deref().unwrap_or(&t.updated_at) < seven.as_str()
            {
                let at = t.handoff_at.clone().unwrap_or_else(|| t.updated_at.clone());
                Some((
                    3,
                    format!(
                        "in progress, where it stands last written {} days ago",
                        days_since(&at)
                    ),
                ))
            } else {
                None
            };
            why.map(|(rank, w)| (rank, t, w))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.priority.cmp(&a.1.priority)));
    Ok(out.into_iter().take(n).map(|(_, t, w)| (t, w)).collect())
}

/// Once a day (from 9 in the morning), when tasks need a look: one notification naming them.
/// Off when the user says so (Rules).
pub fn remind_daily() {
    let now = chrono::Local::now();
    if chrono::Timelike::hour(&now) < 9 {
        return;
    }
    let today = now.format("%Y-%m-%d").to_string();
    let r = db::with(|c| {
        let on = setting_bool(c, "remind.daily", true)?;
        let last: Option<String> = c
            .query_row(
                "SELECT value FROM settings WHERE key = 'remind.lastDay'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(on && last.as_deref() != Some(today.as_str()))
    });
    if !matches!(r, Ok(true)) {
        return;
    }
    let due = attention(50).unwrap_or_default();
    let _ = db::with(|c| {
        c.execute(
            "INSERT INTO settings (key, value) VALUES ('remind.lastDay', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&today],
        )
    });
    if due.is_empty() {
        return;
    }
    let names: Vec<String> = due
        .iter()
        .take(3)
        .map(|(t, _)| format!("{} {}", t.short, t.title))
        .collect();
    let more = if due.len() > 3 {
        format!(" and {} more", due.len() - 3)
    } else {
        String::new()
    };
    crate::server::notify::send(
        &format!(
            "{} task{} need a look",
            due.len(),
            if due.len() == 1 { "" } else { "s" }
        ),
        &format!(
            "{}{more}: going on, close it, or not doing it?",
            names.join("; ")
        ),
    );
}

/// Delete the tasks closed more than `days` days ago: finished work does not pile up in the
/// lists (what is worth keeping from it goes to Notes before it closes). A task still open under
/// one deleted becomes a task of its own.
pub fn trim_closed(days: i64) -> Result<usize, String> {
    let before = (chrono::Utc::now() - chrono::Duration::days(days.max(1)))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let n = db::with(|c| {
        c.execute(
            "DELETE FROM tasks WHERE status IN ('done', 'wont_do') AND closed_at IS NOT NULL AND closed_at < ?1",
            [before],
        )
    })?;
    if n > 0 {
        changed("tasks");
        changed("topics");
    }
    Ok(n)
}

/// What a name taken by another topic answers a rename with: the window then offers to merge.
const TOPIC_TAKEN: &str = "there is a topic named";

/// Rename topic `old` to `new`. `new` naming another topic: refused, unless `merge`, when `old`'s
/// tasks, notes, instructions and agents' links go to it, its summaries too when
/// `keep_summaries` (else they go: they told of `old`, and the newest would read as the merged
/// topic's), and `old` goes.
fn rename_topic(old: &str, new: &str, merge: bool, keep_summaries: bool) -> Result<(), String> {
    let new = new.trim();
    if new.is_empty() || new.chars().count() > 80 {
        return Err("a topic's name is 1 to 80 characters".into());
    }
    db::with(|c| {
        let tx = c.transaction()?;
        let clash: Option<(String, String)> = tx
            .query_row("SELECT id, name FROM topics WHERE name = ?1 COLLATE NOCASE AND name != ?2 COLLATE NOCASE", params![new, old], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        if let Some((into, other)) = clash {
            if !merge {
                return Ok(Err(format!(
                    "{TOPIC_TAKEN} {other} already: merge {old} into it?"
                )));
            }
            let from: Option<String> = tx
                .query_row(
                    "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
                    [old],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(from) = from else {
                return Ok(Err(format!("there is no topic {old}")));
            };
            for sql in [
                "UPDATE tasks SET topic_id = ?1 WHERE topic_id = ?2",
                "UPDATE notes SET topic_id = ?1 WHERE topic_id = ?2",
            ] {
                tx.execute(sql, params![into, from])?;
            }
            if keep_summaries {
                tx.execute(
                    "UPDATE summaries SET scope_ref = ?1 WHERE scope = 'topic' AND scope_ref = ?2",
                    params![into, from],
                )?;
                // one history, numbered in the order it was written, from where it starts (old
                // versions trimmed: still counting past them)
                let first: i64 = tx.query_row(
                    "SELECT coalesce(min(version), 1) FROM summaries WHERE scope = 'topic' AND scope_ref = ?1",
                    [&into],
                    |r| r.get(0),
                )?;
                tx.execute(
                    "UPDATE summaries SET version = ?2 - 1 + (SELECT count(*) FROM summaries s2 WHERE s2.scope = 'topic' AND s2.scope_ref = ?1 AND s2.id <= summaries.id) WHERE scope = 'topic' AND scope_ref = ?1",
                    params![into, first],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM summaries WHERE scope = 'topic' AND scope_ref = ?1",
                    [&from],
                )?;
            }
            // both had instructions: one text, the merged topic's first
            let mine: Option<String> = tx
                .query_row(
                    "SELECT body FROM instructions WHERE scope = 'topic' AND scope_ref = ?1",
                    [&from],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(mine) = mine.filter(|b| !b.trim().is_empty()) {
                tx.execute(
                    "INSERT INTO instructions (scope, scope_ref, body, updated_at) VALUES ('topic', ?1, ?2, ?3) \
                     ON CONFLICT(scope, scope_ref) DO UPDATE SET body = CASE WHEN trim(body) = '' THEN excluded.body ELSE body || char(10) || char(10) || excluded.body END, updated_at = excluded.updated_at",
                    params![into, mine.trim(), now()],
                )?;
            }
            tx.execute(
                "DELETE FROM instructions WHERE scope = 'topic' AND scope_ref = ?1",
                [&from],
            )?;
            tx.execute(
                "UPDATE sessions SET topic = ?1 WHERE topic = ?2 COLLATE NOCASE",
                params![other, old],
            )?;
            rename_in_agents(&tx, "topics", old, Some(&other))?;
            tx.execute("DELETE FROM topics WHERE id = ?1", [&from])?;
            tx.commit()?;
            return Ok(Ok(()));
        }
        let n = tx.execute(
            "UPDATE topics SET name = ?1 WHERE name = ?2 COLLATE NOCASE",
            params![new, old],
        )?;
        if n == 0 {
            return Ok(Err(format!("there is no topic {old}")));
        }
        // agents name the topics they work on: they follow the new name
        rename_in_agents(&tx, "topics", old, Some(new))?;
        tx.commit()?;
        Ok(Ok(()))
    })??;
    for kind in [
        "topics",
        "tasks",
        "notes",
        "rules",
        "summaries",
        "agents",
        "sessions",
    ] {
        changed(kind);
    }
    Ok(())
}

/// A topic's or skill's new name (`None`: it is gone) in the agents that list it (`list`:
/// "topics" or "skills"), so an agent neither keeps a name nothing has nor misses the renamed one.
pub(crate) fn rename_in_agents(
    c: &Connection,
    list: &'static str,
    old: &str,
    new: Option<&str>,
) -> rusqlite::Result<()> {
    let column = list;
    let agents: Vec<(String, String)> = c
        .prepare(&format!("SELECT id, {column} FROM agents"))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, names) in agents {
        let list: Vec<String> = serde_json::from_str(&names).unwrap_or_default();
        if !list.iter().any(|t| t.eq_ignore_ascii_case(old)) {
            continue;
        }
        // merged into a name it lists already: listed once
        let mut seen = std::collections::HashSet::new();
        let list: Vec<String> = list
            .into_iter()
            .filter_map(|t| {
                if t.eq_ignore_ascii_case(old) {
                    new.map(str::to_string)
                } else {
                    Some(t)
                }
            })
            .filter(|t| seen.insert(t.to_lowercase()))
            .collect();
        c.execute(
            &format!("UPDATE agents SET {column} = ?1 WHERE id = ?2"),
            params![serde_json::to_string(&list).unwrap_or_default(), id],
        )?;
    }
    Ok(())
}

/// Delete a topic with what is its own (its instructions and summaries); its tasks and notes
/// stay, with no topic, and agents no longer list it (so a new topic of that name is not taken for it).
pub(crate) fn delete_topic(name: &str) -> Result<(), String> {
    db::with(|c| {
        let tx = c.transaction()?;
        let id: Option<String> = tx
            .query_row(
                "SELECT id FROM topics WHERE name = ?1 COLLATE NOCASE",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(Err(format!("there is no topic {name}")));
        };
        // its notes stay, with no topic (as its tasks do)
        for table in ["instructions", "summaries"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE scope = 'topic' AND scope_ref = ?1"),
                [&id],
            )?;
        }
        // a session named by this topic goes by the next one it worked on, or by its work
        tx.execute(
            "UPDATE sessions SET first_topic_id = (SELECT k.topic_id FROM calls k JOIN topics p ON p.id = k.topic_id WHERE k.session_id = sessions.id AND k.topic_id != ?1 ORDER BY k.id LIMIT 1) WHERE first_topic_id = ?1",
            [&id],
        )?;
        tx.execute(
            "UPDATE sessions SET topic = NULL WHERE topic = ?1 COLLATE NOCASE",
            [name],
        )?;
        tx.execute("DELETE FROM topics WHERE id = ?1", [&id])?;
        rename_in_agents(&tx, "topics", name, None)?;
        tx.commit()?;
        Ok(Ok(()))
    })??;
    for kind in ["topics", "tasks", "notes", "rules", "summaries", "agents"] {
        changed(kind);
    }
    Ok(())
}

pub fn setting_bool(c: &Connection, key: &str, default: bool) -> rusqlite::Result<bool> {
    Ok(
        c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .map(|v| v == "true")
        .unwrap_or(default),
    )
}

// ---------- the old to-do list, once ----------

/// The old `conduit-todo.json`, read into tasks once and renamed `.imported`, so its items
/// (text, done, tags, who made them) carry over. A file that cannot be read is left as it is.
pub fn import_old_list() -> Result<usize, String> {
    import_list_at(&crate::server::settings::data_dir().join("conduit-todo.json"))
}

fn import_list_at(old: &std::path::Path) -> Result<usize, String> {
    if !old.exists() {
        return Ok(0);
    }
    let text = std::fs::read_to_string(old)
        .map_err(|e| format!("{} could not be read ({e})", old.display()))?;
    let items: Vec<Value> = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("items").cloned().or(Some(v)))
        .and_then(|v| v.as_array().cloned())
        .ok_or_else(|| {
            format!(
                "{} is not a to-do list this version can read; left as it is",
                old.display()
            )
        })?;
    let n = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        for it in &items {
            let Some(text) = it["text"].as_str() else {
                continue;
            };
            let id = it["id"].as_str().map(str::to_string).unwrap_or_else(new_id);
            let done = it["done"].as_bool().unwrap_or(false);
            let by = if it["by"] == "claude" {
                "assistant"
            } else {
                "you"
            };
            let created = it["created"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(now);
            let updated = it["updated"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(now);
            let title: String = text
                .lines()
                .next()
                .unwrap_or(text)
                .chars()
                .take(MAX_TITLE)
                .collect();
            let details = if title.len() < text.len() {
                text.to_string()
            } else {
                String::new()
            };
            tx.execute(
                "INSERT OR IGNORE INTO tasks (id, title, details, status, created_by, created_at, updated_at, closed_at, closed_by) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![id, title, details, if done { "done" } else { "open" }, by, created, updated, done.then(|| updated.clone()), done.then_some(by)],
            )?;
            for t in clean_tags(
                &it["tags"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            )
            .unwrap_or_default()
            {
                tx.execute(
                    "INSERT OR IGNORE INTO task_tags (task_id, tag) VALUES (?1, ?2)",
                    params![id, t],
                )?;
            }
            log(&tx, &id, by, "created", None, Some(title))?;
        }
        tx.commit()?;
        Ok(items.len())
    })?;
    let done = old.with_extension("json.imported");
    std::fs::rename(old, &done).map_err(|e| {
        format!(
            "the to-do list was imported, but {} could not be renamed ({e})",
            old.display()
        )
    })?;
    eprintln!(
        "ai panel: {n} to-do items imported into tasks; the old list is kept as {}",
        done.display()
    );
    changed("tasks");
    Ok(n)
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route).post(create_route))
        .route("/topics", routing::get(topics_route))
        .route("/attention", routing::get(attention_route))
        .route("/topics/rename", routing::post(rename_topic_route))
        .route("/topics/delete", routing::post(delete_topic_route))
        .route(
            "/:id",
            routing::get(get_route)
                .patch(update_route)
                .delete(delete_route),
        )
        .route(
            "/:id/history",
            routing::get(history_route).delete(delete_history_route),
        )
        .route("/:id/handoffs", routing::get(handoffs_route))
}

async fn list_route(Query(f): Query<Filter>) -> Json<Value> {
    answer(list(&f))
}
/// Every line a task's handoff log keeps, newest first (the page shows the latest few).
async fn handoffs_route(Path(id): Path<String>) -> Json<Value> {
    answer(handoff_log(&id, HANDOFF_KEPT as usize).map(|(lines, _)| lines))
}
async fn get_route(Path(id): Path<String>) -> Json<Value> {
    answer(get(&id).and_then(|t| t.ok_or_else(|| format!("there is no task {id}"))))
}
async fn create_route(Json(ch): Json<Change>) -> Json<Value> {
    answer(create(&ch, &Actor::You))
}
async fn update_route(Path(id): Path<String>, Json(ch): Json<Change>) -> Json<Value> {
    answer(update(&id, &ch, &Actor::You).map(|o| match o {
        Outcome::Done(t) => json!(t),
        Outcome::Proposed { .. } => unreachable!("the user's change is never a proposal"),
    }))
}
#[derive(Deserialize)]
struct DeleteHow {
    /// `delete`: its sub-tasks go with it; else they stay, as tasks of their own.
    #[serde(default)]
    subtasks: String,
}
async fn delete_route(Path(id): Path<String>, Query(how): Query<DeleteHow>) -> Json<Value> {
    answer(
        delete(&id, how.subtasks == "delete", "", "you")
            .map(|_| json!({ "deleted": id, "recycled": true })),
    )
}
async fn attention_route() -> Json<Value> {
    answer(attention(50).map(|v| {
        v.into_iter()
            .map(|(t, why)| json!({ "task": t, "why": why }))
            .collect::<Vec<_>>()
    }))
}
async fn topics_route() -> Json<Value> {
    answer(topics())
}
async fn history_route(Path(id): Path<String>) -> Json<Value> {
    answer(history(&id))
}

#[derive(Deserialize)]
struct HistoryDelete {
    entry: Option<i64>,
}
async fn delete_history_route(
    Path(id): Path<String>,
    Query(q): Query<HistoryDelete>,
) -> Json<Value> {
    answer(delete_history(&id, q.entry).map(|n| json!({ "deleted": n })))
}

#[derive(Deserialize)]
struct Rename {
    old: String,
    new: String,
    /// `new` names another topic: merge into it
    #[serde(default)]
    merge: bool,
    /// Merging: `drop` lets the merged topic's summaries go; else they are kept
    #[serde(default)]
    summaries: String,
}
async fn rename_topic_route(Json(r): Json<Rename>) -> Json<Value> {
    answer(rename_topic(&r.old, &r.new, r.merge, r.summaries != "drop"))
}

#[derive(Deserialize)]
struct Named {
    name: String,
}
async fn delete_topic_route(Json(r): Json<Named>) -> Json<Value> {
    answer(delete_topic(&r.name))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Each test on its own store. The store is process-wide, so the tests that use it hold this.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A test's own store, held for the test: its files go when the test is done, before the
    /// next test may take the store (fields drop in order).
    pub(crate) struct Fresh {
        _db: crate::server::scratch::Scratch,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    pub(crate) fn fresh() -> Fresh {
        let g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let p = crate::server::scratch::Scratch::new("conduit-ai", ".db");
        db::use_at(&p).unwrap();
        Fresh { _db: p, _serial: g }
    }

    fn ch(v: Value) -> Change {
        serde_json::from_value(v).unwrap()
    }

    // its row and number were kept, then its fields: a failure in between left half a task
    #[test]
    fn a_task_that_cannot_be_made_whole_is_not_made() {
        let _g = fresh();
        let sql = |q: &str| db::with(|c| c.execute_batch(q)).unwrap();
        sql("CREATE TRIGGER full BEFORE INSERT ON task_tags BEGIN SELECT RAISE(ABORT, 'disk full'); END");
        let new = ch(json!({ "title": "one", "tags": ["a"] }));
        assert!(create(&new, &Actor::You).unwrap_err().contains("disk full"));
        assert!(list(&Filter::default()).unwrap().is_empty());
        sql("DROP TRIGGER full");
        assert_eq!(
            create(&new, &Actor::You).unwrap().short,
            "T1",
            "no number was used up"
        );
    }

    #[test]
    fn tasks_that_need_a_look_are_named_until_the_user_says_they_are_still_on_them() {
        let _g = fresh();
        let old = |d: i64| {
            (chrono::Utc::now() - chrono::Duration::days(d))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let late = create(
            &ch(json!({ "title": "late", "due": "2020-01-01" })),
            &Actor::You,
        )
        .unwrap();
        let urgent = create(
            &ch(json!({ "title": "urgent", "priority": 4 })),
            &Actor::You,
        )
        .unwrap();
        let fresh_urgent = create(
            &ch(json!({ "title": "urgent today", "priority": 4 })),
            &Actor::You,
        )
        .unwrap();
        let going = create(
            &ch(json!({ "title": "going", "status": "in_progress" })),
            &Actor::You,
        )
        .unwrap();
        let low = create(&ch(json!({ "title": "low and old" })), &Actor::You).unwrap();
        db::with(|c| {
            c.execute(
                "UPDATE tasks SET updated_at = ?1 WHERE id IN (?2, ?3, ?4)",
                params![old(4), urgent.id, going.id, low.id],
            )?;
            c.execute(
                "UPDATE tasks SET handoff_at = ?1 WHERE id = ?2",
                params![old(8), going.id],
            )
        })
        .unwrap();
        let named: Vec<String> = attention(10)
            .unwrap()
            .into_iter()
            .map(|(t, _)| t.title)
            .collect();
        assert_eq!(
            named,
            ["late", "urgent", "going"],
            "overdue first; a fresh or low one is left alone"
        );
        let _ = fresh_urgent;
        // the assistant snoozes it on the user's word, even on a task it may not change
        db::with(|c| c.execute("UPDATE tasks SET ai_may_edit = 0 WHERE id = ?1", [&late.id]))
            .unwrap();
        let later = (chrono::Local::now() + chrono::Duration::days(3))
            .format("%Y-%m-%d")
            .to_string();
        update(
            &late.id,
            &ch(json!({ "snoozeUntil": later })),
            &Actor::Assistant {
                session: None,
                agent: None,
            },
        )
        .unwrap();
        let named: Vec<String> = attention(10)
            .unwrap()
            .into_iter()
            .map(|(t, _)| t.title)
            .collect();
        assert_eq!(named, ["urgent", "going"]);
        assert!(update(&late.id, &ch(json!({ "snoozeUntil": "soon" })), &Actor::You).is_err());
    }

    #[test]
    fn closed_tasks_go_after_their_days_and_an_open_part_stays_as_a_task() {
        let _g = fresh();
        let old = create(&ch(json!({ "title": "shipped" })), &Actor::You).unwrap();
        let part = create(
            &ch(json!({ "title": "still open", "parent": old.id })),
            &Actor::You,
        )
        .unwrap();
        let recent = create(&ch(json!({ "title": "closed today" })), &Actor::You).unwrap();
        let open = create(&ch(json!({ "title": "open" })), &Actor::You).unwrap();
        update(&old.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        update(&recent.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        db::with(|c| {
            c.execute(
                "UPDATE tasks SET closed_at = '2026-01-01T00:00:00.000Z' WHERE id = ?1",
                [&old.id],
            )
        })
        .unwrap();
        assert_eq!(trim_closed(30).unwrap(), 1);
        assert!(get(&old.id).unwrap().is_none());
        assert!(get(&recent.id).unwrap().is_some(), "closed lately: kept");
        assert!(get(&open.id).unwrap().is_some());
        assert_eq!(
            get(&part.id).unwrap().unwrap().parent,
            None,
            "its open part stays, on its own"
        );
    }

    #[test]
    fn the_assistant_writes_a_handoff_even_on_a_task_it_may_not_change() {
        let _g = fresh();
        let t = create(
            &ch(json!({ "title": "locked", "aiMayEdit": false })),
            &Actor::You,
        )
        .unwrap();
        let ai = Actor::assistant();
        let Outcome::Done(h) = update(
            &t.id,
            &ch(json!({ "handoff": "Next: run the migration on UAT" })),
            &ai,
        )
        .unwrap() else {
            panic!("a handoff waits for no one")
        };
        assert_eq!(
            (h.handoff.as_str(), h.handoff_by.as_deref()),
            ("Next: run the migration on UAT", Some("assistant"))
        );
        assert!(h.handoff_at.is_some());
        // anything more with it still waits
        assert!(matches!(
            update(&t.id, &ch(json!({ "handoff": "x", "title": "y" })), &ai).unwrap(),
            Outcome::Proposed { .. }
        ));
    }

    // two sessions handing off the same task at once: with the whole text, the later write put
    // back the other's handoff without its line; each now adds its own and both land
    #[test]
    fn writers_adding_to_one_handoff_at_once_all_land_and_the_whole_text_stays() {
        let _g = fresh();
        let t = create(
            &ch(json!({ "title": "shared", "aiMayEdit": false })),
            &Actor::You,
        )
        .unwrap();
        update(
            &t.id,
            &ch(json!({ "handoff": "Done: schema\nNext: wire it" })),
            &Actor::You,
        )
        .unwrap();
        let writers: Vec<_> = (0..8)
            .map(|w| {
                let id = t.id.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let me = Actor::Assistant {
                            session: None,
                            agent: None,
                        };
                        let line = format!("writer {w} step {i}");
                        let r = update(&id, &ch(json!({ "handoffAdd": line })), &me).unwrap();
                        // a line is the assistant's to write on a locked task too
                        assert!(matches!(r, Outcome::Done(_)), "{r:?}");
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let (log, total) = handoff_log(&t.id, 200).unwrap();
        assert_eq!(total, 80);
        for w in 0..8 {
            for i in 0..10 {
                let line = format!("writer {w} step {i}");
                assert!(log.iter().any(|e| e.text == line), "{line} lost");
            }
        }
        let now = get(&t.id).unwrap().unwrap();
        assert_eq!(
            now.handoff, "Done: schema\nNext: wire it",
            "the whole text is left as it was"
        );
        assert_eq!(now.handoff_log.len(), HANDOFF_SHOWN);
        assert_eq!(now.handoff_lines, 80);
        assert_eq!(now.handoff_by.as_deref(), Some("assistant"));
        // newest first
        assert!(now.handoff_log[0].id > now.handoff_log[1].id);
    }

    #[test]
    fn the_next_step_comes_from_the_newest_of_the_whole_handoff_and_the_lines_since() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": "next" })), &Actor::You).unwrap();
        let next = || get(&t.id).unwrap().unwrap().next;
        assert_eq!(next(), None);
        update(
            &t.id,
            &ch(json!({ "handoff": "Done: a\nNext: b" })),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(next().as_deref(), Some("b"));
        // a line without a Next keeps the whole text's
        update(
            &t.id,
            &ch(json!({ "handoffAdd": "Looked at the logs" })),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(next().as_deref(), Some("b"));
        std::thread::sleep(std::time::Duration::from_millis(3));
        update(
            &t.id,
            &ch(json!({ "handoffAdd": "Done: b\nNext: c" })),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(next().as_deref(), Some("c"));
        // the whole text written after the lines: it is newer
        std::thread::sleep(std::time::Duration::from_millis(3));
        update(&t.id, &ch(json!({ "handoff": "Next: d" })), &Actor::You).unwrap();
        assert_eq!(next().as_deref(), Some("d"));
        // a line Conduit noted (a session cut off) says no next step
        db::with(|c| note_handoff_in(c, &t.id, "interrupted", "Interrupted at … while get", None))
            .unwrap();
        assert_eq!(next().as_deref(), Some("d"));
        // no whole text: the newest line's first line
        let u = create(&ch(json!({ "title": "lines only" })), &Actor::You).unwrap();
        update(
            &u.id,
            &ch(json!({ "handoffAdd": "Ran the migration" })),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(
            get(&u.id).unwrap().unwrap().next.as_deref(),
            Some("Ran the migration")
        );
    }

    #[test]
    fn a_handoff_log_keeps_its_latest_lines_and_goes_with_its_task() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": "long" })), &Actor::You).unwrap();
        db::with(|c| {
            for i in 0..(HANDOFF_KEPT + 7) {
                add_handoff_in(c, &t.id, "note", &format!("line {i}"), "you", None)?;
            }
            Ok(())
        })
        .unwrap();
        let (log, total) = handoff_log(&t.id, 500).unwrap();
        assert_eq!(total, HANDOFF_KEPT);
        assert_eq!(log[0].text, format!("line {}", HANDOFF_KEPT + 6));
        assert_eq!(log.last().unwrap().text, "line 7");
        // a secret is refused in a line as in the whole text
        let ai = Actor::assistant();
        assert!(update(
            &t.id,
            &ch(json!({ "handoffAdd": "token: ghp_0123456789abcdefghijklmnopqrstuvwxyzAB" })),
            &ai
        )
        .is_err());
        delete(&t.id, false, "", "you").unwrap();
        let left: i64 =
            db::with(|c| c.query_row("SELECT count(*) FROM task_handoffs", [], |r| r.get(0)))
                .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_task_keeps_its_place_when_it_is_edited() {
        let _g = fresh();
        let a = create(&ch(json!({ "title": "first" })), &Actor::You).unwrap();
        let b = create(&ch(json!({ "title": "second" })), &Actor::You).unwrap();
        let u = create(
            &ch(json!({ "title": "urgent", "priority": 4 })),
            &Actor::You,
        )
        .unwrap();
        update(&a.id, &ch(json!({ "details": "more" })), &Actor::You).unwrap();
        let order = |f: &Filter| {
            list(f)
                .unwrap()
                .into_iter()
                .map(|t| t.title)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&Filter::default()), ["urgent", "first", "second"]);
        // closed after the open, the latest closed first
        update(&a.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        update(&u.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        assert_eq!(order(&Filter::default()), ["second", "urgent", "first"]);
        let _ = b;
    }

    #[test]
    fn sub_tasks_go_one_level_deep_in_their_tasks_topic() {
        let _g = fresh();
        let ai = Actor::Assistant {
            session: None,
            agent: None,
        };
        let task = create(
            &ch(json!({ "title": "Migrate memory", "topic": "Migration" })),
            &Actor::You,
        )
        .unwrap();
        let sub = create_as(
            &ch(json!({ "title": "Global first", "parent": task.short })),
            &ai,
            false,
        )
        .unwrap();
        assert_eq!(sub.parent.as_deref(), Some(task.short.as_str()));
        assert_eq!(
            sub.topic.as_deref(),
            Some("Migration"),
            "in its task's topic"
        );
        let t = get(&task.id).unwrap().unwrap();
        assert_eq!((t.sub_open, t.sub_total), (1, 1));
        // no deeper, not of itself, not out of its task's topic
        let e = create(
            &ch(json!({ "title": "deeper", "parent": sub.short })),
            &Actor::You,
        )
        .unwrap_err();
        assert!(e.contains("one level deep"), "{e}");
        let other = create(&ch(json!({ "title": "Other" })), &Actor::You).unwrap();
        assert!(
            update(&task.id, &ch(json!({ "parent": other.short })), &Actor::You)
                .unwrap_err()
                .contains("sub-tasks of its own")
        );
        assert!(update(
            &other.id,
            &ch(json!({ "parent": other.short })),
            &Actor::You
        )
        .unwrap_err()
        .contains("part of itself"));
        assert!(
            update(&sub.id, &ch(json!({ "topic": "Elsewhere" })), &Actor::You)
                .unwrap_err()
                .contains("in its topic")
        );
        // its task's topic changed: it goes along
        update(
            &task.id,
            &ch(json!({ "topic": "Memory work" })),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(
            get(&sub.id).unwrap().unwrap().topic.as_deref(),
            Some("Memory work")
        );
        // the assistant closes the parts first
        let e = match update(
            &task.id,
            &ch(json!({ "status": "done", "resolution": "all moved" })),
            &ai,
        ) {
            Err(e) => e,
            o => panic!("{o:?}"),
        };
        assert!(
            e.contains(&sub.short) && e.contains("open sub-tasks"),
            "{e}"
        );
        update(
            &sub.id,
            &ch(json!({ "status": "done", "resolution": "moved" })),
            &ai,
        )
        .unwrap();
        assert_eq!(get(&task.id).unwrap().unwrap().sub_open, 0);
        // a task of its own again
        update(&sub.id, &ch(json!({ "parent": "" })), &Actor::You).unwrap();
        assert_eq!(get(&sub.id).unwrap().unwrap().parent, None);
        assert_eq!(
            list(&Filter {
                parent: task.id.clone(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            0
        );
    }

    #[test]
    fn a_task_deleted_takes_its_sub_tasks_or_leaves_them_as_tasks() {
        let _g = fresh();
        let a = create(&ch(json!({ "title": "A" })), &Actor::You).unwrap();
        let a1 = create(&ch(json!({ "title": "A1", "parent": a.id })), &Actor::You).unwrap();
        delete(&a.short, false, "", "you").unwrap();
        let kept = get(&a1.id).unwrap().unwrap();
        assert_eq!(kept.parent, None);
        assert!(history(&a1.id)
            .unwrap()
            .iter()
            .any(|h| h["field"] == "part of"));
        let b = create(&ch(json!({ "title": "B" })), &Actor::You).unwrap();
        let b1 = create(
            &ch(json!({ "title": "B1", "parent": b.short })),
            &Actor::You,
        )
        .unwrap();
        delete(&b.id, true, "", "you").unwrap();
        assert!(get(&b1.id).unwrap().is_none());
    }

    #[test]
    fn each_task_has_a_short_number_the_user_can_say_never_given_twice() {
        let _g = fresh();
        let ch = |t: &str| serde_json::from_value::<Change>(json!({ "title": t })).unwrap();
        let a = create(&ch("first"), &Actor::You).unwrap();
        let b = create(&ch("second"), &Actor::You).unwrap();
        assert_eq!((a.short.as_str(), b.short.as_str()), ("T1", "T2"));
        // found by it, as the user writes it
        for said in ["T2", "t2", "#2", "2", " T2 "] {
            assert_eq!(get(said).unwrap().unwrap().id, b.id, "{said}");
        }
        update(
            "T1",
            &serde_json::from_value(json!({ "priority": 3 })).unwrap(),
            &Actor::You,
        )
        .unwrap();
        assert_eq!(get(&a.id).unwrap().unwrap().priority, 3);
        // a deleted one's number is not given again
        delete("T2", false, "", "you").unwrap();
        assert_eq!(create(&ch("third"), &Actor::You).unwrap().short, "T3");
        assert!(get("T2").unwrap_err().contains("no T2"));
    }

    #[test]
    fn the_assistant_changes_an_open_task_like_one_there_rather_than_adding_it_again() {
        let _g = fresh();
        let me = Actor::assistant();
        let ch = |v: serde_json::Value| serde_json::from_value::<Change>(v).unwrap();
        let t = create(
            &ch(json!({ "title": "Fix the rollout of promotion-v2", "topic": "Deploy" })),
            &me,
        )
        .unwrap();
        let e = create(
            &ch(json!({ "title": "fix rollout of promotion-v2", "topic": "deploy" })),
            &me,
        )
        .unwrap_err();
        assert!(e.contains(&t.short) && e.contains("task_update"), "{e}");
        // another topic, a closed one, or said to be another thing: added
        assert!(create(
            &ch(json!({ "title": "Fix the rollout of promotion-v2", "topic": "Other" })),
            &me
        )
        .is_ok());
        assert!(create_as(
            &ch(json!({ "title": "fix rollout of promotion-v2", "topic": "Deploy" })),
            &me,
            true
        )
        .is_ok());
        // the user adds what they like
        assert!(create(
            &ch(json!({ "title": "Fix the rollout of promotion-v2", "topic": "Deploy" })),
            &Actor::You
        )
        .is_ok());
    }

    #[test]
    fn a_task_is_made_with_its_fields_and_its_making_in_history() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": " Fix the rollout ", "topic": "Deploy", "priority": 3, "due": "2026-12-20", "tags": ["#K8s", "k8s", "ops"], "steps": [{ "text": "read events" }] })), &Actor::You).unwrap();
        assert_eq!(t.title, "Fix the rollout");
        assert_eq!(t.topic.as_deref(), Some("Deploy"));
        assert_eq!(t.tags, ["k8s", "ops"]);
        assert_eq!(t.steps.len(), 1);
        assert_eq!(t.status, "open");
        let h = history(&t.id).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["field"], "created");
        // the topic is one, whatever its case
        create(&ch(json!({ "title": "x", "topic": "deploy" })), &Actor::You).unwrap();
        assert_eq!(topics().unwrap().len(), 1);
    }

    #[test]
    fn the_assistant_must_say_how_a_task_was_closed() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": "t" })), &Actor::You).unwrap();
        let e = update(&t.id, &ch(json!({ "status": "done" })), &Actor::assistant()).unwrap_err();
        assert!(e.contains("resolution"), "{e}");
        let Outcome::Done(d) = update(
            &t.id,
            &ch(json!({ "status": "done", "resolution": "restarted the pods" })),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(d.status, "done");
        assert_eq!(d.closed_by.as_deref(), Some("assistant"));
        assert_eq!(d.resolution_by.as_deref(), Some("assistant"));
        // the user may close one without saying how
        let u = create(&ch(json!({ "title": "u" })), &Actor::You).unwrap();
        assert!(matches!(
            update(&u.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap(),
            Outcome::Done(_)
        ));
    }

    #[test]
    fn what_the_assistant_may_not_change_becomes_a_proposal_and_changes_nothing() {
        let _g = fresh();
        let locked = create(
            &ch(json!({ "title": "mine", "aiMayEdit": false })),
            &Actor::You,
        )
        .unwrap();
        let Outcome::Proposed { inbox_id, why } = update(
            &locked.id,
            &ch(json!({ "title": "theirs" })),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        assert!(why.contains("not let"));
        assert_eq!(get(&locked.id).unwrap().unwrap().title, "mine");
        assert!(!inbox_id.is_empty());
        // a task the user closed is not reopened by the assistant
        let closed = create(&ch(json!({ "title": "c" })), &Actor::You).unwrap();
        update(
            &closed.id,
            &ch(json!({ "status": "done", "resolution": "my way" })),
            &Actor::You,
        )
        .unwrap();
        assert!(matches!(
            update(
                &closed.id,
                &ch(json!({ "status": "open" })),
                &Actor::assistant()
            )
            .unwrap(),
            Outcome::Proposed { .. }
        ));
        assert!(matches!(
            update(
                &closed.id,
                &ch(json!({ "resolution": "better way" })),
                &Actor::assistant()
            )
            .unwrap(),
            Outcome::Proposed { .. }
        ));
        assert_eq!(get(&closed.id).unwrap().unwrap().resolution, "my way");
        // nor by way of the other closed status (done → won't do → open), nor any other field
        for change in [
            json!({ "status": "wont_do" }),
            json!({ "title": "renamed" }),
            json!({ "steps": [{ "text": "more" }] }),
        ] {
            assert!(
                matches!(
                    update(&closed.id, &ch(change.clone()), &Actor::assistant()).unwrap(),
                    Outcome::Proposed { .. }
                ),
                "{change}"
            );
        }
        let t = get(&closed.id).unwrap().unwrap();
        assert_eq!(
            (t.status.as_str(), t.title.as_str(), t.closed_by.as_deref()),
            ("done", "c", Some("you"))
        );
        // moved between done and won't do, a close keeps its time; the user moving it makes it
        // theirs, so the assistant may then not reopen it
        let mine = create(&ch(json!({ "title": "m" })), &Actor::You).unwrap();
        let Outcome::Done(m1) = update(
            &mine.id,
            &ch(json!({ "status": "done", "resolution": "fixed" })),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        let Outcome::Done(m2) = update(
            &mine.id,
            &ch(json!({ "status": "wont_do" })),
            &Actor::assistant(),
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            (m2.closed_by.as_deref(), &m2.closed_at),
            (Some("assistant"), &m1.closed_at)
        );
        update(&mine.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        let m3 = get(&mine.id).unwrap().unwrap();
        assert_eq!(
            (m3.closed_by.as_deref(), &m3.closed_at),
            (Some("you"), &m1.closed_at)
        );
        assert!(matches!(
            update(
                &mine.id,
                &ch(json!({ "status": "open" })),
                &Actor::assistant()
            )
            .unwrap(),
            Outcome::Proposed { .. }
        ));
        // nor sets whether it may edit
        assert!(matches!(
            update(
                &closed.id,
                &ch(json!({ "aiMayEdit": true })),
                &Actor::assistant()
            )
            .unwrap(),
            Outcome::Proposed { .. }
        ));
        assert!(create(
            &ch(json!({ "title": "t", "aiMayEdit": true })),
            &Actor::assistant()
        )
        .is_err());
    }

    #[test]
    fn history_keeps_each_change_and_can_be_deleted() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": "a" })), &Actor::You).unwrap();
        update(
            &t.id,
            &ch(json!({ "title": "b", "priority": 2, "due": "2026-01-02" })),
            &Actor::assistant(),
        )
        .unwrap();
        update(&t.id, &ch(json!({ "due": null })), &Actor::You).unwrap();
        let h = history(&t.id).unwrap();
        let fields: Vec<&str> = h.iter().map(|e| e["field"].as_str().unwrap()).collect();
        assert_eq!(fields, ["due", "due", "priority", "title", "created"]);
        assert_eq!(h[0]["after"], Value::Null);
        assert_eq!(h[3]["by"], "assistant");
        assert_eq!(
            delete_history(&t.id, Some(h[0]["id"].as_i64().unwrap())).unwrap(),
            1
        );
        assert_eq!(delete_history(&t.id, None).unwrap(), 4);
        assert!(history(&t.id).unwrap().is_empty());
    }

    #[test]
    fn a_list_puts_urgent_open_work_first_and_finds_words() {
        let _g = fresh();
        let low = create(&ch(json!({ "title": "low", "priority": 1 })), &Actor::You).unwrap();
        let soon = create(
            &ch(json!({ "title": "soon", "priority": 3, "due": "2026-12-09" })),
            &Actor::You,
        )
        .unwrap();
        let later = create(
            &ch(json!({ "title": "later", "priority": 3, "due": "2026-12-30" })),
            &Actor::You,
        )
        .unwrap();
        let done = create(
            &ch(json!({ "title": "done", "priority": 4, "details": "the crash loop" })),
            &Actor::You,
        )
        .unwrap();
        update(&done.id, &ch(json!({ "status": "done" })), &Actor::You).unwrap();
        let ids: Vec<String> = list(&Filter::default())
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, [soon.id.clone(), later.id, low.id, done.id.clone()]);
        let found = list(&Filter {
            q: "cras".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, done.id);
        // a dash between words is no word to find
        assert_eq!(
            list(&Filter {
                q: "cras - ".into(),
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
        // FTS5 syntax typed by the user is words, not a query
        assert!(list(&Filter {
            q: "\" OR * NEAR(".into(),
            ..Default::default()
        })
        .is_ok());
        let open = list(&Filter {
            status: "open".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(open.len(), 3);
    }

    #[test]
    fn chinese_is_found_by_any_two_characters_side_by_side_in_tasks_notes_and_skills() {
        // a CJK run was one word to FTS5, so only its start was found ("检查", not "支付")
        let _g = fresh();
        let t = create(&ch(json!({ "title": "检查支付回调 签名" })), &Actor::You).unwrap();
        for q in [
            "检查",
            "支付",
            "回调",
            "付回调",
            "支付回调",
            "签名",
            "回调 签名",
        ] {
            let found = list(&Filter {
                q: q.into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(found.len(), 1, "{q}");
            assert_eq!(found[0].id, t.id);
        }
        // pairs side by side, not anywhere: "检付" is not in the text
        assert!(list(&Filter {
            q: "检付".into(),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
        let n = super::super::notes::create(
            &serde_json::from_value(json!({ "title": "检查支付回调 签名" })).unwrap(),
            &Actor::You,
        )
        .unwrap()
        .done()
        .unwrap();
        let notes = super::super::notes::list(&super::super::notes::Filter {
            q: "回调".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].id, n.id);
        super::super::agents::save_skill(
            None,
            &serde_json::from_value(
                json!({ "name": "check-callbacks", "description": "核对支付回调的签名" }),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            super::super::agents::search_skills("回调").unwrap().len(),
            1
        );
    }

    // `lower()` in SQLite folds ASCII alone, so a CJK word with `É` or a full-width `Ａ` in it
    // never found itself; a rare character (extension B), half-width katakana or Hangul jamo went
    // to the word index, where only a run's start is found; and punctuation stuck to a word
    #[test]
    fn a_cjk_search_folds_every_script_finds_rare_characters_and_parts_at_punctuation() {
        let _g = fresh();
        let t = create(
            &ch(json!({ "title": "ÉCOLE支付 ＡＰＩ网关 𠀀𠀁𠀂 ｶﾀｶﾅ表記 ᄀᄁᄂ" })),
            &Actor::You,
        )
        .unwrap();
        for q in [
            "ÉCOLE支付",
            "école支付",
            "ＡＰＩ网关",
            "ａｐｉ网关",
            "𠀁",
            "ﾀｶ",
            "ᄁ",
            "“支付”",
            "支付，网关",
            "「网关」",
        ] {
            let found = list(&Filter {
                q: q.into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(found.len(), 1, "{q}");
            assert_eq!(found[0].id, t.id);
        }
        assert_eq!(
            cjk_words("“支付”，回调 支付-v2"),
            ["支付", "回调", "支付", "v2"]
        );
        assert!(list(&Filter {
            q: "支付，退款".into(),
            ..Default::default()
        })
        .unwrap()
        .is_empty());
    }

    #[test]
    fn the_old_to_do_list_comes_over_once_with_who_made_each_item() {
        let _g = fresh();
        let dir = crate::server::scratch::Scratch::new("conduit-import", "");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("conduit-todo.json");
        std::fs::write(
            &old,
            json!([
                { "id": "a1", "text": "check the logs\nsecond line", "done": false, "tags": ["ops"], "by": "you", "created": "2026-12-01T00:00:00Z", "updated": "2026-12-01T00:00:00Z" },
                { "id": "a2", "text": "restart the pods", "done": true, "tags": [], "by": "claude", "created": "2026-12-02T00:00:00Z", "updated": "2026-12-03T00:00:00Z" },
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(import_list_at(&old).unwrap(), 2);
        let a1 = get("a1").unwrap().unwrap();
        assert_eq!(a1.title, "check the logs");
        assert_eq!(a1.details, "check the logs\nsecond line");
        assert_eq!(a1.tags, ["ops"]);
        let a2 = get("a2").unwrap().unwrap();
        assert_eq!(
            (
                a2.status.as_str(),
                a2.created_by.as_str(),
                a2.closed_by.as_deref()
            ),
            ("done", "assistant", Some("assistant"))
        );
        assert!(!old.exists() && dir.join("conduit-todo.json.imported").exists());
        // nothing left to import a second time
        assert_eq!(import_list_at(&old).unwrap(), 0);
        // a file this version cannot read is left as it is
        std::fs::write(&old, "not json").unwrap();
        assert!(import_list_at(&old).is_err());
        assert!(old.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_values_are_refused_with_why() {
        let _g = fresh();
        assert!(create(&ch(json!({ "title": "  " })), &Actor::You).is_err());
        let t = create(&ch(json!({ "title": "t" })), &Actor::You).unwrap();
        for bad in [
            json!({ "status": "finished" }),
            json!({ "priority": 9 }),
            json!({ "due": "next week" }),
            json!({ "tags": (0..11).map(|i| format!("t{i}")).collect::<Vec<_>>() }),
        ] {
            assert!(
                update(&t.id, &ch(bad.clone()), &Actor::You).is_err(),
                "{bad}"
            );
        }
        assert!(
            serde_json::from_value::<Change>(json!({ "titel": "typo" })).is_err(),
            "an unknown field is refused, not ignored"
        );
    }

    #[test]
    fn a_step_keeps_its_id_only_on_its_own_task() {
        let _g = fresh();
        let a = create(
            &ch(json!({ "title": "a", "steps": [{ "text": "one" }] })),
            &Actor::You,
        )
        .unwrap();
        let b = create(
            &ch(json!({ "title": "b", "steps": [{ "text": "two" }] })),
            &Actor::You,
        )
        .unwrap();
        let theirs = b.steps[0].id.clone();
        let mine = a.steps[0].id.clone();
        // another task's step id, and the same id twice: new ids, no clash
        let Outcome::Done(a2) = update(&a.id, &ch(json!({ "steps": [{ "id": mine, "text": "one" }, { "id": mine, "text": "again" }, { "id": theirs, "text": "copied" }] })), &Actor::assistant()).unwrap() else { panic!() };
        assert_eq!(a2.steps[0].id, mine);
        assert_ne!(a2.steps[1].id, mine);
        assert_ne!(a2.steps[2].id, theirs);
        assert_eq!(get(&b.id).unwrap().unwrap().steps[0].id, theirs);
    }

    #[test]
    fn a_topic_renamed_keeps_its_tasks_and_agents_and_deleted_keeps_its_tasks() {
        let _g = fresh();
        let t = create(&ch(json!({ "title": "t", "topic": "Deploy" })), &Actor::You).unwrap();
        create(&ch(json!({ "title": "u", "topic": "Docs" })), &Actor::You).unwrap();
        db::with(|c| c.execute("INSERT INTO agents (id, name, topics, created_at, updated_at) VALUES ('a1', 'Deployer', '[\"deploy\"]', ?1, ?1)", [now()])).unwrap();
        assert!(
            rename_topic("Deploy", "docs", false, true).is_err(),
            "two topics of one name"
        );
        rename_topic("Deploy", "Release", false, true).unwrap();
        assert_eq!(
            get(&t.id).unwrap().unwrap().topic.as_deref(),
            Some("Release")
        );
        assert_eq!(
            super::super::agents::agent("Deployer")
                .unwrap()
                .unwrap()
                .topics,
            ["Release"]
        );
        delete_topic("release").unwrap();
        assert_eq!(get(&t.id).unwrap().unwrap().topic, None);
    }

    #[test]
    fn a_topic_merged_into_another_takes_everything_it_holds_along() {
        let _g = fresh();
        let t = create(
            &ch(json!({ "title": "t", "topic": "orders-migration" })),
            &Actor::You,
        )
        .unwrap();
        create(
            &ch(json!({ "title": "u", "topic": "orders-service" })),
            &Actor::You,
        )
        .unwrap();
        db::with(|c| {
            let id = |n: &str| c.query_row("SELECT id FROM topics WHERE name = ?1", [n], |r| r.get::<_, String>(0));
            let (from, into) = (id("orders-migration")?, id("orders-service")?);
            c.execute("INSERT INTO notes (id, ref, kind, title, topic_id, created_by, created_at, updated_at) VALUES ('m1', 901, 'knowledge', 'kept', ?1, 'you', ?2, ?2)", params![from, now()])?;
            c.execute("INSERT INTO instructions (scope, scope_ref, body, updated_at) VALUES ('topic', ?1, 'old rule', ?3), ('topic', ?2, 'new rule', ?3)", params![from, into, now()])?;
            c.execute("INSERT INTO agents (id, name, topics, created_at, updated_at) VALUES ('a1', 'Dev', '[\"orders-migration\", \"orders-service\"]', ?1, ?1)", [now()])
        })
        .unwrap();
        let e = rename_topic("orders-migration", "Orders-Service", false, true).unwrap_err();
        assert!(e.starts_with(TOPIC_TAKEN) && e.contains("merge"), "{e}");
        db::with(|c| {
            let from: String = c.query_row("SELECT id FROM topics WHERE name = 'orders-migration'", [], |r| r.get(0))?;
            c.execute("INSERT INTO summaries (scope, scope_ref, body, created_by, created_at) VALUES ('topic', ?1, 'merged into orders-service', 'assistant', ?2)", params![from, now()])
        })
        .unwrap();
        // its summary told of it, not of the merged topic: let go when the user says so
        rename_topic("orders-migration", "Orders-Service", true, false).unwrap();
        let summaries: i64 =
            db::with(|c| c.query_row("SELECT count(*) FROM summaries", [], |r| r.get(0))).unwrap();
        assert_eq!(summaries, 0);
        assert_eq!(
            get(&t.id).unwrap().unwrap().topic.as_deref(),
            Some("orders-service")
        );
        // kept: one history of the two, numbered as written
        create(&ch(json!({ "title": "w", "topic": "Old" })), &Actor::You).unwrap();
        for (topic, body) in [
            ("Old", "old one"),
            ("orders-service", "new one"),
            ("Old", "old two"),
        ] {
            super::super::overview::write("topic", topic, body, &Actor::You).unwrap();
        }
        rename_topic("Old", "orders-service", true, true).unwrap();
        let history: Vec<(i64, String)> = db::with(|c| {
            c.prepare("SELECT version, body FROM summaries ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })
        .unwrap();
        assert_eq!(
            history,
            [
                (1, "old one".to_string()),
                (2, "new one".to_string()),
                (3, "old two".to_string())
            ]
        );
        let (n, mem, instr): (i64, String, String) = db::with(|c| {
            Ok((
                c.query_row("SELECT count(*) FROM topics", [], |r| r.get(0))?,
                c.query_row("SELECT p.name FROM notes m JOIN topics p ON p.id = m.topic_id WHERE m.id = 'm1'", [], |r| r.get(0))?,
                c.query_row("SELECT body FROM instructions WHERE scope = 'topic'", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
        assert_eq!(
            (n, mem.as_str(), instr.as_str()),
            (1, "orders-service", "new rule\n\nold rule")
        );
        assert_eq!(
            super::super::agents::agent("Dev").unwrap().unwrap().topics,
            ["orders-service"],
            "listed once"
        );
    }
    #[test]
    fn a_close_the_user_approved_is_the_users_and_a_topic_unchanged_is_no_change() {
        let _g = fresh();
        let t = create(
            &ch(json!({ "title": "t", "topic": "Deploy", "aiMayEdit": false })),
            &Actor::You,
        )
        .unwrap();
        // the assistant's close, approved by the user, then the task opened to it again
        apply_approved(
            &t.id,
            &ch(json!({ "status": "done", "resolution": "fixed" })),
            &db::no_more,
        )
        .unwrap();
        update(&t.id, &ch(json!({ "aiMayEdit": true })), &Actor::You).unwrap();
        assert!(matches!(
            update(&t.id, &ch(json!({ "status": "open" })), &Actor::assistant()).unwrap(),
            Outcome::Proposed { .. }
        ));
        assert!(matches!(
            update(
                &t.id,
                &ch(json!({ "resolution": "other" })),
                &Actor::assistant()
            )
            .unwrap(),
            Outcome::Proposed { .. }
        ));
        // the same topic in another case: nothing changes, nothing is logged
        let before = history(&t.id).unwrap().len();
        update(&t.id, &ch(json!({ "topic": "deploy" })), &Actor::You).unwrap();
        assert_eq!(history(&t.id).unwrap().len(), before);
        assert_eq!(
            get(&t.id).unwrap().unwrap().topic.as_deref(),
            Some("Deploy")
        );
        // a step needs words; a link's label is bounded
        assert!(update(
            &t.id,
            &ch(json!({ "steps": [{ "text": " " }] })),
            &Actor::You
        )
        .is_err());
        assert!(update(&t.id, &ch(json!({ "links": [{ "kind": "url", "ref": "https://x", "label": "l".repeat(201) }] })), &Actor::You).is_err());
        assert!(delete_topic("nothing like it").is_err());
    }
}
