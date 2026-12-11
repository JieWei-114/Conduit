//! The session's wrap-up: summaries and the look back.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, mask, panel};

use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SummaryReadArgs {
    /// global, topic or agent. Left out: the latest of each.
    scope: Option<String>,
    /// The topic's or agent's name.
    name: Option<String>,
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
        result(
            panel::overview::versions(a.scope.as_deref(), a.name.as_deref().unwrap_or(""))
                .map(|v| json!({ "summaries": v })),
        )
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
            assistant::record(
                "summary_write",
                &format!(
                    "Wrote the {} summary",
                    a.name.as_deref().unwrap_or(&a.scope)
                ),
                true,
                json!({ "scope": a.scope, "name": a.name }),
            );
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
        if let Some(part) = said.iter().find_map(|t| mask::secret_in_note(t)) {
            return result(Err(format!("this part looks like it holds a secret (a password, a token, a key): {part:?}. Notes never keep those: leave the value out, and say where the user keeps it instead")));
        }
        let me = panel::current();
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
            assistant::record(
                "session_review",
                &format!(
                    "Proposed a review: {} learned, {}, {}",
                    learned.len(),
                    counted(mistakes.len(), "mistake"),
                    counted(improvements.len(), "improvement")
                ),
                true,
                json!({}),
            );
        }
        result(r.map(|id| json!({ "proposed": id, "status": "in the user's inbox; what they keep becomes knowledge, lessons or rules" })))
    }
}
