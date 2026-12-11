//! Waiting for one event: a webhook call, a broker record, a log line, a metric crossing a line,
//! a rollout or a CI run ending.

use once_cell::sync::Lazy;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::ai::assistant;

use super::deploy::{PREPARED_CI, PREPARED_GENERATION};
use crate::server::ai::mcp::answer::{for_ai, refused, result, source_error, WAIT_MAX};
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WatchArgs {
    /// webhook, kafka, pulsar, log, metric, rollout or ci.
    source: String,
    /// The saved connection's, Logs, Metrics, Deploy or CI source's name (connections), one you may read.
    connection: Option<String>,
    /// Kafka or Pulsar: the topic.
    topic: Option<String>,
    /// The first containing this (Kafka/Pulsar: key, value, headers; webhook: method, path, query, headers, body, secrets masked). Left out: the first at all.
    contains: Option<String>,
    /// How long to wait, in seconds. Default 60, at most 300 (rollout and ci: at most 900).
    timeout_seconds: Option<u64>,
    /// Also this many seconds back (webhook: latest such call; Kafka: earliest; log: a command, a pod or SLS, not a file). Default 0, at most 3600. Pulsar: only new ones.
    look_back_seconds: Option<u64>,
    /// metric: the metric's name (or a part of it), on an endpoint or command source.
    metric: Option<String>,
    /// metric: labels it must have, `key=value,key=value` (a value matches a part).
    labels: Option<String>,
    /// metric: on a Prometheus server source, the PromQL whose result is watched.
    query: Option<String>,
    /// metric: done when a value goes above this.
    above: Option<f64>,
    /// metric: done when a value goes below this.
    below: Option<f64>,
    /// ci: the pipeline's id (from `ci_read`).
    pipeline: Option<String>,
    /// ci: the run to wait for (from `ci_read`; with `after`, the change's own).
    run: Option<String>,
    /// rollout or ci: a deploy_prepare id: waits for the user to confirm it, then for the rollout or run it starts.
    after: Option<String>,
}

/// A rollout or a pipeline takes longer than most things waited for: up to 15 minutes.
const DEPLOY_WAIT_MAX: u64 = 900;

/// Waits running at once; each holds a broker client (threads and connections) for minutes.
static WATCHES: Lazy<tokio::sync::Semaphore> = Lazy::new(|| tokio::sync::Semaphore::new(4));

