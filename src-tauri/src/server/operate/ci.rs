//! The Deploy panel's pipeline side: GitHub Actions, GitLab CI and Jenkins, through their own
//! APIs with the user's token. One shape for all three (pipelines, their inputs, runs, jobs and
//! steps, logs), so the panel and the assistant never ask which one they are talking to; where a
//! provider cannot do something (GitHub has no log for a job still running) the answer says so.

use std::time::{Duration, Instant};

use axum::{routing::post, Json, Router};
use base64::Engine;
use reqwest::{header::HeaderMap, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// How long one call to a provider may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// The most a reply may hold; a log keeps its last part past this.
const BODY_MAX: usize = 16 * 1024 * 1024;
/// Runs listed, newest first.
const RUNS_SHOWN: usize = 20;
/// Redirects followed for a read.
const REDIRECTS: usize = 5;
/// How long a started run is looked for before the answer says it is still on its way.
/// (A test waits less.)
const GITHUB_RUN_WAIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 15 });
const JENKINS_QUEUE_WAIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 30 });
/// A failed job's log lines the assistant gets, and their most bytes.
const LOG_LINES_FOR_AI: usize = 200;
const LOG_BYTES_FOR_AI: usize = 8 * 1024;
/// The failed jobs whose logs the assistant gets with a run.
const FAILED_LOGS_FOR_AI: usize = 5;
/// One job's log the assistant asks for: at most this many lines, and bytes of them.
const JOB_LOG_LINES_MAX: usize = 2000;
const JOB_LOG_BYTES_FOR_AI: usize = 64 * 1024;

pub fn routes() -> Router {
    Router::new()
        .route("/pipelines", post(pipelines_route))
        .route("/inputs", post(inputs_route))
        .route("/runs", post(runs_route))
        .route("/run", post(run_route))
        .route("/log", post(log_route))
        .route("/trigger", post(trigger_route))
        .route("/cancel", post(cancel_route))
        .route("/rerun", post(rerun_route))
        .route("/look", post(look_route))
}

// ---------- a provider ----------

/// Where the pipelines are: which provider, its address, the token, and the project (GitHub's
/// `owner/repo`, GitLab's path or id; Jenkins has none).
#[derive(Deserialize, Serialize, Clone, Debug, Default)]
pub struct Source {
    pub provider: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub token: String,
    /// Jenkins only: the user the API token belongs to.
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub project: String,
}

impl Source {
    /// The API's address, without a trailing `/`.
    fn base(&self) -> String {
        let u = self.url.trim().trim_end_matches('/');
        match (self.provider.as_str(), u) {
            ("github", "") => "https://api.github.com".into(),
            ("gitlab", "") => "https://gitlab.com/api/v4".into(),
            ("gitlab", u) if !u.ends_with("/api/v4") => format!("{u}/api/v4"),
            (_, u) => u.into(),
        }
    }

    /// GitLab's project as the API names it in a path: its id, or its path with `/` encoded.
    fn gitlab_project(&self) -> String {
        format!("{}/projects/{}", self.base(), enc(self.project.trim()))
    }

    /// GitHub's repository as an API path.
    fn github_repo(&self) -> String {
        format!(
            "{}/repos/{}",
            self.base(),
            self.project.trim().trim_matches('/')
        )
    }

    fn check(&self) -> Result<(), String> {
        let name = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        };
        match self.provider.as_str() {
            "github" | "gitlab" if self.project.trim().is_empty() => {
                Err("which project: GitHub's owner/repo, GitLab's group/project".into())
            }
            // GitHub's repository goes into the path as it is: exactly owner/repo
            "github" if !matches!(self.project.trim().split('/').collect::<Vec<_>>().as_slice(), [o, r] if name(o) && name(r)) => {
                Err(format!(
                    "\"{}\" is not a GitHub repository: owner/repo",
                    self.project.trim()
                ))
            }
            "github" | "gitlab" => Ok(()),
            "jenkins" if self.url.trim().is_empty() => Err("Jenkins' address".into()),
            "jenkins" => Ok(()),
            other => Err(format!(
                "unknown provider \"{other}\": github, gitlab or jenkins"
            )),
        }
    }
}

/// A run's or job's id as the provider makes them, before it goes into a path: GitHub and GitLab
/// number them, as Jenkins does its builds; a Jenkins stage is a number or `build` (the whole
/// build's console); a GitHub workflow is a number or its file's name.
fn check_id(provider: &str, what: &str, id: &str) -> Result<(), String> {
    let digits = !id.is_empty() && id.chars().all(|c| c.is_ascii_digit());
    let ok = match (provider, what) {
        ("jenkins", "job") => digits || id == "build",
        ("github", "pipeline") => {
            digits
                || (!id.starts_with('.')
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                    && !id.is_empty())
        }
        // a Jenkins job's path: folders and the job, none of them `.` or `..`
        ("jenkins", "pipeline") => id
            .split('/')
            .filter(|s| !s.is_empty())
            .all(|s| s != "." && s != ".."),
        (_, "pipeline") => true,
        _ => digits,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("\"{id}\" is not a {provider} {what} id"))
    }
}

/// A path segment or query value percent-encoded (everything but unreserved characters).
fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes())
        .collect::<String>()
        .replace('+', "%20")
}

/// A Jenkins job's address from its path (`folder/sub/job`).
fn jenkins_job(src: &Source, path: &str) -> String {
    let segs: String = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| format!("/job/{}", enc(s)))
        .collect();
    format!("{}{segs}", src.base())
}

/// Scheme, host and port: credentials go only where they came from. `localhost`, `127.0.0.1`
/// and `::1` are one host (Jenkins may give its queue's address under another of them).
fn origin(u: &str) -> Option<(String, String, u16)> {
    let u = url::Url::parse(u).ok()?;
    Some((
        u.scheme().to_string(),
        host_key(&u)?,
        u.port_or_known_default()?,
    ))
}

fn host_key(u: &url::Url) -> Option<String> {
    let h = u.host_str()?.trim_matches(['[', ']']).to_ascii_lowercase();
    Some(if is_loopback(&h) {
        "localhost".into()
    } else {
        h
    })
}

fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A host on this machine or a private network: loopback, RFC 1918, link-local (where a cloud's
/// metadata service answers), unique-local IPv6, `.local`/`.internal` names.
fn is_private(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if is_loopback(&h)
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".localhost")
    {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_private() || ip.is_link_local() || ip.is_loopback() || ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Whether a read may follow a redirect from `base` (where the source is) to `next`: to the same
/// host, or over https; and never into a private network unless the source itself is in one.
fn may_follow(base: &str, next: &str) -> Result<(), String> {
    let (Ok(b), Ok(n)) = (url::Url::parse(base), url::Url::parse(next)) else {
        return Err(format!("a redirect to {next}, which is not an address"));
    };
    let same_host = host_key(&b) == host_key(&n);
    if !same_host && n.scheme() != "https" {
        return Err(format!(
            "{} redirected to {} over plain http; not followed",
            host_of(base),
            host_of(next)
        ));
    }
    let to_private = n.host_str().is_some_and(is_private);
    let from_private = b.host_str().is_some_and(is_private);
    if !same_host && to_private && !from_private {
        return Err(format!(
            "{} redirected into a private network ({}); not followed",
            host_of(base),
            host_of(next)
        ));
    }
    Ok(())
}

enum Body {
    None,
    Json(Value),
    Form(Vec<(String, String)>),
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
    url: String,
    /// bytes dropped from the start of a reply past [`BODY_MAX`] (a log keeps its end)
    skipped: u64,
}

impl Reply {
    fn json(&self) -> Result<Value, String> {
        serde_json::from_str(&self.text)
            .map_err(|_| format!("{} did not answer with JSON", self.url))
    }
}

fn http() -> Result<reqwest::Client, String> {
    // redirects are followed here, by hand, so a provider's credentials never reach another host
    // (GitLab's and Jenkins' headers are not ones reqwest knows to drop)
    reqwest::Client::builder()
        .timeout(CALL_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())
}

fn with_auth(src: &Source, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    let token = src.token.trim();
    match src.provider.as_str() {
        "github" => {
            let req = req
                .header("accept", "application/vnd.github+json")
                .header("x-github-api-version", "2022-11-28");
            if token.is_empty() {
                req
            } else {
                req.bearer_auth(token)
            }
        }
        "gitlab" if !token.is_empty() => req.header("private-token", token),
        "jenkins" if !token.is_empty() => req.basic_auth(src.user.trim(), Some(token)),
        _ => req,
    }
}

/// One call: credentials for the provider's own origin only, redirects of a read followed (a
/// log stored elsewhere is fetched without them), the body read up to [`BODY_MAX`] (a longer one
/// keeps its end when `tail`), and an error in words for anything but 2xx.
async fn call(
    src: &Source,
    method: Method,
    url: &str,
    body: Body,
    extra: &[(String, String)],
    tail: bool,
) -> Result<Reply, String> {
    let home = origin(&src.base());
    let client = http()?;
    let mut url = url.to_string();
    for _ in 0..=REDIRECTS {
        let mut req = client
            .request(method.clone(), &url)
            .header("user-agent", "conduit");
        if origin(&url) == home {
            req = with_auth(src, req);
            for (k, v) in extra {
                req = req.header(k.as_str(), v);
            }
        }
        req = match &body {
            Body::None => req,
            Body::Json(v) => req
                .header("content-type", "application/json")
                .body(v.to_string()),
            Body::Form(f) => req.form(f),
        };
        let res = req
            .send()
            .await
            .map_err(|e| format!("{} did not answer ({})", host_of(&url), e.without_url()))?;
        let status = res.status();
        let location = res
            .headers()
            .get("location")
            .and_then(|l| l.to_str().ok())
            .and_then(|next| url::Url::parse(&url).and_then(|b| b.join(next)).ok())
            .map(|u| u.to_string());
        if status.is_redirection() && method == Method::GET {
            if let Some(next) = location {
                may_follow(&src.base(), &next)?;
                url = next;
                continue;
            }
        }
        // a change answered with a redirect: fine to the provider's own pages (Jenkins sends
        // `stop` to the build's page), not to a sign-in page or elsewhere, which means it was
        // not done
        if status.is_redirection() && method != Method::GET {
            let to = location.unwrap_or_default();
            let sign_in = ["login", "securityRealm", "signin", "sign_in", "oauth"]
                .iter()
                .any(|w| to.contains(w));
            if sign_in || origin(&to) != home {
                return Err(format!("{} answered with a redirect to {} instead of doing it (signed out, or the address is not the API's)", host_of(&url), host_of(&to)));
            }
        }
        let headers = res.headers().clone();
        let (text, skipped) = read_body(res, tail).await?;
        let reply = Reply {
            status,
            headers,
            text,
            url: host_of(&url),
            skipped,
        };
        if !status.is_success() && !status.is_redirection() {
            return Err(refusal(src, &reply));
        }
        return Ok(reply);
    }
    Err(format!(
        "{} redirected more than {REDIRECTS} times",
        host_of(&url)
    ))
}

/// A reply's body, and how many bytes were dropped from its start: past [`BODY_MAX`], a log
/// keeps its end (cut at a character's start, so offsets stay byte-true), anything else fails.
async fn read_body(mut res: reqwest::Response, tail: bool) -> Result<(String, u64), String> {
    let mut body: Vec<u8> = Vec::new();
    let mut skipped: u64 = 0;
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| format!("the reply stopped ({e})"))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > BODY_MAX {
            if !tail {
                return Err(format!("the reply is larger than {} MB", BODY_MAX >> 20));
            }
            let mut drop = body.len() - BODY_MAX;
            // not in the middle of a character
            while drop < body.len() && (body[drop] & 0xC0) == 0x80 {
                drop += 1;
            }
            body.drain(..drop);
            skipped += drop as u64;
        }
    }
    Ok((String::from_utf8_lossy(&body).into_owned(), skipped))
}

