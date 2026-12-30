//! Keeps an eye on the pipeline sources the user ticked ("Keep an eye on it", Deploy, Pipelines):
//! looks every quarter of an hour at the last finished run of each pipeline on the default
//! branch. When one turns red it reads why, opens a task with it and says so once; the runs after
//! that are added to the task, and a green one closes it if nobody had begun. A task the user
//! closed is not opened again until the pipeline was green in between. It only reads: nothing is
//! run again by itself. The project's open issues come along for the Overview.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::ci::{self, Source};
use crate::server::ai::assistant;
use crate::server::ai::panel::{changed, db, tasks, Actor};

pub const EVERY: Duration = Duration::from_secs(15 * 60);
const KEPT: &str = "ci.guard";
const TOPIC: &str = "CI";
/// How much of a failed job's log goes into the task: the end, where it says why.
const LOG_LINES: usize = 30;
const LOG_BYTES: usize = 3_000;

/// What is known of one pipeline from the look before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Kept {
    run: String,
    red: bool,
    #[serde(default)]
    task: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Turn {
    Nothing,
    Red,
    StillRed,
    Green,
}

/// A run started again keeps its number, so how it ended counts too.
fn turn(was: Option<&Kept>, run: &str, red: bool) -> Turn {
    match (was, red) {
        (None, true) => Turn::Red,
        (None, false) => Turn::Nothing,
        (Some(w), _) if w.run == run && w.red == red => Turn::Nothing,
        (Some(w), true) if w.red => Turn::StillRed,
        (Some(_), true) => Turn::Red,
        (Some(w), false) if w.red => Turn::Green,
        (Some(_), false) => Turn::Nothing,
    }
}

/// How each source stood at the last look, for the window.
static STATE: Mutex<BTreeMap<String, Value>> = Mutex::new(BTreeMap::new());

/// Each source still ticked, and of each red pipeline whether its task is still open: one the user
/// closed says they know.
pub fn now() -> Value {
    let ticked = assistant::watched_names(assistant::CI_SOURCES);
    let mut all: Vec<Value> = STATE.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    all.retain(|s| ticked.iter().any(|t| *t == s["source"]));
    for head in all.iter_mut().flat_map(|s| s["heads"].as_array_mut().into_iter().flatten()) {
        let Some(id) = head["task"].as_str() else { continue };
        match tasks::get(id) {
            Ok(Some(t)) => head["known"] = json!(ended(&t)),
            Ok(None) => head["task"] = Value::Null,
            Err(_) => {}
        }
    }
    json!(all)
}

fn ended(task: &tasks::Task) -> bool {
    matches!(task.status.as_str(), "done" | "wont_do")
}

fn kept() -> Result<BTreeMap<String, Kept>, String> {
    let text: Option<String> = db::with(|c| {
        c.query_row("SELECT value FROM settings WHERE key = ?1", [KEPT], |r| r.get(0)).optional()
    })?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default())
}

fn keep(all: &BTreeMap<String, Kept>) -> Result<(), String> {
    let text = serde_json::to_string(all).map_err(|e| e.to_string())?;
    db::with(|c| {
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [KEPT, &text],
        )
        .map(|_| ())
    })
}

fn word<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// The run in a line: `#41 "Fix the parser" by ann, on main at 1a2b3c4`; its number alone where the
/// assistants read it and may not read the source.
fn said(run: &Value, whole: bool) -> String {
    let number = match &run["number"] {
        Value::Null => word(run, "id").to_string(),
        n => n.to_string().trim_matches('"').to_string(),
    };
    if !whole {
        return format!("#{number}");
    }
    let mut line = format!("#{number} \"{}\"", word(run, "title"));
    if !word(run, "actor").is_empty() {
        line += &format!(" by {}", word(run, "actor"));
    }
    if !word(run, "branch").is_empty() {
        line += &format!(", on {}", word(run, "branch"));
    }
    let sha: String = word(run, "sha").chars().take(7).collect();
    if !sha.is_empty() {
        line += &format!(" at {sha}");
    }
    line
}

/// Why it failed, from the run read whole: which jobs, at which step, and how the log ends. The log
/// only `with_log`: a task is read by the assistants, and what a pipeline printed is theirs to read
/// only when the source is ("AI can read").
fn why(read: &Value, with_log: bool) -> String {
    let mut out = String::new();
    for job in read["jobs"].as_array().into_iter().flatten().filter(|j| j["status"] == "failed") {
        let step = job["steps"].as_array().into_iter().flatten().find(|s| s["status"] == "failed");
        out += &format!("\n### {}", word(job, "name"));
        if let Some(step) = step {
            out += &format!(": failed at \"{}\"", word(step, "name"));
        }
        out.push('\n');
        if !with_log {
            continue;
        }
        if let Some(log) = read["failedLogs"][word(job, "id")].as_str().filter(|l| !l.trim().is_empty()) {
            // the fence stays whole whatever the log holds
            let end = ci::tail_of(log, LOG_LINES, LOG_BYTES).replace("```", "'''");
            out += &format!("```\n{end}\n```\n");
        }
    }
    out
}