#[tool_router(router = watch_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Wait for one event: a webhook call (source webhook), a Kafka or Pulsar record (connection), a new Logs line (source log), a Metrics value above/below a line (source metric; every 5 s), a rollout ending (source rollout; `after` = a deploy_prepare id waits for that change), or a CI run ending (source ci, with pipeline and run). Returns the first containing `contains`, or that none came in time; leaves no consumer group, subscription or offset behind. Tell the user what to do before you wait."
    )]
    async fn watch(
        &self,
        Parameters(a): Parameters<WatchArgs>,
    ) -> Result<CallToolResult, McpError> {
        use std::time::Duration;
        let timeout = Duration::from_secs(a.timeout_seconds.unwrap_or(60).clamp(1, WAIT_MAX));
        let look_back = Duration::from_secs(a.look_back_seconds.unwrap_or(0).min(3600));
        let contains = a.contains.clone().filter(|c| !c.is_empty());
        let detail = json!({ "source": a.source, "connection": a.connection, "topic": a.topic, "contains": contains, "timeoutSeconds": timeout.as_secs() });
        let Ok(_slot) = WATCHES.try_acquire() else {
            return refused(
                "watch",
                "four waits are already running; wait for one to end".into(),
                detail,
            );
        };
        let need = |v: &Option<String>, what: &str| {
            v.clone()
                .filter(|s| !s.trim().is_empty())
                .ok_or(format!("{what} is needed for {}", a.source))
        };
        let (label, outcome): (String, Result<(Option<Value>, usize), String>) = match a
            .source
            .as_str()
        {
            "webhook" => {
                if let Err(e) = assistant::webhook_readable() {
                    return refused("watch", e, detail);
                }
                (
                    "webhook".into(),
                    Ok(crate::server::protocols::webhook::wait_hit(
                        contains.as_deref(),
                        look_back,
                        timeout,
                    )
                    .await),
                )
            }
            "ci" => {
                let name = match need(&a.connection, "connection (the CI source's name)") {
                    Ok(n) => n,
                    Err(e) => return refused("watch", e, detail),
                };
                let saved = match assistant::readable(assistant::CI_SOURCES, "CI", &name) {
                    Ok(s) => s,
                    Err(e) => return refused("watch", e, detail),
                };
                let timeout =
                    Duration::from_secs(a.timeout_seconds.unwrap_or(300).clamp(1, DEPLOY_WAIT_MAX));
                let end = tokio::time::Instant::now() + timeout;
                // a prepared change: the user's answer first, then the run it starts or acts on
                let (mut pipeline_from, mut run_from) = (a.pipeline.clone(), a.run.clone());
                // a re-run keeps its run's id: its earlier end does not count until the run is seen
                // going again, or changed since the change was prepared
                let mut rerun_of: Option<Option<String>> = None;
                if let Some(id) = a.after.clone().filter(|i| !i.is_empty()) {
                    let Some(prepared) = PREPARED_CI
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&id)
                        .cloned()
                    else {
                        return refused(
                            "watch",
                            format!("{id} is not a pipeline change that deploy_prepare gave you"),
                            detail,
                        );
                    };
                    let answer = assistant::result_of(&id, timeout).await;
                    let made = answer
                        .as_ref()
                        .is_some_and(|v| v["sent"] == true && v["ok"] == true);
                    if !made {
                        let status = match &answer {
                            None => "the user has not confirmed the change yet; wait again with the same `after`",
                            Some(v) if v["sent"] != true => "the user did not confirm the change, so nothing runs",
                            Some(_) => "the change was confirmed but the provider did not take it (see `answer`)",
                        };
                        assistant::record(
                            "watch",
                            &format!("Waited for {name}: {status}"),
                            false,
                            detail,
                        );
                        return result(Ok(for_ai(
                            json!({ "ended": false, "made": false, "status": status, "answer": answer }),
                        )));
                    }
                    pipeline_from = pipeline_from.or(prepared.pipeline);
                    // a trigger's run is new (its id in the answer); a Jenkins re-run is a new build
                    let started = answer
                        .as_ref()
                        .and_then(|v| v["run"].as_str().map(str::to_string));
                    run_from = run_from.or(started.clone()).or(prepared.run.clone());
                    if prepared.action == "rerun" && started.as_deref() == prepared.run.as_deref() {
                        rerun_of = Some(prepared.updated);
                    }
                }
                let (pipeline, run) =
                    match (need(&pipeline_from, "pipeline"), need(&run_from, "run")) {
                        (Ok(p), Ok(r)) => (p, r),
                        (Err(e), _) | (_, Err(e)) => return refused("watch", e, detail),
                    };
                // a run's status every 10 s (well inside the providers' rate limits), the first
                // look sooner; a failed look is tried again until the end
                let ended = |st: &str| matches!(st, "success" | "failed" | "cancelled" | "skipped");
                let (mut status, mut error) = (None::<String>, None::<String>);
                let mut armed = rerun_of.is_none();
                let mut first = true;
                loop {
                    if !first {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                    first = false;
                    match crate::server::operate::ci::run_status(&saved, &pipeline, &run).await {
                        Ok((st, updated)) => {
                            let changed = rerun_of
                                .as_ref()
                                .is_some_and(|before| before.is_some() && *before != updated);
                            armed |= !ended(&st) || changed;
                            status = Some(st);
                        }
                        Err(e) => error = Some(e),
                    }
                    if (armed && status.as_deref().is_some_and(ended))
                        || tokio::time::Instant::now() + Duration::from_secs(10) > end
                    {
                        break;
                    }
                }
                // only the earlier end was seen: the re-run has not shown yet
                if !armed {
                    status = status.map(|_| "queued".to_string());
                }
                let last = status.ok_or_else(|| {
                    format!(
                        "no look at the run could be read; the last said: {}",
                        error.unwrap_or_default()
                    )
                });
                return match last {
                    Ok(status) => {
                        let ended = ended(&status);
                        let said = if ended {
                            format!("Run {run} of {name} ended: {status}")
                        } else {
                            format!(
                                "Waited {}s for run {run} of {name}: still {status}",
                                timeout.as_secs()
                            )
                        };
                        assistant::record("watch", &said, ended, detail);
                        result(Ok(json!({ "ended": ended, "status": status })))
                    }
                    Err(e) => {
                        assistant::record(
                            "watch",
                            &format!("Could not watch run {run} of {name}: {e}"),
                            false,
                            detail,
                        );
                        result(Err(e))
                    }
                };
            }
            "rollout" => {
                let name = match need(&a.connection, "connection (the Deploy target's name)") {
                    Ok(n) => n,
                    Err(e) => return refused("watch", e, detail),
                };
                let t: crate::server::operate::kube::Target =
                    match assistant::readable(assistant::DEPLOY_TARGETS, "Deploy", &name)
                        .and_then(|s| serde_json::from_value(s).map_err(|e| e.to_string()))
                    {
                        Ok(t) => t,
                        Err(e) => return refused("watch", e, detail),
                    };
                let timeout =
                    Duration::from_secs(a.timeout_seconds.unwrap_or(300).clamp(1, DEPLOY_WAIT_MAX));
                let started = tokio::time::Instant::now();
                // a prepared change: the user's answer first, then the rollout it starts
                let mut after_generation = None;
                let mut unsure: Option<&str> = None;
                if let Some(id) = a.after.clone().filter(|i| !i.is_empty()) {
                    let answer = assistant::result_of(&id, timeout).await;
                    let made = answer
                        .as_ref()
                        .is_some_and(|v| v["sent"] == true && v["ok"] == true);
                    if !made {
                        let status = match &answer {
                            None => "the user has not confirmed the change yet; wait again with the same `after`",
                            Some(v) if v["sent"] != true => "the user did not confirm the change, so nothing rolls out",
                            Some(_) => "the change was confirmed but the cluster did not take it (see `answer`)",
                        };
                        assistant::record(
                            "watch",
                            &format!("Waited for {name}: {status}"),
                            false,
                            detail,
                        );
                        return result(Ok(for_ai(
                            json!({ "ended": false, "made": false, "status": status, "answer": answer }),
                        )));
                    }
                    let kept = PREPARED_GENERATION
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&id)
                        .copied();
                    match kept {
                        Some(g) => {
                            after_generation = g;
                            if g.is_none() {
                                unsure = Some("the Deployment could not be read before the change, so this followed its rollout from when the wait began: check that `rollout` shows the change");
                            }
                        }
                        None => {
                            return refused(
                                "watch",
                                format!(
                                    "{id} is not a change to a Deployment that deploy_prepare gave you"
                                ),
                                detail,
                            );
                        }
                    }
                }
                let left = timeout
                    .saturating_sub(started.elapsed())
                    .max(Duration::from_secs(1));
                return match crate::server::operate::kube::wait_rollout(&t, left, after_generation)
                    .await
                {
                    Ok((how, last)) => {
                        use crate::server::operate::kube::Waited;
                        let state = last["deployment"]["state"]
                            .as_str()
                            .unwrap_or("unknown")
                            .to_string();
                        let said = match how {
                            Waited::Ended => format!("The rollout of {name} ended: {state}"),
                            Waited::Stuck => {
                                format!("The rollout of {name} is stuck: its new pods keep failing")
                            }
                            Waited::Paused => format!(
                                "The rollout of {name} is paused: it does not move until resumed"
                            ),
                            Waited::Going => format!(
                                "Waited {}s for the rollout of {name}: still {state}",
                                timeout.as_secs()
                            ),
                        };
                        assistant::record("watch", &said, how == Waited::Ended, detail);
                        let mut out = json!({ "ended": how == Waited::Ended, "stuck": how == Waited::Stuck, "paused": how == Waited::Paused, "state": state, "rollout": last });
                        if let Some(n) = unsure {
                            out["note"] = json!(n);
                        }
                        result(Ok(for_ai(out)))
                    }
                    Err(e) => {
                        let e = crate::server::operate::kube::without_kubeconfig_path(&t, &e);
                        assistant::record(
                            "watch",
                            &format!("Could not watch {name}: {e}"),
                            false,
                            detail,
                        );
                        result(Err(e))
                    }
                };
            }
            "metric" => {
                let name = match need(&a.connection, "connection (the Metrics source's name)") {
                    Ok(n) => n,
                    Err(e) => return refused("watch", e, detail),
                };
                let source = match assistant::readable(assistant::METRICS_SOURCES, "Metrics", &name)
                {
                    Ok(s) => s,
                    Err(e) => return refused("watch", e, detail),
                };
                let line = match (a.above, a.below) {
                    (Some(x), Some(y)) => format!("above {x} or below {y}"),
                    (Some(x), None) => format!("above {x}"),
                    (None, Some(y)) => format!("below {y}"),
                    (None, None) => String::new(),
                };
                let what = a.query.clone().or(a.metric.clone()).unwrap_or_default();
                let out = crate::server::observe::metrics::wait_crossing(
                    source.clone(),
                    a.metric.clone(),
                    crate::server::observe::metrics::label_filter(a.labels.as_deref()),
                    a.query.clone(),
                    a.above,
                    a.below,
                    timeout,
                )
                .await;
                return match out {
                    Ok((Some(hit), _)) => {
                        assistant::record(
                            "watch",
                            &format!("{what} on {name} went {line}"),
                            true,
                            detail,
                        );
                        result(Ok(for_ai(json!({ "found": true, "crossed": hit }))))
                    }
                    Ok((None, last)) => {
                        assistant::record(
                            "watch",
                            &format!(
                                "Waited {}s for {what} on {name} to go {line}: it did not",
                                timeout.as_secs()
                            ),
                            false,
                            detail,
                        );
                        result(Ok(for_ai(
                            json!({ "found": false, "last": last, "status": format!("not {line} within {}s", timeout.as_secs()) }),
                        )))
                    }
                    Err(e) => {
                        assistant::record(
                            "watch",
                            &format!("Could not watch {name}: {e}"),
                            false,
                            detail,
                        );
                        result(Err(source_error(&e, &source, &name)))
                    }
                };
            }
            "log" => {
                let name = match need(&a.connection, "connection (the Logs source's name)") {
                    Ok(n) => n,
                    Err(e) => return refused("watch", e, detail),
                };
                let source = match assistant::readable(assistant::LOG_SOURCES, "Logs", &name) {
                    Ok(s) => s,
                    Err(e) => return refused("watch", e, detail),
                };
                (
                    name,
                    crate::server::observe::logs::wait_line(
                        source,
                        contains.clone(),
                        look_back,
                        timeout,
                    )
                    .await,
                )
            }
            "kafka" | "pulsar" => {
                let (key, what) = if a.source == "kafka" {
                    (assistant::KAFKA_CONNS, "Kafka")
                } else {
                    (assistant::PULSAR_CONNS, "Pulsar")
                };
                let (name, topic) =
                    match (need(&a.connection, "connection"), need(&a.topic, "topic")) {
                        (Ok(n), Ok(t)) => (n, t),
                        (Err(e), _) | (_, Err(e)) => return refused("watch", e, detail),
                    };
                let conn = match assistant::readable(key, what, &name) {
                    Ok(c) => c,
                    Err(e) => return refused("watch", e, detail),
                };
                let out = if a.source == "kafka" {
                    crate::server::data::kafka::wait_record(
                        conn,
                        topic.clone(),
                        contains.clone(),
                        look_back,
                        timeout,
                    )
                    .await
                } else {
                    crate::server::data::pulsar::wait_message(
                        conn,
                        topic.clone(),
                        contains.clone(),
                        timeout,
                    )
                    .await
                };
                (format!("{topic} on {name}"), out)
            }
            other => {
                return refused(
                    "watch",
                    format!(
                    "unknown source {other}: webhook, kafka, pulsar, log, metric, rollout or ci"
                ),
                    detail,
                )
            }
        };
        let filter = contains
            .as_deref()
            .map(|c| format!(" containing \"{c}\""))
            .unwrap_or_default();
        match outcome {
            Ok((Some(found), others)) => {
                assistant::record(
                    "watch",
                    &format!("Got a message{filter} from {label}"),
                    true,
                    detail,
                );
                result(Ok(for_ai(
                    json!({ "found": true, "message": found, "othersSkipped": others }),
                )))
            }
            Ok((None, others)) => {
                assistant::record(
                    "watch",
                    &format!(
                        "Waited {}s for a message{filter} from {label}: none came",
                        timeout.as_secs()
                    ),
                    false,
                    detail,
                );
                result(Ok(
                    json!({ "found": false, "othersSkipped": others, "status": format!("nothing{filter} within {}s", timeout.as_secs()) }),
                ))
            }
            Err(e) => {
                assistant::record(
                    "watch",
                    &format!("Could not watch {label}: {e}"),
                    false,
                    detail,
                );
                result(Err(e))
            }
        }
    }
}