/// A note for the start of a log whose beginning was dropped.
fn cut_note(skipped: u64) -> String {
    if skipped == 0 {
        String::new()
    } else {
        format!(
            "[… the start of this log is cut: only its last {} MB are kept]\n",
            BODY_MAX >> 20
        )
    }
}

fn host_of(u: &str) -> String {
    url::Url::parse(u)
        .ok()
        .and_then(|x| x.host_str().map(str::to_string))
        .unwrap_or_else(|| u.to_string())
}

/// A provider's refusal in words: its own message, and what usually fixes it.
fn refusal(src: &Source, r: &Reply) -> String {
    let said = serde_json::from_str::<Value>(&r.text)
        .ok()
        .and_then(|v| {
            [&v["message"], &v["error"], &v["error_description"]]
                .iter()
                .find_map(|m| match m {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Null => None,
                    other if !other.is_null() => Some(other.to_string()),
                    _ => None,
                })
        })
        .unwrap_or_else(|| {
            r.text
                .chars()
                .take(200)
                .collect::<String>()
                .trim()
                .to_string()
        });
    let hint = match (r.status.as_u16(), src.provider.as_str()) {
        (401, _) => " (the token was not accepted: check it, and that it has not expired)",
        (403, "github") => " (the token lacks a permission: Actions read and write, Contents read; or a rate limit)",
        (403, "jenkins") => " (the user lacks a permission, or Jenkins wants a crumb it did not accept)",
        (403, _) => " (the token lacks a permission for this)",
        (404, "github") => " (no such repository or workflow, or the token cannot see it)",
        (404, "gitlab") => " (no such project or pipeline, or the token cannot see it)",
        (404, _) => " (no such job or build)",
        _ => "",
    };
    format!("{} answered {}: {said}{hint}", r.url, r.status)
}

async fn get_json(src: &Source, url: &str) -> Result<Value, String> {
    call(src, Method::GET, url, Body::None, &[], false)
        .await?
        .json()
}

// ---------- statuses ----------

/// A GitHub run's, job's or step's status and conclusion as one word.
fn github_status(status: &str, conclusion: Option<&str>) -> &'static str {
    match status {
        "completed" => match conclusion.unwrap_or("") {
            "success" | "neutral" => "success",
            "cancelled" => "cancelled",
            "skipped" | "stale" => "skipped",
            _ => "failed",
        },
        "in_progress" => "running",
        _ => "queued",
    }
}

fn gitlab_status(status: &str) -> &'static str {
    match status {
        "running" => "running",
        "success" => "success",
        "failed" => "failed",
        "canceled" | "canceling" => "cancelled",
        "skipped" => "skipped",
        _ => "queued",
    }
}

/// A Jenkins build's state: still building, or its result (an unstable build had failures).
fn jenkins_status(building: bool, result: Option<&str>) -> &'static str {
    if building {
        return "running";
    }
    match result {
        Some("SUCCESS") => "success",
        Some("FAILURE") | Some("UNSTABLE") => "failed",
        Some("ABORTED") => "cancelled",
        Some("NOT_BUILT") => "skipped",
        _ => "queued",
    }
}

/// A Jenkins pipeline stage's state (from `wfapi`).
fn jenkins_stage_status(s: &str) -> &'static str {
    match s {
        "SUCCESS" => "success",
        "FAILED" | "UNSTABLE" => "failed",
        "IN_PROGRESS" => "running",
        "ABORTED" => "cancelled",
        "NOT_EXECUTED" | "SKIPPED" => "skipped",
        _ => "queued",
    }
}

fn millis_to_text(ms: i64) -> Option<String> {
    (ms > 0)
        .then(|| chrono::DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339()))
        .flatten()
}

fn s(v: &Value) -> Value {
    match v {
        Value::Null => Value::Null,
        Value::String(_) => v.clone(),
        other => Value::String(other.to_string()),
    }
}

// ---------- pipelines ----------

#[derive(Deserialize)]
struct SourceReq {
    source: Source,
}

async fn pipelines_route(Json(r): Json<SourceReq>) -> Json<Value> {
    reply(
        pipelines(&r.source)
            .await
            .map(|p| json!({ "pipelines": p })),
    )
}

