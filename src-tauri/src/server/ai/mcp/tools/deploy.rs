//! Kubernetes rollouts and CI pipelines: read them, and prepare a change for the user to confirm.

use once_cell::sync::Lazy;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::json;

use crate::server::ai::assistant;

use crate::server::ai::mcp::answer::{for_ai, refused, result};
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct RolloutReadArgs {
    /// A Deploy target's name, from `connections` (under `deploy`); it must allow you to read.
    #[serde(alias = "target")]
    pub(super) connection: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct CiReadArgs {
    /// A CI source's name, from `connections` (under `ci`); it must allow you to read.
    #[serde(alias = "source")]
    pub(super) connection: String,
    /// A pipeline's id: its recent runs. Left out: the source's pipelines.
    pipeline: Option<String>,
    /// A run's id (with `pipeline`): the run, its jobs, and the end of each failed job's log.
    run: Option<String>,
    /// A job's id (with `run`): only that job's log, finished or running.
    job: Option<String>,
    /// With `job`: its last this many lines. Default 200, at most 2000.
    lines: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(super) struct DeployPrepareArgs {
    /// "rollout" (a Kubernetes Deployment, a Deploy target) or "ci" (a pipeline, a CI source).
    kind: String,
    /// The Deploy target's or CI source's name, from `connections` (under `deploy` or `ci`); it
    /// must allow you to read.
    #[serde(alias = "name")]
    pub(super) connection: String,
    /// rollout: "restart", "scale", "rollback", "pause" or "resume"; ci: "trigger", "cancel" or "rerun".
    action: String,
    /// scale: how many pods.
    replicas: Option<i32>,
    /// rollback: the revision to go back to (see `rollout_read`, under `replicaSets`).
    revision: Option<i64>,
    /// ci: the pipeline's id (from `ci_read`).
    pipeline: Option<String>,
    /// ci trigger: the branch or tag to run on (not for Jenkins, whose parameters say what it
    /// builds).
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    /// ci trigger: the pipeline's inputs, by name.
    inputs: Option<std::collections::BTreeMap<String, String>>,
    /// ci cancel or rerun: the run's id.
    run: Option<String>,
    /// ci rerun: only the jobs that failed.
    failed_only: Option<bool>,
    /// Why, shown to the user above the confirmation.
    note: Option<String>,
}

/// The generation of each Deployment a change was prepared for, read before the user could
/// confirm it, by the change's id: a wait `after` it ends only on the rollout that change starts.
/// None: the generation could not be read then, and a wait after it follows the rollout as it is.
pub(super) static PREPARED_GENERATION: Lazy<
    std::sync::Mutex<std::collections::HashMap<String, Option<i64>>>,
> = Lazy::new(Default::default);

/// A pipeline change prepared, by its id: the run it acts on and when the provider last changed
/// that run before the user could confirm, so a wait `after` it does not take a re-run's earlier
/// end for its own.
pub(super) static PREPARED_CI: Lazy<
    std::sync::Mutex<std::collections::HashMap<String, PreparedCi>>,
> = Lazy::new(Default::default);

#[derive(Clone)]
pub(super) struct PreparedCi {
    pub(super) action: String,
    pub(super) pipeline: Option<String>,
    pub(super) run: Option<String>,
    pub(super) updated: Option<String>,
}

#[tool_router(router = deploy_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "A Kubernetes rollout: the Deployment's state (progressing, complete, failed, paused) and why, its ReplicaSets by revision and images, each pod's state (CrashLoopBackOff, ImagePullBackOff, OOMKilled, Pending and why), restarts and node, the latest events. Pod logs: logs_read on a pod source."
    )]
    async fn rollout_read(
        &self,
        Parameters(a): Parameters<RolloutReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail = json!({ "target": a.connection });
        let saved = match assistant::readable(assistant::DEPLOY_TARGETS, "Deploy", &a.connection) {
            Ok(s) => s,
            Err(e) => return refused("rollout_read", e, detail),
        };
        let t: crate::server::operate::kube::Target = match serde_json::from_value(saved) {
            Ok(t) => t,
            Err(e) => return refused("rollout_read", e.to_string(), detail),
        };
        match crate::server::operate::kube::read_once(&t).await {
            Ok(out) => {
                let state = out["deployment"]["state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                assistant::record(
                    "rollout_read",
                    &format!("Read the rollout of {} ({state})", a.connection),
                    true,
                    detail,
                );
                result(Ok(for_ai(out)))
            }
            Err(e) => {
                let e = crate::server::operate::kube::without_kubeconfig_path(&t, &e);
                assistant::record(
                    "rollout_read",
                    &format!("Could not read {}: {e}", a.connection),
                    false,
                    detail,
                );
                result(Err(e))
            }
        }
    }

    #[tool(
        description = "A CI source (GitHub Actions, GitLab CI, Jenkins). No pipeline: its pipelines; a pipeline: recent runs (status, branch, who, when); a run: jobs, steps, and the last 200 lines of each failed job's log; a job: its log (`lines`)."
    )]
    async fn ci_read(
        &self,
        Parameters(a): Parameters<CiReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail =
            json!({ "source": a.connection, "pipeline": a.pipeline, "run": a.run, "job": a.job });
        let saved = match assistant::readable(assistant::CI_SOURCES, "CI", &a.connection) {
            Ok(s) => s,
            Err(e) => return refused("ci_read", e, detail),
        };
        let job = a.job.as_deref().filter(|j| !j.is_empty());
        let run = a.run.as_deref().filter(|r| !r.is_empty());
        let pipeline = a.pipeline.as_deref().filter(|p| !p.is_empty());
        match crate::server::operate::ci::for_assistant(&saved, pipeline, run, job, a.lines).await {
            Ok(out) => {
                // the Activity line says what was read
                let what = match (pipeline, run, job) {
                    (None, ..) => format!("the pipelines of {}", a.connection),
                    (Some(p), None, _) => format!("the runs of {p} in {}", a.connection),
                    (Some(_), Some(r), None) => format!("run {r} of {}", a.connection),
                    (Some(_), Some(r), Some(j)) => {
                        format!("the log of job {j} of run {r} in {}", a.connection)
                    }
                };
                assistant::record("ci_read", &format!("Read {what}"), true, detail);
                result(Ok(for_ai(out)))
            }
            Err(e) => {
                assistant::record(
                    "ci_read",
                    &format!("Could not read {}: {e}", a.connection),
                    false,
                    detail,
                );
                result(Err(e))
            }
        }
    }

    #[tool(
        description = "A change for the user to confirm in Deploy: a Deployment's restart, scale, rollback, pause or resume (kind rollout), or a pipeline's trigger, cancel or rerun (kind ci; GitLab reruns only failed jobs). The confirmation shows exactly what will happen; read_result says whether they went ahead and how it ended; `watch` (source rollout or ci) with `after` waits for what it starts."
    )]
    async fn deploy_prepare(
        &self,
        Parameters(a): Parameters<DeployPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let detail = json!({ "kind": a.kind, "name": a.connection, "action": a.action, "replicas": a.replicas, "revision": a.revision, "pipeline": a.pipeline, "ref": a.git_ref, "inputs": a.inputs, "run": a.run, "failedOnly": a.failed_only, "note": a.note });
        let (key, what) = match a.kind.as_str() {
            "rollout" => (assistant::DEPLOY_TARGETS, "Deploy"),
            "ci" => (assistant::CI_SOURCES, "CI"),
            other => {
                return refused(
                    "deploy_prepare",
                    format!("kind is rollout or ci, not {other}"),
                    detail,
                )
            }
        };
        let saved = match assistant::readable(key, what, &a.connection) {
            Ok(s) => s,
            Err(e) => return refused("deploy_prepare", e, detail),
        };
        // a Jenkins job is started by its parameters alone; the others on a branch or tag
        let needs_ref = saved["provider"] != "jenkins";
        let missing = match (a.kind.as_str(), a.action.as_str()) {
            ("rollout", "restart" | "pause" | "resume") => None,
            ("rollout", "scale") => a
                .replicas
                .filter(|n| (0..=10_000).contains(n))
                .is_none()
                .then_some("replicas, from 0 to 10 000"),
            ("rollout", "rollback") => a.revision.is_none().then_some("revision"),
            ("ci", "trigger") => (a.pipeline.is_none() || (needs_ref && a.git_ref.is_none()))
                .then_some(if needs_ref {
                    "pipeline and ref"
                } else {
                    "pipeline"
                }),
            ("ci", "cancel") | ("ci", "rerun") => {
                (a.pipeline.is_none() || a.run.is_none()).then_some("pipeline and run")
            }
            ("rollout", _) => Some("an action of restart, scale, rollback, pause or resume"),
            _ => Some("an action of trigger, cancel or rerun"),
        };
        if let Some(m) = missing {
            return refused(
                "deploy_prepare",
                format!("{} {} needs {m}", a.kind, a.action),
                detail,
            );
        }
        // GitLab's retry runs the failed and cancelled jobs again, never the whole pipeline: the
        // confirmation must not say otherwise
        let mut detail = detail;
        if a.kind == "ci" && a.action == "rerun" && saved["provider"] == "gitlab" {
            if a.failed_only == Some(false) {
                return refused(
                    "deploy_prepare",
                    "GitLab re-runs only a pipeline's failed and cancelled jobs: prepare the rerun with failed_only true, or a trigger on its branch for a whole new run".into(),
                    detail,
                );
            }
            detail["failedOnly"] = json!(true);
        }
        let summary = format!("Prepared {} of {}", a.action, a.connection);
        // the Deployment's generation before the user can confirm: a wait `after` this change
        // ends only once the change has reached it
        let before = if a.kind == "rollout" {
            match serde_json::from_value::<crate::server::operate::kube::Target>(saved.clone()) {
                Ok(t) => Some(crate::server::operate::kube::generation(&t).await.ok()),
                Err(_) => Some(None),
            }
        } else {
            None
        };
        // the run as it was before the user could confirm: a re-run keeps its id
        let ci_before = if a.kind == "ci" {
            let updated = match (a.action.as_str(), &a.pipeline, &a.run) {
                ("rerun", Some(p), Some(r)) => crate::server::operate::ci::run_status(&saved, p, r)
                    .await
                    .ok()
                    .and_then(|(_, u)| u),
                _ => None,
            };
            Some(PreparedCi {
                action: a.action.clone(),
                pipeline: a.pipeline.clone(),
                run: a.run.clone(),
                updated,
            })
        } else {
            None
        };
        match assistant::prepare("deploy", detail.clone()) {
            Ok(id) => {
                if let Some(g) = before {
                    let mut kept = PREPARED_GENERATION
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    // a session prepares a handful; the oldest go past a few hundred
                    if kept.len() > 500 {
                        kept.clear();
                    }
                    kept.insert(id.clone(), g);
                }
                if let Some(c) = ci_before {
                    let mut kept = PREPARED_CI.lock().unwrap_or_else(|e| e.into_inner());
                    if kept.len() > 500 {
                        kept.clear();
                    }
                    kept.insert(id.clone(), c);
                }
                assistant::record("deploy_prepare", &summary, true, detail);
                result(Ok(
                    json!({ "id": id, "status": "shown in the Deploy panel; the user confirms it or not. read_result says whether they did; watch (source rollout or ci) with `after` set to this id waits for their answer, then for the rollout or run this change starts" }),
                ))
            }
            Err(e) => refused("deploy_prepare", e, detail),
        }
    }
}
