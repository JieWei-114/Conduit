//! The briefing a session starts with, and `get`, which reads a task or a note whole.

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

use super::tasks::{next_step, task_or_picked, task_whole, with_related};
use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::instructions::rules_once;
use crate::server::ai::mcp::news::needs_look_once;
use crate::server::ai::mcp::Conduit;

/// The briefing's tasks in progress, blocked or overdue, as task_list gives a task: T12, its
/// title, its topic, and what the list is about (why it is blocked, when it was due).
fn brief_tasks(list: &Value, extra: Option<&str>) -> Value {
    let lines: Vec<Value> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let mut v = json!({ "ref": t["ref"], "title": t["title"] });
            let o = v.as_object_mut().expect("an object");
            if t["topic"].is_string() {
                o.insert("topic".into(), t["topic"].clone());
            }
            if let (Some(k), Some(x)) = (extra, t["extra"].as_str().filter(|x| !x.is_empty())) {
                o.insert(k.into(), json!(x));
            }
            let next = t["next"]
                .as_str()
                .map(str::to_string)
                .or_else(|| t["handoff"].as_str().and_then(next_step));
            if let Some(next) = next {
                o.insert("next".into(), json!(next));
            }
            v
        })
        .collect();
    json!(lines)
}

/// The task a briefing picks up, as it gives it: where it stands (its handoff, its latest log
/// lines, the next step), the rest left to `get`.
fn picked_up(t: &tasks::Task) -> Value {
    let mut v = json!({ "ref": t.short, "title": t.title, "status": t.status });
    let o = v.as_object_mut().expect("an object");
    if let Some(n) = &t.next {
        o.insert("next".into(), json!(n));
    }
    if !t.handoff.trim().is_empty() {
        o.insert("handoff".into(), json!(panel::clip(&t.handoff, 1200)));
    }
    let log: Vec<Value> = t
        .handoff_log
        .iter()
        .take(3)
        .map(|e| json!({ "at": e.at, "by": e.who.as_deref().unwrap_or(&e.by), "kind": e.kind, "text": e.text }))
        .collect();
    if !log.is_empty() {
        o.insert("handoffLog".into(), json!(log));
    }
    o.insert(
        "how".into(),
        json!(format!("get {} reads it whole (with: related, lastWork); keep its handoff current with handoffAdd", t.short)),
    );
    v
}

/// What `get` brings besides a task, by the names it takes.
const GET_WITH: &[&str] = &["related", "lastWork"];

/// A task's sections that are fields of its own, besides its details' headings.
const TASK_FIELDS: &[&str] = &["handoff", "details", "steps", "links", "resolution"];

/// The start of a text, for an outline: its first lines of prose (no heading, no code fence),
/// up to a blank line or the next heading, clipped.
fn summary_of(text: &str, max: usize) -> Option<String> {
    let mut words: Vec<&str> = vec![];
    for l in text.lines().map(str::trim) {
        let prose =
            !(l.is_empty() || l.starts_with('#') || l.starts_with("```") || l.starts_with("~~~"));
        if prose {
            words.push(l);
        } else if !words.is_empty() {
            break;
        }
    }
    (!words.is_empty()).then(|| panel::clip(&words.join(" "), max))
}

/// A long text in an outline: how long, its headings, how it starts.
fn text_outline(text: &str) -> Option<Value> {
    if text.trim().is_empty() {
        return None;
    }
    let mut v = json!({ "chars": text.chars().count() });
    let heads = panel::sections::outline(text);
    if !heads.is_empty() {
        v["headings"] = json!(heads);
    }
    if let Some(s) = summary_of(text, 200) {
        v["summary"] = json!(s);
    }
    Some(v)
}

