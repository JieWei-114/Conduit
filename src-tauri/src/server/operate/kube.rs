//! The Deploy panel's Kubernetes side: a Deployment's rollout as the cluster sees it (its
//! ReplicaSets, pods and events, watched as they change), and what a person does to one:
//! restart, scale, roll back, pause and resume. Reached with the user's own kubeconfig and context, so the
//! cluster's permissions are theirs; Conduit adds none and takes none away.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::{Stream, StreamExt};
use k8s_openapi::api::apps::v1::{Deployment, ReplicaSet};
use k8s_openapi::api::autoscaling::v2::HorizontalPodAutoscaler;
use k8s_openapi::api::core::v1::{Event as KubeEvent, Namespace, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::api::{ListParams, LogParams, Patch, PatchParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::runtime::{reflector, watcher, WatchStreamExt};
use kube::{Api, Client, Config, ResourceExt};
use serde::Deserialize;
use serde_json::{json, Value};

/// How long one call to the cluster may take before it is given up.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// The events shown, newest first.
const EVENTS_SHOWN: usize = 60;
/// How often a changed rollout is sent to the window, at most.
const SNAPSHOT_EVERY: Duration = Duration::from_millis(300);
/// The annotation a Deployment and its ReplicaSets carry their revision in.
const REVISION: &str = "deployment.kubernetes.io/revision";
/// The field manager Conduit's own changes are recorded under.
const MANAGER: &str = "conduit";

pub fn routes() -> Router {
    Router::new()
        .route("/contexts", post(contexts_route))
        .route("/namespaces", post(namespaces_route))
        .route("/deployments", post(deployments_route))
        .route("/watch", get(watch_route))
        .route("/action", post(action_route))
}

// ---------- reaching the cluster ----------

/// Where a Deployment is: the kubeconfig file (empty: `~/.kube/config`), its context, the
/// namespace and the Deployment's name.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    #[serde(default)]
    pub kubeconfig: String,
    pub context: String,
    #[serde(default)]
    pub namespace: String,
    #[serde(default)]
    pub deployment: String,
}

fn kubeconfig_path(given: &str) -> PathBuf {
    let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_default();
    match given.trim() {
        "" => home.join(".kube").join("config"),
        "~" => home,
        p => match p.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(p),
        },
    }
}

