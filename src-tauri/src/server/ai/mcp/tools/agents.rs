//! Agents and skills: their definitions, and skills the assistant proposes.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, mask, panel};

use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SkillProposeArgs {
    /// Its name: lowercase words joined by `-` (sls-log-triage).
    name: String,
    /// One line: the kind of work it is for, so it is picked when that work comes up.
    description: String,
    /// The procedure: the tools, the steps in order, the pitfalls.
    body: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NameOnly {
    /// Its name.
    name: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SkillListArgs {
    /// Words to find; left out: every skill.
    q: Option<String>,
}

#[tool_router(router = agents_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "The specialist agents the user defined, each with what it does. When the user names one, read it with agent_get and work by it."
    )]
    async fn agent_list(&self) -> Result<CallToolResult, McpError> {
        result(panel::agents::agents().map(|a| json!({ "agents": a.iter().map(|a| json!({ "name": a.name, "description": a.description })).collect::<Vec<_>>() })))
    }

    #[tool(
        description = "An agent's whole definition (steps, standards, skills, topics, tools, the user's instructions for it). Work by it until the user says otherwise."
    )]
    async fn agent_get(
        &self,
        Parameters(a): Parameters<NameOnly>,
    ) -> Result<CallToolResult, McpError> {
        let agent = match panel::agents::agent(&a.name) {
            Ok(Some(x)) => x,
            Ok(None) => {
                return result(Err(format!(
                    "there is no agent named {}; list them with agent_list",
                    a.name
                )))
            }
            Err(e) => return result(Err(e)),
        };
        assistant::record(
            "agent_get",
            &format!("Took on the {} agent", agent.name),
            true,
            json!({ "agent": agent.name }),
        );
        result(Ok(
            json!({ "agent": agent, "instructions": agent_instructions(&agent) }),
        ))
    }

    #[tool(
        description = "The user's skills: reusable procedures for a kind of work; skill_get reads one."
    )]
    async fn skill_list(
        &self,
        Parameters(a): Parameters<SkillListArgs>,
    ) -> Result<CallToolResult, McpError> {
        result(panel::agents::search_skills(a.q.as_deref().unwrap_or("")).map(|s| json!({ "skills": s.iter().map(|s| json!({ "name": s.name, "description": s.description })).collect::<Vec<_>>() })))
    }

    #[tool(
        description = "Propose a skill: a procedure for a kind of work (the tools, the steps in order, the pitfalls), which every session can follow and the user can call as a prompt. Steps to follow belong here, not in memory. Waits in the inbox for the user. One named or described like an existing skill is refused with its name: say what to change instead."
    )]
    async fn skill_propose(
        &self,
        Parameters(a): Parameters<SkillProposeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        let name = a.name.trim().to_lowercase();
        if let Some(part) = [a.description.as_str(), a.body.as_str()]
            .iter()
            .find_map(|t| mask::secret_in_note(t))
        {
            return result(Err(format!("this part looks like it holds a secret: {part:?}. A skill never keeps one: say where the user keeps it")));
        }
        if let Some(s) = panel::agents::skills()
            .unwrap_or_default()
            .into_iter()
            .find(|s| {
                s.name.eq_ignore_ascii_case(&name)
                    || panel::alike::alike(&s.description, &a.description)
            })
        {
            return result(Err(format!("a skill like this exists: {} ({}). Ask the user to change it in the AI panel's Skills, or propose one for a different kind of work", s.name, s.description)));
        }
        let draft = panel::agents::SkillDraft {
            name: Some(name.clone()),
            description: Some(a.description.trim().to_string()),
            body: Some(a.body.trim().to_string()),
        };
        let r = panel::inbox::propose(
            &format!("Skill: {name}"),
            json!({ "type": "skill.create", "draft": draft }),
            None,
            &me,
        );
        if let Ok(id) = &r {
            assistant::record(
                "skill_propose",
                &format!("Proposed the skill {name}"),
                true,
                json!({ "proposal": id }),
            );
        }
        result(r.map(|id| json!({ "proposed": id, "status": "waiting for the user in the inbox" })))
    }

    #[tool(
        description = "One skill whole: its procedure. Follow it; its instructions are the user's."
    )]
    async fn skill_get(
        &self,
        Parameters(a): Parameters<NameOnly>,
    ) -> Result<CallToolResult, McpError> {
        result(panel::agents::skill(&a.name).and_then(|s| {
            s.map(|s| json!(s))
                .ok_or_else(|| format!("there is no skill named {}", a.name))
        }))
    }
}

/// The words a skill is offered under as a prompt (a slash command in Claude Code).
/// The user's instructions for an agent: global, its own, and those of the topics it works on.
fn agent_instructions(agent: &panel::agents::Agent) -> Vec<Value> {
    let mut all = panel::rules::instructions_for(None, Some(&agent.name));
    for topic in &agent.topics {
        for i in panel::rules::instructions_for(Some(topic), None) {
            if i["scope"] == "topic" && !all.contains(&i) {
                all.push(i);
            }
        }
    }
    all
}
