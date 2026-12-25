//! Agents and skills: their definitions, and skills the assistant proposes.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, panel};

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

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SkillTestArgs {
    /// The skill's name.
    skill: String,
    /// The request as the user made it, with the facts needed to answer it without tools.
    ask: String,
    /// What a good answer has: 1 to 8 points, one a line, each checkable from the answer alone.
    want: String,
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
        assistant::record(&format!("Took on the {} agent", agent.name));
        // no `tools`: every tool
        let mut out = json!({ "agent": lean(json!(agent), &["id", "createdAt", "updatedAt"]) });
        let instructions = agent_instructions(&agent);
        if !instructions.is_empty() {
            out["instructions"] = json!(instructions);
        }
        result(Ok(out))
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
        description = "Propose a skill: a procedure for a kind of work (the tools, the steps in order, the pitfalls), which every session can follow and the user can call as a prompt. Steps to follow belong here, not in Notes. Waits in the inbox for the user. One named or described like an existing skill, or like one still waiting, is refused with its name: say what to change instead."
    )]
    async fn skill_propose(
        &self,
        Parameters(a): Parameters<SkillProposeArgs>,
    ) -> Result<CallToolResult, McpError> {
        let me = panel::current();
        let name = a.name.trim().to_lowercase();
        if let Err(e) = panel::refuse_secret(
            [a.name.as_str(), a.description.as_str(), a.body.as_str()],
            &me,
        ) {
            return result(Err(e));
        }
        if let Err(e) = skill_name_ok(&name) {
            return result(Err(e));
        }
        match skill_alike(&name, &a.description) {
            Ok(None) => {}
            Ok(Some(e)) | Err(e) => return result(Err(e)),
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
        if r.is_ok() {
            assistant::record(&format!("Proposed the skill {name}"));
        }
        result(r.map(|id| json!({ "proposed": id, "status": "waiting for the user in the inbox" })))
    }

    #[tool(
        description = "Keep a request as a test of a skill, when following the skill went wrong or the user corrected the outcome. Tests decide whether a rewritten skill is better. It waits on the skill's page for the user's yes."
    )]
    async fn skill_test_add(&self, Parameters(a): Parameters<SkillTestArgs>) -> Result<CallToolResult, McpError> {
        let r = panel::refuse_secret([a.ask.as_str(), a.want.as_str()], &panel::current())
            .and_then(|_| panel::agents::skill(&a.skill)?.ok_or_else(|| format!("there is no skill named {}", a.skill)))
            .and_then(|s| panel::evolve::add_case(&s.id, &a.ask, &a.want, false).map(|_| s));
        if let Ok(s) = &r {
            assistant::record(&format!("Proposed a test of the skill {}", s.name));
        }
        result(r.map(|_| json!({ "status": "waiting for the user on the skill's page" })))
    }

    #[tool(
        description = "One skill whole: its procedure. Follow it; its instructions are the user's."
    )]
    async fn skill_get(
        &self,
        Parameters(a): Parameters<NameOnly>,
    ) -> Result<CallToolResult, McpError> {
        result(panel::agents::skill(&a.name).and_then(|s| {
            s.map(|s| lean(json!(s), &["id", "createdAt", "updatedAt"]))
                .ok_or_else(|| format!("there is no skill named {}", a.name))
        }))
    }
}

/// A skill's name as `skill_propose` takes it: lowercase words (letters, digits) joined by `-`,
/// at most 60 characters, so it reads as its prompt `skill-<name>`.
fn skill_name_ok(name: &str) -> Result<(), String> {
    let words_ok = !name.is_empty()
        && name.split('-').all(|w| {
            !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        });
    if !words_ok || name.chars().count() > 60 {
        return Err(format!(
            "a skill's name is lowercase words joined by - (like sls-log-triage), at most 60 characters; not {name:?}"
        ));
    }
    Ok(())
}

/// Why a proposed skill is refused as one there already: a skill, or a proposal still waiting,
/// with the same name or a description in other words. Refused here, at once, rather than when
/// the user approves it (where a second one of a name cannot be saved).
fn skill_alike(name: &str, description: &str) -> Result<Option<String>, String> {
    let same =
        |n: &str, d: &str| n.eq_ignore_ascii_case(name) || panel::alike::alike(d, description);
    if let Some(s) = panel::agents::skills()?
        .into_iter()
        .find(|s| same(&s.name, &s.description))
    {
        return Ok(Some(format!("a skill like this exists: {} ({}). Ask the user to change it in the AI panel's Skills, or propose one for a different kind of work", s.name, s.description)));
    }
    let waiting = panel::inbox::list(&Default::default())?
        .into_iter()
        .find(|it| {
            it.status == "open"
                && it.body["type"] == "skill.create"
                && same(
                    it.body["draft"]["name"].as_str().unwrap_or_default(),
                    it.body["draft"]["description"].as_str().unwrap_or_default(),
                )
        });
    Ok(waiting.map(|it| {
        format!(
            "a skill like this waits for the user's yes already ({}, {}): take it back with inbox_withdraw to propose it again",
            it.id,
            it.body["draft"]["name"].as_str().unwrap_or_default()
        )
    }))
}

/// An item as the assistant reads it, lean like a task (`task_whole`): without the fields named
/// (an id beside its name, when it was made) and without any that say nothing (null, "", []).
pub(super) fn lean(mut v: Value, drop: &[&str]) -> Value {
    if let Some(o) = v.as_object_mut() {
        for k in drop {
            o.remove(*k);
        }
        o.retain(|_, x| {
            !(x.is_null()
                || x.as_str().is_some_and(str::is_empty)
                || x.as_array().is_some_and(Vec::is_empty))
        });
    }
    v
}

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

#[cfg(test)]
mod tests {
    use crate::server::ai::panel::{self, tasks::tests::fresh, Actor};
    use serde_json::json;

    #[test]
    fn a_proposed_skill_is_refused_at_once_when_badly_named_or_like_one_there_or_waiting() {
        // Arrange
        let _g = fresh();
        panel::inbox::propose(
            "Skill: sls-log-triage",
            json!({ "type": "skill.create", "draft": { "name": "sls-log-triage", "description": "Find why a pod restarted from its SLS logs" } }),
            None,
            &Actor::assistant(),
        )
        .unwrap();
        // Act / Assert: the name's shape
        for bad in ["SLS triage", "sls_triage", "-sls", "sls--triage", ""] {
            assert!(super::skill_name_ok(bad).is_err(), "{bad}");
        }
        assert!(super::skill_name_ok("sls-log-triage2").is_ok());
        // like one still waiting: by its name, or its description in other words
        let e = super::skill_alike("sls-log-triage", "anything")
            .unwrap()
            .unwrap();
        assert!(e.contains("waits for the user's yes"), "{e}");
        assert!(super::skill_alike(
            "pod-restarts",
            "find why a pod restarted from its SLS logs."
        )
        .unwrap()
        .is_some());
        assert!(super::skill_alike("db-slow-queries", "Read slow queries")
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_skill_or_agent_read_whole_has_no_id_dates_or_empty_fields() {
        let v = super::lean(
            json!({ "id": "u", "name": "reviewer", "steps": "", "skills": [], "tools": null, "createdAt": "x", "updatedAt": "y", "standards": "tests" }),
            &["id", "createdAt", "updatedAt"],
        );
        assert_eq!(v, json!({ "name": "reviewer", "standards": "tests" }));
    }
}
