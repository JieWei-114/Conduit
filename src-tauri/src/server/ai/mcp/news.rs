//! What an answer brings besides its own data, once a session: an answer waiting in the inbox,
//! tasks that need a look.

use once_cell::sync::Lazy;

use crate::server::ai::panel::{self, tasks};

/// For each session, up to when it has been told what the user handled in its inbox.
static TOLD: Lazy<std::sync::Mutex<std::collections::HashMap<String, String>>> =
    Lazy::new(Default::default);

/// What the user handled of this session's inbox items since it was last told, as a note for
/// its next answer; none when nothing is new. A session is told from its first call on, and a
/// call that reads the inbox itself (read_result, inbox_list) counts as being told.
pub(super) fn inbox_news(session: &str, tool: &str) -> Option<String> {
    let now = panel::db::now();
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let since = told.insert(session.to_string(), now.clone())?;
    if ["read_result", "inbox_list"].contains(&tool) {
        return None;
    }
    let news = panel::inbox::handled_for(session, &since, &now).ok()?;
    if news.is_empty() {
        return None;
    }
    let lines: Vec<String> = news.iter().map(panel::inbox::news_line).collect();
    Some(format!(
        "Meanwhile the user handled in Conduit's inbox:\n{}",
        lines.join("\n")
    ))
}

/// The tasks each session was told need a look: each is told once a session (not with every
/// call), so the assistant asks the user about it once and goes on.
static ATTENTION_TOLD: Lazy<
    std::sync::Mutex<std::collections::HashMap<String, std::collections::HashSet<String>>>,
> = Lazy::new(Default::default);

/// The tasks that need a look, as the assistant is told them: every call asks, so it is worked
/// out again only when a task changed or a minute passed (a due date passes with time).
fn needs_a_look() -> Vec<(String, String, String)> {
    type Kept = (u64, std::time::Instant, Vec<(String, String, String)>);
    static AT: Lazy<std::sync::Mutex<Option<Kept>>> = Lazy::new(Default::default);
    let gen = panel::TASKS_CHANGED.load(std::sync::atomic::Ordering::Relaxed);
    let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, v)) = at
        .as_ref()
        .filter(|(g, w, _)| *g == gen && w.elapsed() < std::time::Duration::from_secs(60))
    {
        return v.clone();
    }
    let v: Vec<(String, String, String)> = tasks::attention(20)
        .unwrap_or_default()
        .into_iter()
        .map(|(t, why)| (t.short, t.title, why))
        .collect();
    *at = Some((gen, std::time::Instant::now(), v.clone()));
    v
}

/// What `session` has not yet been told needs a look (at most `n`), now told.
pub(super) fn untold_attention(session: &str, n: usize) -> Vec<(String, String, String)> {
    let all = needs_a_look();
    let mut told = ATTENTION_TOLD.lock().unwrap_or_else(|e| e.into_inner());
    let mine = told.entry(session.to_string()).or_default();
    let fresh: Vec<_> = all
        .into_iter()
        .filter(|(r, _, _)| !mine.contains(r))
        .take(n)
        .collect();
    for (r, _, _) in &fresh {
        mine.insert(r.clone());
    }
    fresh
}

/// A line for the next answer when tasks need a look that this session was not told of yet:
/// the assistant asks the user about them once, briefly, and goes on.
pub(super) fn attention_news(session: &str, tool: &str) -> Option<String> {
    if tool == "briefing" {
        return None;
    }
    let fresh = untold_attention(session, 3);
    if fresh.is_empty() {
        return None;
    }
    let lines: Vec<String> = fresh
        .iter()
        .map(|(r, t, w)| format!("- {r} \"{t}\": {w}"))
        .collect();
    Some(format!(
        "Tasks that need a look (ask the user once, in a line, when it suits: still on it (task_update snoozeUntil a few days on), close it with how it went, or wont_do with why):\n{}",
        lines.join("\n")
    ))
}

/// Whether a tool answers with notes the user and the assistant wrote (tasks, notes, summaries,
/// the inbox, agents and skills), masked as notes ([`mask::mask_notes_for_ai`]); every other answer
/// is data from somewhere else, masked strictly.
pub(super) fn answers_notes(tool: &str) -> bool {
    [
        "task_", "topic_", "note_", "inbox_", "agent_", "skill_", "summary_", "session_",
    ]
    .iter()
    .any(|p| tool.starts_with(p))
        // the guide is Conduit's own words ("session_review: ..."), never the user's data
        || ["briefing", "status", "conduit_guide"].contains(&tool)
}
