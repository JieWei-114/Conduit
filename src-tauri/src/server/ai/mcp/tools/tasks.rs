//! Tools on the user's tasks: list, add, update, delete.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{
    assistant,
    panel::{self, tasks},
};

use crate::server::ai::mcp::answer::{each, result};
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskListArgs {
    /// Statuses, comma-separated: open, in_progress, blocked, done, wont_do. Default: open,in_progress,blocked.
    status: Option<String>,
    /// Only this topic's tasks.
    topic: Option<String>,
    /// Only tasks with this tag.
    tag: Option<String>,
    /// Words to find in the title, details or resolution.
    q: Option<String>,
    /// Only the sub-tasks of this task (T12).
    parent: Option<String>,
    /// At most this many. Default 50, at most 200.
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskIdArgs {
    /// The task: its number as the user says it (T12) or its id, from task_list.
    id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskAddOne {
    /// One line: what is to be done.
    title: String,
    /// More: context, what done looks like.
    details: Option<String>,
    /// A topic's name (a project, a feature, a system); a new name makes the topic.
    topic: Option<String>,
    /// Make it a sub-task of this task (T12), in its topic. One level: a sub-task has none.
    parent: Option<String>,
    /// 0 none, 1 low, 2 medium, 3 high, 4 urgent.
    priority: Option<i64>,
    /// YYYY-MM-DD.
    due: Option<String>,
    /// Words to find it by (`deploy`): at most 10, each up to 40 characters; kept lower-case, a leading # dropped.
    tags: Option<Vec<String>>,
    /// The steps, in order.
    steps: Option<Vec<String>>,
    /// true: add even though an open task like it exists (a different thing).
    new: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskAddArgs {
    /// One line: what is to be done (one task; leave out when you give `tasks`).
    title: Option<String>,
    /// More: context, what done looks like.
    details: Option<String>,
    /// A topic's name (a project, a feature, a system); a new name makes the topic. Left out: the topic this session is on.
    topic: Option<String>,
    /// Make it a sub-task of this task (T12), in its topic. One level: a sub-task has none.
    parent: Option<String>,
    /// 0 none, 1 low, 2 medium, 3 high, 4 urgent.
    priority: Option<i64>,
    /// YYYY-MM-DD.
    due: Option<String>,
    /// Words to find it by (`deploy`): at most 10, each up to 40 characters; kept lower-case, a leading # dropped.
    tags: Option<Vec<String>>,
    /// The steps, in order.
    steps: Option<Vec<String>>,
    /// See `new` of each task in `tasks`: add it even though an open task like it is there.
    new: Option<bool>,
    /// Several tasks at once (up to 50), each with the fields above; then leave those out.
    tasks: Option<Vec<TaskAddOne>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskUpdateOne {
    /// The task: its number as the user says it (T12) or its id, from task_list.
    id: String,
    /// The change (see task_update's `change`).
    change: Value,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskUpdateArgs {
    /// The task: T12 or its id. Left out: the task this session is on (the one it started, handed off, or picked with briefing or continue).
    id: Option<String>,
    /// Any of title, details, status (open, in_progress, blocked, done, wont_do), blockedReason, topic, priority 0-4, due (YYYY-MM-DD or null), parent (T12; "" for a task of its own), resolution (needed to close), handoffAdd (a dated line added to its handoff log: what you did, "Next: …"; never overwrites another writer's), handoff (the whole handoff text, replaced: done, the next step, files, branch), snoozeUntil (YYYY-MM-DD or null: not raised as needing a look until then, when the user says they are still on it), tags, steps [{id?, text, done}], links [{kind, ref, label}]; lists are whole. handoff, handoffAdd and snoozeUntil are yours on any task. Left out: kept.
    change: Option<Value>,
    /// Several at once (up to 50): [{id, change}], each answered (locked ones become proposals).
    changes: Option<Vec<TaskUpdateOne>>,
}

pub(super) use crate::server::ai::panel::tasks::next_step;

/// A task with the knowledge and lessons that bear on it, named (get N12 reads one): what the
/// assistant should keep in mind as it works on it, without every note in its context.
pub(super) fn with_related(mut v: Value, t: &tasks::Task) -> Value {
    let text = format!("{} {}", t.title, t.details);
    if let Ok(r) = panel::notes::related(&text, t.topic.as_deref(), 5) {
        if !r.is_empty() {
            v["related"] = json!(r);
        }
    }
    v
}

/// A task as get gives it whole: T12 to call it by rather than its id, and a field only when it
/// says something (an empty text, list or date is left out, and so are the sub-task counts of a
/// task with none). A yes/no and a number always come, as their false and 0 say something.
pub(super) fn task_whole(t: &tasks::Task) -> Value {
    let mut v = json!(t);
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
        if t.sub_total == 0 {
            o.remove("subOpen");
            o.remove("subTotal");
        }
        // the log's lines without their ids; how many it holds only when more than shown
        if let Some(Value::Array(lines)) = o.get_mut("handoffLog") {
            for l in lines.iter_mut().filter_map(Value::as_object_mut) {
                l.remove("id");
            }
        }
        if t.handoff_lines <= t.handoff_log.len() as i64 {
            o.remove("handoffLines");
        }
        o.retain(|_, x| {
            !(x.is_null()
                || x.as_str().is_some_and(str::is_empty)
                || x.as_array().is_some_and(Vec::is_empty))
        });
    }
    v
}

/// The session making the call, if it has one.
pub(crate) fn my_session() -> Option<String> {
    match panel::current() {
        panel::Actor::Assistant { session, .. } => session,
        panel::Actor::You => None,
    }
}

/// The session whose own task and topic a call may default to: none when the call named no
/// conversation on a connection that carries several (it may be another conversation's).
pub(crate) fn picked_session() -> Option<String> {
    if crate::server::ai::mcp::this_call().unnamed {
        return None;
    }
    my_session()
}

/// The task a call names, else the one its session is on.
pub(crate) fn task_or_picked(id: Option<&str>) -> Result<String, String> {
    match id.map(str::trim).filter(|i| !i.is_empty()) {
        Some(i) => Ok(i.to_string()),
        None if crate::server::ai::mcp::this_call().unnamed => Err(
            "name the task (T12): this connection carries several conversations and this call named none (pass `chat`), so the task yours is on is not known".into(),
        ),
        None => my_session()
            .and_then(|s| panel::sessions::picked(&s).0)
            .ok_or_else(|| {
                "name the task (T12): this session is on none yet (it picks one with briefing's task, continue, or by starting or handing off one)".into()
            }),
    }
}

/// A task as task_list gives it: what it is and where it stands, a field only when it says
/// something (a priority, a due date, tags, steps, a parent, sub-tasks, a lock), T12 to call it by.
fn task_line(t: &tasks::Task) -> Value {
    let mut v = json!({ "ref": t.short, "title": t.title, "status": t.status });
    let o = v.as_object_mut().expect("an object");
    if t.priority > 0 {
        o.insert("priority".into(), json!(t.priority));
    }
    if let Some(d) = &t.due {
        o.insert("due".into(), json!(d));
    }
    if let Some(x) = &t.topic {
        o.insert("topic".into(), json!(x));
    }
    if !t.tags.is_empty() {
        o.insert("tags".into(), json!(t.tags));
    }
    if !t.steps.is_empty() {
        let done = t.steps.iter().filter(|s| s.done).count();
        o.insert(
            "steps".into(),
            json!(format!("{done}/{} done", t.steps.len())),
        );
    }
    if let Some(p) = &t.parent {
        o.insert("parent".into(), json!(p));
    }
    if t.sub_total > 0 {
        o.insert(
            "subtasks".into(),
            json!(format!("{}/{} done", t.sub_total - t.sub_open, t.sub_total)),
        );
    }
    if !t.ai_may_edit {
        o.insert("locked".into(), json!(true));
    }
    v
}

/// A task just written, as task_add and task_update answer: what it is now, and of what was
/// written the values as kept (tags as cleaned, steps with their ids, a topic as named); long
/// texts written are named, not sent back. get T12 reads the whole task.
fn task_written(t: &tasks::Task, written: &[String]) -> Value {
    let mut v = task_line(t);
    let o = v.as_object_mut().expect("an object");
    let mut texts = vec![];
    for k in written {
        // the short fields are in the line already
        match k.as_str() {
            "details" | "resolution" | "blockedReason" | "handoff" | "handoffAdd" => {
                texts.push(k.as_str())
            }
            "tags" => {
                o.insert("tags".into(), json!(t.tags));
            }
            "steps" => {
                o.insert("steps".into(), json!(t.steps));
            }
            "links" => {
                o.insert("links".into(), json!(t.links));
            }
            "aiMayEdit" => {
                o.insert("aiMayEdit".into(), json!(t.ai_may_edit));
            }
            // the day as kept; null when it was cleared
            "snoozeUntil" => {
                o.insert("snoozeUntil".into(), json!(t.snooze_until));
            }
            "due" if t.due.is_none() => {
                o.insert("due".into(), Value::Null);
            }
            _ => {}
        }
    }
    if t.status == "blocked" && !t.blocked_reason.is_empty() && !texts.contains(&"blockedReason") {
        o.insert("blockedReason".into(), json!(t.blocked_reason));
    }
    if !texts.is_empty() {
        o.insert("saved".into(), json!(texts));
    }
    // a handoff written: the next step as it now reads, to check it came out right
    if texts.iter().any(|k| k.starts_with("handoff")) {
        if let Some(n) = &t.next {
            o.insert("next".into(), json!(n));
        }
    }
    v
}

/// The fields a change gives, by the names the assistant wrote them with.
pub(crate) fn written(change: &Value) -> Vec<String> {
    change
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

/// What a change did, in a few words for the session's record (and a later `lastWork`): the
/// status it moved to, else the fields it wrote ("status done, resolution", "handoff").
fn what_changed(change: &Value) -> String {
    written(change)
        .iter()
        .map(|k| match (k.as_str(), change[k].as_str()) {
            ("status", Some(s)) => format!("status {s}"),
            _ => k.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The most tasks added or changed in one call.
pub(crate) const TASKS_AT_ONCE: usize = 50;

/// One task added, as task_add answers it.
fn add_task(a: TaskAddOne) -> Result<Value, String> {
    let mut keys = vec!["title".to_string()];
    for (k, given) in [
        ("details", a.details.is_some()),
        ("tags", a.tags.is_some()),
        ("steps", a.steps.is_some()),
    ] {
        if given {
            keys.push(k.into());
        }
    }
    // no topic and no task it is part of: the topic this session is on
    let topic = match (&a.topic, &a.parent) {
        (None, None) => picked_session().and_then(|s| panel::sessions::picked(&s).1),
        _ => a.topic,
    };
    let ch = tasks::Change {
        title: Some(a.title),
        details: a.details,
        topic,
        parent: a.parent,
        priority: a.priority,
        due: a.due.map(Some),
        tags: a.tags,
        steps: a.steps.map(|s| {
            s.into_iter()
                .map(|text| tasks::Step {
                    id: String::new(),
                    text,
                    done: false,
                })
                .collect()
        }),
        ..Default::default()
    };
    let t = tasks::create_as(&ch, &panel::current(), a.new.unwrap_or(false))?;
    assistant::record(&format!("Added the task {}", t.title));
    let mut v = json!({ "task": task_written(&t, &keys) });
    // the user's Rules lock new tasks, the assistant's own too: said at once, not found out at
    // the first change
    if !t.ai_may_edit {
        v["locked"] = json!("the user's Rules lock new tasks, yours too: a change you make to it waits in the inbox as a proposal; its handoff and snoozeUntil you write directly");
    }
    Ok(v)
}

/// One task changed (or the change proposed), as task_update answers it.
fn update_task(id: &str, change: &Value) -> Result<Value, String> {
    let ch: tasks::Change = serde_json::from_value(change.clone())
        .map_err(|e| format!("the change could not be read: {e}"))?;
    match tasks::update(id, &ch, &panel::current())? {
        tasks::Outcome::Done(t) => {
            assistant::record(&format!(
                "Changed {} \"{}\": {}",
                t.short,
                t.title,
                what_changed(change)
            ));
            // started or handed off: the task this session is on from now on
            let starts = change.get("status").and_then(Value::as_str) == Some("in_progress");
            let hands_off = change.get("handoff").is_some() || change.get("handoffAdd").is_some();
            if starts || (hands_off && !matches!(t.status.as_str(), "done" | "wont_do")) {
                if let Some(s) = picked_session() {
                    panel::sessions::pick_task(&s, &t.id);
                }
            }
            // its task's last open part closed: that task may be done too
            let closed = matches!(t.status.as_str(), "done" | "wont_do");
            let whole = match (&t.parent, closed) {
                (Some(p), true) => tasks::get(p)?.filter(|p| {
                    p.sub_open == 0 && !matches!(p.status.as_str(), "done" | "wont_do")
                }),
                _ => None,
            };
            let mut brief = task_written(&t, &written(change));
            // starting on it: what bears on it, named
            if t.status == "in_progress" && change.get("status").is_some() {
                brief = with_related(brief, &t);
            }
            Ok(match whole {
                Some(p) => {
                    json!({ "task": brief, "next": format!("every sub-task of {} \"{}\" is closed: close it too if it is done", p.short, p.title) })
                }
                None => json!({ "task": brief }),
            })
        }
        tasks::Outcome::Proposed { inbox_id, why } => {
            assistant::record(&format!("Proposed a change to a task ({why})"));
            Ok(
                json!({ "proposed": inbox_id, "why": why, "status": "waiting for the user in the inbox; the task is unchanged until they approve" }),
            )
        }
    }
}

#[tool_router(router = tasks_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "The user's tasks, most urgent first: number (T12), title, status, and what says something (priority, due, topic, tags, steps done, the task it is part of, its sub-tasks done, locked); get T12 reads one whole. A list cut at `limit` says so in `more`."
    )]
    async fn task_list(
        &self,
        Parameters(a): Parameters<TaskListArgs>,
    ) -> Result<CallToolResult, McpError> {
        let f = tasks::Filter {
            status: a
                .status
                .unwrap_or_else(|| "open,in_progress,blocked".into()),
            topic: a.topic.unwrap_or_default(),
            tag: a.tag.unwrap_or_default(),
            q: a.q.unwrap_or_default(),
            parent: match a.parent.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => match panel::db::canon("tasks", 'T', p) {
                    Ok(id) => id,
                    Err(e) => return result(Err(e)),
                },
                None => String::new(),
            },
            limit: Some(a.limit.unwrap_or(50).min(200)),
        };
        result(tasks::list_counted(&f).map(|(ts, total)| {
            let mut v = json!({ "tasks": ts.iter().map(task_line).collect::<Vec<_>>() });
            // cut at the limit: said, with how to see the rest
            if total > ts.len() {
                v["more"] = json!(format!(
                    "{} of {total} shown: pass a larger limit (at most 200), or narrow with status, topic, tag or q",
                    ts.len()
                ));
            }
            v
        }))
    }

    #[tool(
        description = "Add a task, or several (`tasks`, up to 50); `parent` (T12) makes it a sub-task (topic, task, sub-task: no deeper). One like an open task of its topic is refused with its number: change that one."
    )]
    async fn task_add(
        &self,
        Parameters(a): Parameters<TaskAddArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(many) = a.tasks {
            if a.title.is_some() {
                return result(Err(
                    "give either one task's fields or `tasks`, not both".into()
                ));
            }
            return result(each(many, add_task));
        }
        let Some(title) = a.title else {
            return result(Err("give the task's title (or `tasks` for several)".into()));
        };
        result(add_task(TaskAddOne {
            title,
            details: a.details,
            topic: a.topic,
            parent: a.parent,
            priority: a.priority,
            due: a.due,
            tags: a.tags,
            steps: a.steps,
            new: a.new,
        }))
    }

    #[tool(
        description = "Change a task (T12, or the one this session is on), or several (`changes`, up to 50). Keep its handoff current with `handoffAdd` (a line added, not the whole text resent). Closing one (done, wont_do) needs `resolution`. One the user locked or closed: the change waits in the inbox as a proposal."
    )]
    async fn task_update(
        &self,
        Parameters(a): Parameters<TaskUpdateArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Some(many) = a.changes {
            if a.id.is_some() {
                return result(Err(
                    "give either one task's id and change or `changes`, not both".into(),
                ));
            }
            return result(each(many, |c| update_task(&c.id, &c.change)));
        }
        let Some(change) = a.change else {
            return result(Err(
                "give the change (and the task's id, or `changes` for several)".into(),
            ));
        };
        match task_or_picked(a.id.as_deref()) {
            Ok(id) => result(update_task(&id, &change)),
            Err(e) => result(Err(e)),
        }
    }

    #[tool(
        description = "Ask the user to delete a task (T12 or its id); always waits in the inbox."
    )]
    async fn task_delete(
        &self,
        Parameters(a): Parameters<TaskIdArgs>,
    ) -> Result<CallToolResult, McpError> {
        let t = match tasks::get(&a.id) {
            Ok(Some(t)) => t,
            Ok(None) => return result(Err(format!("there is no task {}", a.id))),
            Err(e) => return result(Err(e)),
        };
        // filed under the task's id, whichever way it was named (T12 or the id)
        let r = panel::inbox::propose(
            &format!("Delete task: {}", t.title),
            json!({ "type": "task.delete", "task": t.id, "before": t }),
            Some(&t.id),
            &panel::current(),
        );
        result(r.map(|id| json!({ "proposed": id, "status": "waiting for the user in the inbox" })))
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_task_read_whole_is_called_by_its_number_and_leaves_out_what_says_nothing() {
        use serde_json::json;
        // Arrange: a task with no handoff, links, steps, sub-tasks or dates yet
        let t = super::tasks::Task {
            id: "0b5f6c1e-uuid".into(),
            short: "T12".into(),
            title: "Move the consumer".into(),
            details: String::new(),
            status: "open".into(),
            blocked_reason: String::new(),
            topic: Some("decoupling".into()),
            parent: None,
            sub_open: 0,
            sub_total: 0,
            priority: 0,
            due: None,
            resolution: String::new(),
            resolution_by: None,
            handoff: String::new(),
            handoff_at: None,
            handoff_by: None,
            handoff_log: vec![],
            handoff_lines: 0,
            next: None,
            handoff_set_at: None,
            snooze_until: None,
            ai_may_edit: false,
            tags: vec![],
            steps: vec![],
            links: vec![],
            created_by: "assistant".into(),
            created_at: "2026-12-11T00:00:00Z".into(),
            updated_at: "2026-12-11T00:00:00Z".into(),
            closed_at: None,
            closed_by: None,
        };
        // Act
        let v = super::task_whole(&t);
        // Assert: no id (T12 calls it), nothing empty, and a no or a 0 still said
        let o = v.as_object().unwrap();
        assert_eq!(v["ref"], json!("T12"));
        for gone in [
            "id",
            "details",
            "blockedReason",
            "parent",
            "subOpen",
            "subTotal",
            "due",
            "resolution",
            "handoff",
            "handoffAt",
            "snoozeUntil",
            "tags",
            "steps",
            "links",
            "closedAt",
        ] {
            assert!(!o.contains_key(gone), "{gone}: {v}");
        }
        assert_eq!(v["aiMayEdit"], json!(false));
        assert_eq!(v["priority"], json!(0));
        // a task with sub-tasks says how many are open, 0 included
        let parent = super::tasks::Task {
            sub_open: 0,
            sub_total: 3,
            ..t
        };
        let v = super::task_whole(&parent);
        assert_eq!(
            (v["subOpen"].clone(), v["subTotal"].clone()),
            (json!(0), json!(3))
        );
    }

    /// What the assistant writes into a task is checked as a note is: no secret in any text, a
    /// blocked task says by what, a snooze is not for a day gone by, an empty date clears it,
    /// and what was set is said back.
    #[test]
    fn the_assistant_writes_tasks_without_secrets_and_with_dates_that_mean_something() {
        use serde_json::json;
        let _g = super::tasks::tests::fresh();
        // a token in the title, or in a handoff, is refused in the words a note's is
        let e = super::add_task(super::TaskAddOne {
            title: "Call it with ghp_LeakedTokenValue1234567890abcd".into(),
            details: None,
            topic: None,
            parent: None,
            priority: None,
            due: None,
            tags: None,
            steps: None,
            new: None,
        })
        .unwrap_err();
        assert!(e.contains("looks like it holds a secret"), "{e}");
        let t = super::add_task(super::TaskAddOne {
            title: "Move the consumer".into(),
            details: None,
            topic: None,
            parent: None,
            priority: None,
            due: Some("2030-01-01".into()),
            tags: None,
            steps: None,
            new: None,
        })
        .unwrap();
        let r = t["task"]["ref"].as_str().unwrap().to_string();
        for leak in [
            json!({ "handoff": "Next: log in with password=Hunter2Hunter2" }),
            json!({ "resolution": "used Bearer ghp_LeakedTokenValue1234567890abcd" }),
            json!({ "steps": [{ "text": "export AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "done": false }] }),
        ] {
            let e = super::update_task(&r, &leak).unwrap_err();
            assert!(e.contains("looks like it holds a secret"), "{leak}: {e}");
        }
        // blocked needs a reason
        let e = super::update_task(&r, &json!({ "status": "blocked" })).unwrap_err();
        assert!(e.contains("blockedReason"), "{e}");
        let v = super::update_task(
            &r,
            &json!({ "status": "blocked", "blockedReason": "UAT is down" }),
        )
        .unwrap();
        assert_eq!(
            (v["task"]["status"].clone(), v["task"]["saved"].clone()),
            (json!("blocked"), json!(["blockedReason"]))
        );
        // a day gone by is no snooze; a day to come is said back, and "" clears it
        let e = super::update_task(&r, &json!({ "snoozeUntil": "2020-01-01" })).unwrap_err();
        assert!(e.contains("not one gone by"), "{e}");
        let v = super::update_task(&r, &json!({ "snoozeUntil": "2031-02-03" })).unwrap();
        assert_eq!(v["task"]["snoozeUntil"], json!("2031-02-03"));
        let v = super::update_task(&r, &json!({ "snoozeUntil": "", "due": "" })).unwrap();
        assert_eq!(
            (v["task"]["snoozeUntil"].clone(), v["task"]["due"].clone()),
            (json!(null), json!(null))
        );
        let now = super::tasks::get(&r).unwrap().unwrap();
        assert_eq!((now.snooze_until, now.due), (None, None));
        // a summary is refused a secret too
        let e = super::panel::overview::write(
            "global",
            "",
            "deployed with token=ghp_LeakedTokenValue1234567890abcd",
            &super::panel::Actor::assistant(),
        )
        .unwrap_err();
        assert!(e.contains("looks like it holds a secret"), "{e}");
    }

    /// A list cut at its limit says how many there are in all, not as if that were all.
    #[tokio::test]
    // the store's test guard is held across the call on purpose: no other test may use it
    #[allow(clippy::await_holding_lock)]
    async fn a_task_list_cut_at_its_limit_says_so() {
        use rmcp::handler::server::wrapper::Parameters;
        let _g = super::tasks::tests::fresh();
        for t in ["one", "two thing", "three things here"] {
            super::tasks::create(
                &serde_json::from_value(serde_json::json!({ "title": t })).unwrap(),
                &super::panel::Actor::You,
            )
            .unwrap();
        }
        let list = |limit| async move {
            let r = crate::server::ai::mcp::Conduit::new()
                .task_list(Parameters(super::TaskListArgs {
                    status: None,
                    topic: None,
                    tag: None,
                    q: None,
                    parent: None,
                    limit,
                }))
                .await
                .unwrap();
            serde_json::from_str::<serde_json::Value>(&r.content[0].as_text().unwrap().text)
                .unwrap()
        };
        let cut = list(Some(2)).await;
        assert_eq!(cut["tasks"].as_array().unwrap().len(), 2);
        assert!(
            cut["more"].as_str().unwrap().starts_with("2 of 3 shown"),
            "{cut}"
        );
        assert!(list(None).await.get("more").is_none());
    }

    /// What the sessions before did on a task is what changed it, said in a way worth reading:
    /// not the lists and reads that named it, nor the calls that failed.
    #[test]
    fn last_work_on_a_task_is_what_changed_it() {
        use serde_json::json;
        let _g = super::tasks::tests::fresh();
        let call = |tool: &str, ok: bool, summary: &str| {
            super::panel::sessions::record(&super::panel::sessions::Call {
                session: None,
                tool,
                agent: None,
                ok,
                summary,
                args: &json!({ "id": "T7" }),
                result: "",
                ms: 1,
                bytes_out: 0,
            })
        };
        call("get", true, "Called get");
        call(
            "task_update",
            false,
            "the change could not be read: unknown field `stauts`",
        );
        call(
            "task_update",
            true,
            "Changed T7 \"Move the consumer\": status in_progress, handoff",
        );
        call("http_prepare", true, "Prepared GET /health");
        let work = super::panel::sessions::calls_about(&["T7"], 8).unwrap();
        let tools: Vec<&str> = work.iter().map(|w| w["tool"].as_str().unwrap()).collect();
        assert_eq!(tools, ["http_prepare", "task_update"], "{work:?}");
        assert_eq!(
            work[1]["what"],
            json!("Changed T7 \"Move the consumer\": status in_progress, handoff")
        );
        assert_eq!(
            super::what_changed(&json!({ "status": "done", "resolution": "x" })),
            "status done, resolution"
        );
    }

    #[test]
    fn the_next_step_is_the_step_without_its_label() {
        for (handoff, next) in [
            (
                "Done: the schema\nNext: run the migration on UAT",
                "run the migration on UAT",
            ),
            ("- **Next step:** open a PR", "open a PR"),
            ("下一步：跑 UAT 迁移", "跑 UAT 迁移"),
            // one line saying both, as a line added to the log often does
            ("Done: the schema. Next: run it", "run it"),
            ("完成：表结构。下一步：跑迁移", "跑迁移"),
            // a word that only starts with "next" is no label
            ("Nextcloud: set up", "Nextcloud: set up"),
            ("Only a line", "Only a line"),
        ] {
            assert_eq!(
                super::next_step(handoff).as_deref(),
                Some(next),
                "{handoff}"
            );
        }
    }
}
