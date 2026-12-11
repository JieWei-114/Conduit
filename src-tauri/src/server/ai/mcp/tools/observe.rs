//! Reading what a service does through the user's saved sources: config, logs and metrics.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::{assistant, mask};

use crate::server::ai::mcp::answer::{for_ai, refused, result, source_error};
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfigReadArgs {
    /// A Config source's name, from `connections` (under `config`); it must allow you to read.
    #[serde(alias = "source")]
    connection: String,
    /// Only keys containing this text.
    contains: Option<String>,
    /// The first entry to send (0-based): an answer's `next`, to read on. Default 0.
    from: Option<usize>,
    /// Entries at most. Default 300.
    limit: Option<usize>,
}

/// Entries `config_read` sends at once unless asked for fewer or more.
const CONFIG_ENTRIES: usize = 300;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfigDiffArgs {
    /// Two or more Config source names, from `connections` (under `config`); each must allow you
    /// to read.
    sources: Vec<String>,
    /// Also list the keys that are the same everywhere. Default false: only what differs.
    include_same: Option<bool>,
    /// Only keys containing this text.
    contains: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct LogsReadArgs {
    /// A Logs source's name, from `connections` (under `logs`); it must allow you to read.
    #[serde(alias = "source")]
    connection: String,
    /// How many of the latest lines. Default 200, at most 2000.
    lines: Option<usize>,
    /// Only lines containing this text (SLS: its full-text search, whole words, any case).
    contains: Option<String>,
    /// SLS source only: your own query on its project and logstore, instead of its saved one (search syntax, or `… | select …` for an analytic one; it only reads).
    query: Option<String>,
    /// SLS source only: from when: seconds since the epoch, an RFC 3339 time, or how long ago (15m, 2h, 1d). Default: the source's saved window. At most 7 days in all.
    from: Option<String>,
    /// SLS source only: until when, as `from`. Default: now.
    to: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct MetricsReadArgs {
    /// A Metrics source's name, from `connections` (under `metrics`); it must allow you to read.
    #[serde(alias = "source")]
    connection: String,
    /// Endpoint or command source: metrics whose name contains this.
    name: Option<String>,
    /// Endpoint or command source: labels they must have, `key=value,key=value` (a value matches
    /// a part).
    labels: Option<String>,
    /// Prometheus server source: the PromQL to run.
    query: Option<String>,
    /// Prometheus server source: summarise the last this many minutes (min, max, avg, last per
    /// series) instead of the value now. At most 1440.
    minutes: Option<u64>,
}

/// Lines read from a Logs source as the assistant gets them, masked: each with when it was
/// printed or arrived where that is known apart from the line (`{at, line}`), else the line. When
/// they are more than an answer holds, the oldest are left out (the newest are the ones wanted)
/// and the answer says how many it kept.
fn newest_that_fit(source: &str, lines: Vec<crate::server::observe::logs::ReadLine>) -> Value {
    let total = lines.len();
    let timed = lines.iter().any(|l| l.at.is_some());
    let shown: Vec<Value> = lines
        .into_iter()
        .map(|l| match (timed, l.at) {
            (true, Some(at)) => json!({ "at": at, "line": l.text }),
            (true, None) => json!({ "line": l.text }),
            (false, _) => json!(l.text),
        })
        .collect();
    let Value::Array(masked) = mask::mask_for_ai(Value::Array(shown)) else {
        unreachable!("an array stays an array")
    };
    // room for the rest of the answer
    let budget = assistant::RESULT_BODY_MAX - 512;
    let mut used = 0;
    let mut keep = 0;
    for l in masked.iter().rev() {
        let n = l.to_string().len() + 1;
        if used + n > budget {
            break;
        }
        used += n;
        keep += 1;
    }
    let kept: Vec<Value> = masked.into_iter().skip(total - keep).collect();
    let mut out = json!({ "source": source, "lines": kept });
    if keep < total {
        out["truncated"] = json!(true);
        out["kept"] = json!(keep);
        out["note"] = json!(format!(
            "the newest {keep} of {total} lines: the older ones do not fit in one answer; ask for fewer lines or narrow with contains"
        ));
    }
    out
}

#[tool_router(router = observe_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "A Config source (.env, .properties, YAML, JSON, TOML, or a command's output) as flat keys (`db.pool.max`, `hosts[0]`) and values; secrets masked."
    )]
    async fn config_read(
        &self,
        Parameters(a): Parameters<ConfigReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail = json!({ "source": a.connection, "contains": a.contains });
        let saved = match assistant::readable(assistant::CONFIG_SOURCES, "Config", &a.connection) {
            Ok(s) => s,
            Err(e) => return refused("config_read", e, detail),
        };
        match crate::server::observe::config::read_saved(&saved).await {
            Ok(read) => {
                let matching: Vec<Value> = crate::server::observe::config::masked(&read.entries)
                    .iter()
                    .filter(|e| a.contains.as_deref().is_none_or(|c| e.key.contains(c)))
                    .map(|e| json!({ "key": e.key, "value": e.value }))
                    .collect();
                let (from, limit) = (
                    a.from.unwrap_or(0),
                    a.limit.unwrap_or(CONFIG_ENTRIES).max(1),
                );
                let shown: Vec<Value> = matching.iter().skip(from).take(limit).cloned().collect();
                let next = from + shown.len();
                assistant::record(
                    "config_read",
                    &format!("Read {} of {}", counted(shown.len(), "key"), a.connection),
                    true,
                    detail,
                );
                let mut out = json!({ "source": a.connection, "format": read.format, "entries": shown, "total": matching.len() });
                if next < matching.len() {
                    out["next"] = json!(next);
                    out["note"] = json!(format!(
                        "{} more: read on with from = {next}, or narrow with contains",
                        matching.len() - next
                    ));
                }
                result(Ok(for_ai(out)))
            }
            Err(e) => {
                assistant::record(
                    "config_read",
                    &format!("Could not read {}: {e}", a.connection),
                    false,
                    detail,
                );
                result(Err(source_error(&e, &saved, &a.connection)))
            }
        }
    }

    #[tool(
        description = "Compare two or more Config sources key by key: each key that differs or is missing, with each source's value (secrets masked; two different secrets say only that). `contains` narrows to keys holding that text."
    )]
    async fn config_diff(
        &self,
        Parameters(a): Parameters<ConfigDiffArgs>,
    ) -> Result<CallToolResult, McpError> {
        use std::collections::HashMap;
        let detail = json!({ "sources": a.sources, "contains": a.contains });
        if a.sources.len() < 2 {
            return refused(
                "config_diff",
                "name two or more sources to compare".into(),
                detail,
            );
        }
        // each read once: compared on the real values, shown masked
        // each source: its name, and by key its (real, shown) value
        type Values = HashMap<String, (String, String)>;
        let mut read: Vec<(String, Values)> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for name in &a.sources {
            let saved = match assistant::readable(assistant::CONFIG_SOURCES, "Config", name) {
                Ok(s) => s,
                Err(e) => return refused("config_diff", e, detail),
            };
            let r = match crate::server::observe::config::read_saved(&saved).await {
                Ok(r) => r,
                Err(e) => {
                    return result(Err(format!("{name}: {}", source_error(&e, &saved, name))))
                }
            };
            let shown = crate::server::observe::config::masked(&r.entries);
            let mut by_key = HashMap::new();
            for (real, show) in r.entries.into_iter().zip(shown) {
                if seen.insert(real.key.clone()) {
                    keys.push(real.key.clone());
                }
                by_key.insert(real.key, (real.value, show.value));
            }
            read.push((name.clone(), by_key));
        }
        let mut rows = Vec::new();
        for key in keys {
            if a.contains.as_deref().is_some_and(|c| !key.contains(c)) {
                continue;
            }
            let real: Vec<Option<&String>> = read
                .iter()
                .map(|(_, m)| m.get(&key).map(|v| &v.0))
                .collect();
            let same = real.iter().all(|v| *v == real[0]);
            if same && a.include_same != Some(true) {
                continue;
            }
            // by position, not keyed by source name: a name is not a field to mask
            let values: Vec<Value> = read
                .iter()
                .map(|(name, m)| json!({ "source": name, "value": m.get(&key).map(|v| &v.1) }))
                .collect();
            rows.push(json!({ "key": key, "same": same, "values": values }));
        }
        assistant::record(
            "config_diff",
            &format!(
                "Compared {} ({} differ)",
                a.sources.join(", "),
                counted(rows.iter().filter(|r| r["same"] == false).count(), "key")
            ),
            true,
            detail,
        );
        result(Ok(for_ai(json!({
            "sources": a.sources,
            "keys": rows,
            "note": "value null: the key is missing from that source"
        }))))
    }

    #[tool(
        description = "A Metrics source: an endpoint's or command's samples now (filtered by name and labels; with neither on a large source, its metrics' names, types and series counts), or a Prometheus PromQL result now or summarised over the last minutes (first, last, min, max with when, avg per series)."
    )]
    async fn metrics_read(
        &self,
        Parameters(a): Parameters<MetricsReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail = json!({ "source": a.connection, "name": a.name, "labels": a.labels, "query": a.query, "minutes": a.minutes });
        let saved = match assistant::readable(assistant::METRICS_SOURCES, "Metrics", &a.connection)
        {
            Ok(s) => s,
            Err(e) => return refused("metrics_read", e, detail),
        };
        let labels = crate::server::observe::metrics::label_filter(a.labels.as_deref());
        match crate::server::observe::metrics::for_assistant(
            &saved,
            a.name.as_deref(),
            &labels,
            a.query.as_deref(),
            a.minutes,
        )
        .await
        {
            Ok(out) => {
                assistant::record(
                    "metrics_read",
                    &format!("Read metrics of {}", a.connection),
                    true,
                    detail,
                );
                result(Ok(for_ai(out)))
            }
            Err(e) => {
                assistant::record(
                    "metrics_read",
                    &format!("Could not read {}: {e}", a.connection),
                    false,
                    detail,
                );
                result(Err(source_error(&e, &saved, &a.connection)))
            }
        }
    }

    #[tool(
        description = "The latest lines of a Logs source: a file, a Deployment's pods or one pod (from the cluster), a command's output while open in the window, or an SLS query (`contains` narrows it). A command's and a pod's lines come as {at, line}: when each arrived. On an SLS source you may run your own query (`query`, search or `… | select …`, read only) over your own window (`from`, `to`, at most 7 days); each shows in the user's Activity. A search worth repeating is best saved by the user as a source."
    )]
    async fn logs_read(
        &self,
        Parameters(a): Parameters<LogsReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        // the query and the window are kept with the call: the user sees in Activity what was asked
        let detail = json!({ "source": a.connection, "lines": a.lines, "contains": a.contains, "query": a.query, "from": a.from, "to": a.to });
        let source = match assistant::readable(assistant::LOG_SOURCES, "Logs", &a.connection) {
            Ok(s) => s,
            Err(e) => return refused("logs_read", e, detail),
        };
        let n = a.lines.unwrap_or(200).clamp(1, 2000);
        let contains = a.contains.clone().filter(|c| !c.is_empty());
        let sls = crate::server::observe::logs::SlsAsk {
            query: a.query.clone(),
            from: a.from.clone(),
            to: a.to.clone(),
        };
        match crate::server::observe::logs::read_any(&source, n, contains.as_deref(), &sls).await {
            Ok(lines) => {
                assistant::record(
                    "logs_read",
                    &format!("Read {} of {}", counted(lines.len(), "line"), a.connection),
                    true,
                    detail,
                );
                result(Ok(newest_that_fit(&a.connection, lines)))
            }
            Err(e) => {
                assistant::record(
                    "logs_read",
                    &format!("Could not read {}: {e}", a.connection),
                    false,
                    detail,
                );
                result(Err(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_saved_item_is_named_by_connection_and_the_old_names_still_work() {
        use serde_json::json;
        // one name for a saved item across the reading tools; what callers sent before still works
        let r: crate::server::ai::mcp::tools::deploy::RolloutReadArgs =
            serde_json::from_value(json!({ "target": "api" })).unwrap();
        assert_eq!(r.connection, "api");
        let r: crate::server::ai::mcp::tools::deploy::RolloutReadArgs =
            serde_json::from_value(json!({ "connection": "api" })).unwrap();
        assert_eq!(r.connection, "api");
        let c: crate::server::ai::mcp::tools::deploy::CiReadArgs =
            serde_json::from_value(json!({ "source": "gh" })).unwrap();
        assert_eq!(c.connection, "gh");
        let d: crate::server::ai::mcp::tools::deploy::DeployPrepareArgs =
            serde_json::from_value(json!({ "kind": "ci", "name": "gh", "action": "rerun" }))
                .unwrap();
        assert_eq!(d.connection, "gh");
        let l: super::LogsReadArgs = serde_json::from_value(json!({ "source": "app" })).unwrap();
        assert_eq!(l.connection, "app");
        let m: super::MetricsReadArgs =
            serde_json::from_value(json!({ "connection": "prom", "name": "http_requests" }))
                .unwrap();
        assert_eq!(
            (m.connection.as_str(), m.name.as_deref()),
            ("prom", Some("http_requests"))
        );
        let c: super::ConfigReadArgs = serde_json::from_value(json!({ "source": "dev" })).unwrap();
        assert_eq!(c.connection, "dev");
    }

    #[test]
    fn a_long_log_read_keeps_the_newest_lines_whole() {
        use crate::server::observe::logs::ReadLine;
        let lines: Vec<ReadLine> = (0..5000)
            .map(|i| ReadLine {
                at: None,
                text: format!("line {i:05} {}", "x".repeat(40)),
            })
            .collect();
        let v = super::newest_that_fit("app", lines);
        let kept = v["lines"].as_array().unwrap();
        assert!(
            v.to_string().len() <= crate::server::ai::assistant::RESULT_BODY_MAX,
            "{}",
            v.to_string().len()
        );
        assert_eq!(v["truncated"], true);
        assert_eq!(v["kept"], kept.len());
        assert!(
            kept.last()
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("line 04999"),
            "the newest line is kept"
        );
        // timed lines come with their time
        let v = super::newest_that_fit(
            "app",
            vec![ReadLine {
                at: Some("2026-12-10T01:02:03.000Z".into()),
                text: "hi".into(),
            }],
        );
        assert_eq!(v["lines"][0]["at"], "2026-12-10T01:02:03.000Z");
        assert!(v.get("truncated").is_none());
    }
}