async fn read_kubeconfig(given: &str) -> Result<Kubeconfig, String> {
    let path = kubeconfig_path(given);
    tokio::task::spawn_blocking(move || {
        Kubeconfig::read_from(&path)
            .map_err(|e| format!("{} could not be read as a kubeconfig ({e})", path.display()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// How long a client is kept for reuse. kube-rs refreshes an exec plugin's token itself, so a
/// kept client does not run `aws eks get-token` (or the like) for every call; a kubeconfig changed
/// on disk is read again at once.
const CLIENT_KEPT: Duration = Duration::from_secs(600);

type ClientKey = (PathBuf, Option<std::time::SystemTime>, String);
static CLIENTS: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<ClientKey, (Client, std::time::Instant)>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

/// A client for `context` of the kubeconfig at `given`, reused for [`CLIENT_KEPT`] while the file
/// is unchanged.
async fn client(given: &str, context: &str) -> Result<Client, String> {
    let path = kubeconfig_path(given);
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let key: ClientKey = (path, mtime, context.to_string());
    {
        let mut kept = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
        kept.retain(|_, (_, at)| at.elapsed() < CLIENT_KEPT);
        if let Some((c, _)) = kept.get(&key) {
            return Ok(c.clone());
        }
    }
    let c = new_client(given, context).await?;
    CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (c.clone(), std::time::Instant::now()));
    Ok(c)
}

/// A new client for `context` of the kubeconfig at `given`. An exec plugin (`aws eks get-token`,
/// `gke-gcloud-auth-plugin`, `kubelogin`) runs with the user's own PATH: a desktop app starts
/// with a bare one, where none of them would be found.
async fn new_client(given: &str, context: &str) -> Result<Client, String> {
    let mut kc = read_kubeconfig(given).await?;
    let path = super::commands::login_path().await;
    for user in &mut kc.auth_infos {
        if let Some(exec) = user.auth_info.as_mut().and_then(|a| a.exec.as_mut()) {
            let env = exec.env.get_or_insert_with(Vec::new);
            if !env
                .iter()
                .any(|e| e.get("name").map(String::as_str) == Some("PATH"))
            {
                env.push(HashMap::from([
                    ("name".to_string(), "PATH".to_string()),
                    ("value".to_string(), path.clone()),
                ]));
            }
        }
    }
    let options = KubeConfigOptions {
        context: Some(context.to_string()),
        ..Default::default()
    };
    let mut config = Config::from_custom_kubeconfig(kc, &options)
        .await
        .map_err(|e| format!("the context \"{context}\" could not be used ({e})"))?;
    config.connect_timeout = Some(Duration::from_secs(10));
    config.read_timeout = Some(CALL_TIMEOUT);
    Client::try_from(config)
        .map_err(|e| format!("could not reach the cluster of \"{context}\" ({e})"))
}

/// `e` without the kubeconfig's path, for the assistant: where the user keeps their cluster
/// credentials stays with them.
pub fn without_kubeconfig_path(t: &Target, e: &str) -> String {
    let full = kubeconfig_path(&t.kubeconfig).display().to_string();
    let mut out = e.replace(&full, "the kubeconfig");
    if !t.kubeconfig.trim().is_empty() {
        out = out.replace(t.kubeconfig.trim(), "the kubeconfig");
    }
    out
}

/// What the cluster's refusal or failure means, in words: the API's own message, with what to do
/// about the common ones.
fn why(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(s) if s.code == 403 => format!(
            "not allowed: {} (your account's permissions in this cluster)",
            s.message
        ),
        kube::Error::Api(s) if s.code == 404 => format!("not found: {}", s.message),
        kube::Error::Api(s) if s.code == 401 => format!(
            "not signed in: {} (sign in again with your cluster's tool)",
            s.message
        ),
        kube::Error::Api(s) => s.message.clone(),
        other => other.to_string(),
    }
}

async fn timed<T>(
    f: impl std::future::Future<Output = Result<T, kube::Error>>,
) -> Result<T, String> {
    match tokio::time::timeout(CALL_TIMEOUT, f).await {
        Ok(r) => r.map_err(|e| why(&e)),
        Err(_) => Err(format!(
            "the cluster did not answer within {} s",
            CALL_TIMEOUT.as_secs()
        )),
    }
}

// ---------- listing ----------

#[derive(Deserialize)]
struct ContextsReq {
    #[serde(default)]
    kubeconfig: String,
}

async fn contexts_route(Json(r): Json<ContextsReq>) -> Json<Value> {
    match read_kubeconfig(&r.kubeconfig).await {
        Ok(kc) => Json(json!({
            "ok": true,
            "current": kc.current_context,
            "contexts": kc.contexts.iter().map(|c| json!({
                "name": c.name,
                "cluster": c.context.as_ref().map(|x| x.cluster.clone()),
                "namespace": c.context.as_ref().and_then(|x| x.namespace.clone()),
            })).collect::<Vec<_>>(),
        })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn namespaces_route(Json(t): Json<Target>) -> Json<Value> {
    let r = async {
        let c = client(&t.kubeconfig, &t.context).await?;
        let list = timed(Api::<Namespace>::all(c).list(&ListParams::default())).await?;
        let mut names: Vec<String> = list.items.iter().map(|n| n.name_any()).collect();
        names.sort();
        Ok::<_, String>(names)
    };
    match r.await {
        Ok(names) => Json(json!({ "ok": true, "namespaces": names })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

/// The namespace's Deployments with their rollout state; or, when `deployment` is named, that one
/// only: the form reads the chosen one again every few seconds, and a whole namespace's pods (in
/// full) every time is a load on a busy cluster's API server that one Deployment's do not need.
async fn deployments_route(Json(t): Json<Target>) -> Json<Value> {
    let r = async {
        let c = client(&t.kubeconfig, &t.context).await?;
        let deps = Api::<Deployment>::namespaced(c.clone(), &t.namespace);
        let pods_api = Api::<Pod>::namespaced(c, &t.namespace);
        let one = t.deployment.trim();
        let (items, pods) = if one.is_empty() {
            let list = timed(deps.list(&ListParams::default())).await?;
            // the pods too, for what the Deployment's own counts hide: a pod that crashes is ready
            // between crashes, so a crash-looping rollout reads "2/2 ready, complete". An account
            // that may not list pods still gets the Deployments.
            let pods = timed(pods_api.list(&ListParams::default()))
                .await
                .map(|l| l.items)
                .unwrap_or_default();
            (list.items, pods)
        } else {
            // a Deployment deleted since it was listed is no row: the list drops it
            let Some(d) = timed(deps.get_opt(one)).await? else {
                return Ok(Vec::new());
            };
            let selector = d
                .spec
                .as_ref()
                .map(|s| selector_text(&s.selector))
                .unwrap_or_default();
            // an empty selector would list every pod; `selects` matches none for it anyway
            let pods = if selector.is_empty() {
                Vec::new()
            } else {
                timed(pods_api.list(&ListParams::default().labels(&selector)))
                    .await
                    .map(|l| l.items)
                    .unwrap_or_default()
            };
            (vec![d], pods)
        };
        let now = chrono::Utc::now();
        let mut out: Vec<Value> = items
            .iter()
            .map(|d| deployment_row(d, &pods, now))
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok::<_, String>(out)
    };
    match r.await {
        Ok(list) => Json(json!({ "ok": true, "deployments": list })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

/// One Deployment as the form lists it, with what its pods (of `pods`, those it selects) show.
fn deployment_row(d: &Deployment, pods: &[Pod], now: chrono::DateTime<chrono::Utc>) -> Value {
    let (state, why) = rollout_state(d);
    let s = d.status.clone().unwrap_or_default();
    let mine: Vec<&Pod> = d
        .spec
        .as_ref()
        .map(|sp| pods.iter().filter(|p| selects(&sp.selector, p)).collect())
        .unwrap_or_default();
    json!({
        "name": d.name_any(),
        "replicas": d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1),
        "ready": s.ready_replicas.unwrap_or(0),
        "state": state,
        "why": why,
        "trouble": pods_trouble(&mine, now),
        "images": images_of(d.spec.as_ref().and_then(|s| s.template.spec.as_ref())),
    })
}

// ---------- what a rollout is doing ----------

fn images_of(spec: Option<&k8s_openapi::api::core::v1::PodSpec>) -> Vec<Value> {
    spec.map(|s| {
        s.containers
            .iter()
            .map(|c| json!({ "container": c.name, "image": c.image.clone().unwrap_or_default() }))
            .collect()
    })
    .unwrap_or_default()
}

fn revision_of(meta: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta) -> Option<i64> {
    meta.annotations.as_ref()?.get(REVISION)?.parse().ok()
}

/// Where a rollout is, as `kubectl rollout status` decides it: `progressing`, `complete`,
/// `failed` (past its progress deadline) or `paused`, and why, in words.
fn rollout_state(d: &Deployment) -> (&'static str, String) {
    let spec = d.spec.clone().unwrap_or_default();
    let s = d.status.clone().unwrap_or_default();
    let want = spec.replicas.unwrap_or(1);
    let updated = s.updated_replicas.unwrap_or(0);
    let total = s.replicas.unwrap_or(0);
    let available = s.available_replicas.unwrap_or(0);
    if spec.paused == Some(true) {
        return ("paused", "the rollout is paused".into());
    }
    if d.metadata.generation.unwrap_or(0) > s.observed_generation.unwrap_or(0) {
        return (
            "progressing",
            "waiting for the cluster to see the change".into(),
        );
    }
    if let Some(c) = s
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "Progressing")
    {
        if c.reason.as_deref() == Some("ProgressDeadlineExceeded") {
            return (
                "failed",
                format!(
                    "it did not finish in time: {}",
                    c.message.clone().unwrap_or_default()
                ),
            );
        }
    }
    if updated < want {
        return ("progressing", format!("{updated} of {want} pods updated"));
    }
    if total > updated {
        return (
            "progressing",
            format!("{} old pods still terminating", total - updated),
        );
    }
    if available < updated {
        return (
            "progressing",
            format!("{available} of {updated} updated pods available"),
        );
    }
    (
        "complete",
        match want {
            0 => "scaled to zero".into(),
            1 => "its pod updated and available".into(),
            _ => format!("all {want} pods updated and available"),
        },
    )
}

/// A container's state in a word, and the message behind it: `Running`, `CrashLoopBackOff`,
/// `ImagePullBackOff`, `OOMKilled`, `Completed`.
fn container_state(c: &k8s_openapi::api::core::v1::ContainerStatus) -> (String, String) {
    let st = c.state.clone().unwrap_or_default();
    if let Some(w) = st.waiting {
        return (
            w.reason.unwrap_or_else(|| "Waiting".into()),
            w.message.unwrap_or_default(),
        );
    }
    if let Some(t) = st.terminated {
        return (
            t.reason.unwrap_or_else(|| "Terminated".into()),
            t.message.unwrap_or_default(),
        );
    }
    if st.running.is_some() {
        return (
            (if c.ready {
                "Running"
            } else {
                "Running, not ready"
            })
            .into(),
            String::new(),
        );
    }
    ("Unknown".into(), String::new())
}

/// How long ago a container's last run may have ended badly for its pod to count as crashing,
/// though it runs again now: a container without a readiness probe is ready between crashes.
const RECENT_CRASH_MS: i64 = 5 * 60 * 1000;

/// The pod's state from its init containers, as kubectl writes it (`Init:CrashLoopBackOff`,
/// `Init:ErrImagePull`, `Init:1/2`), while they have not all finished; with the message behind it.
fn init_state(st: &k8s_openapi::api::core::v1::PodStatus) -> Option<(String, String)> {
    let inits = st.init_container_statuses.clone().unwrap_or_default();
    let done = inits
        .iter()
        .filter(|c| {
            c.state
                .as_ref()
                .and_then(|s| s.terminated.as_ref())
                .is_some_and(|t| t.exit_code == 0)
        })
        .count();
    for c in &inits {
        let s = c.state.clone().unwrap_or_default();
        if let Some(t) = s.terminated.as_ref() {
            if t.exit_code == 0 {
                continue;
            }
            return Some((
                format!(
                    "Init:{}",
                    t.reason.clone().unwrap_or_else(|| "Error".into())
                ),
                t.message.clone().unwrap_or_default(),
            ));
        }
        if let Some(w) = s.waiting {
            let reason = w.reason.unwrap_or_default();
            if !reason.is_empty() && reason != "PodInitializing" {
                return Some((format!("Init:{reason}"), w.message.unwrap_or_default()));
            }
        }
        return Some((format!("Init:{done}/{}", inits.len()), String::new()));
    }
    None
}

/// A container whose last run ended badly (not `Completed`, or a non-zero exit) within
/// [`RECENT_CRASH_MS`] of `now`.
fn crashed_lately(
    c: &k8s_openapi::api::core::v1::ContainerStatus,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    c.restart_count > 0
        && c.last_state
            .as_ref()
            .and_then(|l| l.terminated.as_ref())
            .is_some_and(|t| {
                (t.exit_code != 0 || t.reason.as_deref().is_some_and(|r| r != "Completed"))
                    && t.finished_at.as_ref().is_some_and(|f| {
                        now.timestamp_millis() - f.0.as_millisecond() <= RECENT_CRASH_MS
                    })
            })
}

fn pod_view(
    p: &Pod,
    revisions: &HashMap<String, i64>,
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let st = p.status.clone().unwrap_or_default();
    let statuses = st.container_statuses.clone().unwrap_or_default();
    let rs = p
        .metadata
        .owner_references
        .iter()
        .flatten()
        .find(|o| o.kind == "ReplicaSet")
        .map(|o| o.name.clone())
        .unwrap_or_default();
    let ready = statuses.iter().filter(|c| c.ready).count();
    let restarts: i32 = statuses.iter().map(|c| c.restart_count).sum();
    let containers: Vec<Value> = statuses
        .iter()
        .map(|c| {
            let (state, message) = container_state(c);
            let last = c.last_state.as_ref().and_then(|l| l.terminated.as_ref()).map(|t| {
                json!({
                    "reason": t.reason,
                    "exitCode": t.exit_code,
                    "finishedAt": t.finished_at.as_ref().map(|x| x.0.to_string()),
                })
            });
            json!({ "name": c.name, "ready": c.ready, "restarts": c.restart_count, "state": state, "message": message, "lastTerminated": last })
        })
        .collect();
    // the pod in a word: what is wrong with it first, else its phase
    let (state, why) = if p.metadata.deletion_timestamp.is_some() {
        ("Terminating".to_string(), String::new())
    } else if let Some(init) = init_state(&st) {
        init
    } else if let Some(bad) = statuses
        .iter()
        .map(container_state)
        .find(|(s, _)| !s.starts_with("Running") && s != "Completed")
    {
        bad
    } else if let Some(c) = st
        .conditions
        .iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False")
    {
        (
            format!("Pending: {}", c.reason.clone().unwrap_or_default()),
            c.message.clone().unwrap_or_default(),
        )
    } else if statuses.iter().any(|c| !c.ready) {
        ("Running, not ready".into(), String::new())
    } else {
        (
            st.phase.clone().unwrap_or_else(|| "Unknown".into()),
            String::new(),
        )
    };
    json!({
        "name": p.name_any(),
        "replicaSet": rs,
        "revision": revisions.get(&rs),
        "state": state,
        "why": why,
        "ready": format!("{ready}/{}", p.spec.as_ref().map(|s| s.containers.len()).unwrap_or(statuses.len())),
        "restarts": restarts,
        // its last run ended badly a short while ago, though it may run now
        "recentCrash": statuses.iter().any(|c| crashed_lately(c, now)),
        "node": p.spec.as_ref().and_then(|s| s.node_name.clone()),
        "started": st.start_time.as_ref().map(|t| t.0.to_string()),
        "containers": containers,
    })
}

/// The whole rollout now: see [`snapshot_at`].
fn snapshot(
    d: &Deployment,
    rss: &[Arc<ReplicaSet>],
    pods: &[Arc<Pod>],
    events: &[Arc<KubeEvent>],
) -> Value {
    snapshot_at(d, rss, pods, events, chrono::Utc::now())
}

/// The whole rollout at `now`: the Deployment and its state, its ReplicaSets (newest first),
/// their pods, and the events about any of them (newest first).
fn snapshot_at(
    d: &Deployment,
    rss: &[Arc<ReplicaSet>],
    pods: &[Arc<Pod>],
    events: &[Arc<KubeEvent>],
    now: chrono::DateTime<chrono::Utc>,
) -> Value {
    let uid = d.metadata.uid.clone().unwrap_or_default();
    let own = |m: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
        m.owner_references.iter().flatten().any(|o| o.uid == uid)
    };
    let mut mine: Vec<&ReplicaSet> = rss
        .iter()
        .map(|r| r.as_ref())
        .filter(|r| own(&r.metadata))
        .collect();
    mine.sort_by_key(|r| std::cmp::Reverse(revision_of(&r.metadata).unwrap_or(0)));
    let revisions: HashMap<String, i64> = mine
        .iter()
        .map(|r| (r.name_any(), revision_of(&r.metadata).unwrap_or(0)))
        .collect();
    let current = revision_of(&d.metadata);
    let mut pod_list: Vec<&Pod> = pods
        .iter()
        .map(|p| p.as_ref())
        .filter(|p| {
            p.metadata
                .owner_references
                .iter()
                .flatten()
                .any(|o| revisions.contains_key(&o.name))
        })
        .collect();
    // the newest revision's pods first, then by name
    pod_list.sort_by(|a, b| {
        let ra = |p: &Pod| {
            p.metadata
                .owner_references
                .iter()
                .flatten()
                .find_map(|o| revisions.get(&o.name))
                .copied()
                .unwrap_or(0)
        };
        ra(b)
            .cmp(&ra(a))
            .then_with(|| a.name_any().cmp(&b.name_any()))
    });
    let names: HashSet<String> = std::iter::once(d.name_any())
        .chain(revisions.keys().cloned())
        .chain(pod_list.iter().map(|p| p.name_any()))
        .collect();
    let mut evs: Vec<&KubeEvent> = events
        .iter()
        .map(|e| e.as_ref())
        .filter(|e| {
            e.involved_object
                .name
                .as_ref()
                .is_some_and(|n| names.contains(n))
        })
        .collect();
    let when = |e: &KubeEvent| {
        e.last_timestamp
            .as_ref()
            .map(|t| t.0)
            .or_else(|| e.event_time.as_ref().map(|t| t.0))
            .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0))
    };
    evs.sort_by_key(|e| std::cmp::Reverse(when(e)));
    let (state, why) = rollout_state(d);
    let pods_json: Vec<Value> = pod_list
        .iter()
        .map(|p| pod_view(p, &revisions, now))
        .collect();
    // what `kubectl rollout status` does not say: the new revision's pods are crashing or cannot
    // start, so the rollout will not finish by waiting
    let failing: Vec<Value> = pods_json
        .iter()
        .filter(|p| {
            p["revision"].as_i64() == current
                && failing_state(p["state"].as_str().unwrap_or_default())
        })
        .map(|p| json!({ "pod": p["name"], "state": p["state"] }))
        .collect();
    // the new revision's pods that crashed lately though they may run now: `kubectl` can call
    // such a rollout complete
    let restarting: Vec<Value> = pod_list
        .iter()
        .zip(&pods_json)
        .filter(|(_, v)| v["revision"].as_i64() == current && v["recentCrash"] == true)
        .map(|(p, v)| {
            let last = p
                .status
                .as_ref()
                .and_then(|s| s.container_statuses.as_ref())
                .and_then(|cs| cs.iter().find(|c| crashed_lately(c, now)))
                .and_then(|c| c.last_state.as_ref()?.terminated.clone());
            json!({
                "pod": v["name"],
                "restarts": v["restarts"],
                "lastReason": last.as_ref().and_then(|t| t.reason.clone()),
                "exitCode": last.as_ref().map(|t| t.exit_code),
            })
        })
        .collect();
    let warning = if !failing.is_empty() && state != "complete" {
        Some("the new pods keep failing: this rollout will not finish by waiting")
    } else if !restarting.is_empty() && state == "complete" {
        Some("complete, but pods keep restarting")
    } else if !restarting.is_empty() {
        Some("the new pods keep restarting")
    } else {
        None
    };
    let spec = d.spec.clone().unwrap_or_default();
    let s = d.status.clone().unwrap_or_default();
    json!({
        "deployment": {
            "name": d.name_any(),
            "revision": current,
            "replicas": spec.replicas.unwrap_or(1),
            "updated": s.updated_replicas.unwrap_or(0),
            "ready": s.ready_replicas.unwrap_or(0),
            "available": s.available_replicas.unwrap_or(0),
            "total": s.replicas.unwrap_or(0),
            "state": state,
            "why": why,
            "failing": failing,
            "restarting": restarting,
            "warning": warning,
            "generation": d.metadata.generation,
            "observedGeneration": s.observed_generation,
            "strategy": spec.strategy.and_then(|x| x.type_).unwrap_or_else(|| "RollingUpdate".into()),
            "images": images_of(spec.template.spec.as_ref()),
            "conditions": s.conditions.iter().flatten().map(|c| json!({
                "type": c.type_, "status": c.status, "reason": c.reason, "message": c.message,
            })).collect::<Vec<_>>(),
        },
        "replicaSets": mine.iter().map(|r| {
            let rs = r.status.clone().unwrap_or_default();
            json!({
                "name": r.name_any(),
                "revision": revision_of(&r.metadata),
                "current": revision_of(&r.metadata).is_some() && revision_of(&r.metadata) == current,
                "desired": r.spec.as_ref().and_then(|s| s.replicas).unwrap_or(0),
                "ready": rs.ready_replicas.unwrap_or(0),
                "images": images_of(r.spec.as_ref().and_then(|s| s.template.as_ref()).and_then(|t| t.spec.as_ref())),
                "created": r.metadata.creation_timestamp.as_ref().map(|t| t.0.to_string()),
            })
        }).collect::<Vec<_>>(),
        "pods": pods_json,
        "events": evs.iter().take(EVENTS_SHOWN).map(|e| json!({
            "type": e.type_,
            "reason": e.reason,
            "message": e.message,
            "object": format!("{}/{}", e.involved_object.kind.clone().unwrap_or_default(), e.involved_object.name.clone().unwrap_or_default()),
            "count": e.count.unwrap_or(1),
            "at": when(e).map(|t| t.to_string()),
        })).collect::<Vec<_>>(),
    })
}

/// A pod state that will not get better by waiting: it crashes, cannot pull its image, cannot
/// create its container, or ran out of memory.
fn failing_state(state: &str) -> bool {
    [
        "BackOff",
        "Err",
        "Error",
        "OOMKilled",
        "CreateContainer",
        "Invalid",
        "Failed",
    ]
    .iter()
    .any(|w| state.contains(w))
}

/// Whether selector `s` picks pod `p` by its labels; an empty selector picks none, as the API
/// refuses one on a Deployment.
fn selects(s: &LabelSelector, p: &Pod) -> bool {
    let empty = std::collections::BTreeMap::new();
    let labels = p.metadata.labels.as_ref().unwrap_or(&empty);
    let ml = s.match_labels.iter().flatten();
    let me = s.match_expressions.iter().flatten();
    if s.match_labels.as_ref().is_none_or(|m| m.is_empty())
        && s.match_expressions.as_ref().is_none_or(|m| m.is_empty())
    {
        return false;
    }
    ml.into_iter().all(|(k, v)| labels.get(k) == Some(v))
        && me.into_iter().all(|e| {
            let values = e.values.clone().unwrap_or_default();
            match e.operator.as_str() {
                "In" => labels.get(&e.key).is_some_and(|v| values.contains(v)),
                "NotIn" => labels.get(&e.key).is_none_or(|v| !values.contains(v)),
                "Exists" => labels.contains_key(&e.key),
                "DoesNotExist" => !labels.contains_key(&e.key),
                _ => false,
            }
        })
}

/// What is wrong with a Deployment's pods that its counts do not say, in words, or None: how many
/// are in a state that waiting will not fix (`CrashLoopBackOff`, `ImagePullBackOff`, `OOMKilled`),
/// or crashed in the last few minutes though they run again now.
fn pods_trouble(pods: &[&Pod], now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let mut states: Vec<String> = Vec::new();
    let (mut failing, mut crashed) = (0, 0);
    for p in pods {
        if p.metadata.deletion_timestamp.is_some() {
            continue;
        }
        let st = p.status.clone().unwrap_or_default();
        let statuses = st.container_statuses.clone().unwrap_or_default();
        let bad = init_state(&st)
            .map(|(s, _)| s)
            .filter(|s| failing_state(s))
            .or_else(|| {
                statuses
                    .iter()
                    .map(|c| container_state(c).0)
                    .find(|s| failing_state(s))
            });
        if let Some(s) = bad {
            failing += 1;
            if !states.contains(&s) {
                states.push(s);
            }
        } else if statuses.iter().any(|c| crashed_lately(c, now)) {
            crashed += 1;
        }
    }
    let pods_word = |n: usize| if n == 1 { "pod" } else { "pods" };
    if failing > 0 {
        states.sort();
        return Some(format!(
            "{failing} {} failing ({})",
            pods_word(failing),
            states.join(", ")
        ));
    }
    (crashed > 0).then(|| {
        format!(
            "{crashed} {} crashed in the last few minutes",
            pods_word(crashed)
        )
    })
}

/// A label selector as the API's query text (`app=api,tier in (web,edge)`).
fn selector_text(s: &LabelSelector) -> String {
    let mut parts: Vec<String> = s
        .match_labels
        .iter()
        .flatten()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    for e in s.match_expressions.iter().flatten() {
        let values = e.values.clone().unwrap_or_default().join(",");
        parts.push(match e.operator.as_str() {
            "In" => format!("{} in ({values})", e.key),
            "NotIn" => format!("{} notin ({values})", e.key),
            "Exists" => e.key.clone(),
            "DoesNotExist" => format!("!{}", e.key),
            other => format!("{} {other} ({values})", e.key),
        });
    }
    parts.join(",")
}

/// The autoscaler that sizes `deployment`, among `hpas`: its name and the bounds it keeps the pod
/// count in, so a scale by hand is known to be undone. None when none points at it.
fn autoscaler_of(hpas: &[Arc<HorizontalPodAutoscaler>], deployment: &str) -> Value {
    hpas.iter()
        .find(|h| {
            h.spec.as_ref().is_some_and(|s| {
                s.scale_target_ref.kind == "Deployment" && s.scale_target_ref.name == deployment
            })
        })
        .map_or(Value::Null, |h| {
            let spec = h.spec.clone().unwrap_or_default();
            json!({
                "name": h.name_any(),
                "min": spec.min_replicas.unwrap_or(1),
                "max": spec.max_replicas,
                // 0 until the autoscaler has worked one out (its metrics not read yet)
                "desired": h.status.as_ref().map(|s| s.desired_replicas).filter(|&d| d > 0),
            })
        })
}

// ---------- following a rollout ----------

fn sse_error(e: impl Into<String>) -> Event {
    Event::default()
        .event("error")
        .data(json!({ "error": e.into() }).to_string())
}

async fn watch_route(
    Query(t): Query<Target>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let s = async_stream::stream! {
        let c = match client(&t.kubeconfig, &t.context).await {
            Ok(c) => c,
            Err(e) => { yield Ok(sse_error(e)); return; }
        };
        let deployments: Api<Deployment> = Api::namespaced(c.clone(), &t.namespace);
        let first = match timed(deployments.get(&t.deployment)).await {
            Ok(d) => d,
            Err(e) => { yield Ok(sse_error(e)); return; }
        };
        let selector = first.spec.as_ref().map(|s| selector_text(&s.selector)).unwrap_or_default();
        let (deps, dw) = reflector::store::<Deployment>();
        let (rss, rw) = reflector::store::<ReplicaSet>();
        let (pods, pw) = reflector::store::<Pod>();
        let (hpas, hw) = reflector::store::<HorizontalPodAutoscaler>();
        // the namespace's events, of which only this Deployment's are kept: its own, and its
        // ReplicaSets' and pods', whose names start with its name (an event watch cannot be
        // narrowed to a set of names)
        let evs = std::sync::Arc::new(std::sync::Mutex::new(KeptEvents::default()));
        let by_name = watcher::Config::default().fields(&format!("metadata.name={}", t.deployment));
        let by_labels = watcher::Config::default().labels(&selector);
        // each watch says when it changed something, or why it could not
        let changes = futures_util::stream::select_all(vec![
            reflector(dw, watcher(deployments, by_name)).default_backoff().map(|r| r.err().map(|e| format!("the Deployment: {e}"))).boxed(),
            reflector(rw, watcher(Api::<ReplicaSet>::namespaced(c.clone(), &t.namespace), by_labels.clone())).default_backoff().map(|r| r.err().map(|e| format!("its ReplicaSets: {e}"))).boxed(),
            reflector(pw, watcher(Api::<Pod>::namespaced(c.clone(), &t.namespace), by_labels)).default_backoff().map(|r| r.err().map(|e| format!("its pods: {e}"))).boxed(),
            // the namespace's autoscalers (a handful): one may size this Deployment. An account
            // that may not list them still sees the rest, without a notice for each retry
            reflector(hw, watcher(Api::<HorizontalPodAutoscaler>::namespaced(c.clone(), &t.namespace), watcher::Config::default())).default_backoff().map(|_| None).boxed(),
            {
                let (evs, owner) = (evs.clone(), t.deployment.clone());
                watcher(Api::<KubeEvent>::namespaced(c.clone(), &t.namespace), watcher::Config::default()).default_backoff().map(move |r| match r {
                    Ok(e) => { evs.lock().unwrap_or_else(|p| p.into_inner()).take(e, &owner); None }
                    Err(e) => Some(format!("its events: {e}")),
                }).boxed()
            },
        ]);
        futures_util::pin_mut!(changes);
        let mut last = Value::Null;
        let mut dirty = true;
        let mut shown = false;
        let mut tick = tokio::time::interval(SNAPSHOT_EVERY);
        loop {
            tokio::select! {
                change = changes.next() => match change {
                    None => break,
                    Some(Some(err)) => yield Ok(Event::default().event("notice").data(json!({ "notice": err }).to_string())),
                    Some(None) => dirty = true,
                },
                _ = tick.tick(), if dirty => {
                    dirty = false;
                    let kept: Vec<Arc<KubeEvent>> = evs.lock().unwrap_or_else(|p| p.into_inner()).now.values().cloned().collect();
                    let now = match deps.state().first() {
                        Some(d) => {
                            let mut v = snapshot(d, &rss.state(), &pods.state(), &kept);
                            v["deployment"]["autoscaler"] = autoscaler_of(&hpas.state(), &t.deployment);
                            v
                        }
                        // shown before and gone now: deleted (a relist keeps the old ones until it
                        // has the new)
                        None if shown => {
                            yield Ok(sse_error(format!("the Deployment {} is gone: deleted, or renamed", t.deployment)));
                            break;
                        }
                        None => continue,
                    };
                    shown = true;
                    if now != last {
                        yield Ok(Event::default().event("rollout").data(now.to_string()));
                        last = now;
                    }
                }
            }
        }
    };
    Sse::new(s).keep_alive(crate::server::keep_alive())
}

/// The events a rollout watch keeps: those about `owner` (a Deployment) and the objects named
/// after it, as a watch's list and changes arrive.
#[derive(Default)]
struct KeptEvents {
    now: HashMap<String, Arc<KubeEvent>>,
    /// a relist in progress: what it has listed so far, in place of `now` once done
    relist: Option<HashMap<String, Arc<KubeEvent>>>,
}

impl KeptEvents {
    fn take(&mut self, e: watcher::Event<KubeEvent>, owner: &str) {
        let about = |ev: &KubeEvent| {
            ev.involved_object
                .name
                .as_deref()
                .is_some_and(|n| n == owner || n.starts_with(&format!("{owner}-")))
        };
        let key = |ev: &KubeEvent| ev.metadata.uid.clone().unwrap_or_else(|| ev.name_any());
        match e {
            watcher::Event::Apply(ev) if about(&ev) => {
                self.now.insert(key(&ev), Arc::new(ev));
            }
            watcher::Event::Delete(ev) => {
                self.now.remove(&key(&ev));
            }
            watcher::Event::Init => self.relist = Some(HashMap::new()),
            watcher::Event::InitApply(ev) if about(&ev) => {
                self.relist
                    .get_or_insert_with(HashMap::new)
                    .insert(key(&ev), Arc::new(ev));
            }
            watcher::Event::InitDone => {
                if let Some(all) = self.relist.take() {
                    self.now = all;
                }
            }
            _ => {}
        }
    }
}

/// The rollout now, read once, with its events (for the assistant).
pub async fn read_once(t: &Target) -> Result<Value, String> {
    read(t, true).await
}

/// The objects a rollout's events are listed for, one call each, when there are no more than
/// this; past it, the namespace's events are listed once and filtered.
const EVENT_LISTS_MAX: usize = 8;

/// The rollout now; with its events or not (a wait that looks every few seconds needs none).
async fn read(t: &Target, with_events: bool) -> Result<Value, String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let d =
        timed(Api::<Deployment>::namespaced(c.clone(), &t.namespace).get(&t.deployment)).await?;
    let selector = d
        .spec
        .as_ref()
        .map(|s| selector_text(&s.selector))
        .unwrap_or_default();
    let by_labels = ListParams::default().labels(&selector);
    let rss =
        timed(Api::<ReplicaSet>::namespaced(c.clone(), &t.namespace).list(&by_labels)).await?;
    let pods = timed(Api::<Pod>::namespaced(c.clone(), &t.namespace).list(&by_labels)).await?;
    // events may be refused to an account that can read the rest: the rollout without them
    let events = if !with_events {
        Vec::new()
    } else {
        let api = Api::<KubeEvent>::namespaced(c.clone(), &t.namespace);
        let names: Vec<String> = std::iter::once(t.deployment.clone())
            .chain(rss.items.iter().map(|r| r.name_any()))
            .chain(pods.items.iter().map(|p| p.name_any()))
            .collect();
        if names.len() <= EVENT_LISTS_MAX {
            let mut all = Vec::new();
            for n in names {
                let by = ListParams::default().fields(&format!("involvedObject.name={n}"));
                all.extend(
                    timed(api.list(&by))
                        .await
                        .map(|l| l.items)
                        .unwrap_or_default(),
                );
            }
            all
        } else {
            timed(api.list(&ListParams::default()))
                .await
                .map(|l| l.items)
                .unwrap_or_default()
        }
    };
    fn arc<T>(v: Vec<T>) -> Vec<Arc<T>> {
        v.into_iter().map(Arc::new).collect()
    }
    // an autoscaler that sizes it, when the account may list them (a wait needs none)
    let hpas = if with_events {
        timed(
            Api::<HorizontalPodAutoscaler>::namespaced(c.clone(), &t.namespace)
                .list(&ListParams::default()),
        )
        .await
        .map(|l| l.items)
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut v = snapshot(&d, &arc(rss.items), &arc(pods.items), &arc(events));
    v["deployment"]["autoscaler"] = autoscaler_of(&arc(hpas), &t.deployment);
    Ok(v)
}

// ---------- changing a Deployment ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionReq {
    #[serde(flatten)]
    target: Target,
    action: String,
    replicas: Option<i32>,
    revision: Option<i64>,
}

async fn action_route(Json(r): Json<ActionReq>) -> Json<Value> {
    let t = &r.target;
    let what = match r.action.as_str() {
        "restart" => "restart".to_string(),
        "scale" => format!("scale to {}", r.replicas.unwrap_or(-1)),
        "rollback" => format!("roll back to revision {}", r.revision.unwrap_or(-1)),
        "pause" | "resume" => r.action.clone(),
        other => return Json(json!({ "ok": false, "error": format!("unknown action {other}") })),
    };
    let res = act(t, &r.action, r.replicas, r.revision).await;
    // a change to a live service: one line each, whether it worked or not
    match &res {
        Ok(()) => eprintln!(
            "deploy: {what} {}/{}/{} done",
            t.context, t.namespace, t.deployment
        ),
        Err(e) => eprintln!(
            "deploy: {what} {}/{}/{} failed: {e}",
            t.context, t.namespace, t.deployment
        ),
    }
    match res {
        Ok(()) => Json(json!({ "ok": true })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn act(
    t: &Target,
    action: &str,
    replicas: Option<i32>,
    revision: Option<i64>,
) -> Result<(), String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let api: Api<Deployment> = Api::namespaced(c.clone(), &t.namespace);
    let merge = PatchParams {
        field_manager: Some(MANAGER.into()),
        ..Default::default()
    };
    match action {
        // as `kubectl rollout restart`: a new pod template, so every pod is replaced in turn
        "restart" => {
            let patch = json!({ "spec": { "template": { "metadata": { "annotations": {
                "kubectl.kubernetes.io/restartedAt": chrono::Utc::now().to_rfc3339(),
            } } } } });
            timed(api.patch(&t.deployment, &merge, &Patch::Strategic(patch))).await?;
        }
        "scale" => {
            let n = replicas
                .filter(|n| (0..=10_000).contains(n))
                .ok_or("the number of pods is from 0 to 10 000")?;
            timed(api.patch_scale(
                &t.deployment,
                &merge,
                &Patch::Merge(json!({ "spec": { "replicas": n } })),
            ))
            .await?;
        }
        // as `kubectl rollout undo --to-revision`: that revision's pod template, back on the
        // Deployment, which then rolls out like any change
        "rollback" => {
            let want = revision.ok_or("which revision to go back to")?;
            let d = timed(api.get(&t.deployment)).await?;
            let selector = d
                .spec
                .as_ref()
                .map(|s| selector_text(&s.selector))
                .unwrap_or_default();
            let rss = timed(
                Api::<ReplicaSet>::namespaced(c, &t.namespace)
                    .list(&ListParams::default().labels(&selector)),
            )
            .await?;
            let uid = d.metadata.uid.clone().unwrap_or_default();
            let rs = rss
                .items
                .into_iter()
                .find(|r| r.metadata.owner_references.iter().flatten().any(|o| o.uid == uid) && revision_of(&r.metadata) == Some(want))
                .ok_or(format!("revision {want} is no longer kept (the cluster keeps the last few ReplicaSets)"))?;
            if revision_of(&d.metadata) == Some(want) {
                return Err(format!("revision {want} is the one running"));
            }
            let mut template = serde_json::to_value(
                rs.spec
                    .and_then(|s| s.template)
                    .ok_or("that revision has no pod template")?,
            )
            .map_err(|e| e.to_string())?;
            // the hash the ReplicaSet's controller added is not part of the template
            if let Some(labels) = template
                .pointer_mut("/metadata/labels")
                .and_then(Value::as_object_mut)
            {
                labels.remove("pod-template-hash");
            }
            let patch: json_patch::Patch = serde_json::from_value(
                json!([{ "op": "replace", "path": "/spec/template", "value": template }]),
            )
            .map_err(|e| e.to_string())?;
            timed(api.patch(&t.deployment, &merge, &Patch::Json::<()>(patch))).await?;
        }
        // as `kubectl rollout pause` and `resume`: a paused Deployment takes changes to its
        // template without rolling them out until resumed
        "pause" | "resume" => {
            let patch = json!({ "spec": { "paused": action == "pause" } });
            timed(api.patch(&t.deployment, &merge, &Patch::Merge(patch))).await?;
        }
        other => return Err(format!("unknown action {other}")),
    }
    Ok(())
}

// ---------- pod logs (the Logs panel's pod sources) ----------

/// The container a log is read from when none is named: the pod's
/// `kubectl.kubernetes.io/default-container`, else its first, as `kubectl logs` chooses.
fn default_container(p: &Pod) -> Option<String> {
    p.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get("kubectl.kubernetes.io/default-container").cloned())
        .or_else(|| p.spec.as_ref()?.containers.first().map(|c| c.name.clone()))
}

/// The pods of `t`'s Deployment now (not those being deleted), each with the container a log is
/// read from: `container` when it has one by that name, else its default.
pub async fn pods_of(t: &Target, container: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let d =
        timed(Api::<Deployment>::namespaced(c.clone(), &t.namespace).get(&t.deployment)).await?;
    let selector = d
        .spec
        .as_ref()
        .map(|s| selector_text(&s.selector))
        .unwrap_or_default();
    let pods = timed(
        Api::<Pod>::namespaced(c, &t.namespace).list(&ListParams::default().labels(&selector)),
    )
    .await?;
    Ok(pods
        .items
        .iter()
        .filter(|p| p.metadata.deletion_timestamp.is_none())
        .filter_map(|p| {
            let named = container.filter(|n| {
                p.spec
                    .as_ref()
                    .is_some_and(|s| s.containers.iter().any(|c| c.name == *n))
            });
            Some((
                p.name_any(),
                named.map(str::to_string).or_else(|| default_container(p))?,
            ))
        })
        .collect())
}

/// A pod's log as lines, from its container (`None`: the default one): its last `tail` lines, or
/// with `since` every line of the last that many seconds, then each new one while `follow`;
/// `previous` reads the run before its last restart (why it crashed), which has ended, so it is
/// never followed.
pub async fn pod_log(
    t: &Target,
    pod: &str,
    container: Option<&str>,
    tail: i64,
    since: Option<i64>,
    previous: bool,
    follow: bool,
) -> Result<(String, impl Stream<Item = Result<String, String>>), String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let api: Api<Pod> = Api::namespaced(c, &t.namespace);
    let container = match container.filter(|c| !c.is_empty()) {
        Some(c) => c.to_string(),
        None => {
            default_container(&timed(api.get(pod)).await?).ok_or("the pod has no containers")?
        }
    };
    let params = LogParams {
        container: Some(container.clone()),
        follow: follow && !previous,
        previous,
        tail_lines: if since.is_some() { None } else { Some(tail) },
        since_seconds: since.filter(|s| *s > 0),
        ..Default::default()
    };
    let lines = api.log_stream(pod, &params).await.map_err(|e| {
        let w = why(&e);
        if previous {
            previous_log_why(&w)
        } else {
            w
        }
    })?;
    use futures_util::AsyncBufReadExt;
    Ok((
        container,
        lines.lines().map(|l| l.map_err(|e| e.to_string())),
    ))
}

/// Why the log of a container's run before its last restart could not be read, in words: the
/// cluster answers with the runtime's bare "unable to retrieve container logs for containerd://…"
/// when the node no longer has that log, and "previous terminated container … not found" when
/// there was no earlier run.
fn previous_log_why(cluster: &str) -> String {
    let lower = cluster.to_ascii_lowercase();
    if lower.contains("unable to retrieve container logs") {
        format!(
            "the log of its run before the last restart is no longer on the node: the container runtime keeps only the last run's log, and drops it once that container is removed (a restart after it, the pod moved or cleaned up). Try again right after its next restart, or read its current log ({cluster})"
        )
    } else if lower.contains("previous terminated container") && lower.contains("not found") {
        format!(
            "it has not restarted since it started, so there is no earlier run to read ({cluster})"
        )
    } else {
        cluster.to_string()
    }
}

/// The last `n` lines of a pod's log, or of every pod of `t`'s Deployment (`pod` empty), in time
/// order, each marked with its pod when there are several: for the assistant, read once. Each
/// comes with the time the cluster received it (RFC 3339; empty for a pod that has no log).
pub async fn last_lines(
    t: &Target,
    pod: &str,
    container: Option<&str>,
    n: i64,
) -> Result<Vec<(String, String)>, String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let api: Api<Pod> = Api::namespaced(c, &t.namespace);
    let pods = if pod.is_empty() {
        pods_of(t, container).await?
    } else {
        let p = timed(api.get(pod)).await?;
        let from = container
            .map(str::to_string)
            .or_else(|| default_container(&p))
            .ok_or("the pod has no containers")?;
        vec![(pod.to_string(), from)]
    };
    let several = pods.len() > 1;
    let mut all: Vec<(String, String)> = Vec::new();
    for (name, from) in pods {
        let params = LogParams {
            container: Some(from),
            tail_lines: Some(n),
            timestamps: true,
            ..Default::default()
        };
        // a pod that has not started (an image it cannot pull) has no log: said in its place,
        // and the others still read, since this is when logs are wanted most
        let text = match timed(api.logs(&name, &params)).await {
            Ok(t) => t,
            Err(e) => {
                all.push((String::new(), format!("{name} | (no log: {e})")));
                continue;
            }
        };
        for line in text.lines() {
            // each line starts with the time the cluster received it, then a space
            let (at, rest) = line.split_once(' ').unwrap_or(("", line));
            all.push((
                at.to_string(),
                if several {
                    format!("{name} | {rest}")
                } else {
                    rest.to_string()
                },
            ));
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let skip = all.len().saturating_sub(n.max(0) as usize);
    Ok(all.into_iter().skip(skip).collect())
}

/// How a wait for a rollout ended.
#[derive(Debug, PartialEq)]
pub enum Waited {
    /// complete or failed, as `kubectl rollout status` says, with no pod of the new revision
    /// crashing
    Ended,
    /// the rollout is paused: it does not move until resumed
    Paused,
    /// the new revision's pods have been failing (crashing, unable to start) for a while: it will
    /// not end by waiting, though the cluster may call it progressing, or even complete
    Stuck,
    /// still going when the time was up
    Going,
}

/// How long the new revision's pods fail before a wait calls the rollout stuck.
const STUCK_AFTER: Duration = Duration::from_secs(30);
/// How long the pods may look well, after failing, before the wait stops counting toward stuck:
/// a crashing container is ready for a moment between crashes.
const WELL_AGAIN: Duration = Duration::from_secs(60);
/// A pod that restarts this many times during a wait is failing, even while it runs.
const RESTARTS_FAILING: i64 = 2;

/// What a wait sees at each look, and decides from: the rollout's state, whether the change it
/// waits for has reached it, and which of the new revision's pods fail.
#[derive(Default)]
struct Watching {
    failing_since: Option<tokio::time::Instant>,
    last_failing: Option<tokio::time::Instant>,
    /// each new-revision pod's restarts at the first look that saw it
    restarts_at_start: HashMap<String, i64>,
}

impl Watching {
    /// How the wait ends with this look, if it does. `after_generation`: the Deployment's
    /// generation before the change waited for, which must be past it.
    fn look(
        &mut self,
        now: &Value,
        after_generation: Option<i64>,
        at: tokio::time::Instant,
    ) -> Option<Waited> {
        let d = &now["deployment"];
        let state = d["state"].as_str().unwrap_or_default();
        if let Some(g) = after_generation {
            if d["generation"].as_i64().unwrap_or(0) <= g {
                // the change has not reached the Deployment yet: the state is the old one's
                return None;
            }
        }
        if state == "paused" {
            return Some(Waited::Paused);
        }
        if state == "failed" {
            return Some(Waited::Ended);
        }
        let revision = d["revision"].as_i64();
        let mut restarted = false;
        for p in now["pods"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["revision"].as_i64() == revision)
        {
            let name = p["name"].as_str().unwrap_or_default().to_string();
            let n = p["restarts"].as_i64().unwrap_or(0);
            let start = *self.restarts_at_start.entry(name).or_insert(n);
            restarted |= n - start >= RESTARTS_FAILING;
        }
        let failing = d["failing"].as_array().is_some_and(|f| !f.is_empty()) || restarted;
        if failing {
            self.last_failing = Some(at);
            let since = *self.failing_since.get_or_insert(at);
            if at.duration_since(since) >= STUCK_AFTER {
                return Some(Waited::Stuck);
            }
            return None;
        }
        if self
            .last_failing
            .is_some_and(|l| at.duration_since(l) > WELL_AGAIN)
        {
            self.failing_since = None;
            self.last_failing = None;
        }
        // complete, and no pod failing of late: done
        (state == "complete" && self.last_failing.is_none()).then_some(Waited::Ended)
    }
}

/// Wait for `t`'s rollout to end, looking every few seconds, up to `timeout`: how the wait
/// ended, and the rollout as last seen (with its events). `after_generation`: wait first for the
/// Deployment's generation to pass it (a change the user confirmed reaching the cluster).
pub async fn wait_rollout(
    t: &Target,
    timeout: Duration,
    after_generation: Option<i64>,
) -> Result<(Waited, Value), String> {
    let end = tokio::time::Instant::now() + timeout;
    let mut last_error = None;
    let mut seen = false;
    let mut w = Watching::default();
    loop {
        match read(t, false).await {
            Ok(now) => {
                seen = true;
                if let Some(how) = w.look(&now, after_generation, tokio::time::Instant::now()) {
                    return Ok((how, read(t, true).await.unwrap_or(now)));
                }
            }
            // a look that fails (the API busy, a token refreshing) is tried again until the end
            Err(e) => last_error = Some(e),
        }
        if tokio::time::Instant::now() + Duration::from_secs(3) > end {
            return match (seen, last_error) {
                (false, Some(e)) => Err(format!(
                    "no look at the rollout could be read; the last said: {e}"
                )),
                _ => Ok((Waited::Going, read(t, true).await.unwrap_or(Value::Null))),
            };
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

/// The Deployment's generation now (before a change, for a wait to know it has passed).
pub async fn generation(t: &Target) -> Result<i64, String> {
    let c = client(&t.kubeconfig, &t.context).await?;
    let d = timed(Api::<Deployment>::namespaced(c, &t.namespace).get(&t.deployment)).await?;
    Ok(d.metadata.generation.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_log_before_the_last_restart_is_explained() {
        let bare = "unable to retrieve container logs for containerd://4f1c9a";
        let w = previous_log_why(bare);
        assert!(
            w.starts_with("the log of its run before the last restart is no longer on the node"),
            "{w}"
        );
        assert!(w.contains(bare), "the cluster's own words are kept: {w}");
        assert!(previous_log_why(
            "previous terminated container \"api\" in pod \"api-1\" not found"
        )
        .starts_with("it has not restarted"));
        assert_eq!(previous_log_why("not allowed: x"), "not allowed: x");
    }

    #[test]
    fn a_crash_looping_deployment_is_not_listed_as_only_ready_and_complete() {
        // a container without a readiness probe is ready between crashes: the Deployment's own
        // counts said "2/2 ready, complete" while its pods crash-looped
        let pod = |name: &str, app: &str, waiting: Option<&str>| -> Pod {
            let state = match waiting {
                Some(r) => json!({ "waiting": { "reason": r } }),
                None => json!({ "running": {} }),
            };
            serde_json::from_value(json!({
                "metadata": { "name": name, "labels": { "app": app } },
                "status": { "phase": "Running", "containerStatuses": [{ "name": "c", "ready": true, "restartCount": 4, "image": "", "imageID": "", "state": state }] },
            }))
            .unwrap()
        };
        let sel: LabelSelector =
            serde_json::from_value(json!({ "matchLabels": { "app": "api" } })).unwrap();
        let (a, b, other) = (
            pod("api-1", "api", Some("CrashLoopBackOff")),
            pod("api-2", "api", None),
            pod("web-1", "web", Some("ImagePullBackOff")),
        );
        let mine: Vec<&Pod> = [&a, &b, &other]
            .into_iter()
            .filter(|p| selects(&sel, p))
            .collect();
        assert_eq!(mine.len(), 2);
        assert_eq!(
            pods_trouble(&mine, chrono::Utc::now()).as_deref(),
            Some("1 pod failing (CrashLoopBackOff)")
        );
        assert_eq!(pods_trouble(&[&b], chrono::Utc::now()), None);
        // an empty selector picks nothing
        assert!(!selects(&LabelSelector::default(), &a));
    }

    fn deployment(v: Value) -> Deployment {
        serde_json::from_value(v).unwrap()
    }

    fn dep(replicas: i32, generation: i64, status: Value) -> Deployment {
        deployment(json!({
            "metadata": { "name": "api", "uid": "d1", "generation": generation, "annotations": { REVISION: "3" } },
            "spec": { "replicas": replicas, "selector": { "matchLabels": { "app": "api" } }, "template": { "spec": { "containers": [{ "name": "api", "image": "api:3" }] } } },
            "status": status,
        }))
    }

    #[test]
    fn a_rollout_is_where_kubectl_rollout_status_says_it_is() {
        let s = |d: &Deployment| rollout_state(d).0;
        // the controller has not seen the change yet
        assert_eq!(
            s(&dep(3, 2, json!({ "observedGeneration": 1 }))),
            "progressing"
        );
        assert_eq!(
            rollout_state(&dep(
                3,
                2,
                json!({ "observedGeneration": 2, "updatedReplicas": 1, "replicas": 3 })
            ))
            .1,
            "1 of 3 pods updated"
        );
        assert_eq!(
            rollout_state(&dep(
                3,
                2,
                json!({ "observedGeneration": 2, "updatedReplicas": 3, "replicas": 4 })
            ))
            .1,
            "1 old pods still terminating"
        );
        assert_eq!(rollout_state(&dep(3, 2, json!({ "observedGeneration": 2, "updatedReplicas": 3, "replicas": 3, "availableReplicas": 2 }))).1, "2 of 3 updated pods available");
        assert_eq!(
            s(&dep(
                3,
                2,
                json!({ "observedGeneration": 2, "updatedReplicas": 3, "replicas": 3, "availableReplicas": 3 })
            )),
            "complete"
        );
        assert_eq!(
            rollout_state(&dep(0, 2, json!({ "observedGeneration": 2 }))).1,
            "scaled to zero"
        );
        // past its deadline, whatever the counts say
        let failed = dep(
            3,
            2,
            json!({ "observedGeneration": 2, "updatedReplicas": 1, "conditions": [{ "type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded", "message": "ReplicaSet \"api-7\" has timed out progressing." }] }),
        );
        assert_eq!(s(&failed), "failed");
        assert!(rollout_state(&failed).1.contains("timed out"));
        let mut paused = dep(3, 2, json!({ "observedGeneration": 2 }));
        paused.spec.as_mut().unwrap().paused = Some(true);
        assert_eq!(s(&paused), "paused");
    }

    #[test]
    fn a_snapshot_has_only_this_deployments_replicasets_pods_and_events_newest_first() {
        let d = dep(
            2,
            2,
            json!({ "observedGeneration": 2, "updatedReplicas": 1, "replicas": 2 }),
        );
        let rs = |name: &str, rev: &str, owner: &str| -> Arc<ReplicaSet> {
            Arc::new(serde_json::from_value(json!({
                "metadata": { "name": name, "annotations": { REVISION: rev }, "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "Deployment", "name": "api", "uid": owner }] },
                "spec": { "replicas": 1, "selector": {}, "template": { "spec": { "containers": [{ "name": "api", "image": format!("api:{rev}") }] } } },
            })).unwrap())
        };
        let pod = |name: &str, rs: &str, waiting: Option<&str>, restarts: i32| -> Arc<Pod> {
            let state = match waiting {
                Some(r) => {
                    json!({ "waiting": { "reason": r, "message": "back-off 5m0s restarting failed container" } })
                }
                None => json!({ "running": {} }),
            };
            Arc::new(serde_json::from_value(json!({
                "metadata": { "name": name, "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": rs, "uid": "x" }] },
                "spec": { "containers": [{ "name": "api" }] },
                "status": { "phase": "Running", "containerStatuses": [{ "name": "api", "ready": waiting.is_none(), "restartCount": restarts, "image": "api", "imageID": "", "state": state,
                    "lastState": { "terminated": { "reason": "OOMKilled", "exitCode": 137 } } }] },
            })).unwrap())
        };
        let ev = |object: &str, reason: &str, at: &str| -> Arc<KubeEvent> {
            Arc::new(
                serde_json::from_value(json!({
                    "metadata": { "name": format!("{object}.{reason}") },
                    "involvedObject": { "kind": "Pod", "name": object },
                    "reason": reason, "message": reason, "type": "Warning", "lastTimestamp": at,
                }))
                .unwrap(),
            )
        };
        let snap = snapshot(
            &d,
            &[
                rs("api-2", "2", "d1"),
                rs("api-3", "3", "d1"),
                rs("other-9", "9", "someone-else"),
            ],
            &[
                pod("api-2-a", "api-2", None, 0),
                pod("api-3-a", "api-3", Some("CrashLoopBackOff"), 4),
                pod("other-9-a", "other-9", None, 0),
            ],
            &[
                ev("api-3-a", "BackOff", "2026-12-08T10:00:05Z"),
                ev("api-2-a", "Pulled", "2026-12-08T10:00:01Z"),
                ev("other-9-a", "Pulled", "2026-12-08T10:00:09Z"),
            ],
        );
        let names = |k: &str| {
            snap[k]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| {
                    x["name"]
                        .as_str()
                        .unwrap_or(x["reason"].as_str().unwrap_or(""))
                        .to_string()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names("replicaSets"), ["api-3", "api-2"]);
        assert_eq!(snap["replicaSets"][0]["current"], true);
        // the newest revision's pods first; another Deployment's are not here
        assert_eq!(names("pods"), ["api-3-a", "api-2-a"]);
        let crashing = &snap["pods"][0];
        assert_eq!(crashing["state"], "CrashLoopBackOff");
        assert_eq!(crashing["revision"], 3);
        assert_eq!(crashing["restarts"], 4);
        assert_eq!(crashing["ready"], "0/1");
        assert_eq!(
            crashing["containers"][0]["lastTerminated"]["reason"],
            "OOMKilled"
        );
        assert_eq!(snap["pods"][1]["state"], "Running");
        assert_eq!(names("events"), ["BackOff", "Pulled"]);
        assert_eq!(snap["deployment"]["state"], "progressing");
        // the new revision's crashing pod is named as failing; the old revision's is not counted
        assert_eq!(
            snap["deployment"]["failing"],
            json!([{ "pod": "api-3-a", "state": "CrashLoopBackOff" }])
        );
    }

    #[test]
    fn a_selector_reads_as_the_api_query_it_is() {
        let s: LabelSelector = serde_json::from_value(json!({
            "matchLabels": { "app": "api" },
            "matchExpressions": [
                { "key": "tier", "operator": "In", "values": ["web", "edge"] },
                { "key": "canary", "operator": "DoesNotExist" },
            ],
        }))
        .unwrap();
        assert_eq!(selector_text(&s), "app=api,tier in (web,edge),!canary");
    }

    #[test]
    fn a_kubeconfig_path_is_the_default_or_under_home() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert_eq!(kubeconfig_path(""), home.join(".kube/config"));
        assert_eq!(kubeconfig_path("~/k/dev.yaml"), home.join("k/dev.yaml"));
        assert_eq!(kubeconfig_path("/etc/k.yaml"), PathBuf::from("/etc/k.yaml"));
    }

    fn pod_with(statuses: Value, inits: Value) -> Pod {
        serde_json::from_value(json!({
            "metadata": { "name": "api-3-a", "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "api-3", "uid": "x" }] },
            "spec": { "containers": [{ "name": "api" }] },
            "status": { "phase": "Pending", "containerStatuses": statuses, "initContainerStatuses": inits },
        }))
        .unwrap()
    }

    #[test]
    fn an_init_container_that_fails_is_the_pods_state_as_kubectl_writes_it() {
        let revs = HashMap::from([("api-3".to_string(), 3i64)]);
        let now = chrono::Utc::now();
        let waiting = json!([{ "name": "api", "ready": false, "restartCount": 0, "image": "", "imageID": "", "state": { "waiting": { "reason": "PodInitializing" } } }]);
        let crash = pod_with(
            waiting.clone(),
            json!([
                { "name": "migrate", "ready": false, "restartCount": 3, "image": "", "imageID": "", "state": { "waiting": { "reason": "CrashLoopBackOff", "message": "back-off" } } },
            ]),
        );
        let v = pod_view(&crash, &revs, now);
        assert_eq!(v["state"], "Init:CrashLoopBackOff");
        assert!(failing_state(v["state"].as_str().unwrap()));
        let pull = pod_with(
            waiting.clone(),
            json!([
                { "name": "a", "ready": true, "restartCount": 0, "image": "", "imageID": "", "state": { "terminated": { "exitCode": 0, "reason": "Completed" } } },
                { "name": "b", "ready": false, "restartCount": 0, "image": "", "imageID": "", "state": { "waiting": { "reason": "ErrImagePull" } } },
            ]),
        );
        assert_eq!(pod_view(&pull, &revs, now)["state"], "Init:ErrImagePull");
        let running = pod_with(
            waiting,
            json!([
                { "name": "a", "ready": true, "restartCount": 0, "image": "", "imageID": "", "state": { "terminated": { "exitCode": 0 } } },
                { "name": "b", "ready": false, "restartCount": 0, "image": "", "imageID": "", "state": { "running": {} } },
            ]),
        );
        assert_eq!(pod_view(&running, &revs, now)["state"], "Init:1/2");
    }

    #[test]
    fn a_container_ready_between_crashes_is_restarting_and_a_complete_rollout_says_so() {
        let now = chrono::Utc::now();
        let ended = |mins: i64| (now - chrono::Duration::minutes(mins)).to_rfc3339();
        let running = |restarts: i32, ended_at: &str| {
            json!([{ "name": "api", "ready": true, "restartCount": restarts, "image": "", "imageID": "", "state": { "running": {} },
                "lastState": { "terminated": { "exitCode": 1, "reason": "Error", "finishedAt": ended_at } } }])
        };
        let d = dep(
            1,
            2,
            json!({ "observedGeneration": 2, "updatedReplicas": 1, "replicas": 1, "availableReplicas": 1 }),
        );
        let rs: Arc<ReplicaSet> = Arc::new(serde_json::from_value(json!({
            "metadata": { "name": "api-3", "annotations": { REVISION: "3" }, "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "Deployment", "name": "api", "uid": "d1" }] },
            "spec": { "selector": {} },
        })).unwrap());
        let crashing = Arc::new(pod_with(running(4, &ended(1)), json!(null)));
        let snap = snapshot_at(&d, std::slice::from_ref(&rs), &[crashing], &[], now);
        // kubectl calls it complete: the state stays so, and the warning says what it misses
        assert_eq!(snap["deployment"]["state"], "complete");
        assert_eq!(
            snap["deployment"]["warning"],
            "complete, but pods keep restarting"
        );
        assert_eq!(snap["deployment"]["restarting"][0]["lastReason"], "Error");
        assert_eq!(snap["deployment"]["restarting"][0]["exitCode"], 1);
        // a crash long ago is history, not a warning
        let settled = Arc::new(pod_with(running(4, &ended(30)), json!(null)));
        let snap = snapshot_at(&d, &[rs], &[settled], &[], now);
        assert!(snap["deployment"]["warning"].is_null());
        assert_eq!(snap["deployment"]["restarting"], json!([]));
    }

    fn look(state: &str, generation: i64, failing: bool, restarts: i64) -> Value {
        json!({
            "deployment": { "state": state, "generation": generation, "revision": 3, "failing": if failing { json!([{ "pod": "p" }]) } else { json!([]) } },
            "pods": [{ "name": "p", "revision": 3, "restarts": restarts }],
        })
    }

    #[test]
    fn a_wait_ends_on_the_rollout_it_waits_for() {
        let t0 = tokio::time::Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        // the change has not reached the Deployment: its old "complete" does not end the wait
        let mut w = Watching::default();
        assert_eq!(w.look(&look("complete", 4, false, 0), Some(4), at(0)), None);
        assert_eq!(
            w.look(&look("complete", 5, false, 0), Some(4), at(3)),
            Some(Waited::Ended)
        );
        // paused: at once
        assert_eq!(
            Watching::default().look(&look("paused", 5, false, 0), None, at(0)),
            Some(Waited::Paused)
        );
        // failing pods: stuck after 30 s, though the cluster says complete between crashes
        let mut w = Watching::default();
        assert_eq!(w.look(&look("progressing", 5, true, 1), None, at(0)), None);
        assert_eq!(
            w.look(&look("complete", 5, false, 1), None, at(10)),
            None,
            "complete between two crashes"
        );
        assert_eq!(w.look(&look("progressing", 5, true, 2), None, at(20)), None);
        assert_eq!(
            w.look(&look("progressing", 5, true, 3), None, at(31)),
            Some(Waited::Stuck)
        );
        // a pod that keeps restarting while it runs is failing too
        let mut w = Watching::default();
        assert_eq!(
            w.look(&look("complete", 5, false, 0), None, at(0)),
            Some(Waited::Ended)
        );
        let mut w = Watching::default();
        assert_eq!(w.look(&look("progressing", 5, false, 0), None, at(0)), None);
        assert_eq!(w.look(&look("progressing", 5, false, 2), None, at(3)), None);
        assert_eq!(
            w.look(&look("complete", 5, false, 2), None, at(40)),
            Some(Waited::Stuck)
        );
        // well again for over a minute: the rollout may end
        let mut w = Watching::default();
        assert_eq!(w.look(&look("progressing", 5, true, 0), None, at(0)), None);
        assert_eq!(
            w.look(&look("progressing", 5, false, 0), None, at(10)),
            None
        );
        assert_eq!(
            w.look(&look("complete", 5, false, 0), None, at(80)),
            Some(Waited::Ended)
        );
    }

    #[test]
    fn the_kubeconfig_path_stays_out_of_what_the_assistant_reads() {
        let t = Target {
            kubeconfig: "~/secret/prod.yaml".into(),
            context: "c".into(),
            ..Default::default()
        };
        let full = kubeconfig_path("~/secret/prod.yaml").display().to_string();
        let e = format!("{full} could not be read as a kubeconfig (no such file)");
        assert_eq!(
            without_kubeconfig_path(&t, &e),
            "the kubeconfig could not be read as a kubeconfig (no such file)"
        );
        assert!(!without_kubeconfig_path(&t, "~/secret/prod.yaml: bad").contains("secret"));
    }

    #[test]
    fn a_watch_keeps_only_the_events_about_its_deployment() {
        let ev = |name: &str, uid: &str| -> KubeEvent {
            serde_json::from_value(json!({ "metadata": { "name": uid, "uid": uid }, "involvedObject": { "name": name } })).unwrap()
        };
        let mut k = KeptEvents::default();
        k.take(watcher::Event::Init, "api");
        k.take(watcher::Event::InitApply(ev("api", "1")), "api");
        k.take(watcher::Event::InitApply(ev("api-7d9f-x2", "2")), "api");
        k.take(watcher::Event::InitApply(ev("apix", "3")), "api");
        k.take(watcher::Event::InitApply(ev("other-1", "4")), "api");
        k.take(watcher::Event::InitDone, "api");
        let mut kept: Vec<&str> = k.now.keys().map(String::as_str).collect();
        kept.sort();
        assert_eq!(kept, ["1", "2"]);
        k.take(watcher::Event::Delete(ev("api", "1")), "api");
        assert_eq!(k.now.len(), 1);
    }
}
