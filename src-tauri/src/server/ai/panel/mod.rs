//! The AI panel's backend: tasks, notes, the inbox, agents and skills, rules, sessions and the
//! overview, kept in one SQLite store (`db`), reached by the window over `/api/ai-panel` and by
//! the assistant through its MCP tools. Design: `docs/AI-PANEL.md`.

pub mod agents;
pub mod alike;
pub mod ask;
pub mod backups;
pub mod continuity;
pub mod conversations;
pub mod db;
pub mod evolve;
pub mod inbox;
pub mod meaning;
pub mod media;
pub mod notes;
pub mod overview;
pub mod recycle;
pub mod rules;
pub mod sections;
pub mod sessions;
pub mod sources;
pub mod tasks;
pub mod waits;
pub mod web;

use std::convert::Infallible;

use axum::{
    response::sse::{Event, Sse},
    routing::get,
    Router,
};
use futures_util::Stream;
use once_cell::sync::Lazy;
use serde::Serialize;
use serde_json::json;
use tokio::sync::broadcast;
use tokio_stream::{wrappers::BroadcastStream, StreamExt};

/// Who is acting: the user in the window, or the assistant (in a session, maybe as an agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Actor {
    You,
    Assistant {
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
}

impl Actor {
    pub fn assistant() -> Self {
        Actor::Assistant {
            session: None,
            agent: None,
        }
    }

    /// As the store writes it: `you`, or `assistant`.
    pub fn word(&self) -> &'static str {
        match self {
            Actor::You => "you",
            Actor::Assistant { .. } => "assistant",
        }
    }

    pub fn is_you(&self) -> bool {
        matches!(self, Actor::You)
    }
}

/// The assistant writes no secret into anything Conduit keeps (a task, a note, a question, a
/// summary, a skill, a review): what it writes is shown in the window and read back by every
/// later session. The first text that holds one is refused, in the same words wherever it
/// writes; the user's own writing is theirs. Only what really is a secret is refused
/// ([`secret_in_writing`](crate::server::ai::mask::secret_in_writing)): ordinary work text that
/// names a setting, a scheme or a placeholder goes through.
pub fn refuse_secret<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    by: &Actor,
) -> Result<(), String> {
    if by.is_you() {
        return Ok(());
    }
    match texts
        .into_iter()
        .find_map(crate::server::ai::mask::secret_in_writing)
    {
        Some(part) => Err(format!("this part looks like it holds a secret (a password, a token, a key): {part:?}. Conduit never keeps those: leave the value out, and write where the user keeps it instead")),
        None => Ok(()),
    }
}

/// The digits of a short number such as `T12` or `n7` (`letter` in either case), or `None` when
/// `r` is not one. Checked by character, never by byte: an id the assistant wrote may start with
/// any letter (`任务`, `é1`), and slicing its first byte off would panic mid-call.
pub fn ref_digits(r: &str, letter: char) -> Option<&str> {
    let mut chars = r.chars();
    let first = chars.next()?;
    let digits = chars.as_str();
    (first.eq_ignore_ascii_case(&letter)
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit()))
    .then_some(digits)
}

tokio::task_local! {
    /// Who the tool call being made is from: its session and agent.
    pub static CURRENT: Actor;
    /// What the tool said it did, in a line, for the call's record.
    pub static SUMMARY: std::cell::RefCell<Option<String>>;
}

/// The assistant making the call in progress (outside one: the assistant, unknown session).
pub fn current() -> Actor {
    CURRENT
        .try_with(|a| a.clone())
        .unwrap_or_else(|_| Actor::assistant())
}

/// Keep `line` as what the call in progress did (the last one said wins).
pub fn summarize(line: &str) {
    let _ = SUMMARY.try_with(|s| *s.borrow_mut() = Some(line.to_string()));
}

/// What changed, for an open window to read again: `tasks`, `topics`, `inbox`, …
static CHANGES: Lazy<broadcast::Sender<&'static str>> = Lazy::new(|| broadcast::channel(256).0);

/// The first `max` characters of `s`, for a one-line summary: cut where a word ends (a Latin word
/// is not cut in two; CJK has a place between any two characters), and `…` says it goes on.
pub fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut end = max;
    // in the middle of a Latin word or number: back to where it starts
    let wordy = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if wordy(chars[end - 1]) && wordy(chars[end]) {
        let start = (0..end).rev().find(|&i| !wordy(chars[i])).map(|i| i + 1);
        // a single word longer than the line: cut it rather than leave nothing
        if let Some(start) = start.filter(|&i| i > max / 2) {
            end = start;
        }
    }
    let kept: String = chars[..end].iter().collect();
    format!(
        "{}…",
        kept.trim_end_matches(|c: char| c.is_whitespace() || ",;:、，；：".contains(c))
    )
}