fn reply(r: Result<Value, String>) -> Json<Value> {
    match r {
        Ok(Value::Object(mut m)) => {
            m.insert("ok".into(), Value::Bool(true));
            Json(Value::Object(m))
        }
        Ok(other) => Json(json!({ "ok": true, "value": other })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

pub async fn pipelines(src: &Source) -> Result<Vec<Value>, String> {
    src.check()?;
    match src.provider.as_str() {
        "github" => {
            let v = get_json(
                src,
                &format!("{}/actions/workflows?per_page=100", src.github_repo()),
            )
            .await?;
            Ok(v["workflows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|w| json!({ "id": s(&w["id"]), "name": w["name"], "path": w["path"], "state": w["state"] }))
                .collect())
        }
        "gitlab" => Ok(vec![json!({ "id": "project", "name": src.project.trim() })]),
        _ => {
            let tree = "jobs[name,_class,jobs[name,_class,jobs[name,_class]]]";
            let v = get_json(src, &format!("{}/api/json?tree={}", src.base(), enc(tree))).await?;
            let side = jenkins_side_branches(&v, "");
            Ok(jenkins_jobs(&v, "")
                .into_iter()
                .map(|p| json!({ "id": p, "name": p, "side": side.contains(&p) }))
                .collect())
        }
    }
}

/// The branches and pull requests of its multibranch projects, but for the main one: each is a job
/// of its own there.
fn jenkins_side_branches(v: &Value, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for j in v["jobs"].as_array().into_iter().flatten() {
        let name = j["name"].as_str().unwrap_or_default();
        let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
        if j["_class"].as_str().unwrap_or_default().contains("MultiBranch") {
            let main = |b: &String| ["main", "master", "trunk"].iter().any(|m| *b == format!("{path}/{m}"));
            out.extend(jenkins_jobs(j, &path).into_iter().filter(|b| !main(b)));
        } else {
            out.extend(jenkins_side_branches(j, &path));
        }
    }
    out
}

/// Jenkins' buildable jobs as paths (`folder/sub/job`): what holds jobs (a folder, a multibranch
/// project) is walked into, never listed itself.
fn jenkins_jobs(v: &Value, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for j in v["jobs"].as_array().into_iter().flatten() {
        let name = j["name"].as_str().unwrap_or_default();
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let class = j["_class"].as_str().unwrap_or_default();
        if j.get("jobs").is_some() || class.contains("Folder") || class.contains("MultiBranch") {
            out.extend(jenkins_jobs(j, &path));
        } else if !name.is_empty() {
            out.push(path);
        }
    }
    out
}

// ---------- inputs ----------

#[derive(Deserialize)]
struct PipelineReq {
    source: Source,
    pipeline: String,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
}

async fn inputs_route(Json(r): Json<PipelineReq>) -> Json<Value> {
    reply(inputs(&r.source, &r.pipeline, r.git_ref.as_deref()).await)
}

async fn inputs(src: &Source, pipeline: &str, git_ref: Option<&str>) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    match src.provider.as_str() {
        "github" => {
            let repo = get_json(src, &src.github_repo()).await?;
            let default_ref = repo["default_branch"]
                .as_str()
                .unwrap_or("main")
                .to_string();
            let wf = get_json(
                src,
                &format!("{}/actions/workflows/{}", src.github_repo(), enc(pipeline)),
            )
            .await?;
            let path = wf["path"].as_str().ok_or("the workflow has no file")?;
            let at = git_ref.filter(|r| !r.is_empty()).unwrap_or(&default_ref);
            let file = get_json(
                src,
                &format!("{}/contents/{}?ref={}", src.github_repo(), path, enc(at)),
            )
            .await?;
            let b64: String = file["content"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .collect();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|_| format!("{path} could not be read"))?;
            let inputs = dispatch_inputs(&String::from_utf8_lossy(&bytes))?;
            let branches =
                get_json(src, &format!("{}/branches?per_page=100", src.github_repo())).await?;
            Ok(json!({ "inputs": inputs, "refs": names(&branches), "defaultRef": default_ref }))
        }
        "gitlab" => {
            let project = get_json(src, &src.gitlab_project()).await?;
            let branches = get_json(
                src,
                &format!("{}/repository/branches?per_page=100", src.gitlab_project()),
            )
            .await?;
            Ok(
                json!({ "inputs": [], "refs": names(&branches), "defaultRef": project["default_branch"], "freeVariables": true }),
            )
        }
        _ => {
            let tree = "property[parameterDefinitions[name,type,_class,description,choices,defaultParameterValue[value]]]";
            let v = get_json(
                src,
                &format!("{}/api/json?tree={}", jenkins_job(src, pipeline), enc(tree)),
            )
            .await?;
            Ok(json!({ "inputs": jenkins_params(&v) }))
        }
    }
}

fn names(v: &Value) -> Vec<Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .take(100)
        .map(|b| b["name"].clone())
        .collect()
}

fn yaml_scalar(y: &Yaml) -> Value {
    match y {
        Yaml::String(s) | Yaml::Real(s) => Value::String(s.clone()),
        Yaml::Integer(i) => Value::String(i.to_string()),
        Yaml::Boolean(b) => Value::String(b.to_string()),
        _ => Value::Null,
    }
}

/// A workflow file's `workflow_dispatch` inputs, or why it cannot be started by hand. `on` may be
/// the event's name, a list of names, or a map of them.
fn dispatch_inputs(text: &str) -> Result<Vec<Value>, String> {
    let docs = YamlLoader::load_from_str(text)
        .map_err(|e| format!("the workflow file is not valid YAML ({e})"))?;
    let doc = docs.first().ok_or("the workflow file is empty")?;
    let on = &doc["on"];
    let no = || "this workflow cannot be started by hand: it has no workflow_dispatch".to_string();
    let dispatch = match on {
        Yaml::String(e) if e == "workflow_dispatch" => return Ok(vec![]),
        Yaml::Array(a) if a.iter().any(|e| e.as_str() == Some("workflow_dispatch")) => {
            return Ok(vec![])
        }
        Yaml::Hash(h) => h
            .get(&Yaml::String("workflow_dispatch".into()))
            .ok_or_else(no)?,
        _ => return Err(no()),
    };
    let Yaml::Hash(inputs) = &dispatch["inputs"] else {
        return Ok(vec![]);
    };
    Ok(inputs
        .iter()
        .map(|(name, i)| {
            let kind = match i["type"].as_str().unwrap_or("string") {
                k @ ("boolean" | "choice" | "number" | "environment") => k,
                _ => "string",
            };
            let options: Vec<Value> = i["options"]
                .as_vec()
                .map(|o| o.iter().map(yaml_scalar).collect())
                .unwrap_or_default();
            json!({
                "name": name.as_str().unwrap_or_default(),
                "kind": kind,
                "required": i["required"].as_bool().unwrap_or(false),
                "default": yaml_scalar(&i["default"]),
                "options": options,
                "description": i["description"].as_str(),
            })
        })
        .collect())
}

/// A Jenkins job's parameters in the same shape.
fn jenkins_params(v: &Value) -> Vec<Value> {
    v["property"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["parameterDefinitions"].as_array().cloned().unwrap_or_default())
        .map(|d| {
            let class = d["_class"].as_str().or(d["type"].as_str()).unwrap_or_default();
            let kind = if class.contains("Choice") {
                "choice"
            } else if class.contains("Boolean") {
                "boolean"
            } else if class.contains("Password") {
                "password"
            } else {
                "string"
            };
            json!({
                "name": d["name"],
                "kind": kind,
                "required": false,
                // a password's default is not shown
                "default": if kind == "password" { Value::Null } else { s(&d["defaultParameterValue"]["value"]) },
                "options": d["choices"].as_array().cloned().unwrap_or_default(),
                "description": d["description"],
            })
        })
        .collect()
}

// ---------- runs ----------

async fn runs_route(Json(r): Json<PipelineReq>) -> Json<Value> {
    reply(
        runs(&r.source, &r.pipeline)
            .await
            .map(|v| json!({ "runs": v })),
    )
}

fn github_run(r: &Value) -> Value {
    json!({
        "id": s(&r["id"]),
        "number": r["run_number"],
        "title": r["display_title"].as_str().or(r["name"].as_str()),
        "status": github_status(r["status"].as_str().unwrap_or(""), r["conclusion"].as_str()),
        "branch": r["head_branch"],
        "sha": r["head_sha"],
        "actor": r["triggering_actor"]["login"].as_str().or(r["actor"]["login"].as_str()),
        "event": r["event"],
        "created": r["created_at"],
        // when it left the queue (a re-run's latest attempt): what "took" counts from
        "started": r["run_started_at"],
        "updated": r["updated_at"],
        "url": r["html_url"],
    })
}

fn gitlab_run(p: &Value) -> Value {
    json!({
        "id": s(&p["id"]),
        "number": p["iid"],
        "title": p["name"].as_str().unwrap_or(p["ref"].as_str().unwrap_or_default()),
        "status": gitlab_status(p["status"].as_str().unwrap_or("")),
        "branch": p["ref"],
        "sha": p["sha"],
        "actor": p["user"]["username"],
        "event": p["source"],
        "created": p["created_at"],
        "started": p["started_at"],
        "updated": p["updated_at"],
        "url": p["web_url"],
    })
}

fn jenkins_run(b: &Value) -> Value {
    let actions = b["actions"].as_array().cloned().unwrap_or_default();
    let causes: Vec<&Value> = actions
        .iter()
        .flat_map(|a| a["causes"].as_array().into_iter().flatten())
        .collect();
    let revision = actions.iter().find_map(|a| a.get("lastBuiltRevision"));
    let started = b["timestamp"].as_i64().unwrap_or(0);
    json!({
        "id": s(&b["number"]),
        "number": b["number"],
        "title": b["displayName"],
        "status": jenkins_status(b["building"].as_bool().unwrap_or(false), b["result"].as_str()),
        "branch": revision.and_then(|r| r["branch"][0]["name"].as_str()),
        "sha": revision.and_then(|r| r["SHA1"].as_str()),
        "actor": causes.iter().find_map(|c| c["userName"].as_str()),
        "event": causes.first().and_then(|c| c["shortDescription"].as_str()),
        "created": millis_to_text(started),
        "started": millis_to_text(started),
        "updated": millis_to_text(started + b["duration"].as_i64().unwrap_or(0)),
        "url": b["url"],
    })
}

const JENKINS_BUILD_TREE: &str = "number,result,building,timestamp,duration,url,displayName,actions[causes[shortDescription,userName],lastBuiltRevision[SHA1,branch[name]],parameters[name,value]]";

pub async fn runs(src: &Source, pipeline: &str) -> Result<Vec<Value>, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    match src.provider.as_str() {
        "github" => {
            let v = get_json(
                src,
                &format!(
                    "{}/actions/workflows/{}/runs?per_page={RUNS_SHOWN}",
                    src.github_repo(),
                    enc(pipeline)
                ),
            )
            .await?;
            Ok(v["workflow_runs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(github_run)
                .collect())
        }
        "gitlab" => {
            let v = get_json(
                src,
                &format!("{}/pipelines?per_page={RUNS_SHOWN}", src.gitlab_project()),
            )
            .await?;
            Ok(v.as_array().into_iter().flatten().map(gitlab_run).collect())
        }
        _ => {
            let tree = format!("builds[{JENKINS_BUILD_TREE}]{{0,{RUNS_SHOWN}}}");
            let v = get_json(
                src,
                &format!(
                    "{}/api/json?tree={}",
                    jenkins_job(src, pipeline),
                    enc(&tree)
                ),
            )
            .await?;
            Ok(v["builds"]
                .as_array()
                .into_iter()
                .flatten()
                .map(jenkins_run)
                .collect())
        }
    }
}

/// A run that ended well or badly: one still going, cancelled or skipped says nothing yet.
fn has_ended(run: &Value) -> bool {
    matches!(run["status"].as_str(), Some("success" | "failed"))
}

/// The last finished run of each pipeline on the default branch (a red pull request is its
/// author's to see): `{ pipeline, name, run, newer }`, `newer` the ids of the runs after it, which
/// say nothing yet: a run started again keeps its id and its place, and the one before it is not
/// the last while it runs, nor when it was cancelled. And what could not be read.
pub async fn heads(src: &Source) -> Result<(Vec<Value>, Option<String>), String> {
    src.check()?;
    let mut out: Vec<Value> = Vec::new();
    let mut problem = None;
    match src.provider.as_str() {
        "github" => {
            let repo = get_json(src, &src.github_repo()).await?;
            let branch = enc(repo["default_branch"].as_str().unwrap_or("main"));
            let url = format!("{}/actions/runs?per_page=100&branch={branch}", src.github_repo());
            let v = get_json(src, &url).await?;
            // one switched off or deleted stays as it last ended for good
            let off: Vec<Value> = pipelines(src)
                .await
                .unwrap_or_default()
                .iter()
                .filter(|w| w["state"].as_str().is_some_and(|s| s != "active"))
                .map(|w| w["id"].clone())
                .collect();
            out = github_heads(&v, &off);
        }
        "gitlab" => {
            let project = get_json(src, &src.gitlab_project()).await?;
            let branch = enc(project["default_branch"].as_str().unwrap_or("main"));
            let url = format!("{}/pipelines?per_page={RUNS_SHOWN}&ref={branch}", src.gitlab_project());
            let v = get_json(src, &url).await?;
            let all: Vec<Value> = v.as_array().into_iter().flatten().map(gitlab_run).collect();
            out.extend(head(&json!("project"), &json!(src.project.trim()), &all));
        }
        _ => {
            for p in pipelines(src).await?.iter().filter(|p| p["side"] != true).take(JENKINS_JOBS_FOLLOWED) {
                let id = p["id"].as_str().unwrap_or_default();
                match runs(src, id).await {
                    Ok(all) => out.extend(head(&p["id"], &p["name"], &all)),
                    // the others are looked at all the same
                    Err(e) => problem = Some(format!("{id}: {e}")),
                }
            }
        }
    }
    Ok((out, problem))
}

/// Of one pipeline's runs, the latest first.
fn head(pipeline: &Value, name: &Value, runs: &[Value]) -> Option<Value> {
    let run = runs.iter().find(|r| has_ended(r))?;
    let newer: Vec<&Value> = runs.iter().take_while(|r| !has_ended(r)).map(|r| &r["id"]).collect();
    Some(json!({ "pipeline": pipeline, "name": name, "run": run, "newer": newer }))
}

/// What runs for the branch itself. A pull request from a fork whose branch has the same name comes
/// in the same list, and so does what GitHub runs for its own ends (Dependabot).
const BRANCH_EVENTS: &[&str] = &["push", "schedule", "workflow_dispatch", "repository_dispatch", "workflow_run", "merge_group"];

fn github_heads(listed: &Value, off: &[Value]) -> Vec<Value> {
    let mut of: Vec<(Value, Value, Vec<Value>)> = Vec::new();
    for r in listed["workflow_runs"].as_array().into_iter().flatten() {
        let pipeline = s(&r["workflow_id"]);
        if !r["event"].as_str().is_some_and(|e| BRANCH_EVENTS.contains(&e)) || off.contains(&pipeline) {
            continue;
        }
        match of.iter_mut().find(|(p, ..)| *p == pipeline) {
            Some((.., runs)) => runs.push(github_run(r)),
            None => of.push((pipeline, r["name"].clone(), vec![github_run(r)])),
        }
    }
    of.iter().filter_map(|(pipeline, name, runs)| head(pipeline, name, runs)).collect()
}

/// Each job of a Jenkins is asked for on its own: not hundreds at every look.
const JENKINS_JOBS_FOLLOWED: usize = 20;

/// The project's open issues, the latest first. Jenkins has none.
pub async fn issues(src: &Source) -> Result<Vec<Value>, String> {
    src.check()?;
    let (url, number, link) = match src.provider.as_str() {
        "github" => (format!("{}/issues?state=open&per_page=30", src.github_repo()), "number", "html_url"),
        "gitlab" => (format!("{}/issues?state=opened&per_page=30", src.gitlab_project()), "iid", "web_url"),
        _ => return Ok(vec![]),
    };
    let v = get_json(src, &url).await?;
    Ok(v.as_array()
        .into_iter()
        .flatten()
        // GitHub lists pull requests among them
        .filter(|i| i["pull_request"].is_null())
        .map(|i| json!({ "number": i[number], "title": i["title"], "url": i[link], "at": i["created_at"] }))
        .collect())
}

async fn look_route() -> Json<Value> {
    reply(super::ci_guard::look().await.map(|()| json!({ "sources": super::ci_guard::now() })))
}

// ---------- one run ----------

#[derive(Deserialize)]
struct RunReq {
    source: Source,
    #[serde(default)]
    pipeline: String,
    run: String,
    #[serde(default)]
    job: String,
    #[serde(default)]
    from: u64,
    #[serde(default, rename = "failedOnly")]
    failed_only: bool,
}

async fn run_route(Json(r): Json<RunReq>) -> Json<Value> {
    reply(run(&r.source, &r.pipeline, &r.run).await)
}

pub async fn run(src: &Source, pipeline: &str, id: &str) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    check_id(&src.provider, "run", id)?;
    match src.provider.as_str() {
        "github" => {
            let r = get_json(
                src,
                &format!("{}/actions/runs/{}", src.github_repo(), enc(id)),
            )
            .await?;
            // a run's id is the repository's: one of another workflow is not this pipeline's run
            // (a cancel or re-run asked for it here would act on something not shown)
            let workflow = id_text(&r["workflow_id"]);
            let path = r["path"].as_str().unwrap_or_default();
            if !workflow.is_empty()
                && workflow != pipeline
                && !path.ends_with(&format!("/{pipeline}"))
            {
                return Err(format!("run {id} is not a run of this workflow"));
            }
            let jobs = get_json(
                src,
                &format!(
                    "{}/actions/runs/{}/jobs?per_page=100",
                    src.github_repo(),
                    enc(id)
                ),
            )
            .await?;
            let jobs: Vec<Value> = jobs["jobs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|j| {
                    json!({
                        "id": s(&j["id"]),
                        "name": j["name"],
                        "status": github_status(j["status"].as_str().unwrap_or(""), j["conclusion"].as_str()),
                        "started": j["started_at"],
                        "finished": j["completed_at"],
                        "steps": j["steps"].as_array().into_iter().flatten().map(|st| json!({
                            "name": st["name"],
                            "status": github_status(st["status"].as_str().unwrap_or(""), st["conclusion"].as_str()),
                            "started": st["started_at"],
                            "finished": st["completed_at"],
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(json!({ "run": github_run(&r), "jobs": jobs }))
        }
        "gitlab" => {
            let p = get_json(
                src,
                &format!("{}/pipelines/{}", src.gitlab_project(), enc(id)),
            )
            .await?;
            let jobs = get_json(
                src,
                &format!(
                    "{}/pipelines/{}/jobs?per_page=100",
                    src.gitlab_project(),
                    enc(id)
                ),
            )
            .await?;
            let mut jobs: Vec<Value> = jobs
                .as_array()
                .into_iter()
                .flatten()
                .map(|j| {
                    json!({
                        "id": s(&j["id"]),
                        "name": j["name"],
                        "stage": j["stage"],
                        "status": gitlab_status(j["status"].as_str().unwrap_or("")),
                        "started": j["started_at"],
                        "finished": j["finished_at"],
                        "steps": [],
                    })
                })
                .collect();
            // the API lists the newest job first; a pipeline reads in the order it runs
            jobs.reverse();
            Ok(json!({ "run": gitlab_run(&p), "jobs": jobs }))
        }
        _ => {
            let build = format!("{}/{}", jenkins_job(src, pipeline), enc(id));
            let b = get_json(
                src,
                &format!("{build}/api/json?tree={}", enc(JENKINS_BUILD_TREE)),
            )
            .await?;
            let run = jenkins_run(&b);
            // a Pipeline job's stages, when the Pipeline Stage View plugin answers; else the build
            let jobs = match get_json(src, &format!("{build}/wfapi/describe")).await {
                Ok(d) if d["stages"].is_array() => d["stages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|st| {
                        let start = st["startTimeMillis"].as_i64().unwrap_or(0);
                        let dur = st["durationMillis"].as_i64().unwrap_or(0);
                        let status = jenkins_stage_status(st["status"].as_str().unwrap_or(""));
                        json!({
                            "id": s(&st["id"]),
                            "name": st["name"],
                            "status": status,
                            "started": millis_to_text(start),
                            "finished": if status == "running" || status == "queued" { Value::Null } else { json!(millis_to_text(start + dur)) },
                            "steps": [],
                        })
                    })
                    .collect(),
                _ => vec![json!({ "id": "build", "name": "build", "status": run["status"], "started": run["created"], "finished": if run["status"] == "running" { Value::Null } else { run["updated"].clone() }, "steps": [] })],
            };
            Ok(json!({ "run": run, "jobs": jobs }))
        }
    }
}

/// A run's status and when the provider last changed it: a re-run keeps its id (GitHub, GitLab),
/// so its end is told from the earlier one by that time.
pub async fn run_status(
    source: &Value,
    pipeline: &str,
    id: &str,
) -> Result<(String, Option<String>), String> {
    let src: Source = serde_json::from_value(source.clone())
        .map_err(|e| format!("not a pipeline source ({e})"))?;
    let r = run(&src, pipeline, id).await?;
    Ok((
        r["run"]["status"].as_str().unwrap_or("queued").to_string(),
        r["run"]["updated"].as_str().map(str::to_string),
    ))
}

// ---------- logs ----------

async fn log_route(Json(r): Json<RunReq>) -> Json<Value> {
    reply(log(&r.source, &r.pipeline, &r.run, &r.job, r.from).await)
}

/// The log from byte `from` on, given `text`, which starts at byte `starts_at` of the whole log:
/// the text from there (cut back to a character's start), and where the next read starts, in
/// bytes of the whole log. A `from` before what is kept starts at what is kept.
fn from_offset(text: &str, starts_at: u64, from: u64) -> (String, u64) {
    let mut at = (from.saturating_sub(starts_at) as usize).min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    (text[at..].to_string(), starts_at + text.len() as u64)
}

/// A job's log from byte `from`: `more` while it may still grow. GitHub gives a job's log only
/// once the job has finished; Jenkins gives the whole build's console for any of its stages.
pub async fn log(
    src: &Source,
    pipeline: &str,
    run: &str,
    job: &str,
    from: u64,
) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    check_id(&src.provider, "run", run)?;
    check_id(&src.provider, "job", job)?;
    match src.provider.as_str() {
        "github" => {
            let j = get_json(
                src,
                &format!("{}/actions/jobs/{}", src.github_repo(), enc(job)),
            )
            .await?;
            if j["status"] != "completed" {
                return Ok(
                    json!({ "text": "", "next": 0, "more": true, "pending": "GitHub gives a job's log once it has finished" }),
                );
            }
            let r = call(
                src,
                Method::GET,
                &format!("{}/actions/jobs/{}/logs", src.github_repo(), enc(job)),
                Body::None,
                &[],
                true,
            )
            .await?;
            let (text, next) = from_offset(&r.text, r.skipped, from);
            let note = if from == 0 {
                cut_note(r.skipped)
            } else {
                String::new()
            };
            Ok(json!({ "text": format!("{note}{text}"), "next": next, "more": false }))
        }
        "gitlab" => {
            let j = get_json(src, &format!("{}/jobs/{}", src.gitlab_project(), enc(job))).await?;
            let running = matches!(
                gitlab_status(j["status"].as_str().unwrap_or("")),
                "running" | "queued"
            );
            // only what is new, where GitLab serves a range; the whole trace where it does not
            let range = [("range".to_string(), format!("bytes={from}-"))];
            let r = call(
                src,
                Method::GET,
                &format!("{}/jobs/{}/trace", src.gitlab_project(), enc(job)),
                Body::None,
                if from > 0 { &range } else { &[] },
                true,
            )
            .await?;
            let starts_at = if r.status == StatusCode::PARTIAL_CONTENT {
                from + r.skipped
            } else {
                r.skipped
            };
            let (text, next) = from_offset(&r.text, starts_at, from);
            let note = if from < starts_at {
                cut_note(starts_at - from)
            } else {
                String::new()
            };
            Ok(json!({ "text": format!("{note}{text}"), "next": next, "more": running }))
        }
        _ => {
            let url = format!(
                "{}/{}/logText/progressiveText?start={from}",
                jenkins_job(src, pipeline),
                enc(run)
            );
            let r = call(src, Method::GET, &url, Body::None, &[], true).await?;
            let header = |k: &str| {
                r.headers
                    .get(k)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            };
            let next = header("x-text-size")
                .and_then(|n| n.parse().ok())
                .unwrap_or(from + r.skipped + r.text.len() as u64);
            Ok(
                json!({ "text": format!("{}{}", cut_note(r.skipped), r.text), "next": next, "more": header("x-more-data").as_deref() == Some("true") }),
            )
        }
    }
}

// ---------- starting, stopping, again ----------

#[derive(Deserialize)]
struct TriggerReq {
    source: Source,
    pipeline: String,
    #[serde(default, rename = "ref")]
    git_ref: String,
    #[serde(default)]
    inputs: serde_json::Map<String, Value>,
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

async fn trigger_route(Json(r): Json<TriggerReq>) -> Json<Value> {
    let res = trigger(&r.source, &r.pipeline, &r.git_ref, &r.inputs).await;
    match &res {
        Ok(v) => eprintln!(
            "ci: start {} {} {} on {:?}: run {}",
            r.source.provider, r.source.project, r.pipeline, r.git_ref, v["run"]
        ),
        Err(e) => eprintln!(
            "ci: start {} {} {} on {:?} failed: {e}",
            r.source.provider, r.source.project, r.pipeline, r.git_ref
        ),
    }
    reply(res)
}

/// Jenkins' crumb (its guard against cross-site requests) with the session cookie it belongs to;
/// none when Jenkins does not issue one (an API token does not need it on recent versions).
async fn jenkins_crumb(src: &Source) -> Vec<(String, String)> {
    let Ok(r) = call(
        src,
        Method::GET,
        &format!("{}/crumbIssuer/api/json", src.base()),
        Body::None,
        &[],
        false,
    )
    .await
    else {
        return vec![];
    };
    let Ok(v) = r.json() else { return vec![] };
    let (Some(field), Some(crumb)) = (v["crumbRequestField"].as_str(), v["crumb"].as_str()) else {
        return vec![];
    };
    let mut out = vec![(field.to_string(), crumb.to_string())];
    let cookies: Vec<String> = r
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|c| c.to_str().ok()?.split(';').next().map(str::to_string))
        .collect();
    if !cookies.is_empty() {
        out.push(("cookie".to_string(), cookies.join("; ")));
    }
    out
}

pub async fn trigger(
    src: &Source,
    pipeline: &str,
    git_ref: &str,
    inputs: &serde_json::Map<String, Value>,
) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    match src.provider.as_str() {
        "github" => {
            // no ref: the repository's default branch, as GitHub's own button does
            let git_ref = if git_ref.trim().is_empty() {
                get_json(src, &src.github_repo()).await?["default_branch"]
                    .as_str()
                    .map(str::to_string)
                    .ok_or("which branch or tag to run on: the repository did not say its default branch")?
            } else {
                git_ref.trim().to_string()
            };
            let runs_url = format!(
                "{}/actions/workflows/{}/runs?event=workflow_dispatch&per_page=20",
                src.github_repo(),
                enc(pipeline)
            );
            // the runs there before, so the one this starts is the new one, not a colleague's
            // or an earlier one (a list that fails leaves the time as the only guide)
            let before: Vec<String> = get_json(src, &runs_url)
                .await
                .map(|v| github_run_ids(&v))
                .unwrap_or_default();
            let since = chrono::Utc::now();
            let body = json!({ "ref": git_ref, "inputs": inputs.iter().map(|(k, v)| (k.clone(), Value::String(as_text(v)))).collect::<serde_json::Map<_, _>>() });
            call(
                src,
                Method::POST,
                &format!(
                    "{}/actions/workflows/{}/dispatches",
                    src.github_repo(),
                    enc(pipeline)
                ),
                Body::Json(body),
                &[],
                false,
            )
            .await?;
            // started: from here on nothing is an error, or the user would start it again
            let started = Instant::now();
            let mut last_error = None;
            while started.elapsed() < GITHUB_RUN_WAIT {
                match get_json(src, &runs_url).await {
                    Ok(v) => {
                        if let Some(id) = github_new_run(&v, &before, &git_ref, since) {
                            return Ok(json!({ "run": id }));
                        }
                    }
                    Err(e) => last_error = Some(e),
                }
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            Ok(json!({ "run": null, "note": match last_error {
                Some(e) => format!("started; the run could not be found ({e}): it will show in the runs"),
                None => "started; GitHub has not listed the run yet, so it will show in the runs in a moment".into(),
            } }))
        }
        "gitlab" => {
            let vars: Vec<Value> = inputs
                .iter()
                .map(|(k, v)| json!({ "key": k, "value": as_text(v) }))
                .collect();
            let r = call(
                src,
                Method::POST,
                &format!("{}/pipeline", src.gitlab_project()),
                Body::Json(json!({ "ref": git_ref, "variables": vars })),
                &[],
                false,
            )
            .await?;
            // started: an answer that cannot be read is no reason to start it again
            Ok(match r.json() {
                Ok(v) if !v["id"].is_null() => json!({ "run": s(&v["id"]) }),
                _ => {
                    json!({ "run": null, "note": "started; GitLab's answer did not say which pipeline: it will show in the runs" })
                }
            })
        }
        _ => {
            let job = jenkins_job(src, pipeline);
            let crumb = jenkins_crumb(src).await;
            let form: Vec<(String, String)> = inputs
                .iter()
                .map(|(k, v)| (k.clone(), as_text(v)))
                .collect();
            let url = if form.is_empty() {
                format!("{job}/build")
            } else {
                format!("{job}/buildWithParameters")
            };
            let r = call(src, Method::POST, &url, Body::Form(form), &crumb, false).await?;
            let queue = r
                .headers
                .get("location")
                .and_then(|l| l.to_str().ok())
                .map(str::to_string);
            let Some(queue) = queue else {
                return Ok(
                    json!({ "run": null, "note": "started; Jenkins did not say which queue item it is" }),
                );
            };
            // queued: from here on nothing is an error, or the user would start it again
            let started = Instant::now();
            let mut last_error = None;
            while started.elapsed() < JENKINS_QUEUE_WAIT {
                match get_json(src, &format!("{}/api/json", queue.trim_end_matches('/'))).await {
                    Ok(item) if item["cancelled"] == true => {
                        return Ok(
                            json!({ "run": null, "note": "queued, then cancelled in Jenkins: nothing runs" }),
                        );
                    }
                    Ok(item) => {
                        if let Some(n) = item["executable"]["number"].as_i64() {
                            return Ok(json!({ "run": n.to_string() }));
                        }
                    }
                    Err(e) => last_error = Some(e),
                }
                tokio::time::sleep(Duration::from_millis(1000)).await;
            }
            Ok(json!({ "run": null, "note": match last_error {
                Some(e) => format!("queued in Jenkins; its build could not be found ({e}): it will show in the runs once it starts"),
                None => "still queued in Jenkins; it will show in the runs once it starts".into(),
            } }))
        }
    }
}

/// An id as text, whether the API gave a number or a string.
fn id_text(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn github_run_ids(v: &Value) -> Vec<String> {
    v["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| id_text(&r["id"]))
        .collect()
}

/// The run a dispatch started: one that was not there before, for `git_ref` (its branch, or the
/// commit or tag it names), created no earlier than a minute before `since` (clocks differ).
fn github_new_run(
    v: &Value,
    before: &[String],
    git_ref: &str,
    since: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let earliest = since - chrono::Duration::seconds(60);
    v["workflow_runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| !before.contains(&id_text(&r["id"])))
        // a dispatch runs on a branch or a tag, which GitHub gives as the run's head_branch
        .filter(|r| {
            r["head_branch"] == git_ref
                || r["head_sha"]
                    .as_str()
                    .is_some_and(|h| h.starts_with(git_ref))
        })
        .filter(|r| {
            r["created_at"]
                .as_str()
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                .is_none_or(|t| t >= earliest)
        })
        // the oldest new one: the first started after the dispatch
        .min_by_key(|r| r["id"].as_i64().unwrap_or(i64::MAX))
        .map(|r| id_text(&r["id"]))
}

async fn cancel_route(Json(r): Json<RunReq>) -> Json<Value> {
    let res = cancel(&r.source, &r.pipeline, &r.run).await;
    match &res {
        Ok(_) => eprintln!(
            "ci: cancel {} {} run {} done",
            r.source.provider, r.source.project, r.run
        ),
        Err(e) => eprintln!(
            "ci: cancel {} {} run {} failed: {e}",
            r.source.provider, r.source.project, r.run
        ),
    }
    reply(res)
}

pub async fn cancel(src: &Source, pipeline: &str, id: &str) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    check_id(&src.provider, "run", id)?;
    match src.provider.as_str() {
        "github" => {
            call(
                src,
                Method::POST,
                &format!("{}/actions/runs/{}/cancel", src.github_repo(), enc(id)),
                Body::None,
                &[],
                false,
            )
            .await?
        }
        "gitlab" => {
            call(
                src,
                Method::POST,
                &format!("{}/pipelines/{}/cancel", src.gitlab_project(), enc(id)),
                Body::None,
                &[],
                false,
            )
            .await?
        }
        _ => {
            let crumb = jenkins_crumb(src).await;
            call(
                src,
                Method::POST,
                &format!("{}/{}/stop", jenkins_job(src, pipeline), enc(id)),
                Body::None,
                &crumb,
                false,
            )
            .await?
        }
    };
    Ok(json!({}))
}

async fn rerun_route(Json(r): Json<RunReq>) -> Json<Value> {
    let res = rerun(&r.source, &r.pipeline, &r.run, r.failed_only).await;
    match &res {
        Ok(v) => eprintln!(
            "ci: run again {} {} run {}: {}",
            r.source.provider, r.source.project, r.run, v
        ),
        Err(e) => eprintln!(
            "ci: run again {} {} run {} failed: {e}",
            r.source.provider, r.source.project, r.run
        ),
    }
    reply(res)
}

pub async fn rerun(
    src: &Source,
    pipeline: &str,
    id: &str,
    failed_only: bool,
) -> Result<Value, String> {
    src.check()?;
    check_id(&src.provider, "pipeline", pipeline)?;
    check_id(&src.provider, "run", id)?;
    match src.provider.as_str() {
        "github" => {
            let what = if failed_only {
                "rerun-failed-jobs"
            } else {
                "rerun"
            };
            call(
                src,
                Method::POST,
                &format!("{}/actions/runs/{}/{what}", src.github_repo(), enc(id)),
                Body::None,
                &[],
                false,
            )
            .await?;
            Ok(json!({ "run": id }))
        }
        "gitlab" => {
            call(
                src,
                Method::POST,
                &format!("{}/pipelines/{}/retry", src.gitlab_project(), enc(id)),
                Body::None,
                &[],
                false,
            )
            .await?;
            Ok(
                json!({ "run": id, "note": "GitLab runs the failed and cancelled jobs of the pipeline again" }),
            )
        }
        _ => {
            // the same parameters as that build, as a new build
            let b = get_json(
                src,
                &format!(
                    "{}/{}/api/json?tree={}",
                    jenkins_job(src, pipeline),
                    enc(id),
                    enc("actions[parameters[_class,name,value]]")
                ),
            )
            .await?;
            // a password parameter comes back without its value: left out, so the job's default
            // applies rather than an empty password
            let params: serde_json::Map<String, Value> = b["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|a| a["parameters"].as_array().cloned().unwrap_or_default())
                .filter(|p| !p["_class"].as_str().is_some_and(|c| c.contains("Password")))
                .filter(|p| !p["value"].is_null())
                .filter_map(|p| Some((p["name"].as_str()?.to_string(), p["value"].clone())))
                .collect();
            let mut out = trigger(src, pipeline, "", &params).await?;
            out["note"] = json!(format!(
                "a new build with the same parameters (passwords left to their defaults); it builds what the job is set to build now, which may be a newer commit than build {id}{}",
                out["note"].as_str().map(|n| format!(". {n}")).unwrap_or_default()
            ));
            Ok(out)
        }
    }
}

// ---------- the assistant ----------

/// What the assistant reads of a pipeline source: its pipelines; a pipeline's recent runs; or a
/// run with its jobs and the end of each failed job's log. Secrets are masked by the caller.
pub async fn for_assistant(
    source: &Value,
    pipeline: Option<&str>,
    run_id: Option<&str>,
    job: Option<&str>,
    lines: Option<usize>,
) -> Result<Value, String> {
    let src: Source = serde_json::from_value(source.clone())
        .map_err(|e| format!("not a pipeline source ({e})"))?;
    let Some(pipeline) = pipeline.filter(|p| !p.is_empty()) else {
        return Ok(json!({ "pipelines": pipelines(&src).await? }));
    };
    let Some(id) = run_id.filter(|r| !r.is_empty()) else {
        return Ok(json!({ "runs": runs(&src, pipeline).await? }));
    };
    // one job's log, failed or not, finished or still running (as far as the provider gives it)
    if let Some(job) = job.filter(|j| !j.is_empty()) {
        let l = log(&src, pipeline, id, job, 0).await?;
        let keep = lines
            .unwrap_or(LOG_LINES_FOR_AI)
            .clamp(1, JOB_LOG_LINES_MAX);
        let mut out = json!({
            "job": job,
            "text": tail_of(l["text"].as_str().unwrap_or_default(), keep, JOB_LOG_BYTES_FOR_AI),
            "stillGrowing": l["more"] == true,
        });
        if let Some(p) = l["pending"].as_str() {
            out["note"] = json!(p);
        }
        return Ok(out);
    }
    let mut r = run(&src, pipeline, id).await?;
    let failed: Vec<String> = r["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|j| j["status"] == "failed")
        .filter_map(|j| j["id"].as_str().map(str::to_string))
        .collect();
    let mut logs = serde_json::Map::new();
    let truncated = failed.len() > FAILED_LOGS_FOR_AI;
    for job in failed.into_iter().take(FAILED_LOGS_FOR_AI) {
        let text = match log(&src, pipeline, id, &job, 0).await {
            Ok(l) => l["text"].as_str().unwrap_or_default().to_string(),
            Err(e) => format!("(the log could not be read: {e})"),
        };
        logs.insert(job, Value::String(log_end(&text)));
        // Jenkins has one console for the whole build
        if src.provider == "jenkins" {
            break;
        }
    }
    r["failedLogs"] = Value::Object(logs);
    if truncated {
        r["truncated"] = json!(true);
        r["note"] = json!(format!("the logs of the first {FAILED_LOGS_FOR_AI} failed jobs only; read another job's log with ci_read and its id as `job`"));
    }
    Ok(r)
}

/// A failed job's log as the assistant gets it with its run: its last [`LOG_LINES_FOR_AI`] lines,
/// no more than [`LOG_BYTES_FOR_AI`] of them (the end kept).
fn log_end(text: &str) -> String {
    tail_of(text, LOG_LINES_FOR_AI, LOG_BYTES_FOR_AI)
}

/// The last `lines` lines of `text`, masked, no more than `bytes` of them (the end kept).
pub(crate) fn tail_of(text: &str, lines: usize, bytes: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let tail: Vec<String> = crate::server::ai::mask::lines_for_ai(&all, lines, |_| true)
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    let tail = tail.join("\n");
    if tail.len() <= bytes {
        return tail;
    }
    let mut at = tail.len() - bytes;
    while !tail.is_char_boundary(at) {
        at += 1;
    }
    format!("[… cut to its last {} KB]\n{}", bytes >> 10, &tail[at..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{HeaderMap as AxHeaders, StatusCode as AxStatus},
        response::IntoResponse,
        routing::{get, post as axpost},
    };
    use std::sync::{Arc, Mutex};

    #[test]
    fn statuses_read_as_one_word_whichever_provider() {
        assert_eq!(github_status("queued", None), "queued");
        assert_eq!(github_status("waiting", None), "queued");
        assert_eq!(github_status("in_progress", None), "running");
        assert_eq!(github_status("completed", Some("success")), "success");
        assert_eq!(github_status("completed", Some("failure")), "failed");
        assert_eq!(github_status("completed", Some("timed_out")), "failed");
        assert_eq!(
            github_status("completed", Some("startup_failure")),
            "failed"
        );
        assert_eq!(github_status("completed", Some("cancelled")), "cancelled");
        assert_eq!(github_status("completed", Some("skipped")), "skipped");
        assert_eq!(gitlab_status("pending"), "queued");
        assert_eq!(gitlab_status("manual"), "queued");
        assert_eq!(gitlab_status("running"), "running");
        assert_eq!(gitlab_status("success"), "success");
        assert_eq!(gitlab_status("failed"), "failed");
        assert_eq!(gitlab_status("canceled"), "cancelled");
        assert_eq!(gitlab_status("skipped"), "skipped");
        assert_eq!(jenkins_status(true, None), "running");
        assert_eq!(jenkins_status(false, Some("SUCCESS")), "success");
        assert_eq!(jenkins_status(false, Some("UNSTABLE")), "failed");
        assert_eq!(jenkins_status(false, Some("FAILURE")), "failed");
        assert_eq!(jenkins_status(false, Some("ABORTED")), "cancelled");
        assert_eq!(jenkins_status(false, Some("NOT_BUILT")), "skipped");
        assert_eq!(jenkins_status(false, None), "queued");
        assert_eq!(jenkins_stage_status("IN_PROGRESS"), "running");
        assert_eq!(jenkins_stage_status("NOT_EXECUTED"), "skipped");
        assert_eq!(jenkins_stage_status("PAUSED_PENDING_INPUT"), "queued");
    }

    #[test]
    fn the_last_run_of_a_branch_is_not_a_forks_and_a_cancelled_one_hides_no_newer() {
        let run = |id: u64, workflow: u64, event: &str, ended: &str| {
            json!({ "id": id, "workflow_id": workflow, "name": format!("w{workflow}"), "event": event, "status": "completed", "conclusion": ended })
        };
        let listed = json!({ "workflow_runs": [
            run(9, 1, "pull_request_target", "failure"),
            run(8, 1, "push", "cancelled"),
            run(7, 1, "push", "success"),
            run(6, 1, "push", "cancelled"),
            run(5, 2, "push", "failure"),
            run(4, 3, "dynamic", "failure"),
        ] });

        let heads = github_heads(&listed, &["2".into()]);

        assert_eq!(heads.len(), 1, "one switched off and one of GitHub's own are left out: {heads:?}");
        assert_eq!(heads[0]["run"]["id"], "7");
        assert_eq!(heads[0]["newer"], json!(["8"]), "6 is older: it holds nothing back");
    }

    #[test]
    fn a_workflows_inputs_of_every_kind_and_every_way_of_writing_on() {
        let wf = r#"
name: deploy
on:
  push:
    branches: [main]
  workflow_dispatch:
    inputs:
      env:
        description: Where to
        type: environment
        required: true
      region:
        type: choice
        options: [sg, my, 3]
        default: sg
      dry:
        type: boolean
        default: true
      replicas:
        type: number
        default: 2
      note:
        description: free text
"#;
        let i = dispatch_inputs(wf).unwrap();
        let by = |n: &str| i.iter().find(|x| x["name"] == n).unwrap().clone();
        assert_eq!(by("env")["kind"], "environment");
        assert_eq!(by("env")["required"], true);
        assert_eq!(by("region")["kind"], "choice");
        assert_eq!(by("region")["options"], json!(["sg", "my", "3"]));
        assert_eq!(by("region")["default"], "sg");
        assert_eq!(by("dry")["kind"], "boolean");
        assert_eq!(by("dry")["default"], "true");
        assert_eq!(by("replicas")["kind"], "number");
        assert_eq!(by("replicas")["default"], "2");
        assert_eq!(by("note")["kind"], "string");
        assert_eq!(by("note")["required"], false);
        // the order the file gives
        assert_eq!(
            i.iter()
                .map(|x| x["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["env", "region", "dry", "replicas", "note"]
        );
        assert_eq!(
            dispatch_inputs("on: workflow_dispatch\njobs: {}").unwrap(),
            Vec::<Value>::new()
        );
        assert_eq!(
            dispatch_inputs("on: [push, workflow_dispatch]\n").unwrap(),
            Vec::<Value>::new()
        );
        assert_eq!(
            dispatch_inputs("on:\n  workflow_dispatch:\n").unwrap(),
            Vec::<Value>::new()
        );
        assert!(dispatch_inputs("on: [push]\n")
            .unwrap_err()
            .contains("no workflow_dispatch"));
        assert!(dispatch_inputs("on:\n  push: {}\n")
            .unwrap_err()
            .contains("no workflow_dispatch"));
    }

    #[test]
    fn jenkins_jobs_are_walked_into_and_its_parameters_read() {
        let tree = json!({ "jobs": [
            { "name": "build", "_class": "hudson.model.FreeStyleProject" },
            { "name": "team", "_class": "com.cloudbees.hudson.plugins.folder.Folder", "jobs": [
                { "name": "deploy", "_class": "org.jenkinsci.plugins.workflow.job.WorkflowJob" },
                { "name": "svc", "_class": "org.jenkinsci.plugins.workflow.multibranch.WorkflowMultiBranchProject", "jobs": [
                    { "name": "main", "_class": "org.jenkinsci.plugins.workflow.job.WorkflowJob" },
                    { "name": "PR-7", "_class": "org.jenkinsci.plugins.workflow.job.WorkflowJob" },
                ] },
            ] },
        ] });
        assert_eq!(jenkins_side_branches(&tree, ""), ["team/svc/PR-7"]);
        assert_eq!(
            jenkins_jobs(&tree, ""),
            ["build", "team/deploy", "team/svc/main", "team/svc/PR-7"]
        );
        assert_eq!(
            jenkins_job(
                &Source {
                    url: "https://ci.x/".into(),
                    ..Default::default()
                },
                "team/svc/feature x"
            ),
            "https://ci.x/job/team/job/svc/job/feature%20x"
        );
        let p = jenkins_params(&json!({ "property": [{}, { "parameterDefinitions": [
            { "_class": "hudson.model.ChoiceParameterDefinition", "name": "ENV", "choices": ["dev", "prod"], "defaultParameterValue": { "value": "dev" } },
            { "_class": "hudson.model.BooleanParameterDefinition", "name": "DRY", "defaultParameterValue": { "value": true } },
            { "_class": "hudson.model.PasswordParameterDefinition", "name": "PW", "defaultParameterValue": { "value": "s3cret" } },
            { "_class": "hudson.model.StringParameterDefinition", "name": "TAG", "description": "image tag" },
        ] }] }));
        assert_eq!(
            p.iter()
                .map(|x| x["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["choice", "boolean", "password", "string"]
        );
        assert_eq!(p[0]["options"], json!(["dev", "prod"]));
        assert_eq!(p[1]["default"], "true");
        assert_eq!(
            p[2]["default"],
            Value::Null,
            "a password's default was shown"
        );
        assert_eq!(p[3]["description"], "image tag");
    }

    #[test]
    fn a_log_read_from_an_offset_never_cuts_a_character() {
        let t = "ab日本c";
        assert_eq!(from_offset(t, 0, 0), (t.to_string(), t.len() as u64));
        // 3 is inside 日 (bytes 2..5): from its start
        assert_eq!(from_offset(t, 0, 3).0, "日本c");
        assert_eq!(from_offset(t, 0, 5).0, "本c");
        assert_eq!(from_offset(t, 0, 99), (String::new(), t.len() as u64));
    }

    /// Past the size kept, offsets stay those of the whole log: a log kept from byte 100 on.
    #[test]
    fn a_log_cut_at_its_start_keeps_its_offsets() {
        let kept = "line a\nline b\n";
        // asked from before what is kept: all that is kept, and the next read after it
        assert_eq!(
            from_offset(kept, 100, 40),
            (kept.to_string(), 100 + kept.len() as u64)
        );
        assert_eq!(from_offset(kept, 100, 107).0, "line b\n");
        // GitLab answering a range: the text starts where it was asked from
        assert_eq!(from_offset("new\n", 500, 500), ("new\n".to_string(), 504));
    }

    #[test]
    fn ids_and_projects_cannot_walk_out_of_their_path() {
        let gh = |p: &str| {
            Source {
                provider: "github".into(),
                project: p.into(),
                ..Default::default()
            }
            .check()
        };
        assert!(gh("o/r").is_ok());
        assert!(gh("my-org/my.repo_1").is_ok());
        for bad in ["o", "o/r/x", "../r", "o/..", "o/r?x=1", "o/r#", "o r/x"] {
            assert!(gh(bad).is_err(), "{bad}");
        }
        assert!(check_id("github", "run", "123").is_ok());
        for bad in ["", "1/../2", "12a", "../9"] {
            assert!(check_id("github", "run", bad).is_err(), "{bad}");
            assert!(check_id("gitlab", "job", bad).is_err(), "{bad}");
        }
        assert!(check_id("github", "pipeline", "deploy.yml").is_ok());
        assert!(check_id("github", "pipeline", "../x").is_err());
        assert!(check_id("jenkins", "pipeline", "team/deploy").is_ok());
        assert!(check_id("jenkins", "pipeline", "team/../admin").is_err());
        assert!(check_id("jenkins", "job", "build").is_ok());
        assert!(check_id("jenkins", "run", "build").is_err());
    }

    #[test]
    fn redirects_are_followed_to_the_same_host_or_over_https_and_never_into_a_private_network() {
        assert!(
            may_follow("http://127.0.0.1:8080", "http://localhost:9000/blob").is_ok(),
            "one machine, two names"
        );
        assert!(may_follow(
            "https://api.github.com",
            "https://pipelines.actions.githubusercontent.com/x"
        )
        .is_ok());
        assert!(
            may_follow("https://ci.example.com", "http://other.example.com/x").is_err(),
            "plain http elsewhere"
        );
        assert!(
            may_follow("https://api.github.com", "https://169.254.169.254/latest").is_err(),
            "a cloud's metadata service"
        );
        assert!(may_follow("https://api.github.com", "https://10.0.0.5/x").is_err());
        assert!(may_follow("https://api.github.com", "https://[fd00::1]/x").is_err());
        // a source on a private network may send its reads elsewhere on it
        assert!(may_follow("http://10.0.0.4:8080", "https://10.0.0.5/x").is_ok());
        assert_eq!(
            origin("http://localhost:8080/x"),
            origin("http://127.0.0.1:8080/y")
        );
        assert_ne!(
            origin("http://localhost:8080/x"),
            origin("http://localhost:8081/y")
        );
    }

    #[test]
    fn the_run_a_dispatch_started_is_a_new_one_on_its_branch() {
        let now = chrono::Utc::now();
        let at = |s: i64| (now + chrono::Duration::seconds(s)).to_rfc3339();
        let v = json!({ "workflow_runs": [
            { "id": 103, "head_branch": "main", "created_at": at(2) },
            { "id": 102, "head_branch": "release", "created_at": at(1) },
            { "id": 101, "head_branch": "main", "created_at": at(1) },
            { "id": 100, "head_branch": "main", "created_at": at(-5) },
        ] });
        // 100 was there before; 102 is on another branch; of 101 and 103, the first started
        assert_eq!(
            github_new_run(&v, &["100".into()], "main", now).as_deref(),
            Some("101")
        );
        // a clock 30 s behind GitHub's still finds it
        assert_eq!(
            github_new_run(
                &v,
                &["100".into(), "101".into()],
                "main",
                now + chrono::Duration::seconds(30)
            )
            .as_deref(),
            Some("103")
        );
        assert_eq!(
            github_new_run(&v, &["100".into(), "101".into(), "103".into()], "main", now),
            None
        );
    }

    #[test]
    fn a_failed_jobs_log_for_the_assistant_is_its_end_within_8_kb() {
        let long: String = (0..300)
            .map(|i| format!("{i:04} {}\n", "x".repeat(60)))
            .collect();
        let end = log_end(&long);
        assert!(end.len() <= LOG_BYTES_FOR_AI + 64, "{}", end.len());
        assert!(end.ends_with(&format!("0299 {}", "x".repeat(60))));
        assert!(end.starts_with("[… cut"));
        assert_eq!(log_end("a\nb"), "a\nb");
    }

    #[test]
    fn addresses_and_refusals() {
        let gl = Source {
            provider: "gitlab".into(),
            url: "https://git.x/".into(),
            project: "g/sub/p".into(),
            ..Default::default()
        };
        assert_eq!(
            gl.gitlab_project(),
            "https://git.x/api/v4/projects/g%2Fsub%2Fp"
        );
        let gh = Source {
            provider: "github".into(),
            project: "o/r".into(),
            ..Default::default()
        };
        assert_eq!(gh.github_repo(), "https://api.github.com/repos/o/r");
        let r = Reply {
            status: StatusCode::NOT_FOUND,
            headers: HeaderMap::new(),
            text: r#"{"message":"Not Found"}"#.into(),
            url: "api.github.com".into(),
            skipped: 0,
        };
        let e = refusal(&gh, &r);
        assert!(
            e.contains("Not Found") && e.contains("no such repository"),
            "{e}"
        );
        let r = Reply {
            status: StatusCode::UNAUTHORIZED,
            headers: HeaderMap::new(),
            text: r#"{"message":"401 Unauthorized"}"#.into(),
            url: "git.x".into(),
            skipped: 0,
        };
        assert!(refusal(&gl, &r).contains("token was not accepted"));
        assert!(Source {
            provider: "gitea".into(),
            ..Default::default()
        }
        .check()
        .is_err());
    }

    // ---------- against a provider served here ----------

    #[derive(Default)]
    struct Seen {
        dispatched: Option<Value>,
        /// the Authorization header the log storage got, if any
        storage_auth: Option<Option<String>>,
        crumb: Option<String>,
        cookie: Option<String>,
    }
    type Shared = Arc<Mutex<Seen>>;

    /// Started is started: a lookup that fails after the provider took the start is a note, never
    /// an error the user would answer by starting it again.
    #[tokio::test]
    async fn a_start_whose_run_cannot_be_found_is_still_a_start() {
        let seen: Shared = Arc::default();
        let api = serve(
            Router::new()
                .route(
                    "/repos/o/r/actions/workflows/7/dispatches",
                    axpost(|State(s): State<Shared>, Json(b): Json<Value>| async move {
                        s.lock().unwrap().dispatched = Some(b);
                        AxStatus::NO_CONTENT
                    }),
                )
                // listing the runs works before the start, then fails
                .route(
                    "/repos/o/r/actions/workflows/7/runs",
                    get(|State(s): State<Shared>| async move {
                        if s.lock().unwrap().dispatched.is_some() {
                            (AxStatus::BAD_GATEWAY, "upstream down").into_response()
                        } else {
                            Json(json!({ "workflow_runs": [] })).into_response()
                        }
                    }),
                )
                .route(
                    "/repos/o/r",
                    get(|| async { Json(json!({ "default_branch": "trunk" })) }),
                )
                .with_state(seen.clone()),
        )
        .await;
        let src = Source {
            provider: "github".into(),
            url: api,
            token: "T".into(),
            project: "o/r".into(),
            ..Default::default()
        };
        let t = trigger(&src, "7", "", &serde_json::Map::new())
            .await
            .expect("a start reported as failed");
        assert!(t["run"].is_null());
        assert!(
            t["note"]
                .as_str()
                .unwrap()
                .starts_with("started; the run could not be found"),
            "{t}"
        );
        // no ref: the repository's default branch
        assert_eq!(
            seen.lock().unwrap().dispatched.clone().unwrap()["ref"],
            "trunk"
        );
    }

    /// Jenkins may give its queue's address under another name for the same machine: it is still
    /// Jenkins, so it gets the credentials and the build is found.
    #[tokio::test]
    async fn jenkins_queue_under_another_name_for_the_same_host_gets_the_credentials() {
        let port = Arc::new(Mutex::new(0u16));
        let p2 = port.clone();
        let api = serve(
            Router::new()
                .route(
                    "/job/j/build",
                    axpost(move || {
                        let port = *p2.lock().unwrap();
                        async move {
                            (
                                AxStatus::CREATED,
                                [("location", format!("http://localhost:{port}/queue/item/7/"))],
                            )
                        }
                    }),
                )
                .route(
                    "/queue/item/7/api/json",
                    get(|h: AxHeaders| async move {
                        if h.get("authorization").is_none() {
                            return (AxStatus::FORBIDDEN, "no credentials").into_response();
                        }
                        Json(json!({ "executable": { "number": 31 } })).into_response()
                    }),
                ),
        )
        .await;
        *port.lock().unwrap() = url::Url::parse(&api).unwrap().port().unwrap();
        let src = Source {
            provider: "jenkins".into(),
            url: api,
            token: "T".into(),
            user: "u".into(),
            ..Default::default()
        };
        let t = trigger(&src, "j", "", &serde_json::Map::new())
            .await
            .unwrap();
        assert_eq!(t["run"], "31", "{t}");
    }

    /// A change answered by a redirect to a sign-in page was not done.
    #[tokio::test]
    async fn a_change_redirected_to_sign_in_is_an_error() {
        let api = serve(
            Router::new()
                .route(
                    "/job/j/9/stop",
                    axpost(|| async {
                        (
                            AxStatus::FOUND,
                            [("location", "/login?from=%2Fjob%2Fj%2F9%2Fstop")],
                        )
                    }),
                )
                .route(
                    "/job/k/9/stop",
                    axpost(|| async { (AxStatus::FOUND, [("location", "/job/k/9/")]) }),
                ),
        )
        .await;
        let src = Source {
            provider: "jenkins".into(),
            url: api,
            token: "T".into(),
            user: "u".into(),
            ..Default::default()
        };
        let e = cancel(&src, "j", "9").await.unwrap_err();
        assert!(e.contains("redirect"), "{e}");
        // Jenkins' own answer to stop: the build's page
        assert!(cancel(&src, "k", "9").await.is_ok());
    }

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://127.0.0.1:{}", addr.port())
    }

    #[tokio::test]
    async fn github_starts_a_workflow_finds_its_run_and_reads_a_log_without_sending_the_token_elsewhere(
    ) {
        let seen: Shared = Arc::default();
        // the log storage: another origin
        let storage = serve(
            Router::new()
                .route(
                    "/blob",
                    get(|State(s): State<Shared>, h: AxHeaders| async move {
                        s.lock().unwrap().storage_auth = Some(
                            h.get("authorization")
                                .map(|v| v.to_str().unwrap().to_string()),
                        );
                        "2026-12-08T10:00:00Z step 1\nerror: boom\n"
                    }),
                )
                .with_state(seen.clone()),
        )
        .await;
        let storage2 = storage.clone();
        let api = serve(
            Router::new()
                .route("/repos/o/r/actions/workflows/7/dispatches", axpost(|State(s): State<Shared>, h: AxHeaders, Json(b): Json<Value>| async move {
                    assert_eq!(h.get("authorization").unwrap(), "Bearer T0KEN");
                    s.lock().unwrap().dispatched = Some(b);
                    AxStatus::NO_CONTENT
                }))
                .route("/repos/o/r/actions/workflows/7/runs", get(|State(s): State<Shared>| async move {
                    let now = chrono::Utc::now().to_rfc3339();
                    // the run the dispatch starts shows only after it
                    let mut runs = vec![json!({ "id": 98, "head_branch": "main", "created_at": "2020-01-01T00:00:00Z", "status": "completed", "conclusion": "success" })];
                    if s.lock().unwrap().dispatched.is_some() {
                        runs.insert(0, json!({ "id": 99, "head_branch": "main", "created_at": now, "status": "queued" }));
                    }
                    Json(json!({ "workflow_runs": runs }))
                }))
                .route("/repos/o/r/actions/jobs/5", get(|| async { Json(json!({ "status": "completed" })) }))
                .route("/repos/o/r/actions/jobs/6", get(|| async { Json(json!({ "status": "in_progress" })) }))
                .route("/repos/o/r/actions/jobs/5/logs", get(move || {
                    let to = format!("{storage2}/blob");
                    async move { (AxStatus::FOUND, [("location", to)]) }
                }))
                .with_state(seen.clone()),
        )
        .await;
        let src = Source {
            provider: "github".into(),
            url: api,
            token: "T0KEN".into(),
            project: "o/r".into(),
            ..Default::default()
        };
        let mut inputs = serde_json::Map::new();
        inputs.insert("dry".into(), json!(true));
        inputs.insert("replicas".into(), json!(2));
        let t = trigger(&src, "7", "main", &inputs).await.unwrap();
        assert_eq!(t["run"], "99");
        // every input goes as text, as GitHub wants
        assert_eq!(
            seen.lock().unwrap().dispatched.clone().unwrap(),
            json!({ "ref": "main", "inputs": { "dry": "true", "replicas": "2" } })
        );
        let l = log(&src, "7", "99", "5", 0).await.unwrap();
        assert!(l["text"].as_str().unwrap().contains("error: boom"));
        assert_eq!(
            seen.lock().unwrap().storage_auth,
            Some(None),
            "the token went to the log storage"
        );
        let pending = log(&src, "7", "99", "6", 0).await.unwrap();
        assert_eq!(pending["more"], true);
        assert!(pending["pending"]
            .as_str()
            .unwrap()
            .contains("once it has finished"));
    }

    #[tokio::test]
    async fn jenkins_asks_for_a_crumb_and_follows_the_queue_to_the_build() {
        let seen: Shared = Arc::default();
        let polls = Arc::new(Mutex::new(0));
        let base = Arc::new(Mutex::new(String::new()));
        let b2 = base.clone();
        let p2 = polls.clone();
        let url = serve(
            Router::new()
                .route(
                    "/crumbIssuer/api/json",
                    get(|| async {
                        (
                            [("set-cookie", "JSESSIONID.ab=xyz; Path=/; HttpOnly")],
                            Json(json!({ "crumbRequestField": "Jenkins-Crumb", "crumb": "c-123" })),
                        )
                    }),
                )
                .route(
                    "/job/team/job/deploy/buildWithParameters",
                    axpost(move |State(s): State<Shared>, h: AxHeaders, body: String| {
                        let b = b2.lock().unwrap().clone();
                        async move {
                            let mut seen = s.lock().unwrap();
                            seen.crumb = h
                                .get("jenkins-crumb")
                                .map(|v| v.to_str().unwrap().to_string());
                            seen.cookie = h.get("cookie").map(|v| v.to_str().unwrap().to_string());
                            assert!(
                                body.contains("TAG=v1.2") && body.contains("DRY=true"),
                                "{body}"
                            );
                            assert!(h
                                .get("authorization")
                                .unwrap()
                                .to_str()
                                .unwrap()
                                .starts_with("Basic "));
                            (
                                AxStatus::CREATED,
                                [("location", format!("{b}/queue/item/41/"))],
                            )
                                .into_response()
                        }
                    }),
                )
                .route(
                    "/queue/item/41/api/json",
                    get(move || {
                        let n = {
                            let mut p = p2.lock().unwrap();
                            *p += 1;
                            *p
                        };
                        async move {
                            Json(if n < 2 {
                                json!({ "why": "waiting" })
                            } else {
                                json!({ "executable": { "number": 57 } })
                            })
                        }
                    }),
                )
                .with_state(seen.clone()),
        )
        .await;
        *base.lock().unwrap() = url.clone();
        let src = Source {
            provider: "jenkins".into(),
            url,
            user: "me".into(),
            token: "api-tok".into(),
            ..Default::default()
        };
        let mut inputs = serde_json::Map::new();
        inputs.insert("TAG".into(), json!("v1.2"));
        inputs.insert("DRY".into(), json!(true));
        let t = trigger(&src, "team/deploy", "", &inputs).await.unwrap();
        assert_eq!(t["run"], "57");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.crumb.as_deref(), Some("c-123"));
        assert_eq!(
            seen.cookie.as_deref(),
            Some("JSESSIONID.ab=xyz"),
            "the crumb's session was not sent with it"
        );
        assert!(*polls.lock().unwrap() >= 2);
    }

    #[tokio::test]
    async fn jenkins_without_a_crumb_issuer_still_starts() {
        let url = serve(
            Router::new().route("/job/j/build", axpost(|| async { (AxStatus::CREATED, "") })),
        )
        .await;
        let src = Source {
            provider: "jenkins".into(),
            url,
            ..Default::default()
        };
        let t = trigger(&src, "j", "", &serde_json::Map::new())
            .await
            .unwrap();
        assert_eq!(t["run"], Value::Null);
        assert!(t["note"].as_str().unwrap().contains("queue item"));
    }
}