/// A task in outline: what it is, where it stands, how its texts are laid out, not the texts.
fn task_outline(t: &tasks::Task) -> Value {
    let mut v = task_whole(t);
    let o = v.as_object_mut().expect("an object");
    for k in [
        "details",
        "handoff",
        "handoffLog",
        "handoffLines",
        "steps",
        "links",
        "resolution",
        "blockedReason",
    ] {
        o.remove(k);
    }
    if let Some(d) = text_outline(&t.details) {
        o.insert("details".into(), d);
    }
    if !t.handoff.trim().is_empty() || t.handoff_lines > 0 {
        let mut h = json!({ "chars": t.handoff.chars().count(), "lines": t.handoff_lines });
        if let Some(e) = t.handoff_log.first() {
            h["last"] = json!(panel::clip(&e.text, 160));
        }
        o.insert("handoff".into(), h);
    }
    if !t.steps.is_empty() {
        let done = t.steps.iter().filter(|s| s.done).count();
        o.insert(
            "steps".into(),
            json!(format!("{done}/{} done", t.steps.len())),
        );
    }
    if !t.resolution.is_empty() {
        o.insert("resolution".into(), json!(panel::clip(&t.resolution, 160)));
    }
    if !t.blocked_reason.is_empty() {
        o.insert(
            "blockedReason".into(),
            json!(panel::clip(&t.blocked_reason, 160)),
        );
    }
    v
}

/// One section of a task: one of its own fields, or a `## heading` of its details.
fn task_section(t: &tasks::Task, wanted: &str, nth: Option<usize>) -> Result<Value, String> {
    let mut v = json!({ "ref": t.short, "title": t.title });
    let field = wanted.trim().trim_start_matches('#').trim().to_lowercase();
    match field.as_str() {
        "handoff" => {
            // the log as far back as a reader may want, not just the latest few
            let (log, lines) = tasks::handoff_log(&t.id, 20)?;
            v["handoff"] = json!(t.handoff);
            if let Some(at) = &t.handoff_at {
                v["handoffAt"] = json!(at);
            }
            if let Some(n) = &t.next {
                v["next"] = json!(n);
            }
            let log: Vec<Value> = log
                .iter()
                .map(|e| {
                    let mut l = json!({ "at": e.at, "by": e.by, "kind": e.kind, "text": e.text });
                    if let Some(w) = &e.who {
                        l["who"] = json!(w);
                    }
                    l
                })
                .collect();
            if !log.is_empty() {
                v["handoffLog"] = json!(log);
            }
            if lines > 20 {
                v["handoffLines"] = json!(lines);
            }
        }
        "details" => v["details"] = json!(t.details),
        "steps" => v["steps"] = json!(t.steps),
        "links" => v["links"] = json!(t.links),
        "resolution" => v["resolution"] = json!(t.resolution),
        _ => {
            let s = panel::sections::find(&t.details, wanted, nth).map_err(|e| {
                format!(
                    "{e} (in its details; a task's own parts: {})",
                    TASK_FIELDS.join(", ")
                )
            })?;
            v["section"] = json!(format!("{} {}", "#".repeat(s.level), s.heading));
            v["text"] = json!(panel::sections::body(&t.details, &s));
        }
    }
    Ok(v)
}

/// A note in outline: what it is, how long, its headings, how it starts.
fn note_outline(n: &panel::notes::Note) -> Value {
    let mut v = super::notes::note_whole(n);
    let o = v.as_object_mut().expect("an object");
    o.remove("body");
    o.remove("answer");
    if let Some(b) = text_outline(&n.body) {
        o.insert("body".into(), b);
    }
    if !n.answer.trim().is_empty() {
        o.insert("answer".into(), json!(panel::clip(&n.answer, 200)));
    }
    v
}

