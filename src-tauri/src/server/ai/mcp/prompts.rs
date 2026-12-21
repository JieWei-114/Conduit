//! The prompts a client offers as commands: start, wrap-up, tidy and continue.

use crate::server::ai::panel::{self, tasks};

pub(super) const START: &str = "Start working with Conduit, the user's debug console:\n\
1. Call briefing, with the topic (and the agent) if the user named one: the user's instructions, what Notes holds (and what bears on the topic), the latest summaries, what waits for the user.\n\
2. Work by it: the instructions are the user's, the knowledge and lessons are what was learned before (read those that bear on your work), the tasks are where the work stands. Change a task or a note that is there rather than adding another.\n\
3. Tell the user in a few lines where things stand (in progress, blocked, waiting in the inbox), then go on with what they asked, or ask what to do.";

pub(super) const WRAP_UP: &str = "Wrap up this session in Conduit:\n\
1. Bring the tasks you worked on up to date (task_update): what is done (with how it was solved), what is in progress, what is blocked and why, and each one's handoff (handoffAdd: where it stands, the next step, files, branch) so the next session picks it up.\n\
2. Write the summary of this work (summary_write, global, and the topic's if there was one): what was done, finished, left, what to watch out for. What outlives the tasks you closed: knowledge or lessons (note_add).\n\
3. Look back (session_review): what you learned worth knowing next time (knowledge), what you got wrong (what, why, the rule that would have prevented it), what you could do better.\n\
Then tell the user, in a few lines, what you did and what waits for them in Conduit's inbox.";

/// What wants tidying, found here (so the assistant reads only that), and what to do with each.
pub(super) fn tidy_prompt() -> String {
    let line = |r: &str, t: &str| format!("- {r} {t}\n");
    let mut out = String::from("Tidy Conduit with the user. Found here:\n\n");
    // grouped, so twenty notes that say the same are one line, not 190 pairs; none the user
    // keeps from the assistant
    let groups = panel::notes::duplicates(true).unwrap_or_default();
    out.push_str("Notes that may say the same (move what only a repeat holds into the one that stays (note_update), then propose deleting the repeats in one go: note_delete, reason duplicate, `of` the one that stays; or tell the user which to merge in Notes, and why):\n");
    if groups.is_empty() {
        out.push_str("- none\n");
    }
    for g in groups.iter().take(30) {
        let named: Vec<String> = g
            .iter()
            .map(|n| format!("{} \"{}\"", n.short, n.title))
            .collect();
        out.push_str(&format!("- {} ({})\n", named.join(", "), g[0].kind));
    }
    // notes that may no longer hold: knowledge naming files that are gone, questions taken back
    let stale = panel::notes::looks_stale().unwrap_or_default();
    out.push_str("\nNotes that look stale (check each: propose its correction with note_update, or its deletion with note_delete, reason stale, or answered for a question):\n");
    if stale.is_empty() {
        out.push_str("- none\n");
    }
    for n in stale.iter().take(30) {
        let why = n.stale.as_deref().unwrap_or("a question taken back");
        out.push_str(&format!("- {} \"{}\" ({why})\n", n.short, n.title));
    }
    // open tasks of a topic that may be one piece of work
    let open_tasks = tasks::list(&tasks::Filter {
        status: "open,in_progress,blocked".into(),
        ..Default::default()
    })
    .unwrap_or_default();
    let same_work = panel::alike::groups(&open_tasks, |a, b| {
        a.topic == b.topic && panel::alike::similar(&a.title, &b.title)
    });
    out.push_str("\nOpen tasks that may be the same work (keep one: move what the others hold into it, then close them as wont_do saying which it went into):\n");
    if same_work.is_empty() {
        out.push_str("- none\n");
    }
    for g in same_work.iter().take(30) {
        let named: Vec<String> = g
            .iter()
            .map(|t| format!("{} \"{}\"", t.short, t.title))
            .collect();
        out.push_str(&format!("- {}\n", named.join(", ")));
    }
    // closed tasks go after the user's days (Rules); those due within a week are named
    let keep = panel::rules::value("keep.closedTasksDays")
        .as_i64()
        .unwrap_or(30);
    let soon = (chrono::Utc::now() - chrono::Duration::days((keep - 7).max(0)))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let closed = tasks::list(&tasks::Filter {
        status: "done,wont_do".into(),
        limit: Some(200),
        ..Default::default()
    })
    .unwrap_or_default();
    out.push_str("\nClosed tasks that go within a week (keep what outlives them as knowledge or a lesson, note_add):\n");
    let mut any = false;
    for t in closed
        .iter()
        .filter(|_| keep > 0)
        .filter(|t| t.closed_at.as_deref().is_some_and(|c| c < soon.as_str()))
    {
        out.push_str(&line(&t.short, &t.title));
        any = true;
    }
    if !any {
        out.push_str("- none\n");
    }
    let open = tasks::list(&tasks::Filter {
        status: "in_progress,blocked".into(),
        ..Default::default()
    })
    .unwrap_or_default();
    out.push_str("\nTasks in progress or blocked with no handoff (write one if you know where it stands; else ask the user):\n");
    let mut any = false;
    for t in open.iter().filter(|t| t.handoff.trim().is_empty()) {
        out.push_str(&line(&t.short, &t.title));
        any = true;
    }
    if !any {
        out.push_str("- none\n");
    }
    out.push_str("\nThen: knowledge or a lesson you know no longer holds, propose its correction (note_update). Tell the user in a few lines what you did and what is theirs to do (merges, deletions). Read only what you need (get N12).");
    out
}

