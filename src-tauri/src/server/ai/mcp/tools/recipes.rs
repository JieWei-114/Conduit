//! Utils operations and saved recipes: run, and prepare one for the user.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use std::collections::BTreeMap;

use crate::server::ai::assistant;

use super::requests::{vars_problem, VarArg, VarsArgs};
use crate::server::ai::mcp::answer::{refused, result};
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
struct StepArg {
    /// An operation's id (base64.encode, hash, jwt.decode, json.get, now…; conduit_guide Utils lists them with their options).
    op: String,
    /// Options by name ({"algorithm": "sha256"}); `{{name}}` takes a variable. Left out: the default.
    params: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct UtilsRunArgs {
    /// The first step's input.
    input: Option<String>,
    /// The steps, each taking the one before's output.
    steps: Vec<StepArg>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RecipeRunArgs {
    /// A saved recipe's name (connections lists them; it must be marked AI can run).
    name: String,
    /// The first step's input; left out: the recipe's own.
    input: Option<String>,
    /// Values for the recipe's variables that are not secret (its own are the default).
    vars: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RecipePrepareArgs {
    /// An input to try it with.
    input: Option<String>,
    /// The steps, each taking the one before's output.
    steps: Vec<StepArg>,
    /// Its variables; a secret one (a key) without a value: the user fills it.
    vars: Option<Vec<VarArg>>,
    /// One short line for the user: what the recipe is for.
    note: Option<String>,
}

/// Every operation a step can name, one line each: its id, then each option with its choices or
/// default; a secret one (a key) takes a `{{variable}}` the user fills.
pub(super) fn op_catalog() -> Vec<String> {
    crate::server::operate::recipes::catalog::CATALOG
        .iter()
        .map(|o| {
            let params: Vec<String> = o
                .params
                .iter()
                .map(|p| {
                    let mut s = p.name.to_string();
                    if !p.options.is_empty() {
                        s += &format!(" {}", p.options.join("|"));
                    }
                    if !p.default.is_empty() {
                        s += &format!(" (default {})", p.default);
                    }
                    if p.secret {
                        s += " (secret: a {{variable}})";
                    }
                    s
                })
                .collect();
            if params.is_empty() {
                o.id.to_string()
            } else {
                format!("{}: {}", o.id, params.join("; "))
            }
        })
        .collect()
}

/// The steps of a recipe as the engine runs them, or why one is not known.
fn steps_of(steps: &[StepArg]) -> Result<Vec<crate::server::operate::recipes::Step>, String> {
    steps
        .iter()
        .map(|s| {
            crate::server::operate::recipes::catalog::find(&s.op)
                .ok_or_else(|| {
                    let ids: Vec<&str> = crate::server::operate::recipes::catalog::CATALOG.iter().map(|o| o.id).collect();
                    format!(
                        "there is no operation {:?}; the operations are {} (conduit_guide Utils gives each one's options)",
                        s.op,
                        ids.join(", ")
                    )
                })?;
            Ok(crate::server::operate::recipes::Step {
                op: s.op.clone(),
                params: s.params.clone().unwrap_or_default().into_iter().collect(),
                disabled: false,
            })
        })
        .collect()
}

/// A recipe's report as the assistant reads it: the output (text when it is text, else base64),
/// or the step that failed and why.
/// One recipe run where CPU-bound steps (RSA, large inputs) do not hold up the async workers.
async fn run_off_thread(
    recipe: crate::server::operate::recipes::Recipe,
    vars: std::collections::HashMap<String, String>,
) -> Result<crate::server::operate::recipes::RecipeResult, String> {
    tokio::task::spawn_blocking(move || {
        crate::server::operate::recipes::run_recipes(&vars, std::slice::from_ref(&recipe))
            .1
            .remove(0)
    })
    .await
    .map_err(|e| format!("the run did not finish: {e}"))
}

/// The most of a recipe's output the assistant is given, as for any response body.
const RECIPE_OUTPUT_MAX: usize = 64 * 1024;

fn recipe_answer(r: &crate::server::operate::recipes::RecipeResult) -> Value {
    // each form of a large output cut to what the assistant is given of any body
    let cut = |t: &str| {
        let mut end = t.len().min(RECIPE_OUTPUT_MAX);
        while !t.is_char_boundary(end) {
            end -= 1;
        }
        t[..end].to_string()
    };
    // one form, not three: text when the output is text; otherwise base64, and hex too when it
    // is short (a raw digest or key reads better so)
    let output = r.output.as_ref().map(|o| match o.text.as_deref() {
        Some(t) => json!({
            "text": cut(t),
            "size": o.size,
            "cut": (t.len() > RECIPE_OUTPUT_MAX).then_some(true),
        }),
        None => json!({
            "base64": cut(&o.base64),
            "hex": (o.size <= 64).then(|| o.hex.clone()),
            "size": o.size,
            "cut": (o.base64.len() > RECIPE_OUTPUT_MAX).then_some(true),
        }),
    });
    json!({
        "ok": r.ok,
        "error": r.error,
        "output": output,
        "failedStep": r.steps.iter().position(|s| !s.ok && !s.skipped).map(|i| json!({ "step": i + 1, "op": r.steps[i].op, "error": r.steps[i].error })),
    })
}

#[tool_router(router = recipes_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Run Utils steps here and get the result: encode/decode (base64, hex, URL), hash (md5, sha1, sha256…), JWT decode, JSON get/format, timestamps, UUIDs, random bytes, gzip. Steps that need or make a key are refused: put them in a recipe (recipe_prepare)."
    )]
    async fn utils_run(
        &self,
        Parameters(a): Parameters<UtilsRunArgs>,
    ) -> Result<CallToolResult, McpError> {
        let steps = match steps_of(&a.steps) {
            Ok(s) => s,
            Err(e) => return refused("utils_run", e, json!({})),
        };
        if steps.is_empty() {
            return refused("utils_run", "give at least one step".into(), json!({}));
        }
        // a key is the user's: what needs one, or makes one, runs only in a recipe they allowed
        if let Some(s) = steps.iter().find(|s| {
            s.op == "rsa.generate"
                || crate::server::operate::recipes::catalog::find(&s.op)
                    .is_some_and(|spec| spec.params.iter().any(|p| p.secret))
        }) {
            return refused("utils_run", format!("{} needs or makes a key: put it in a recipe the user saves and marks AI can run (recipe_prepare, then recipe_run)", s.op), json!({ "op": s.op }));
        }
        let recipe = crate::server::operate::recipes::Recipe {
            name: String::new(),
            input: a.input.unwrap_or_default(),
            steps,
            defaults: Default::default(),
        };
        let ops: Vec<String> = recipe.steps.iter().map(|s| s.op.clone()).collect();
        let r = match run_off_thread(recipe, Default::default()).await {
            Ok(r) => r,
            Err(e) => return refused("utils_run", e, json!({ "steps": ops })),
        };
        let r = &r;
        assistant::record(
            "utils_run",
            &format!("Ran {}", ops.join(" → ")),
            r.ok,
            json!({ "steps": ops }),
        );
        result(Ok(recipe_answer(r)))
    }

