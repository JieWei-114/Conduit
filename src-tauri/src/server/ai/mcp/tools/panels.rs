//! The panels themselves: the guide to each, what the user saved, and fields marked for the user.

use once_cell::sync::Lazy;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, panel};

use super::recipes::op_catalog;
use crate::server::ai::mcp::answer::{refused, result};
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct GuideArgs {
    /// A panel's name as its tab reads (HTTP, gRPC, DB…). Left out: every panel in short.
    panel: Option<String>,
}

/// What every panel is for, its fields by the names it shows, what you may do there and what is
/// the user's: kept in `guide.json`, checked against the window by the tests.
static GUIDE: Lazy<Value> =
    Lazy::new(|| serde_json::from_str(include_str!("guide.json")).expect("guide.json is JSON"));

/// The guide: every panel in short, or one panel whole (its shared parts written out).
pub(crate) fn guide(panel: Option<&str>) -> Result<Value, String> {
    let g = &*GUIDE;
    let panels = g["panels"].as_array().cloned().unwrap_or_default();
    let Some(want) = panel.map(str::trim).filter(|p| !p.is_empty()) else {
        let short: Vec<Value> = panels
            .iter()
            .map(|p| json!({ "panel": p["name"], "purpose": p["purpose"], "ai": p["ai"] }))
            .collect();
        return Ok(json!({
            "about": g["about"],
            "rules": g["rules"],
            "panels": short,
            "more": "conduit_guide with a panel's name gives its views and every field by the name it shows",
        }));
    };
    let p = panels
        .into_iter()
        .find(|p| {
            [&p["name"], &p["id"]]
                .iter()
                .any(|n| n.as_str().is_some_and(|n| n.eq_ignore_ascii_case(want)))
        })
        .ok_or_else(|| format!("there is no panel {want}; the panels are HTTP, gRPC, WS/SSE, Webhook, DB, Redis, Kafka, Pulsar, Logs, Metrics, Config, Diag, Deploy, Commands, Utils, AI"))?;
    let mut whole = p.clone();
    // the operations utils_run and recipe_prepare take, from the engine's own list
    if p["id"] == "utils" {
        whole["operations"] = json!(op_catalog());
    }
    if let Some(parts) = p["parts"].as_array() {
        whole["parts"] = Value::Array(
            parts
                .iter()
                .filter_map(|k| k.as_str().map(|k| g["shared"][k].clone()))
                .collect(),
        );
    }
    Ok(whole)
}

/// A field for the user to fill, and why.
#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub(super) struct FieldNeed {
    /// As the panel shows it: its label ("URL"), placeholder, or a row's name (a header's).
    field: String,
    /// One short line for the user: what to fill in.
    note: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct FlagFieldsArgs {
    /// The panel, as its tab reads: "HTTP", "gRPC", "DB", "Redis", "Commands", "Metrics", …
    panel: String,
    /// The fields to mark red, each with what the user should fill in.
    fields: Vec<FieldNeed>,
    /// Take your earlier marks off this panel first. Default false.
    clear: Option<bool>,
}

