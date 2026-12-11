//! The prompts a client offers as commands: start, wrap-up, tidy and continue.

use crate::server::ai::panel::{self, tasks};

pub(super) const START: &str = "Start working with Conduit, the user's debug console:\n\
1. Call briefing, with the topic (and the agent) if the user named one: the user's instructions, what Notes holds (and what bears on the topic), the latest summaries, what waits for the user.\n\
2. Work by it: the instructions are the user's, the knowledge and lessons are what was learned before (read those that bear on your work), the tasks are where the work stands. Change a task or a note that is there rather than adding another.\n\
3. Tell the user in a few lines where things stand (in progress, blocked, waiting in the inbox), then go on with what they asked, or ask what to do.";

pub(super) const WRAP_UP: &str = "Wrap up this session in Conduit:\n\
1. Bring the tasks you worked on up to date (task_update): what is done (with how it was solved), what is in progress, what is blocked and why, and each one's handoff (where it stands, the next step, files, branch) so the next session picks it up.\n\
2. Write the summary of this work (summary_write, global, and the topic's if there was one): what was done, finished, left, what to watch out for. What outlives the tasks you closed: knowledge or lessons (note_add).\n\
3. Look back (session_review): what you learned worth knowing next time (knowledge), what you got wrong (what, why, the rule that would have prevented it), what you could do better.\n\
Then tell the user, in a few lines, what you did and what waits for them in Conduit's inbox.";

/// What wants tidying, found here (so the assistant reads only that), and what to do with each.
pub(super) fn tidy_prompt() -> String {
    let line = |r: &str, t: &str| format!("- {r} {t}\n");
    let mut out = String::from("Tidy Conduit with the user. Found here:\n\n");
    let dups = panel::notes::duplicates().unwrap_or_default();
    out.push_str("Notes that may say the same (the user merges them in Notes; tell them which into which, and why):\n");
    if dups.is_empty() {
        out.push_str("- none\n");
    }
    for (a, b) in dups.iter().take(30) {
        out.push_str(&format!(
            "- {} \"{}\" and {} \"{}\" ({})\n",
            a.short, a.title, b.short, b.title, a.kind
        ));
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

pub(super) const CONTINUE_TASK: &str = "Pick up {task} in Conduit, where an earlier session left it:\n\
1. get {task}: its handoff (where it stands, the next step), what the last sessions did on it (lastWork), and the knowledge and lessons that bear on it (related): read those that matter (get N12).\n\
2. Check what the handoff names is still so (the branch, the files, what runs) before you rely on it.\n\
3. Tell the user in a few lines where it stands and what you would do next, then go on once they agree.\n\
4. As you work, keep its handoff up to date (task_update with handoff) after each step that matters: any session may end at any time.";

pub(super) const CONTINUE: &str = "Pick up where earlier sessions left off, in Conduit:\n\
1. Call briefing: the tasks in progress, each with its next step.\n\
2. Show the user those tasks (number, title, next step) and ask which to continue.\n\
3. Then get that task: its handoff, what the last sessions did on it (lastWork), and what bears on it (related); check that what the handoff names is still so; tell the user where it stands and go on once they agree, keeping its handoff up to date as you work.";