/// One section of a note: a `## heading` of its text, or a question's answer.
fn note_section(n: &panel::notes::Note, wanted: &str, nth: Option<usize>) -> Result<Value, String> {
    let mut v = json!({ "ref": n.short, "title": n.title });
    if wanted.trim().eq_ignore_ascii_case("answer") {
        v["answer"] = json!(n.answer);
        return Ok(v);
    }
    let s = panel::sections::find(&n.body, wanted, nth)?;
    v["section"] = json!(format!("{} {}", "#".repeat(s.level), s.heading));
    v["text"] = json!(panel::sections::body(&n.body, &s));
    Ok(v)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BriefingArgs {
    /// The topic you are working on (a project, a feature, a system), if any.
    topic: Option<String>,
    /// The task you are picking up (T12), if any: this session is on it from now on (later calls default to it), its topic is the briefing's, and its handoff comes with it.
    task: Option<String>,
    /// The agent you are acting as, if the user named one.
    agent: Option<String>,
    /// true once your context was summarized or cleared: the rules and each explanation come
    /// again (otherwise once a session).
    again: Option<bool>,
    /// Your conversation's key (C12), as Conduit's hook or your last briefing gave it; left out on
    /// your first briefing (it gives one).
    // read where every call is routed to its conversation (`mcp::call_tool`); declared here so
    // the assistant is told of it
    #[allow(dead_code)]
    chat: Option<String>,
    /// The folder you work in (its absolute path), when Conduit does not know it: this session then reads as that project.
    folder: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
struct GetArgs {
    /// Its number as the user says it (T12, N3), or its id. Left out: the task this session is on.
    id: Option<String>,
    /// `outline`: what it is and how it is laid out (its headings, a summary, the next step), not its texts.
    part: Option<String>,
    /// One part only: a `## heading` of a note's text or a task's details (`Decisions`, or `## Decisions` for that level); of a task also handoff (with its log), details, steps, links, resolution; of a question, answer.
    section: Option<String>,
    /// Which of several sections with the same heading (1 for the first).
    nth: Option<usize>,
    /// Of a task, what to bring besides: related (the knowledge and lessons that bear on it), lastWork (what the last sessions did on it).
    with: Option<Vec<String>>,
}

/// What a briefing is about: a topic, an agent, or neither.
struct Here {
    topic: Option<String>,
    agent: Option<String>,
}

/// The topics and agents a briefing leaves out, each with what it holds: knowledge and lessons,
/// open questions, its latest summary's date, open tasks. One with any of these is named, so a
/// briefing without a topic still shows where the work is.
fn elsewhere(ctx: &Here, summaries: &[panel::overview::Summary]) -> Vec<Value> {
    use std::collections::BTreeMap;
    let mut at: BTreeMap<(String, String), serde_json::Map<String, Value>> = BTreeMap::new();
    let here = |scope: &str, name: &str| match scope {
        "topic" => ctx
            .topic
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(name)),
        "agent" => ctx
            .agent
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(name)),
        _ => true,
    };
    for (name, known, open) in panel::notes::by_topic().unwrap_or_default() {
        if here("topic", &name) {
            continue;
        }
        let o = at.entry(("topic".into(), name)).or_default();
        if known > 0 {
            o.insert("knowledge".into(), json!(known));
        }
        if open > 0 {
            o.insert("openQuestions".into(), json!(open));
        }
    }
    for s in summaries.iter().filter(|s| s.scope != "global") {
        let Some(name) = s.name.as_deref() else {
            continue;
        };
        if !here(&s.scope, name) {
            at.entry((s.scope.clone(), name.to_string()))
                .or_default()
                .insert(
                    "summary".into(),
                    json!(s.created_at.get(..10).unwrap_or(&s.created_at)),
                );
        }
    }
    let open = panel::tasks::list(&panel::tasks::Filter {
        status: "open,in_progress,blocked".into(),
        ..Default::default()
    })
    .unwrap_or_default();
    let mut tasks: BTreeMap<String, usize> = BTreeMap::new();
    for t in open {
        if let Some(name) = t.topic.filter(|n| !here("topic", n)) {
            *tasks.entry(name).or_default() += 1;
        }
    }
    for (name, n) in tasks {
        at.entry(("topic".into(), name))
            .or_default()
            .insert("openTasks".into(), json!(n));
    }
    at.into_iter()
        .map(|((scope, name), mut o)| {
            o.insert("scope".into(), json!(scope));
            o.insert("name".into(), json!(name));
            Value::Object(o)
        })
        .collect()
}

