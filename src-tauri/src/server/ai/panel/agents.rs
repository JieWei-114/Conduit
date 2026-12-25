//! Agents and skills. An agent is a specialist the user names ("use the review agent"): what it
//! does, how it works, the standards it keeps, the skills it uses, the topics it knows, and maybe
//! which tools it may use (enforced for connections made with its own token). A skill is a
//! procedure any agent or the assistant can read. Templates give a start to copy and change.

use axum::{extract::Path, routing, Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::changed;
use super::db::{self, new_id, now};
use crate::server::answer;

const MAX_TEXT: usize = 40_000;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub steps: String,
    pub standards: String,
    pub skills: Vec<String>,
    pub topics: Vec<String>,
    /// None: every tool.
    pub tools: Option<Vec<String>>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDraft {
    pub name: Option<String>,
    pub description: Option<String>,
    pub steps: Option<String>,
    pub standards: Option<String>,
    pub skills: Option<Vec<String>>,
    pub topics: Option<Vec<String>>,
    /// null: every tool; a list: only those.
    #[serde(default, with = "super::tasks::double_option")]
    pub tools: Option<Option<Vec<String>>>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
}

fn list_of(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

fn agent_row(r: &rusqlite::Row) -> rusqlite::Result<Agent> {
    let tools: Option<String> = r.get("tools")?;
    Ok(Agent {
        id: r.get("id")?,
        name: r.get("name")?,
        description: r.get("description")?,
        steps: r.get("steps")?,
        standards: r.get("standards")?,
        skills: list_of(&r.get::<_, String>("skills")?),
        topics: list_of(&r.get::<_, String>("topics")?),
        tools: tools.map(|t| list_of(&t)),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn skill_row(r: &rusqlite::Row) -> rusqlite::Result<Skill> {
    Ok(Skill {
        id: r.get("id")?,
        name: r.get("name")?,
        description: r.get("description")?,
        body: r.get("body")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

pub fn agents() -> Result<Vec<Agent>, String> {
    db::with(|c| {
        let mut st = c.prepare("SELECT * FROM agents ORDER BY name COLLATE NOCASE")?;
        let rows = st
            .query_map([], agent_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn agent_in(c: &Connection, name_or_id: &str) -> rusqlite::Result<Option<Agent>> {
    c.query_row(
        "SELECT * FROM agents WHERE id = ?1 OR name = ?1 COLLATE NOCASE",
        [name_or_id],
        agent_row,
    )
    .optional()
}

pub fn agent(name_or_id: &str) -> Result<Option<Agent>, String> {
    db::with(|c| agent_in(c, name_or_id))
}

fn check_text(v: &Option<String>, what: &str) -> Result<(), String> {
    if v.as_deref().is_some_and(|s| s.chars().count() > MAX_TEXT) {
        return Err(format!("{what} is at most {MAX_TEXT} characters"));
    }
    Ok(())
}

fn check_name(v: &Option<String>) -> Result<(), String> {
    if v.as_deref()
        .is_some_and(|n| n.trim().is_empty() || n.trim().chars().count() > 60)
    {
        return Err("a name is 1 to 60 characters".into());
    }
    Ok(())
}

fn save_agent(id: Option<&str>, d: &AgentDraft) -> Result<Agent, String> {
    check_name(&d.name)?;
    for (v, what) in [
        (&d.description, "what it does"),
        (&d.steps, "how it works"),
        (&d.standards, "its standards"),
    ] {
        check_text(v, what)?;
    }
    let a = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let id = match id {
            Some(id) => {
                if agent_in(&tx, id)?.is_none() {
                    return Ok(Err(format!("there is no agent {id}")));
                }
                id.to_string()
            }
            None => {
                let Some(name) = d.name.as_deref().map(str::trim) else {
                    return Ok(Err("an agent needs a name".to_string()));
                };
                let id = new_id();
                if let Err(e) = tx.execute(
                    "INSERT INTO agents (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                    params![id, name, now()],
                ) {
                    return Ok(Err(if e.to_string().contains("UNIQUE") {
                        format!("there is an agent named {name} already")
                    } else {
                        e.to_string()
                    }));
                }
                id
            }
        };
        let set = |col: &str, v: &Option<String>| -> rusqlite::Result<()> {
            if let Some(v) = v {
                tx.execute(
                    &format!("UPDATE agents SET {col} = ?1 WHERE id = ?2"),
                    params![v, id],
                )?;
            }
            Ok(())
        };
        if let Some(n) = &d.name {
            if let Err(e) = tx.execute(
                "UPDATE agents SET name = ?1 WHERE id = ?2",
                params![n.trim(), id],
            ) {
                return Ok(Err(if e.to_string().contains("UNIQUE") {
                    format!("there is an agent named {} already", n.trim())
                } else {
                    e.to_string()
                }));
            }
        }
        set("description", &d.description)?;
        set("steps", &d.steps)?;
        set("standards", &d.standards)?;
        set("skills", &d.skills.as_ref().map(|s| json!(s).to_string()))?;
        set("topics", &d.topics.as_ref().map(|s| json!(s).to_string()))?;
        if let Some(t) = &d.tools {
            tx.execute(
                "UPDATE agents SET tools = ?1 WHERE id = ?2",
                params![t.as_ref().map(|t| json!(t).to_string()), id],
            )?;
        }
        tx.execute(
            "UPDATE agents SET updated_at = ?1 WHERE id = ?2",
            params![now(), id],
        )?;
        tx.commit()?;
        Ok(Ok(agent_in(c, &id)?.expect("just saved")))
    })??;
    changed("agents");
    Ok(a)
}

/// Add lines to an agent's standards (what the user kept from a session's look back), on `c`
/// (the transaction that keeps the rest of the look back): read and written in one statement.
pub fn add_standards_in(
    c: &Connection,
    name: &str,
    lines: &[String],
) -> rusqlite::Result<Result<(), String>> {
    let add = lines.join("\n");
    let n = c.execute(
        "UPDATE agents SET standards = CASE WHEN trim(standards) = '' THEN ?1 ELSE rtrim(standards, ' ' || char(9) || char(10) || char(13)) || char(10) || ?1 END, updated_at = ?2 \
         WHERE name = ?3 COLLATE NOCASE AND length(standards) + length(?1) + 1 <= ?4",
        params![add, now(), name, MAX_TEXT as i64],
    )?;
    if n == 0 {
        let exists: bool = c.query_row(
            "SELECT count(*) > 0 FROM agents WHERE name = ?1 COLLATE NOCASE",
            [name],
            |r| r.get(0),
        )?;
        return Ok(Err(if exists {
            format!(
                "the {name} agent's standards would pass {MAX_TEXT} characters: shorten them first"
            )
        } else {
            format!("there is no agent named {name} any more")
        }));
    }
    Ok(Ok(()))
}

/// Delete an agent with what is its own (its instructions and summaries); its tokens
/// are revoked, so none outlives it as a token for every tool.
pub fn delete_agent(id: &str) -> Result<(), String> {
    let n = db::with(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "UPDATE tokens SET revoked_at = ?1 WHERE agent_id = ?2 AND revoked_at IS NULL",
            params![now(), id],
        )?;
        tx.execute(
            "DELETE FROM instructions WHERE scope = 'agent' AND scope_ref = ?1",
            [id],
        )?;
        tx.execute(
            "DELETE FROM summaries WHERE scope = 'agent' AND scope_ref = ?1",
            [id],
        )?;
        let n = tx.execute("DELETE FROM agents WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(n)
    })?;
    if n == 0 {
        return Err("there is no such agent".into());
    }
    for kind in ["agents", "rules", "summaries"] {
        changed(kind);
    }
    Ok(())
}

pub fn skills() -> Result<Vec<Skill>, String> {
    db::with(|c| {
        let mut st = c.prepare("SELECT * FROM skills ORDER BY name COLLATE NOCASE")?;
        let rows = st
            .query_map([], skill_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn skill(name_or_id: &str) -> Result<Option<Skill>, String> {
    db::with(|c| {
        c.query_row(
            "SELECT * FROM skills WHERE id = ?1 OR name = ?1 COLLATE NOCASE",
            [name_or_id],
            skill_row,
        )
        .optional()
    })
}

#[derive(Debug, Clone, Default, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct SkillDraft {
    pub name: Option<String>,
    pub description: Option<String>,
    pub body: Option<String>,
}

pub fn save_skill(id: Option<&str>, d: &SkillDraft) -> Result<Skill, String> {
    save_skill_and(id, d, &db::no_more)
}

/// [`save_skill`], and with it what `and` does: all of it kept, or none.
pub fn save_skill_and(
    id: Option<&str>,
    d: &SkillDraft,
    and: db::AndThen<Skill>,
) -> Result<Skill, String> {
    check_name(&d.name)?;
    check_text(&d.body, "a skill")?;
    check_text(&d.description, "what it is for")?;
    let s = db::with(|c| {
        let tx = db::begin(c)?;
        let c = &*tx;
        let id = match id {
            Some(id) => id.to_string(),
            None => {
                let Some(name) = d.name.as_deref().map(str::trim) else {
                    return Ok(Err("a skill needs a name".to_string()));
                };
                let id = new_id();
                if let Err(e) = c.execute(
                    "INSERT INTO skills (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                    params![id, name, now()],
                ) {
                    return Ok(Err(if e.to_string().contains("UNIQUE") {
                        format!("there is a skill named {name} already")
                    } else {
                        e.to_string()
                    }));
                }
                id
            }
        };
        if let Some(n) = &d.name {
            let old: String =
                c.query_row("SELECT name FROM skills WHERE id = ?1", [&id], |r| r.get(0))?;
            if let Err(e) = c.execute(
                "UPDATE skills SET name = ?1 WHERE id = ?2",
                params![n.trim(), id],
            ) {
                return Ok(Err(if e.to_string().contains("UNIQUE") {
                    format!("there is a skill named {} already", n.trim())
                } else {
                    e.to_string()
                }));
            }
            super::tasks::rename_in_agents(c, "skills", &old, Some(n.trim()))?;
        }
        if let Some(v) = &d.description {
            c.execute(
                "UPDATE skills SET description = ?1 WHERE id = ?2",
                params![v, id],
            )?;
        }
        if let Some(v) = &d.body {
            let old: String = c.query_row("SELECT body FROM skills WHERE id = ?1", [&id], |r| r.get(0))?;
            if &old != v {
                super::evolve::keep_version(c, &id, &old)?;
            }
            c.execute("UPDATE skills SET body = ?1 WHERE id = ?2", params![v, id])?;
        }
        c.execute(
            "UPDATE skills SET updated_at = ?1 WHERE id = ?2",
            params![now(), id],
        )?;
        let made = c
            .query_row("SELECT * FROM skills WHERE id = ?1", [&id], skill_row)
            .optional()?;
        let Some(s) = made else {
            return Ok(Err(format!("there is no skill {id}")));
        };
        if let Err(e) = and(c, &s)? {
            return Ok(Err(e));
        }
        tx.commit()?;
        Ok(Ok(s))
    })??;
    changed("agents");
    Ok(s)
}

fn delete_skill(id: &str) -> Result<(), String> {
    db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let name: Option<String> = tx
            .query_row("SELECT name FROM skills WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        if let Some(name) = name {
            super::tasks::rename_in_agents(&tx, "skills", &name, None)?;
            tx.execute("DELETE FROM skills WHERE id = ?1", [id])?;
        }
        tx.commit()
    })?;
    changed("agents");
    Ok(())
}

pub fn search_skills(q: &str) -> Result<Vec<Skill>, String> {
    let fts = super::tasks::fts_query(q);
    let cjk = super::tasks::cjk_filter(q, &["s.name", "s.description", "s.body"]);
    if fts.is_none() && cjk.is_none() {
        return skills();
    }
    // best match first when FTS5 can rank; by name when only CJK words were given
    let mut sql = String::from("SELECT s.* FROM skills s");
    let mut wh: Vec<String> = vec![];
    let mut args: Vec<String> = vec![];
    if let Some(q) = &fts {
        sql.push_str(" JOIN skills_fts f ON f.rowid = s.rowid");
        wh.push("skills_fts MATCH ?".into());
        args.push(q.clone());
    }
    if let Some((cond, words)) = cjk {
        wh.push(cond);
        args.extend(words);
    }
    sql.push_str(&format!(" WHERE {}", wh.join(" AND ")));
    sql.push_str(if fts.is_some() {
        " ORDER BY rank LIMIT 50"
    } else {
        " ORDER BY s.name COLLATE NOCASE LIMIT 50"
    });
    db::with(|c| {
        let mut st = c.prepare(&sql)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args.iter()), skill_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Starting points to copy: general, not tied to a company or a product.
pub fn templates() -> Vec<Value> {
    vec![
        json!({
            "name": "Reviewer",
            "description": "Reviews a change (code, config, a schema, a proposal) for what is wrong or risky, before it is merged or deployed.",
            "steps": "1. Read what changed and why (the task, the description).\n2. Read the code around each change, not only the diff.\n3. Check: correctness, security (inputs, secrets, permissions), failure handling, concurrency, data migrations, tests that would fail without the change.\n4. Run what can be run (tests, a build) and say what you ran.\n5. Report every finding, also the uncertain ones.",
            "standards": "Every finding as a table row: file:line, finding, severity (critical, high, medium, low, nit), confidence (high, medium, low), how to fix it.\nSay what you verified and what you only read.\nNo finding without a concrete failure: inputs or state, and what goes wrong.",
        }),
        json!({
            "name": "Debugger",
            "description": "Finds why something fails, from the symptom to the root cause, with evidence at each step.",
            "steps": "1. Restate the symptom: what was expected, what happened, since when.\n2. Gather evidence: logs, metrics, recent changes, the request that fails.\n3. Make one hypothesis at a time and test it; keep what ruled each out.\n4. Find the root cause, not the first thing that changes the symptom.\n5. Propose the fix and the test that would have caught it.",
            "standards": "Every claim backed by something read or run (a log line, a query, a measurement).\nSay what is confirmed and what is a guess.\nNever change a running system to test a hypothesis without the user's yes.",
        }),
        json!({
            "name": "Deployer",
            "description": "Takes a change to production safely: checks before, watches during, verifies after.",
            "steps": "1. Check what is about to go out: the change, its migrations, its configuration.\n2. Check the environment: the current rollout is healthy, nothing else is deploying.\n3. Prepare the deploy for the user to confirm (deploy_prepare); never start it yourself.\n4. Watch the rollout (watch, source rollout, with after) and its logs and metrics.\n5. Verify: the new version answers, errors did not rise. Say if a rollback is needed.",
            "standards": "Production changes only through the user's confirmation.\nAt each step, say what you checked and what you saw.\nA rollout whose pods keep failing is reported at once, with the rollback ready to confirm.",
        }),
        json!({
            "name": "Writer",
            "description": "Writes and updates documentation: READMEs, runbooks, design notes.",
            "steps": "1. Find who reads it and what they need to do with it.\n2. Read the code or system it describes; never describe what is not there.\n3. Write the shortest text that lets the reader act: what, why, how, what can go wrong.\n4. Check every command, path and name against the real thing.",
            "standards": "Plain words; the reader's language.\nEvery example runs as written.\nA doc that is wrong is fixed in the same change.",
        }),
    ]
}

/// An agent as a Claude Code agent file (`.claude/agents/<name>.md`), so Claude Code can run it
/// as a subagent.
fn as_claude_agent(a: &Agent) -> String {
    // Claude Code names an agent in lower-case letters, digits and hyphens: a name in another
    // script goes by its id
    let slug = a
        .name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = if slug.is_empty() {
        format!("agent-{}", &a.id[..8.min(a.id.len())])
    } else {
        slug
    };
    let desc = a.description.replace('\n', " ");
    let mut out = format!(
        "---\nname: {slug}\ndescription: {}\n---\n\n",
        serde_json::to_string(&desc).unwrap_or_default()
    );
    out.push_str(&format!("You are the {} agent.", a.name));
    if !a.description.is_empty() {
        out.push_str(&format!(" {}", a.description));
    }
    out.push_str("\n\n");
    if !a.steps.is_empty() {
        out.push_str(&format!("## How you work\n\n{}\n\n", a.steps));
    }
    if !a.standards.is_empty() {
        out.push_str(&format!("## Your standards\n\n{}\n\n", a.standards));
    }
    if !a.skills.is_empty() {
        out.push_str(&format!(
            "## Skills\n\nRead these with Conduit's `skill_get` when they apply: {}.\n\n",
            a.skills.join(", ")
        ));
    }
    out.push_str(&format!("When Conduit is connected, call `agent_get` with \"{}\" first: it has this agent's current definition and your instructions for it.\n", a.name));
    out
}

// ---------- routes ----------

pub fn routes() -> Router {
    Router::new()
        .route("/", routing::get(list_route).post(create_route))
        .route("/templates", routing::get(templates_route))
        .route(
            "/skills",
            routing::get(skills_route).post(create_skill_route),
        )
        .route(
            "/skills/:id",
            routing::patch(update_skill_route).delete(delete_skill_route),
        )
        .route("/:id", routing::patch(update_route).delete(delete_route))
        .route("/:id/claude", routing::get(claude_route))
}

async fn list_route() -> Json<Value> {
    answer(agents())
}
async fn templates_route() -> Json<Value> {
    answer(Ok::<_, String>(templates()))
}
async fn create_route(Json(d): Json<AgentDraft>) -> Json<Value> {
    answer(save_agent(None, &d))
}
async fn update_route(Path(id): Path<String>, Json(d): Json<AgentDraft>) -> Json<Value> {
    answer(save_agent(Some(&id), &d))
}
async fn delete_route(Path(id): Path<String>) -> Json<Value> {
    answer(delete_agent(&id))
}
async fn claude_route(Path(id): Path<String>) -> Json<Value> {
    answer(agent(&id).and_then(|a| {
        a.map(|a| as_claude_agent(&a))
            .ok_or_else(|| "there is no such agent".into())
    }))
}
/// A skill's prompt name: its words, lower-cased, joined by `-` (letters of any script kept);
/// a name with no letters or digits goes by its id.
fn prompt_name(skill: &Skill) -> String {
    let slug: String = skill
        .name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        format!("skill-{}", &skill.id[..8.min(skill.id.len())])
    } else {
        format!("skill-{slug}")
    }
}

/// Each skill with its prompt name; two that would share one are told apart by their ids.
pub fn skill_prompts() -> Vec<(String, Skill)> {
    let skills = skills().unwrap_or_default();
    let names: Vec<String> = skills.iter().map(prompt_name).collect();
    skills
        .into_iter()
        .zip(names.iter())
        .map(|(s, n)| {
            let name = if names.iter().filter(|m| *m == n).count() > 1 {
                format!("{n}-{}", &s.id[..8.min(s.id.len())])
            } else {
                n.clone()
            };
            (name, s)
        })
        .collect()
}

/// The skills, each with the prompt it is offered as (`/mcp__conduit__<prompt>` in Claude Code).
async fn skills_route() -> Json<Value> {
    answer(Ok::<_, String>(
        skill_prompts()
            .into_iter()
            .map(|(prompt, s)| {
                let mut v = json!(s);
                v["prompt"] = json!(prompt);
                v
            })
            .collect::<Vec<_>>(),
    ))
}
async fn create_skill_route(Json(d): Json<SkillDraft>) -> Json<Value> {
    answer(save_skill(None, &d))
}
async fn update_skill_route(Path(id): Path<String>, Json(d): Json<SkillDraft>) -> Json<Value> {
    answer(save_skill(Some(&id), &d))
}
async fn delete_skill_route(Path(id): Path<String>) -> Json<Value> {
    answer(delete_skill(&id))
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    #[test]
    fn an_agent_is_made_from_a_template_changed_and_exported_for_claude_code() {
        let _g = fresh();
        let t = &templates()[0];
        let a = save_agent(None, &serde_json::from_value(json!({ "name": t["name"], "description": t["description"], "steps": t["steps"], "standards": t["standards"], "tools": ["task_list", "logs_read"] })).unwrap()).unwrap();
        assert_eq!(
            a.tools.as_deref(),
            Some(&["task_list".to_string(), "logs_read".to_string()][..])
        );
        // every tool again
        let a = save_agent(
            Some(&a.id),
            &serde_json::from_value(json!({ "tools": null })).unwrap(),
        )
        .unwrap();
        assert_eq!(a.tools, None);
        assert!(save_agent(
            None,
            &serde_json::from_value(json!({ "name": "reviewer" })).unwrap()
        )
        .unwrap_err()
        .contains("already"));
        let md = as_claude_agent(&a);
        assert!(md.starts_with("---\nname: reviewer\n"), "{md}");
        assert!(md.contains("## Your standards") && md.contains("agent_get"));
        assert_eq!(agent("REVIEWER").unwrap().unwrap().id, a.id);
    }

    #[test]
    fn an_agent_follows_its_skill_renamed_and_lets_go_of_it_deleted() {
        let _g = fresh();
        let s = save_skill(
            None,
            &SkillDraft {
                name: Some("Rollback".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let a = save_agent(
            None,
            &AgentDraft {
                name: Some("Deployer".into()),
                skills: Some(vec!["Rollback".into(), "Other".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        save_skill(
            Some(&s.id),
            &SkillDraft {
                name: Some("Roll back a deploy".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            agent(&a.id).unwrap().unwrap().skills,
            ["Roll back a deploy", "Other"]
        );
        delete_skill(&s.id).unwrap();
        assert_eq!(agent(&a.id).unwrap().unwrap().skills, ["Other"]);
    }

    #[test]
    fn skills_are_found_by_their_words() {
        let _g = fresh();
        save_skill(
            None,
            &SkillDraft {
                name: Some("Rollback a deploy".into()),
                description: Some("when a rollout fails".into()),
                body: Some("1. open Deploy".into()),
            },
        )
        .unwrap();
        save_skill(
            None,
            &SkillDraft {
                name: Some("Read slow queries".into()),
                description: None,
                body: Some("pg_stat_statements".into()),
            },
        )
        .unwrap();
        assert_eq!(search_skills("rollout").unwrap().len(), 1);
        assert_eq!(search_skills("").unwrap().len(), 2);
        assert!(save_skill(
            None,
            &SkillDraft {
                name: Some("rollback a deploy".into()),
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn a_skill_is_offered_as_a_prompt_by_its_words_in_any_script_and_never_two_alike() {
        let _g = fresh();
        for name in ["Roll back a deploy", "回滚 部署", "Roll-back: a deploy!"] {
            save_skill(
                None,
                &SkillDraft {
                    name: Some(name.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let names: Vec<String> = skill_prompts().into_iter().map(|(p, _)| p).collect();
        assert!(names.contains(&"skill-回滚-部署".to_string()), "{names:?}");
        // the two English ones slug alike: each told apart by its id
        let rolls: Vec<&String> = names
            .iter()
            .filter(|n| n.starts_with("skill-roll-back-a-deploy"))
            .collect();
        assert_eq!(rolls.len(), 2);
        assert_ne!(rolls[0], rolls[1]);
    }
}
