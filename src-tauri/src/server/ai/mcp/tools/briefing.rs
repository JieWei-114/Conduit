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

use super::tasks::{next_step, task_whole, with_related};
use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::instructions::rules_once;
use crate::server::ai::mcp::news::untold_attention;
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
            if let Some(next) = t["handoff"].as_str().and_then(next_step) {
                o.insert("next".into(), json!(next));
            }
            v
        })
        .collect();
    json!(lines)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct BriefingArgs {
    /// The topic you are working on (a project, a feature, a system), if any.
    topic: Option<String>,
    /// The agent you are acting as, if the user named one.
    agent: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct IdOnly {
    /// Its id (its number as the user says it, T12 or N3, does too).
    id: String,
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
        let rules = rules_once(session.as_deref());
        // a connection made with an agent's token is that agent, whatever it asks for
        let agent = conn_agent.or(a.agent);
        // the session is about this topic from now on (Sessions shows it)
        if let (Some(s), Some(t)) = (
            session.as_deref(),
            a.topic.as_deref().map(str::trim).filter(|t| !t.is_empty()),
        ) {
            panel::sessions::set_topic(s, t);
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
                Ok(Some(d)) => json!(d),
                _ => json!(format!(
                    "there is no agent named {n}; list them with agent_list"
                )),
            },
            None => Value::Null,
        };
        assistant::record(
            "briefing",
            &format!(
                "Read the briefing{}",
                a.topic
                    .as_deref()
                    .map(|t| format!(" for {t}"))
                    .unwrap_or_default()
            ),
            true,
            json!({ "topic": a.topic, "agent": agent }),
        );
        let elsewhere = elsewhere(&ctx, &summaries_all);
        let needs_look = session.as_deref().map(|s| untold_attention(s, 5));
        // notes: how many, not what (read when the work calls for it); of a topic, the knowledge
        // and lessons that bear on it by name
        let topic = a.topic.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let notes = panel::notes::counts(None).map(|mut all| {
            if let Some(t) = topic {
                all["thisTopic"] = panel::notes::counts(Some(t)).unwrap_or(Value::Null);
                let related = panel::notes::related(t, Some(t), 8).unwrap_or_default();
                if !related.is_empty() {
                    all["related"] = json!(related);
                }
            }
            all["how"] = json!("note_list (kind, topic, q) finds them; get N12 reads one whole; the ones that bear on a task come with it as you start it");
            all
        });
        result(notes.map(|notes| {
            json!({
                "rules": rules,
                "instructions": panel::rules::instructions_for(a.topic.as_deref(), agent.as_deref()),
                "agent": agent_def,
                "notes": notes,
                // the other topics and agents: what each holds, to call briefing again with one
                "elsewhere": (!elsewhere.is_empty()).then(|| json!({
                    "where": elsewhere,
                    "how": "call briefing again with that topic (or agent) when the work touches it",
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
                    "how": "ask the user once, in a line: still on it (task_update snoozeUntil a few days on), close it with how it went, or wont_do with why",
                })),
                "tasks": {
                    "inProgress": brief_tasks(&status["inProgress"], None),
                    "blocked": brief_tasks(&status["blocked"], Some("blockedBy")),
                    "overdue": brief_tasks(&status["overdue"], Some("due")),
                },
            })
        }))
    }

    #[tool(
        description = "One task or note whole, by its number: T12 (details, steps, links, resolution, whether you may edit it, its handoff (where it stands), what the last sessions did on it (lastWork), and the knowledge and lessons that bear on it), N3 (its text, a question's answer; knowledge naming a file that is gone comes back stale: check before relying on it)."
    )]
    async fn get(&self, Parameters(a): Parameters<IdOnly>) -> Result<CallToolResult, McpError> {
        let r = a.id.trim().trim_start_matches('#');
        result(match r.chars().next().map(|c| c.to_ascii_uppercase()) {
            Some('T') => tasks::get(r).and_then(|t| {
                let t = t.ok_or_else(|| format!("there is no task {r}"))?;
                let mut v = with_related(task_whole(&t), &t);
                // what the sessions before did on it, for the one picking it up
                let earlier =
                    panel::sessions::calls_about(&[&t.short, &t.id], 8).unwrap_or_default();
                if !earlier.is_empty() {
                    v["lastWork"] = json!(earlier);
                }
                Ok(v)
            }),
            Some('N') => panel::notes::read_for_assistant(r).map(|n| json!(n)),
            _ => Err(format!("{r} is not a number like T12 or N3")),
        })
    }
}