/// The task for a red pipeline: the one open already (the source was unticked and ticked again), or
/// a new one. `taken`: those of other pipelines, which may have the same name.
fn open_task(source: &str, head: &Value, reason: &str, whole: bool, taken: &[String]) -> Result<String, String> {
    let run = &head["run"];
    let title = format!("CI is red: {} ({source})", word(head, "name"));
    let open = tasks::list(&tasks::Filter { status: "open,in_progress,blocked".into(), topic: TOPIC.into(), ..Default::default() })?;
    if let Some(t) = open.iter().find(|t| t.title == title && !taken.contains(&t.id)) {
        add_to_task(&t.id, "Red", run, whole, false)?;
        return Ok(t.id.clone());
    }
    let task = |about: String| tasks::Change {
        title: Some(title.clone()),
        details: Some(about),
        topic: Some(TOPIC.into()),
        priority: Some(3),
        ..Default::default()
    };
    let made = tasks::create_as(&task(format!("Run {}\n{}\n{reason}", said(run, whole), word(run, "url"))), &Actor::assistant(), true)
        // a log or a commit that seems to hold a secret in spite of the masking is left where it is
        .or_else(|_| tasks::create_as(&task(format!("The run's page says why: {}", word(run, "url"))), &Actor::assistant(), true))?;
    Ok(made.id)
}

/// A line on the task, while it is open; a green run closes one nobody had begun.
fn add_to_task(id: &str, how: &str, run: &Value, whole: bool, green: bool) -> Result<(), String> {
    let Some(task) = tasks::get(id)? else { return Ok(()) };
    if ended(&task) {
        return Ok(());
    }
    let add = |whole: bool| {
        let line = format!("{how}: run {}", said(run, whole));
        let line_only = tasks::Change { handoff_add: Some(line.clone()), ..Default::default() };
        if green && task.status == "open" {
            let done = tasks::Change { status: Some("done".into()), resolution: Some(line), ..line_only.clone() };
            // one with parts still open is the user's to close
            if tasks::update(id, &done, &Actor::assistant()).is_ok() {
                return Ok(());
            }
        }
        tasks::update(id, &line_only, &Actor::assistant()).map(|_| ())
    };
    // a commit that seems to hold a secret is not written down
    add(whole).or_else(|_| add(false))
}

/// What a pipeline's turn asks for: its task from now on.
async fn act(name: &str, src: &Source, logs: bool, head: &Value, turn: Turn, task: Option<String>, taken: &[String]) -> Result<Option<String>, String> {
    let run = &head["run"];
    match (turn, task) {
        (Turn::Nothing, task) => Ok(task),
        (Turn::Red, _) => {
            let read = ci::for_assistant(&json!(src), Some(word(head, "pipeline")), Some(word(run, "id")), None, None).await;
            let reason = read.map_or_else(|e| if logs { format!("\nWhy could not be read: {e}") } else { "\nWhy could not be read.".into() }, |r| why(&r, logs));
            let task = open_task(name, head, &reason, logs, taken)?;
            crate::server::notify::send(
                &format!("CI is red: {} ({name})", word(head, "name")),
                &format!("Run {}. A task with the reason is in Conduit.", said(run, true)),
            );
            Ok(Some(task))
        }
        (Turn::StillRed, Some(t)) => add_to_task(&t, "Still red", run, logs, false).map(|()| Some(t)),
        (Turn::Green, Some(t)) => add_to_task(&t, "Green again", run, logs, true).map(|()| None),
        (Turn::StillRed | Turn::Green, None) => Ok(None),
    }
}

/// One source, looked at now: how its pipelines stand, and what went wrong with one of them (the
/// others are looked at all the same). `all` is what is known of every pipeline.
async fn look_at(name: &str, src: &Source, logs: bool, all: &mut BTreeMap<String, Kept>) -> Result<(Value, Option<String>), String> {
    let (heads, mut problem) = ci::heads(src).await?;
    let mut shown = Vec::new();
    for head in heads {
        let run = &head["run"];
        let key = format!("{name}\n{}", word(&head, "pipeline"));
        let was = all.get(&key).cloned();
        let again = was.as_ref().is_some_and(|w| head["newer"].as_array().is_some_and(|r| r.iter().any(|id| *id == w.run)));
        // started again: until it ends well or badly, it stands as it stood, not as the run before it
        let now = match was.clone().filter(|_| again) {
            Some(kept) => kept,
            None => {
                let (id, red) = (word(run, "id").to_string(), run["status"] == "failed");
                let turned = turn(was.as_ref(), &id, red);
                let taken: Vec<String> = all.iter().filter(|(k, _)| **k != key).filter_map(|(_, w)| w.task.clone()).collect();
                match act(name, src, logs, &head, turned, was.as_ref().and_then(|w| w.task.clone()), &taken).await {
                    Ok(task) => Kept { run: id, red, task },
                    // not kept: tried again at the next look
                    Err(e) => {
                        problem = Some(format!("{}: {e}", word(&head, "name")));
                        continue;
                    }
                }
            }
        };
        shown.push(json!({
            "name": head["name"], "red": now.red, "task": now.task, "url": run["url"], "at": run["updated"],
        }));
        all.insert(key, now);
    }
    Ok((json!(shown), problem))
}