pub fn changed(what: &'static str) {
    // "all": the store itself was replaced (a restore)
    if matches!(what, "tasks" | "all") {
        TASKS_CHANGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = CHANGES.send(what);
}

/// Each change from now on, by name.
pub fn changes() -> broadcast::Receiver<&'static str> {
    CHANGES.subscribe()
}

/// Counts task changes: what is worked out from the tasks is kept until it moves.
pub static TASKS_CHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn routes() -> Router {
    Router::new()
        .route("/events", get(events))
        .nest("/tasks", tasks::routes())
        .nest("/inbox", inbox::routes())
        .nest("/notes", notes::routes())
        .nest("/sources", sources::routes())
        .nest("/media", media::routes())
        .nest("/web", web::routes())
        .nest("/rules", rules::routes())
        .nest("/sessions", sessions::routes())
        .nest("/agents", agents::routes())
        .nest("/evolve", evolve::routes())
        .nest("/overview", overview::routes())
        .nest("/bin", recycle::routes())
        .nest("/waits", waits::routes())
        .nest("/backups", backups::routes())
}

/// Each change as it happens, so the window reads what changed again.
async fn events() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = BroadcastStream::new(CHANGES.subscribe()).map(|m| {
        Ok(match m {
            Ok(what) => Event::default()
                .event("changed")
                .data(json!({ "what": what }).to_string()),
            // fell behind: everything may have changed
            Err(_) => Event::default()
                .event("changed")
                .data(json!({ "what": "all" }).to_string()),
        })
    });
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

/// What is kept no longer than the rules say goes: ended sessions and their calls, task history,
/// what has been in the recycle bin 30 days.
/// Run at start and every hour after, so it holds for a Conduit left open for weeks too.
pub fn trim_to_rules() {
    backups::clear_cut_short();
    if let Err(e) = db::back_up_daily() {
        eprintln!("ai panel: today's copy of the store was not made ({e})");
    }
    let days = |k: &str, default: i64| rules::value(k).as_i64().unwrap_or(default);
    if let Err(e) = sessions::trim(days("keep.sessionsDays", 30)) {
        eprintln!("ai panel: old sessions were not trimmed ({e})");
    }
    // one whose session ended a while ago is named by no hook again (a resumed chat is, soon)
    if let Err(e) = conversations::trim(30) {
        eprintln!("ai panel: old conversations were not trimmed ({e})");
    }
    tasks::remind_daily();
    let closed = days("keep.closedTasksDays", 30);
    if closed > 0 {
        match tasks::trim_closed(closed) {
            Ok(n) if n > 0 => {
                eprintln!("ai panel: {n} tasks closed over {closed} days ago were deleted")
            }
            Ok(_) => {}
            Err(e) => eprintln!("ai panel: closed tasks were not trimmed ({e})"),
        }
    }
    // what has been in the recycle bin 30 days goes for good
    if let Err(e) = recycle::purge_expired() {
        eprintln!("ai panel: the recycle bin was not purged ({e})");
    }
    let history = days("keep.taskHistoryDays", 0);
    if history > 0 {
        if let Err(e) = tasks::trim_history(history) {
            eprintln!("ai panel: old task history was not trimmed ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_summary_is_cut_where_a_word_ends_and_says_it_goes_on() {
        assert_eq!(super::clip("short", 10), "short");
        assert_eq!(
            super::clip("settle the reconciliation now", 20),
            "settle the…"
        );
        assert_eq!(
            super::clip("对账在 pulsar 之后才跑，所以 lag 会先升", 10),
            "对账在 pulsar…"
        );
        assert_eq!(super::clip("中文一句话没有空格也能切", 5), "中文一句话…");
        // one word longer than the line: cut, not nothing
        assert_eq!(super::clip("abcdefghijklmnop", 5), "abcde…");
    }

    #[test]
    fn a_short_number_is_read_by_character_so_any_text_is_safe() {
        assert_eq!(super::ref_digits("T12", 'T'), Some("12"));
        assert_eq!(super::ref_digits("n7", 'N'), Some("7"));
        assert_eq!(super::ref_digits("T", 'T'), None);
        assert_eq!(super::ref_digits("T1a", 'T'), None);
        assert_eq!(super::ref_digits("N12", 'T'), None);
        // ids starting with a multi-byte character: no panic, simply not a number
        for id in ["任务", "é1", "😀12", "Ｔ12", ""] {
            assert_eq!(super::ref_digits(id, 'T'), None, "{id}");
        }
    }
}