    #[tool(
        description = "Run a saved recipe marked AI can run with an input and variable values: its output (a signature, an encrypted value), never its keys. Output shaped like a credential (a JWT) comes back masked: to send one, use the recipe as a request's computed value."
    )]
    async fn recipe_run(
        &self,
        Parameters(a): Parameters<RecipeRunArgs>,
    ) -> Result<CallToolResult, McpError> {
        let saved = match assistant::runnable_recipe(&a.name) {
            Ok(r) => r,
            Err(e) => return refused("recipe_run", e, json!({ "name": a.name })),
        };
        let draft = &saved["draft"];
        let vars = draft["vars"].as_array().cloned().unwrap_or_default();
        // the recipe's own values are the defaults; the assistant may set only those not secret
        let secret: std::collections::HashSet<&str> = vars
            .iter()
            .filter(|v| v["secret"] == true)
            .filter_map(|v| v["name"].as_str())
            .collect();
        if let Some(n) = a
            .vars
            .iter()
            .flatten()
            .map(|(k, _)| k.as_str())
            .find(|k| secret.contains(k))
        {
            return refused(
                "recipe_run",
                format!("{n} is a secret of the recipe: it keeps its own"),
                json!({ "name": a.name }),
            );
        }
        // a secret goes only where the user put it: an input or value naming one would carry the
        // key itself through the steps to the output
        let given_text = a
            .input
            .iter()
            .chain(a.vars.iter().flatten().map(|(_, v)| v));
        if let Some(n) = given_text.filter_map(|t| secret_named(t, &secret)).next() {
            return refused(
                "recipe_run",
                format!(
                    "{{{{{n}}}}} is a secret of the recipe: only the recipe's own steps use it"
                ),
                json!({ "name": a.name }),
            );
        }
        let defaults = vars
            .iter()
            .filter_map(|v| {
                Some((
                    v["name"].as_str()?.to_string(),
                    v["value"].as_str().unwrap_or_default().to_string(),
                ))
            })
            .collect();
        let steps = match serde_json::from_value::<Vec<crate::server::operate::recipes::Step>>(
            draft["steps"].clone(),
        ) {
            Ok(s) => s,
            Err(e) => {
                return refused(
                    "recipe_run",
                    format!("the saved recipe could not be read ({e})"),
                    json!({ "name": a.name }),
                )
            }
        };
        let recipe = crate::server::operate::recipes::Recipe {
            name: String::new(),
            input: a
                .input
                .unwrap_or_else(|| draft["input"].as_str().unwrap_or_default().to_string()),
            steps,
            defaults,
        };
        let given = a.vars.unwrap_or_default().into_iter().collect();
        let r = match run_off_thread(recipe, given).await {
            Ok(r) => r,
            Err(e) => return refused("recipe_run", e, json!({ "name": a.name })),
        };
        let r = &r;
        assistant::record(
            "recipe_run",
            &format!("Ran the recipe {}", a.name),
            r.ok,
            json!({ "name": a.name }),
        );
        result(Ok(recipe_answer(r)))
    }

    #[tool(
        description = "Open a new Utils recipe (steps, options, input, variables) for the user to check and save, any key left to them. For what needs a key (HMAC, AES, JWT): saved and marked AI can run, recipe_run runs it, and requests use its output as a computed value. read_result gives the name it was saved under."
    )]
    async fn recipe_prepare(
        &self,
        Parameters(a): Parameters<RecipePrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(e) = steps_of(&a.steps) {
            return refused("recipe_prepare", e, json!({}));
        }
        let probe = VarsArgs {
            variables: a.vars,
            ..Default::default()
        };
        if let Some(why) = vars_problem(&probe) {
            return refused("recipe_prepare", why, json!({}));
        }
        let vars = probe.variables.unwrap_or_default();
        let needs: Vec<Value> = vars
            .iter()
            .filter(|v| v.secret == Some(true))
            .map(|v| json!({ "field": format!("Value of {}", v.name), "note": format!("Fill in the secret {}", v.name) }))
            .collect();
        let data = json!({ "input": a.input, "steps": a.steps, "vars": vars, "note": a.note, "needs": needs });
        match assistant::prepare("utils", data.clone()) {
            Ok(id) => {
                assistant::record(
                    "recipe_prepare",
                    &format!("Prepared a recipe of {}", counted(a.steps.len(), "step")),
                    true,
                    data,
                );
                result(Ok(
                    json!({ "id": id, "status": "opened in Utils, Recipe; the user checks it, fills in any secret and saves it; read_result gives its name" }),
                ))
            }
            Err(e) => refused("recipe_prepare", e, data),
        }
    }
}

