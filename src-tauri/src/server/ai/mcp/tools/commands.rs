//! Registered commands the user marked AI can run.

use once_cell::sync::Lazy;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use std::collections::BTreeMap;

use crate::server::ai::{assistant, mask};

use crate::server::ai::mcp::answer::{refused, result};
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RunCommandArgs {
    /// A registered command's name, from `connections`; it must allow you to run it.
    name: String,
    /// A value for each of its parameters (`params` in `connections`), by name.
    params: Option<BTreeMap<String, String>>,
    /// The last this many lines of each output. Default 200, at most 2000.
    lines: Option<usize>,
    /// Only lines containing this text (any case).
    contains: Option<String>,
}

/// The longest one of the assistant's command runs may take.
const AI_RUN_MAX_SECS: u64 = 300;

/// Commands the assistant runs at once.
static RUNS: Lazy<tokio::sync::Semaphore> = Lazy::new(|| tokio::sync::Semaphore::new(4));

#[tool_router(router = commands_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Run a registered command marked AI can run (runs once, changes nothing) with values for its parameters: exit code and the last lines of each output (`lines`, `contains`; each cut at 64 KB). A value may not name a local file unless the command's pathParams list that parameter."
    )]
    async fn run_command(
        &self,
        Parameters(a): Parameters<RunCommandArgs>,
    ) -> Result<CallToolResult, McpError> {
        let params = a.params.clone().unwrap_or_default();
        let detail = json!({ "name": a.name, "params": params });
        let c = match assistant::runnable(&a.name) {
            Ok(c) => c,
            Err(e) => return refused("run_command", e, detail),
        };
        // Only plain values from the assistant: one word of letters, digits and `. _ : / @ % + = , -`,
        // not starting with `-` (an option: `--output=…` writes a file). A command that runs its
        // arguments is not runnable at all (`assistant::runnable`); a value with no spaces and nothing
        // a shell or a tool's mini-language acts on is what is left if one slips past that rule.
        let plain = |v: &str| {
            !v.starts_with('-')
                && v.chars()
                    .all(|c| c.is_alphanumeric() || "._:/@%+=,-".contains(c))
        };
        if let Some((k, _)) = params.iter().find(|(_, v)| !plain(v)) {
            return refused(
                "run_command",
                format!("the value for {k} is not a plain value: one word of letters, digits and . _ : / @ % + = , - that does not start with -. Ask the user to run it"),
                detail,
            );
        }
        // what it prints goes to the provider: a value that would point the command at a local
        // file (`cat {{f}}`, `curl {{url}}`) only where the user said that parameter takes a path
        let paths: Vec<&str> = c["pathParams"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let cwd = c["cwd"].as_str();
        if let Some((k, why)) = params
            .iter()
            .filter(|(k, _)| !paths.contains(&k.as_str()))
            .find_map(|(k, v)| {
                crate::server::operate::commands::local_path_in(v, cwd).map(|why| (k, why))
            })
        {
            return refused(
                "run_command",
                format!("the value for {k} looks like a local file or folder ({why}); the user has not let you give a path for {k}. Ask them to run it, or to tick \"AI may give a path\" for {k}"),
                detail,
            );
        }
        let Ok(_slot) = RUNS.try_acquire() else {
            return refused(
                "run_command",
                "four commands are already running; wait for one to end".into(),
                detail,
            );
        };
        let mut spec = crate::server::operate::commands::Spec::from_saved(&c, params);
        // the assistant's runs end within five minutes, whatever the saved limit, so its four
        // slots are not held for an hour
        spec.timeout_secs = Some(spec.timeout_secs.unwrap_or(60).min(AI_RUN_MAX_SECS));
        let out = crate::server::operate::commands::run_once(&spec).await;
        let ok = out["ok"] == true;
        let summary = if ok {
            format!("Ran {} (exit {})", a.name, out["exitCode"])
        } else {
            format!(
                "Ran {}: {}",
                a.name,
                out["error"].as_str().unwrap_or("failed")
            )
        };
        assistant::record("run_command", &summary, ok, detail);
        // each output on its own: its matching lines, the last `lines` of them, masked, then cut
        // at 64 KB, so a long stdout does not hide stderr
        let keep = a.lines.unwrap_or(200).clamp(1, 2000);
        let needle = a
            .contains
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(str::to_lowercase);
        let mut left_out = false;
        let mut cut = |v: &Value| {
            let text = v.as_str().unwrap_or_default();
            let all: Vec<&str> = text.lines().collect();
            let kept: Vec<&str> = all
                .iter()
                .copied()
                .filter(|l| needle.as_ref().is_none_or(|n| l.to_lowercase().contains(n)))
                .collect();
            let tail = &kept[kept.len().saturating_sub(keep)..];
            // all of it: as printed, its last newline too
            let shown = if tail.len() == all.len() {
                text.to_string()
            } else {
                left_out = true;
                tail.join("\n") + if text.ends_with('\n') { "\n" } else { "" }
            };
            let t = &mask::mask_text_for_ai(&shown);
            let mut end = t.len().min(assistant::RESULT_BODY_MAX);
            left_out |= end < t.len();
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            json!({ "text": &t[..end], "lines": all.len() })
        };
        let (stdout, stderr) = (cut(&out["stdout"]), cut(&out["stderr"]));
        let mut shown = json!({
            "ok": out["ok"],
            "exitCode": out["exitCode"],
            "stdout": stdout["text"],
            "stderr": stderr["text"],
            "truncated": out["truncated"] == true || left_out,
            "error": out["error"],
            "durationMs": out["durationMs"],
        });
        if left_out {
            shown["note"] = json!(format!(
                "{} the last {keep} lines of each (stdout has {}, stderr {}); pass lines (at most 2000) or contains for others",
                if needle.is_some() { "the lines with your text," } else { "" },
                stdout["lines"], stderr["lines"]
            ).trim().to_string());
        }
        if ok {
            result(Ok(shown))
        } else {
            result(Err(shown.to_string()))
        }
    }
}