pub(super) const CONTINUE_TASK: &str = "Pick up {task} in Conduit, where an earlier session left it (this session is on it now: task_update and get default to it):\n\
1. get {task} with with: [\"related\", \"lastWork\"]: its handoff and the latest lines of its log (where it stands, the next step, and where a session was cut off or compacted), what the last sessions did on it, and the knowledge and lessons that bear on it: read those that matter (get N12).\n\
2. Check what the handoff names is still so (the branch, the files, what runs) before you rely on it.\n\
3. Tell the user in a few lines where it stands and what you would do next, then go on once they agree.\n\
4. As you work, add to its handoff (task_update with handoffAdd: what you did, Next: …) after each step that matters: any session may end at any time.";

pub(super) const CONTINUE: &str = "Pick up where earlier sessions left off, in Conduit:\n\
1. Call briefing: the tasks in progress, each with its next step.\n\
2. Show the user those tasks (number, title, next step) and ask which to continue.\n\
3. Then call briefing with that task (task: T12): this session is on it from then on, and its handoff comes with it. Read more of it as you need (get T12, with related or lastWork); check that what the handoff names is still so; tell the user where it stands and go on once they agree, adding to its handoff (handoffAdd) as you work.";

/// The `continue` prompt: for one task, that task by its number (it must be a task there, else
/// the assistant would be told to pick up one that is not); with none, the choice among those in
/// progress.
pub(super) fn continue_prompt(task: Option<&str>, session: Option<&str>) -> Result<String, String> {
    let Some(t) = task else {
        return Ok(CONTINUE.to_string());
    };
    match tasks::get(t) {
        Ok(Some(found)) => {
            // picked up: the session is on it from now on. Without one known for sure (a
            // connection that carries several conversations), the assistant picks it itself
            let text = match session {
                Some(s) => {
                    panel::sessions::pick_task(s, &found.id);
                    CONTINUE_TASK.to_string()
                }
                None => CONTINUE_TASK.replace(
                    "(this session is on it now: task_update and get default to it)",
                    "(first call briefing with task: {task}, and your conversation's chat key, so this conversation is on it)",
                ),
            };
            Ok(text.replace("{task}", &found.short))
        }
        _ => Err(format!(
            "there is no task {t}: give a task's number (T12), or leave it out to choose among the tasks in progress"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::panel::{notes, tasks::tests::fresh, Actor};

    #[test]
    fn tidy_names_notes_and_tasks_that_say_the_same_grouped_and_never_a_hidden_one() {
        let _g = fresh();
        let note = |v: serde_json::Value| {
            notes::create(&serde_json::from_value(v).unwrap(), &Actor::You).unwrap();
        };
        for _ in 0..2 {
            note(
                serde_json::json!({ "kind": "knowledge", "title": "Payment callback retries three times" }),
            );
        }
        for i in 1..=20 {
            note(serde_json::json!({ "title": format!("Retry policy of service {i}") }));
        }
        note(
            serde_json::json!({ "kind": "knowledge", "title": "Payment callback retries three times!", "hidden": true }),
        );
        for _ in 0..2 {
            crate::server::ai::panel::tasks::create(
                &serde_json::from_value(serde_json::json!({ "title": "Check the refund webhook" }))
                    .unwrap(),
                &Actor::You,
            )
            .unwrap();
        }
        let p = tidy_prompt();
        assert!(p.contains("- N1 \"Payment callback retries three times\", N2 \"Payment callback retries three times\" (knowledge)"), "{p}");
        assert!(
            p.contains("N3 \"Retry policy of service 1\", N4"),
            "one line for the twenty: {p}"
        );
        assert!(
            !p.contains("N23"),
            "the hidden note is not there for the assistant: {p}"
        );
        assert!(
            p.contains("- T1 \"Check the refund webhook\", T2 \"Check the refund webhook\""),
            "{p}"
        );
    }
}