/// Looks at all that are ticked; those no longer ticked are forgotten.
pub async fn look() -> Result<(), String> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let saved = tokio::task::spawn_blocking(|| assistant::watched(assistant::CI_SOURCES))
        .await
        .map_err(|e| e.to_string())??;
    let mut all = kept()?;
    let before = all.clone();
    all.retain(|key, _| saved.iter().any(|s| key.split('\n').next() == s["name"].as_str()));
    let mut state = BTreeMap::new();
    for entry in &saved {
        let name = word(entry, "name").to_string();
        let src: Result<Source, String> = serde_json::from_value(entry.clone()).map_err(|e| e.to_string());
        let mut seen = json!({ "source": name, "at": db::now(), "heads": [], "issues": [], "problem": null });
        match src {
            Ok(src) => {
                match look_at(&name, &src, entry["aiRead"] == true, &mut all).await {
                    Ok((heads, problem)) => {
                        seen["heads"] = heads;
                        seen["problem"] = json!(problem);
                    }
                    Err(e) => seen["problem"] = json!(e),
                }
                // a token that may read runs only is no reason to say something is wrong
                seen["issues"] = json!(ci::issues(&src).await.unwrap_or_default());
            }
            Err(e) => seen["problem"] = json!(e),
        }
        // written after each: a source that hangs must not have the one before open its task twice
        if all != before {
            keep(&all)?;
        }
        state.insert(name, seen);
    }
    if all != before {
        keep(&all)?;
    }
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = state;
    changed("ci");
    Ok(())
}

/// For as long as Conduit is open.
pub async fn follow() {
    let mut every = tokio::time::interval(EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        if let Err(e) = look().await {
            eprintln!("ci: the pipelines were not looked at ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipeline_says_it_once_when_it_turns_and_not_at_every_look() {
        let kept = |run: &str, red| Kept { run: run.into(), red, task: None };
        for (was, run, red, want) in [
            (None, "1", false, Turn::Nothing),
            (None, "1", true, Turn::Red),
            (Some(kept("1", true)), "1", true, Turn::Nothing),
            (Some(kept("1", true)), "2", true, Turn::StillRed),
            (Some(kept("1", true)), "2", false, Turn::Green),
            // the same run, started again and passed
            (Some(kept("1", true)), "1", false, Turn::Green),
            (Some(kept("1", false)), "2", true, Turn::Red),
            (Some(kept("1", false)), "2", false, Turn::Nothing),
        ] {
            assert_eq!(turn(was.as_ref(), run, red), want, "{was:?} then {run} {red}");
        }
    }

    #[test]
    fn what_the_assistants_may_not_read_is_not_in_the_line() {
        let run = json!({ "id": "9", "number": 41, "title": "Fix the parser", "actor": "ann", "branch": "main", "sha": "1a2b3c4d5" });
        assert_eq!(said(&run, true), "#41 \"Fix the parser\" by ann, on main at 1a2b3c4");
        assert_eq!(said(&run, false), "#41");
    }

    #[test]
    fn the_reason_names_the_job_the_step_and_how_the_log_ends() {
        let read = json!({
            "jobs": [
                { "id": "5", "name": "test", "status": "failed", "steps": [
                    { "name": "Checkout", "status": "success" }, { "name": "pnpm test", "status": "failed" } ] },
                { "id": "6", "name": "lint", "status": "success", "steps": [] },
            ],
            "failedLogs": { "5": "one\n```\nAssertionError: 1 != 2" },
        });

        let said = why(&read, true);

        assert!(said.contains("### test: failed at \"pnpm test\""), "{said}");
        assert!(said.contains("AssertionError: 1 != 2") && !said.contains("lint"), "{said}");
        assert_eq!(said.matches("```").count(), 2, "the log cannot end its own block: {said}");

        let short = why(&read, false);
        assert!(short.contains("pnpm test") && !short.contains("AssertionError"), "{short}");
    }
}