#[tool_router(router = panels_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Every panel's purpose and tools; with a panel's name, its views, every field by the name it shows (what flag_fields and needs take), its actions and what only the user does. Read a panel's before you first work in it."
    )]
    async fn conduit_guide(
        &self,
        Parameters(a): Parameters<GuideArgs>,
    ) -> Result<CallToolResult, McpError> {
        let r = guide(a.panel.as_deref());
        if r.is_ok() {
            assistant::record(
                "conduit_guide",
                &match a.panel.as_deref() {
                    Some(p) => format!("Read the guide to {p}"),
                    None => "Read the guide to Conduit".into(),
                },
                true,
                json!({ "panel": a.panel }),
            );
        }
        result(r)
    }

    #[tool(
        description = "What the user saved, by name: DB, Redis, Kafka and Pulsar connections and whether you may read each; Logs, Config, Metrics, Deploy and CI sources; commands and recipes you may run (with parameters); the webhook capture URL; environments and their variable names (values only for non-secret ones). Never a URL, password or secret."
    )]
    async fn connections(&self) -> Result<CallToolResult, McpError> {
        assistant::record(
            "connections",
            "Listed the saved connections and environments",
            true,
            json!({}),
        );
        result(Ok(assistant::connections()))
    }

    #[tool(
        description = "Mark fields of a panel red, each with a note, for the user to fill (a value you do not know, a secret); a mark goes when its field is typed in. Says which were found, and for one not found the fields the panel has. `clear` takes your earlier marks off."
    )]
    async fn flag_fields(
        &self,
        Parameters(a): Parameters<FlagFieldsArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail = json!({ "panel": a.panel, "fields": a.fields });
        if a.fields.is_empty() && a.clear != Some(true) {
            return refused(
                "flag_fields",
                "name at least one field to mark".into(),
                detail,
            );
        }
        let id = match assistant::flag(&a.panel, json!(a.fields), a.clear == Some(true)) {
            Ok(id) => id,
            Err(e) => return refused("flag_fields", e, detail),
        };
        let names: Vec<&str> = a.fields.iter().map(|f| f.field.as_str()).collect();
        match assistant::result_of(&id, std::time::Duration::from_secs(5)).await {
            Some(r) => {
                let found = r["found"].as_array().map_or(0, Vec::len);
                // listed in the inbox too, until the user is done with them
                if found > 0 {
                    let marked: Vec<(String, String)> = a
                        .fields
                        .iter()
                        .filter(|f| {
                            r["found"]
                                .as_array()
                                .is_some_and(|x| x.iter().any(|n| n == f.field.as_str()))
                        })
                        .map(|f| (f.field.clone(), f.note.clone()))
                        .collect();
                    if let Err(e) = panel::inbox::fields(
                        r["panel"].as_str().unwrap_or(&a.panel),
                        &marked,
                        &panel::current(),
                    ) {
                        eprintln!("ai panel: marked fields not listed in the inbox ({e})");
                    }
                }
                assistant::record(
                    "flag_fields",
                    &format!(
                        "Marked {} in {} for you: {}",
                        counted(found, "field"),
                        a.panel,
                        names.join(", ")
                    ),
                    found > 0 || a.fields.is_empty(),
                    detail,
                );
                result(Ok(r))
            }
            None => {
                assistant::record(
                    "flag_fields",
                    &format!(
                        "Asked to mark {} in {}: the window did not answer",
                        names.join(", "),
                        a.panel
                    ),
                    false,
                    detail,
                );
                result(Err(
                    "the window did not answer; it may be closed or busy".into()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {

    // the guide tells the assistant which tool does what in each panel: a renamed or removed
    // tool must not leave it pointing at one that is not there
    #[test]
    fn every_tool_the_guide_names_is_a_tool() {
        let tools: std::collections::HashSet<String> = crate::server::ai::mcp::Conduit::new()
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        let mut named = 0;
        for panel in super::GUIDE["panels"].as_array().unwrap() {
            for line in panel["ai"].as_array().into_iter().flatten() {
                // the tools a line is about come before its colon: "a / b: …", "task_*, note_*: …"
                let line = line.as_str().unwrap();
                let head = line.split(':').next().unwrap();
                for name in head
                    .split([',', '/'])
                    .map(|n| n.split_whitespace().next().unwrap_or(""))
                {
                    let found = match name.strip_suffix('*') {
                        Some(prefix) => tools.iter().any(|t| t.starts_with(prefix)),
                        None => tools.contains(name),
                    };
                    assert!(found, "{}: {name:?} in {line:?} is no tool", panel["id"]);
                    named += 1;
                }
            }
        }
        assert!(named > 20, "the guide names {named} tools");
        // and the other way: every tool that opens something in a panel is in that panel's guide
        let guide = super::GUIDE["panels"].to_string();
        for t in tools.iter().filter(|t| t.ends_with("_prepare")) {
            assert!(
                guide.contains(&format!("{t}:"))
                    || guide.contains(&format!("{t} "))
                    || guide.contains(&format!("{t},")),
                "{t} is in no panel's guide"
            );
        }
    }
}