/// The first of `secret` that `text` names as a `{{variable}}`.
fn secret_named<'a>(text: &str, secret: &std::collections::HashSet<&'a str>) -> Option<&'a str> {
    text.split("{{")
        .skip(1)
        .filter_map(|t| t.split_once("}}"))
        .find_map(|(name, _)| secret.get(name.trim()).copied())
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_utils_guide_lists_every_operation_and_an_unknown_one_names_them() {
        let g = crate::server::ai::mcp::tools::panels::guide(Some("Utils")).unwrap();
        let ops = g["operations"].as_array().unwrap();
        for o in crate::server::operate::recipes::catalog::CATALOG {
            assert!(
                ops.iter().any(|l| l
                    .as_str()
                    .is_some_and(|l| l == o.id || l.starts_with(&format!("{}:", o.id)))),
                "{} is not in the guide",
                o.id
            );
        }
        let e = super::steps_of(&[super::StepArg {
            op: "base65.encode".into(),
            params: None,
        }])
        .unwrap_err();
        assert!(e.contains("base64.encode") && e.contains("hash"), "{e}");
    }

    #[test]
    fn a_recipe_output_comes_once_as_text_or_as_base64() {
        use crate::server::operate::recipes::{run_recipes, Recipe, Step};
        let answer = |input: &str, op: &str| {
            let recipe = Recipe {
                name: String::new(),
                input: input.into(),
                steps: vec![Step {
                    op: op.into(),
                    params: Default::default(),
                    disabled: false,
                }],
                defaults: Default::default(),
            };
            super::recipe_answer(&run_recipes(&Default::default(), &[recipe]).1[0])
        };
        let t = answer("aGVsbG8=", "base64.decode");
        assert_eq!(t["output"]["text"], "hello");
        assert!(
            t["output"].get("base64").is_none() && t["output"].get("hex").is_none(),
            "{t}"
        );
        let b = answer("ff0010", "hex.decode");
        assert_eq!(b["output"]["base64"], "/wAQ");
        assert_eq!(b["output"]["hex"], "ff0010");
        assert!(b["output"].get("text").is_none(), "{b}");
    }

    #[test]
    fn a_recipe_run_never_takes_a_secret_into_what_the_assistant_gives() {
        let secret = ["signingKey"].into_iter().collect();
        assert_eq!(
            super::secret_named("{{signingKey}}", &secret),
            Some("signingKey")
        );
        assert_eq!(
            super::secret_named("a {{ signingKey }} b", &secret),
            Some("signingKey")
        );
        assert_eq!(
            super::secret_named("{{body}}.{{signingKey}}", &secret),
            Some("signingKey")
        );
        assert_eq!(super::secret_named("{{body}} and {{ts}}", &secret), None);
        assert_eq!(super::secret_named("signingKey {{", &secret), None);
    }
}
