//! The session's wrap-up: summaries and the look back.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, panel};

use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SummaryReadArgs {
    /// global, topic or agent. Left out: the latest of each.
    scope: Option<String>,
    /// The topic's or agent's name.
    name: Option<String>,
    /// A topic's summaries: the same as scope topic with this name.
    topic: Option<String>,
    /// An agent's summaries: the same as scope agent with this name.
    agent: Option<String>,
}

/// The scope and name a summary_read asks for: `topic: X` or `agent: X` say both at once, as the
/// other tools take a topic; given beside a scope or name that says otherwise, it is refused.
fn summary_scope(a: &SummaryReadArgs) -> Result<(Option<String>, String), String> {
    let by = match (&a.topic, &a.agent) {
        (Some(_), Some(_)) => return Err("give topic or agent, not both".into()),
        (Some(t), None) => Some(("topic", t)),
        (None, Some(g)) => Some(("agent", g)),
        (None, None) => None,
    };
    match by {
        None => Ok((a.scope.clone(), a.name.clone().unwrap_or_default())),
        Some((scope, name)) => {
            let clash = a.scope.as_deref().is_some_and(|s| s != scope)
                || a.name.as_deref().is_some_and(|n| n != name);
            if clash {
                return Err(format!(
                    "{scope} {name:?} names the scope and the name already: leave scope and name out"
                ));
            }
            Ok((Some(scope.to_string()), name.clone()))
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SummaryWriteArgs {
    /// global (all recent work), topic or agent.
    scope: String,
    /// The topic's or agent's name.
    name: Option<String>,
    /// What was done, what was finished, what is left, what to watch out for.
    body: String,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
struct Mistake {
    /// What went wrong.
    what: String,
    /// Why it happened.
    why: String,
    /// The rule that would have prevented it, for next time.
    rule: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ReviewArgs {
    /// What you learned this session worth knowing next time (facts, where things are).
    learned: Option<Vec<String>>,
    /// What you got wrong, why, and the rule that would have prevented it.
    mistakes: Option<Vec<Mistake>>,
    /// What you could do better next time.
    improvements: Option<Vec<String>>,
    /// The topic this session worked on, if one.
    topic: Option<String>,
    /// The agent you worked as, if one: its mistakes and improvements can go into its standards.
    agent: Option<String>,
}

#[tool_router(router = summaries_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Summaries of recent work (overall, per topic, per agent): the latest of each, or every version of one."
    )]
    async fn summary_read(
        &self,
        Parameters(a): Parameters<SummaryReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        result(summary_scope(&a).and_then(|(scope, name)| {
            // its date stays: how old a summary is says how far to trust it
            panel::overview::versions(scope.as_deref(), &name).map(|v| {
                let v: Vec<Value> = v
                    .iter()
                    .map(|s| super::agents::lean(json!(s), &["id"]))
                    .collect();
                json!({ "summaries": v })
            })
        }))
    }

    #[tool(
        description = "A new version of a summary (global, a topic's or an agent's): done, finished, left, what to watch out for. The user sees it on the Overview; the next session reads it in its briefing."
    )]
    async fn summary_write(
        &self,
        Parameters(a): Parameters<SummaryWriteArgs>,
    ) -> Result<CallToolResult, McpError> {
        let r = panel::overview::write(
            &a.scope,
            a.name.as_deref().unwrap_or(""),
            &a.body,
            &panel::current(),
        );
        if r.is_ok() {
            assistant::record(&format!(
                "Wrote the {} summary",
                a.name.as_deref().unwrap_or(&a.scope)
            ));
        }
        result(r.map(|s| json!({ "version": s.version })))
    }

    #[tool(
        description = "Before the session ends: what you learned worth knowing next time, what you got wrong (what, why, the rule that would have prevented it), what you could do better. Goes to the inbox; what the user keeps becomes knowledge, lessons, or rules in their instructions. Honest and specific; nothing true only this once."
    )]
    async fn session_review(
        &self,
        Parameters(a): Parameters<ReviewArgs>,
    ) -> Result<CallToolResult, McpError> {
        let learned = a.learned.unwrap_or_default();
        let mistakes = a.mistakes.unwrap_or_default();
        let improvements = a.improvements.unwrap_or_default();
        if learned.is_empty() && mistakes.is_empty() && improvements.is_empty() {
            return result(Err(
                "a review needs something learned, a mistake or an improvement".into(),
            ));
        }
        let mut items: Vec<Value> = vec![];
        items.extend(
            learned
                .iter()
                .map(|l| json!({ "part": "learned", "kind": "knowledge", "title": l, "body": "" })),
        );
        items.extend(mistakes.iter().map(|m| json!({ "part": "mistake", "kind": "lesson", "title": m.rule, "body": format!("Mistake: {}\nWhy: {}", m.what, m.why) })));
        items.extend(
            improvements
                .iter()
                .map(|i| json!({ "part": "improvement", "kind": "rule", "title": i, "body": "" })),
        );
        // what is kept becomes knowledge, lessons or instructions: never a secret
        let said: Vec<&str> = items
            .iter()
            .flat_map(|i| [i["title"].as_str(), i["body"].as_str()])
            .flatten()
            .collect();
        let me = panel::current();
        if let Err(e) = panel::refuse_secret(said, &me) {
            return result(Err(e));
        }
        // the agent it worked as: the token's, or the one it names (when there is such an agent)
        let agent = match &me {
            panel::Actor::Assistant { agent: Some(g), .. } => Some(g.clone()),
            _ => a
                .agent
                .filter(|n| panel::agents::agent(n).ok().flatten().is_some()),
        };
        let r = panel::inbox::propose(
            "Session review",
            json!({ "type": "session.review", "items": items, "topic": a.topic, "agent": agent }),
            None,
            &me,
        );
        if r.is_ok() {
            assistant::record(&format!(
                "Proposed a review: {} learned, {}, {}",
                learned.len(),
                counted(mistakes.len(), "mistake"),
                counted(improvements.len(), "improvement")
            ));
        }
        result(r.map(|id| json!({ "proposed": id, "status": "in the user's inbox; what they keep becomes knowledge, lessons or rules" })))
    }
}

#[cfg(test)]
mod tests {
    use super::{summary_scope, SummaryReadArgs};

    fn ask(scope: Option<&str>, name: Option<&str>, topic: Option<&str>) -> SummaryReadArgs {
        SummaryReadArgs {
            scope: scope.map(Into::into),
            name: name.map(Into::into),
            topic: topic.map(Into::into),
            agent: None,
        }
    }

    // summary_read {topic: "payments"} once read every scope's latest, the topic left unread
    #[test]
    fn a_topic_given_reads_that_topics_summaries() {
        assert_eq!(
            summary_scope(&ask(None, None, Some("payments"))).unwrap(),
            (Some("topic".into()), "payments".into())
        );
        assert_eq!(
            summary_scope(&ask(Some("topic"), Some("payments"), Some("payments"))).unwrap(),
            (Some("topic".into()), "payments".into())
        );
        assert!(summary_scope(&ask(Some("agent"), None, Some("payments"))).is_err());
        assert_eq!(
            summary_scope(&ask(None, None, None)).unwrap(),
            (None, String::new())
        );
    }
}