/// A folder as the assistant names it: an absolute path, without a trailing `/`, of a sane
/// length and no control characters; none otherwise.
fn folder_of(given: &str) -> Option<String> {
    let f = given.trim().trim_end_matches('/');
    (f.starts_with('/') && f.len() > 1 && f.len() <= 1024 && !f.chars().any(char::is_control))
        .then(|| f.to_string())
}

/// The explanations (`how`) each session was given already: one is said once a session, with
/// the first briefing that has it, not again with every briefing.
static TOLD_HOW: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashMap<String, std::collections::HashSet<&'static str>>>,
> = once_cell::sync::Lazy::new(Default::default);

/// The session's connection went: the explanations it was given are no longer kept for it.
pub(crate) fn forget(session: &str) {
    TOLD_HOW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session);
}

/// Whether `session` is yet to be told the `how` named `what` (now told). A connection with no
/// session cannot be told apart: it is told every time.
fn how_untold(session: Option<&str>, what: &'static str) -> bool {
    match session {
        Some(s) => TOLD_HOW
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(s.to_string())
            .or_default()
            .insert(what),
        None => true,
    }
}

/// Notes that look duplicate or stale (none the user keeps from the assistant), for it to
/// propose their cleanup: a few by number, how many in all. None when there are none.
fn tidy_hint() -> Option<Value> {
    let dup = panel::notes::duplicates(true).unwrap_or_default();
    let stale = panel::notes::looks_stale().unwrap_or_default();
    if dup.is_empty() && stale.is_empty() {
        return None;
    }
    let mut v = json!({
        "how": "check them (get N12) when it suits; then propose the cleanup in one go: note_delete, each with its reason (duplicate or merged with `of`, stale, answered). The tidy prompt lists them all",
    });
    if !dup.is_empty() {
        v["duplicates"] = json!(dup
            .iter()
            .take(5)
            .map(|g| g.iter().map(|n| n.short.clone()).collect::<Vec<_>>())
            .collect::<Vec<_>>());
        if dup.len() > 5 {
            v["duplicateGroups"] = json!(dup.len());
        }
    }
    if !stale.is_empty() {
        v["stale"] = json!(stale
            .iter()
            .take(10)
            .map(|n| n.short.clone())
            .collect::<Vec<_>>());
        if stale.len() > 10 {
            v["staleCount"] = json!(stale.len());
        }
    }
    Some(v)
}

/// Notes' counts as the briefing gives them: each kind there is, and its questions once, as how
/// many are open and how many closed (answered or taken back), what is none left out.
fn lean_counts(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        let all = o.remove("question").and_then(|x| x.as_i64()).unwrap_or(0);
        let open = o
            .remove("openQuestions")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        let mut q = serde_json::Map::new();
        if open > 0 {
            q.insert("open".into(), json!(open));
        }
        if all > open {
            q.insert("closed".into(), json!(all - open));
        }
        if !q.is_empty() {
            o.insert("question".into(), Value::Object(q));
        }
        o.retain(|_, x| x.as_i64() != Some(0));
    }
    v
}

/// What says nothing taken out, all the way down: a null, an empty list or text, an object left
/// empty. A 0 or a false stays: those say something (an empty inbox).
fn prune(v: &mut Value) {
    match v {
        Value::Object(o) => {
            for x in o.values_mut() {
                prune(x);
            }
            o.retain(|_, x| {
                !(x.is_null()
                    || x.as_str().is_some_and(str::is_empty)
                    || x.as_array().is_some_and(Vec::is_empty)
                    || x.as_object().is_some_and(serde_json::Map::is_empty))
            });
        }
        Value::Array(a) => a.iter_mut().for_each(prune),
        _ => {}
    }
}

#[tool_router(router = briefing_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Call first, and again when you change topic or agent: the user's instructions, what Notes holds (counts; of a topic, the knowledge and lessons that bear on it), the latest summaries, what waits for the user, and the other topics and agents with what they hold. Pass the agent the user names."
    )]
    async fn briefing(
        &self,
        Parameters(a): Parameters<BriefingArgs>,
    ) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        let (session, conn_agent) = match &me {
            panel::Actor::Assistant { session, agent } => (session.clone(), agent.clone()),
            panel::Actor::You => (None, None),
        };
        // a connection made with an agent's token is told the rules about its agent's tools only
        let allowed = conn_agent
            .as_deref()
            .and_then(|n| panel::agents::agent(n).ok().flatten())
            .and_then(|g| g.tools);
        let this = crate::server::ai::mcp::this_call();
        // a client that tells Conduit no folder (no MCP roots): the one the assistant names
        if let (Some(s), Some(f)) = (session.as_deref(), a.folder.as_deref().and_then(folder_of)) {
            panel::sessions::give_project(s, &f);
        }
        let again = a.again == Some(true);
        if again {
            if let Some(s) = session.as_deref() {
                forget(s);
            }
        }
        let rules = rules_once(session.as_deref(), allowed.as_deref(), again);
        // a connection made with an agent's token is that agent, whatever it asks for
        let agent = conn_agent.or(a.agent.clone());
        // the task picked up: the session is on it, and its topic is the briefing's
        let picked = match a.task.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            Some(r) => match tasks::get(r) {
                Ok(Some(t)) => Some(t),
                Ok(None) => return result(Err(format!("there is no task {r}"))),
                Err(e) => return result(Err(e)),
            },
            None => None,
        };
        let mut a = a;
        if a.topic.is_none() {
            a.topic = picked.as_ref().and_then(|t| t.topic.clone());
        }
        // the session is about this topic from now on (Sessions shows it)
        if let (Some(s), Some(t)) = (
            session.as_deref(),
            a.topic.as_deref().map(str::trim).filter(|t| !t.is_empty()),
        ) {
            panel::sessions::set_topic(s, t);
        }
        if let (Some(s), Some(t)) = (session.as_deref(), &picked) {
            panel::sessions::pick_task(s, &t.id);
        }
        let ctx = Here {
            topic: a.topic.clone(),
            agent: agent.clone(),
        };
        let summaries = panel::overview::versions(None, "").unwrap_or_default();
        let summaries_all = summaries.clone();
        let wanted: Vec<_> = summaries
            .into_iter()
            .filter(|s| {
                s.scope == "global"
                    || (s.scope == "topic"
                        && s.name
                            .as_deref()
                            .zip(a.topic.as_deref())
                            .is_some_and(|(n, t)| n.eq_ignore_ascii_case(t)))
                    || (s.scope == "agent"
                        && s.name
                            .as_deref()
                            .zip(agent.as_deref())
                            .is_some_and(|(n, g)| n.eq_ignore_ascii_case(g)))
            })
            .map(
                |s| json!({ "scope": s.scope, "name": s.name, "body": s.body, "at": s.created_at }),
            )
            .collect();
        let status = panel::overview::status().unwrap_or(Value::Null);
        let agent_def = match agent.as_deref() {
            Some(n) => match panel::agents::agent(n) {
                Ok(Some(d)) => {
                    let mut v = json!(d);
                    // no tool at all: said in words, since an empty list is left out below and
                    // its absence reads as every tool
                    if v["tools"].as_array().is_some_and(Vec::is_empty) {
                        v["tools"] = json!("none: this agent may use no tool");
                    }
                    v
                }
                _ => json!(format!(
                    "there is no agent named {n}; list them with agent_list"
                )),
            },
            None => Value::Null,
        };
        assistant::record(&format!(
            "Read the briefing{}",
            a.topic
                .as_deref()
                .map(|t| format!(" for {t}"))
                .unwrap_or_default()
        ));
        let elsewhere = elsewhere(&ctx, &summaries_all);
        // once a session, of its topic when it is on one
        let needs_look = session.as_deref().map(|s| needs_look_once(s, 5));
        // notes: how many, not what (read when the work calls for it); of a topic, the knowledge
        // and lessons that bear on it by name
        let topic = a.topic.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let notes = panel::notes::counts(None).map(lean_counts).map(|mut all| {
            if let Some(t) = topic {
                all["thisTopic"] = panel::notes::counts(Some(t))
                    .map(lean_counts)
                    .unwrap_or(Value::Null);
                let related = panel::notes::related(t, Some(t), 8).unwrap_or_default();
                if !related.is_empty() {
                    all["related"] = json!(related);
                }
            }
            if how_untold(session.as_deref(), "notes") {
                all["how"] = json!("note_list (kind, topic, q) finds them; get N12 reads one whole; the ones that bear on a task come with it as you start it");
            }
            all
        });
        let elsewhere_how = (!elsewhere.is_empty() && how_untold(session.as_deref(), "elsewhere"))
            .then_some("call briefing again with that topic (or agent) when the work touches it");
        // once a session: notes that look duplicate or stale, so the assistant proposes a cleanup
        let tidy = how_untold(session.as_deref(), "tidy")
            .then(tidy_hint)
            .flatten();
        // the conversation's key, and (once) what to do with it; on a connection that carries
        // several, with every call
        let chat_how = this.chat.as_ref().and_then(|k| {
            if this.conversations > 1 {
                Some(format!("this connection carries {} conversations: pass chat: \"{k}\" with every call, so each lands on yours", this.conversations))
            } else {
                how_untold(session.as_deref(), "chat").then(|| format!("pass chat: \"{k}\" with each later briefing (and with every call if Conduit says this connection carries several conversations)"))
            }
        });
        let chat_unknown = this
            .unknown
            .as_ref()
            .map(|k| format!("{k} is no conversation Conduit gave; yours is the key above"));
        let look_how = (needs_look.as_ref().is_some_and(|v| !v.is_empty())
            && how_untold(session.as_deref(), "needsALook"))
        .then_some("ask the user once, in a line: still on it (task_update snoozeUntil a few days on), close it with how it went, or wont_do with why");
        result(notes.map(|notes| {
            let mut v = json!({
                "chat": this.chat,
                "chatHow": chat_how,
                "chatUnknown": chat_unknown,
                "rules": rules,
                "instructions": panel::rules::instructions_for(a.topic.as_deref(), agent.as_deref()),
                "agent": agent_def,
                "notes": notes,
                // the other topics and agents: what each holds, to call briefing again with one
                "elsewhere": (!elsewhere.is_empty()).then(|| json!({
                    "where": elsewhere,
                    "how": elsewhere_how,
                })),
                "summaries": wanted,
                "waitingForUser": {
                    "inbox": status["inbox"], "blocking": status["blocking"],
                    // the inbox holds so many: past it, what is asked or proposed is refused
                    "inboxMost": panel::inbox::MAX_OPEN,
                    "inboxRoom": (panel::inbox::MAX_OPEN - status["inbox"].as_i64().unwrap_or(0)).max(0),
                },
                // what needs a look (overdue, urgent and untouched, a stale handoff): ask the user
                // about each once
                "needsALook": needs_look.as_ref().filter(|v| !v.is_empty()).map(|v| json!({
                    "tasks": v.iter().map(|(r, t, w)| json!({ "ref": r, "title": t, "why": w })).collect::<Vec<_>>(),
                    "how": look_how,
                })),
                "tidy": tidy,
                // the task picked up: where it stands
                "task": picked.as_ref().map(picked_up),
                "tasks": {
                    "inProgress": brief_tasks(&status["inProgress"], None),
                    "blocked": brief_tasks(&status["blocked"], Some("blockedBy")),
                    "overdue": brief_tasks(&status["overdue"], Some("due")),
                },
            });
            // lean: what says nothing (no rules after the first, no agent, an empty list) is left
            // out, as every answer leaves it out
            prune(&mut v);
            v
        }))
    }

    #[tool(
        description = "A task or a note by its number (T12, N3; left out: the task this session is on): whole by default (a task's details, steps, links, handoff with its latest log lines and next step; a note's text, a question's answer, `asked`, `stale` for knowledge naming a file that is gone), or `part: outline` (its headings and a summary), or one `section`. Of a task, `with` brings related (knowledge and lessons that bear on it) and lastWork (what the last sessions did on it)."
    )]
    async fn get(&self, Parameters(a): Parameters<GetArgs>) -> Result<CallToolResult, McpError> {
        let r = match task_or_picked(a.id.as_deref()) {
            Ok(r) => r.trim_start_matches('#').to_string(),
            // on a connection that carries several conversations, which one's task is not known
            Err(e) if crate::server::ai::mcp::this_call().unnamed => return result(Err(e)),
            Err(_) => {
                return result(Err(
                    "give its number (T12, N3): this session is on no task yet".into(),
                ))
            }
        };
        let r = r.as_str();
        let part = a.part.as_deref().map(str::trim).filter(|p| !p.is_empty());
        if let Some(p) =
            part.filter(|p| !p.eq_ignore_ascii_case("outline") && !p.eq_ignore_ascii_case("whole"))
        {
            return result(Err(format!(
                "part is outline (or whole, the default), not {p}"
            )));
        }
        let outline = part.is_some_and(|p| p.eq_ignore_ascii_case("outline"));
        let section = a
            .section
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if outline && section.is_some() {
            return result(Err("give part: outline or a section, not both".into()));
        }
        let with: Vec<String> = a.with.clone().unwrap_or_default();
        if let Some(w) = with
            .iter()
            .find(|w| !GET_WITH.iter().any(|g| g.eq_ignore_ascii_case(w)))
        {
            return result(Err(format!("with takes {}, not {w}", GET_WITH.join(", "))));
        }
        let wants = |w: &str| with.iter().any(|x| x.eq_ignore_ascii_case(w));
        let task_now = |t: tasks::Task| -> Result<Value, String> {
            let mut v = match section {
                Some(sec) => task_section(&t, sec, a.nth)?,
                None if outline => task_outline(&t),
                None => task_whole(&t),
            };
            if wants("related") {
                v = with_related(v, &t);
            }
            // what the sessions before did on it, for the one picking it up
            if wants("lastWork") {
                let earlier =
                    panel::sessions::calls_about(&[&t.short, &t.id], 8).unwrap_or_default();
                if !earlier.is_empty() {
                    v["lastWork"] = json!(earlier);
                }
            }
            Ok(v)
        };
        let note_now = |n: panel::notes::Note| -> Result<Value, String> {
            if !with.is_empty() {
                return Err("with is for a task (related, lastWork)".into());
            }
            match section {
                Some(sec) => note_section(&n, sec, a.nth),
                None if outline => Ok(note_outline(&n)),
                None => Ok(super::notes::note_whole(&n)),
            }
        };
        let is_ref = |c: char| panel::ref_digits(r, c).is_some();
        result(if is_ref('T') {
            tasks::get(r).and_then(|t| {
                t.ok_or_else(|| format!("there is no task {r}"))
                    .and_then(task_now)
            })
        } else if is_ref('N') {
            panel::notes::read_for_assistant(r).and_then(note_now)
        } else if uuid::Uuid::parse_str(r).is_ok() {
            // an id from an older answer: a task's or a note's, whichever it is
            match tasks::get(r) {
                Ok(Some(t)) => task_now(t),
                Ok(None) => match panel::notes::read_for_assistant(r) {
                    Ok(n) => note_now(n),
                    Err(_) => Err(format!("there is no task or note {r}")),
                },
                Err(e) => Err(e),
            }
        } else {
            Err(format!(
                "{r} is not a number like T12 or N3, nor a task's or a note's id"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::ai::panel::{db, Actor};

    // `get {id:"任务"}` sliced the id's first byte and panicked: the request hung
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn get_answers_an_id_in_any_script() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        for id in ["任务", "é1", "😀12"] {
            let r = Conduit::new()
                .get(Parameters(GetArgs {
                    id: Some(id.into()),
                    ..Default::default()
                }))
                .await
                .unwrap();
            assert_eq!(r.is_error, Some(true), "{id}");
        }
    }

    /// A later briefing says only what says something: no rules, no agent, no empty list, no
    /// `how` told before, questions counted once, a next step without its "Next:".
    // the store's test guard is held across the calls on purpose: no other test may use it
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_later_briefing_is_lean_and_says_each_how_once() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        db::with(|c| {
            c.execute(
                "INSERT INTO sessions (id, started_at) VALUES ('s-brief', ?1)",
                [db::now()],
            )
        })
        .unwrap();
        let t = tasks::create(
            &serde_json::from_value(json!({ "title": "Move the consumer", "topic": "deploy" }))
                .unwrap(),
            &Actor::You,
        )
        .unwrap();
        tasks::update(&t.id, &serde_json::from_value(json!({ "status": "in_progress", "handoff": "Done: schema\nNext: run the migration" })).unwrap(), &Actor::You).unwrap();
        for (title, answer) in [("Which region?", None), ("Which env?", Some("staging"))] {
            let n = panel::notes::create(
                &serde_json::from_value(json!({ "kind": "question", "title": title })).unwrap(),
                &Actor::You,
            )
            .unwrap()
            .done()
            .unwrap();
            if let Some(a) = answer {
                panel::notes::update(
                    &n.id,
                    &serde_json::from_value(json!({ "answer": a })).unwrap(),
                    &Actor::You,
                )
                .unwrap();
            }
        }
        let me = Actor::Assistant {
            session: Some("s-brief".into()),
            agent: None,
        };
        panel::CURRENT
            .scope(me, async {
                let brief_with = |again: Option<bool>| async move {
                    let r = Conduit::new()
                        .briefing(Parameters(BriefingArgs {
                            topic: None,
                            task: None,
                            agent: None,
                            again,
                            chat: None,
                            folder: None,
                        }))
                        .await
                        .unwrap();
                    serde_json::from_str::<Value>(&r.content[0].as_text().unwrap().text).unwrap()
                };
                let brief = || brief_with(None);
                let first = brief().await;
                assert!(first["rules"].is_string(), "{first}");
                assert!(first["notes"]["how"].is_string(), "{first}");
                assert_eq!(
                    first["notes"]["question"],
                    json!({ "open": 1, "closed": 1 }),
                    "{first}"
                );
                assert!(first["notes"].get("openQuestions").is_none(), "{first}");
                assert_eq!(
                    first["tasks"]["inProgress"][0]["next"],
                    json!("run the migration"),
                    "{first}"
                );
                let again = brief().await;
                let text = again.to_string();
                for gone in ["\"rules\"", "\"agent\"", "\"how\"", "null", "[]", "{}"] {
                    assert!(!text.contains(gone), "{gone}: {text}");
                }
                // what says something stays, an empty inbox included
                assert_eq!(again["waitingForUser"]["inbox"], json!(0), "{again}");
                // after the assistant's context was summarized: the rules and each how again
                let whole = brief_with(Some(true)).await;
                assert!(whole["rules"].is_string(), "{whole}");
                assert!(whole["notes"]["how"].is_string(), "{whole}");
                assert!(!brief().await.to_string().contains("\"rules\""));
            })
            .await;
    }

    /// `connections` goes with an agent's other tools, not to one that may use none.
    #[test]
    fn an_agent_with_no_tool_has_no_connections_either() {
        let _g = crate::server::ai::panel::tasks::tests::fresh();
        let none: Vec<String> = vec![];
        let some = vec!["db_read".to_string()];
        assert!(!panel::rules::listed("connections", Some(&none)));
        assert!(panel::rules::refusal("connections", Some(&none)).is_some());
        assert!(panel::rules::listed("connections", Some(&some)));
        assert!(panel::rules::refusal("connections", Some(&some)).is_none());
        assert!(panel::rules::refusal("connections", None).is_none());
    }
}
