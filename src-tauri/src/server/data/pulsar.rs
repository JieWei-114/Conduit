use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use futures_util::stream::{Stream, StreamExt};
use pulsar::{consumer::InitialPosition, producer, Authentication, Pulsar, SubType, TokioExecutor};
use serde::Deserialize;
use serde_json::{json, Value};

use super::broker_payload::{broker_targets, bytes_view, unless_refused, ProtoAsk, ProtoDecoder};
use crate::server::ai::mask::MASK;
use crate::server::attempt::{chain, describe, failure, redact_url, Attempt, Reply};

const TIMEOUT: Duration = Duration::from_secs(10);
/// How long a produce may take end to end (connect, create the producer, send, receipt).
const PRODUCE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long connecting to the broker, and creating a consumer, may each take: past it the panel
/// says why instead of sitting on "Connecting…".
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

pub fn routes() -> Router {
    Router::new()
        .route("/tenants", post(tenants))
        .route("/namespaces", post(namespaces))
        .route("/topics", post(topics))
        .route("/subs", post(subs))
        .route("/sub-skip", post(sub_skip))
        .route("/sub-delete", post(sub_delete))
        .route("/peek", post(peek))
        .route("/stats", post(stats))
        .route("/produce", post(produce))
        .route("/consume-open", post(crate::server::stream_ticket::open))
        .route("/consume", get(consume))
}

fn base_of(admin_url: &str) -> String {
    admin_url.trim().trim_end_matches('/').to_string()
}

/// A topic as the admin API's path names it (`persistent/tenant/ns/name`), each segment
/// URL-encoded. A bare name lives in `public/default`.
fn topic_path(topic: &str) -> String {
    let t = topic.trim();
    let (domain, rest) = if let Some(rest) = t.strip_prefix("persistent://") {
        ("persistent", rest.to_string())
    } else if let Some(rest) = t.strip_prefix("non-persistent://") {
        ("non-persistent", rest.to_string())
    } else {
        ("persistent", format!("public/default/{t}"))
    };
    let segments: Vec<String> = rest.split('/').map(urlencode).collect();
    format!("{domain}/{}", segments.join("/"))
}

/// A request refused before anything was sent (a missing field), in the failure shape.
fn not_sent(message: &str) -> Value {
    failure(
        plain_error("request", "request", message, vec![]),
        Value::Null,
        0,
    )
}

/// The refusal for a call that needs a topic and got none.
fn need_topic(topic: &str) -> Option<Value> {
    topic
        .trim()
        .is_empty()
        .then(|| not_sent("Enter a topic first."))
}

/// A failure that is not a transport error (an HTTP status, a body that is not JSON): no probe.
fn plain_error(stage: &str, kind: &str, message: &str, hints: Vec<String>) -> Value {
    json!({
        "stage": stage,
        "kind": kind,
        "message": message,
        "chain": [message],
        "hints": hints,
        "probe": Value::Null,
    })
}

/// What an admin API status code usually means, for the way the connection signs in.
fn http_hints(status: u16, auth_type: &str) -> Vec<String> {
    match status {
        401 => vec![match auth_type {
            "token" => "The admin API did not accept the credentials: the Token is sent as a bearer token. Check it is set and not expired.".into(),
            "oauth2" => "The admin API did not accept the OAuth2 token Conduit got from the issuer: check the client and the audience the cluster expects.".into(),
            _ => "The admin API wants credentials: choose Token or OAuth2 under Auth.".into(),
        }],
        403 => vec!["The credentials were accepted but this role may not do that here: it lacks admin permission on the tenant, namespace or topic.".into()],
        404 => vec!["Not found: check the tenant, namespace or topic name, and that the Admin URL points at the admin (HTTP) port, usually 8080.".into()],
        _ => vec![],
    }
}

fn snip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The request headers as the log shows them: the bearer token is never written down.
fn logged_headers(bearer: Option<&str>) -> HashMap<String, String> {
    let mut h = HashMap::new();
    if bearer.is_some_and(|t| !t.is_empty()) {
        h.insert("authorization".to_string(), format!("Bearer {MASK}"));
    }
    h
}

/// How an admin call reaches the cluster: its URL, how it signs in (the connection's own auth:
/// a token only for Token, a token fetched from the issuer for OAuth2, nothing for None), and the
/// TLS settings for an https Admin URL.
#[derive(Deserialize, Clone, Default)]
struct AdminConn {
    #[serde(rename = "adminUrl", default)]
    admin_url: String,
    #[serde(rename = "authType", default)]
    auth_type: String,
    token: Option<String>,
    oauth: Option<OAuthCfg>,
    #[serde(flatten)]
    tls: Tls,
}

/// A CA file to trust, and whether any certificate is accepted (a test cluster only).
#[derive(Deserialize, Clone, Default, Debug)]
struct Tls {
    #[serde(rename = "tlsCaPath")]
    ca_path: Option<String>,
    #[serde(rename = "tlsAllowInsecure", default)]
    allow_insecure: bool,
}

impl Tls {
    fn ca(&self) -> Option<&str> {
        self.ca_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

impl AdminConn {
    /// The bearer token to send, if this connection signs in with one.
    async fn bearer(&self) -> Result<Option<String>, Value> {
        match self.auth_type.as_str() {
            "token" => Ok(self.token.clone().filter(|t| !t.trim().is_empty())),
            "oauth2" => {
                let o = self.oauth.as_ref().ok_or_else(|| {
                    not_sent("Fill in the OAuth2 issuer, client and audience first.")
                })?;
                oauth_token(o).await.map(Some).map_err(|e| {
                    failure(
                        plain_error(
                            "auth",
                            "auth",
                            &format!("the OAuth2 issuer gave no token: {e}"),
                            vec![
                                "Check the Issuer URL, Client ID, Client secret and Audience."
                                    .into(),
                            ],
                        ),
                        Value::Null,
                        0,
                    )
                })
            }
            _ => Ok(None),
        }
    }

    fn client(&self) -> Result<reqwest::Client, Value> {
        http_client(&self.tls).map_err(|e| not_sent(&e))
    }
}

fn http_client(tls: &Tls) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder();
    if let Some(path) = tls.ca() {
        let pem =
            std::fs::read(path).map_err(|e| format!("the CA file {path} cannot be read ({e})"))?;
        let cert = reqwest::Certificate::from_pem(&pem)
            .map_err(|e| format!("the CA file {path} is not a PEM certificate ({e})"))?;
        b = b.add_root_certificate(cert);
    }
    if tls.allow_insecure {
        b = b.danger_accept_invalid_certs(true);
    }
    b.build().map_err(|e| e.to_string())
}

/// OAuth2 tokens got for admin calls, by issuer, client, secret and audience, until shortly before
/// they expire: memory only.
/// An OAuth2 client (issuer, id, secret, audience) and its token with when to stop using it.
type OAuthKey = (String, String, String, String);
type OAuthCache = std::sync::Mutex<HashMap<OAuthKey, (String, std::time::Instant)>>;
static OAUTH_TOKENS: once_cell::sync::Lazy<OAuthCache> =
    once_cell::sync::Lazy::new(Default::default);

/// A token for the admin API through the client-credentials grant, as the broker connection
/// gets one: the issuer's token endpoint from its discovery document, then the client's id and
/// secret and the audience.
async fn oauth_token(o: &OAuthCfg) -> Result<String, String> {
    let key = (
        o.issuer_url.trim().to_string(),
        o.client_id.clone(),
        o.client_secret.clone(),
        o.audience.clone(),
    );
    if let Some((t, until)) = OAUTH_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
    {
        if std::time::Instant::now() < *until {
            return Ok(t.clone());
        }
    }
    let client = reqwest::Client::new();
    let issuer = o.issuer_url.trim().trim_end_matches('/');
    if issuer.is_empty() {
        return Err("the Issuer URL is empty".into());
    }
    let discovery = format!("{issuer}/.well-known/openid-configuration");
    let doc: Value = client
        .get(&discovery)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("{discovery}: {}", describe(&e.without_url())))?
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| format!("{discovery} did not answer with a discovery document"))?;
    let endpoint = doc["token_endpoint"]
        .as_str()
        .ok_or_else(|| format!("{discovery} names no token_endpoint"))?;
    let mut form = vec![
        ("grant_type", "client_credentials"),
        ("client_id", o.client_id.as_str()),
        ("client_secret", o.client_secret.as_str()),
    ];
    if !o.audience.trim().is_empty() {
        form.push(("audience", o.audience.trim()));
    }
    let resp = client
        .post(endpoint)
        .timeout(TIMEOUT)
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("{endpoint}: {}", describe(&e.without_url())))?;
    let status = resp.status().as_u16();
    let body: Value = resp
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null);
    let Some(token) = body["access_token"].as_str() else {
        let said = body["error_description"]
            .as_str()
            .or(body["error"].as_str())
            .unwrap_or("no access_token in the answer");
        return Err(format!(
            "HTTP {status} from the token endpoint: {}",
            snip(said, 200)
        ));
    };
    // a minute early, so a call never goes out with one about to expire
    let life = body["expires_in"]
        .as_u64()
        .unwrap_or(300)
        .saturating_sub(60)
        .max(10);
    OAUTH_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            key,
            (
                token.to_string(),
                std::time::Instant::now() + Duration::from_secs(life),
            ),
        );
    Ok(token.to_string())
}

/// A 2xx answer from the admin API: its body, its headers and the record of the call.
struct AdminReply {
    body: Vec<u8>,
    headers: HashMap<String, String>,
    log: Value,
}

/// One admin API call. A transport error, a non-2xx status or a cut-off body comes back as the
/// failure shape, with the record of the call.
async fn admin_call(
    client: &reqwest::Client,
    conn: &AdminConn,
    bearer: Option<&str>,
    path: &str,
    method: reqwest::Method,
) -> Result<AdminReply, Value> {
    // every admin route comes through here, so this one check covers them all
    if conn.admin_url.trim().is_empty() {
        return Err(not_sent(
            "Set the Admin URL first (usually http://host:8080).",
        ));
    }
    let url = format!("{}{}", base_of(&conn.admin_url), path);
    let attempt = Attempt::start(
        method.as_str(),
        &redact_url(&url),
        logged_headers(bearer),
        Value::Null,
        0,
    );
    let timeout_ms = TIMEOUT.as_millis() as u64;
    let mut req = client.request(method, &url).timeout(TIMEOUT);
    if let Some(t) = bearer.filter(|t| !t.is_empty()) {
        req = req.bearer_auth(t);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let timed_out = e.is_timeout();
            let stage = if timed_out { "timeout" } else { "network" };
            let (error, log) = attempt
                .failed(stage, &e.without_url(), timed_out, timeout_ms)
                .await;
            return Err(failure(error, log, attempt.elapsed_ms()));
        }
    };
    let status = resp.status().as_u16();
    let headers: HashMap<String, String> = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), header_text(v.as_bytes())))
        .collect();
    let body = match resp.bytes().await {
        Ok(b) => b.to_vec(),
        Err(e) => {
            let timed_out = e.is_timeout();
            let (error, log) = attempt
                .failed("body", &e.without_url(), timed_out, timeout_ms)
                .await;
            return Err(failure(error, log, attempt.elapsed_ms()));
        }
    };
    let text = String::from_utf8_lossy(&body);
    let shown =
        serde_json::from_slice::<Value>(&body).unwrap_or_else(|_| Value::String(snip(&text, 4000)));
    let log = attempt.succeeded(Reply {
        status,
        headers: &headers,
        trailers: None,
        body: shown,
        bytes: body.len(),
    });
    if !(200..300).contains(&status) {
        let message = format!("HTTP {status}: {}", admin_reason(&text));
        let error = plain_error(
            "http",
            "http",
            &message,
            http_hints(status, &conn.auth_type),
        );
        return Err(failure(error, log, attempt.elapsed_ms()));
    }
    Ok(AdminReply { body, headers, log })
}

/// One signed-in client for several admin calls: the OAuth2 token is got once.
struct Admin {
    conn: AdminConn,
    client: reqwest::Client,
    bearer: Option<String>,
}

impl Admin {
    async fn new(conn: &AdminConn) -> Result<Self, Value> {
        if conn.admin_url.trim().is_empty() {
            return Err(not_sent(
                "Set the Admin URL first (usually http://host:8080).",
            ));
        }
        Ok(Admin {
            client: conn.client()?,
            bearer: conn.bearer().await?,
            conn: conn.clone(),
        })
    }

    async fn call(&self, path: &str, method: reqwest::Method) -> Result<AdminReply, Value> {
        admin_call(
            &self.client,
            &self.conn,
            self.bearer.as_deref(),
            path,
            method,
        )
        .await
    }

    /// A GET whose answer is JSON: `(json, log)`.
    async fn get(&self, path: &str) -> Result<(Value, Value), Value> {
        let r = self.call(path, reqwest::Method::GET).await?;
        match serde_json::from_slice::<Value>(&r.body) {
            Ok(v) => Ok((v, r.log)),
            Err(e) => {
                let message = format!(
                    "the admin API answered, but not with JSON: {}",
                    describe(&e)
                );
                let dur = r.log["durationMs"].as_u64().unwrap_or(0) as u128;
                Err(failure(
                    plain_error("decode", "body", &message, vec!["Check that the Admin URL points at the Pulsar admin API (usually http://host:8080), not at a web page.".into()]),
                    r.log,
                    dur,
                ))
            }
        }
    }

    /// How many partitions `topic` has: 0 for one that is not partitioned.
    async fn partitions(&self, topic: &str) -> Result<u32, Value> {
        let (v, _) = self
            .get(&format!("/admin/v2/{}/partitions", topic_path(topic)))
            .await?;
        Ok(v["partitions"].as_u64().unwrap_or(0) as u32)
    }

    /// The topics of a namespace as a person names them: persistent and non-persistent, a
    /// partitioned topic once by its own name (not as its `-partition-N` parts). The partitioned
    /// ones are also listed apart.
    async fn topics(
        &self,
        tenant: &str,
        namespace: &str,
    ) -> Result<(Vec<String>, Vec<String>, Value), Value> {
        let mut plain = Vec::new();
        let mut partitioned = Vec::new();
        let mut log = Value::Null;
        for kind in ["persistent", "non-persistent"] {
            let base = format!(
                "/admin/v2/{kind}/{}/{}",
                urlencode(tenant),
                urlencode(namespace)
            );
            let (v, l) = self.get(&base).await?;
            plain.extend(string_list(&v, |s| s.to_string()));
            let (v, _) = self.get(&format!("{base}/partitioned")).await?;
            partitioned.extend(string_list(&v, |s| s.to_string()));
            if kind == "persistent" {
                log = l;
            }
        }
        Ok((merge_topics(plain, &partitioned), partitioned, log))
    }
}

/// A namespace's topics with each partitioned one once: its `-partition-N` parts folded into it.
fn merge_topics(plain: Vec<String>, partitioned: &[String]) -> Vec<String> {
    let part_of = |t: &str| {
        t.rsplit_once("-partition-")
            .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map(|(parent, _)| parent.to_string())
    };
    let mut out: Vec<String> = plain
        .into_iter()
        .filter(|t| part_of(t).is_none_or(|p| !partitioned.contains(&p)))
        .chain(partitioned.iter().cloned())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A sorted list of the strings in `v`, each passed through `f`.
fn string_list(v: &Value, f: impl Fn(&str) -> String) -> Vec<String> {
    let mut list: Vec<String> = v
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).map(&f).collect())
        .unwrap_or_default();
    list.sort();
    list
}

#[derive(Deserialize)]
struct TenantsReq {
    #[serde(flatten)]
    conn: AdminConn,
}

async fn tenants(Json(b): Json<TenantsReq>) -> Json<Value> {
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    match admin.get("/admin/v2/tenants").await {
        Ok((v, log)) => {
            Json(json!({ "ok": true, "tenants": string_list(&v, |s| s.to_string()), "log": log }))
        }
        Err(f) => Json(f),
    }
}

#[derive(Deserialize)]
struct NamespacesReq {
    #[serde(flatten)]
    conn: AdminConn,
    tenant: Option<String>,
}

async fn namespaces(Json(b): Json<NamespacesReq>) -> Json<Value> {
    let tenant = b.tenant.unwrap_or_else(|| "public".into());
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    match admin
        .get(&format!("/admin/v2/namespaces/{}", urlencode(&tenant)))
        .await
    {
        Ok((v, log)) => {
            let list = string_list(&v, |s| s.rsplit('/').next().unwrap_or(s).to_string());
            Json(json!({ "ok": true, "namespaces": list, "log": log }))
        }
        Err(f) => Json(f),
    }
}

#[derive(Deserialize)]
struct TopicsReq {
    #[serde(flatten)]
    conn: AdminConn,
    tenant: Option<String>,
    namespace: Option<String>,
}

async fn topics(Json(b): Json<TopicsReq>) -> Json<Value> {
    let tenant = b.tenant.unwrap_or_else(|| "public".into());
    let namespace = b.namespace.unwrap_or_else(|| "default".into());
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    match admin.topics(&tenant, &namespace).await {
        Ok((list, partitioned, log)) => {
            Json(json!({ "ok": true, "topics": list, "partitioned": partitioned, "log": log }))
        }
        Err(f) => Json(f),
    }
}

#[derive(Deserialize)]
struct SubsReq {
    #[serde(flatten)]
    conn: AdminConn,
    #[serde(default)]
    topic: String,
}

/// A topic's stats: for a partitioned one, its parts' added together (the subscriptions with
/// their backlog summed), and how many parts it has.
async fn topic_stats(admin: &Admin, topic: &str) -> Result<(Value, Value, u32), Value> {
    let n = admin.partitions(topic).await?;
    let which = if n > 0 { "partitioned-stats" } else { "stats" };
    let (v, log) = admin
        .get(&format!("/admin/v2/{}/{which}", topic_path(topic)))
        .await?;
    Ok((v, log, n))
}

async fn subs(Json(b): Json<SubsReq>) -> Json<Value> {
    if let Some(f) = need_topic(&b.topic) {
        return Json(f);
    }
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    let (stats, log, partitions) = match topic_stats(&admin, &b.topic).await {
        Ok(x) => x,
        Err(f) => return Json(f),
    };
    let mut out: Vec<Value> = Vec::new();
    if let Some(map) = stats.get("subscriptions").and_then(|s| s.as_object()) {
        for (name, s) in map {
            let backlog = s.get("msgBacklog").and_then(|x| x.as_i64()).unwrap_or(0);
            let consumers = s
                .get("consumers")
                .and_then(|x| x.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let rate = s.get("msgRateOut").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let rate = (rate * 10.0).round() / 10.0;
            out.push(json!({
                "name": name,
                "type": s.get("type").and_then(|x| x.as_str()).unwrap_or(""),
                "backlog": backlog,
                "consumers": consumers,
                "msgRateOut": rate,
                "lastConsumedTimestamp": s.get("lastConsumedTimestamp").and_then(|x| x.as_i64()).unwrap_or(0),
            }));
        }
    }
    Json(json!({ "ok": true, "subs": out, "partitions": partitions, "log": log }))
}

#[derive(Deserialize)]
struct SubActionReq {
    #[serde(flatten)]
    conn: AdminConn,
    #[serde(default)]
    topic: String,
    #[serde(default)]
    sub: String,
}

async fn sub_mutate(b: SubActionReq, path: String, method: reqwest::Method) -> Json<Value> {
    if let Some(f) = need_topic(&b.topic) {
        return Json(f);
    }
    if b.sub.trim().is_empty() {
        return Json(not_sent("Name the subscription first."));
    }
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    match admin.call(&path, method).await {
        Ok(r) => Json(json!({ "ok": true, "log": r.log })),
        Err(f) => Json(f),
    }
}

async fn sub_skip(Json(b): Json<SubActionReq>) -> Json<Value> {
    let path = format!(
        "/admin/v2/{}/subscription/{}/skip_all",
        topic_path(&b.topic),
        urlencode(&b.sub)
    );
    sub_mutate(b, path, reqwest::Method::POST).await
}

async fn sub_delete(Json(b): Json<SubActionReq>) -> Json<Value> {
    let path = format!(
        "/admin/v2/{}/subscription/{}",
        topic_path(&b.topic),
        urlencode(&b.sub)
    );
    sub_mutate(b, path, reqwest::Method::DELETE).await
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[derive(Deserialize)]
struct PeekReq {
    #[serde(flatten)]
    conn: AdminConn,
    #[serde(default)]
    topic: String,
    position: Option<String>,
    count: Option<Value>,
}

/// The messages a batch entry holds: each a single-message header (its key, properties, event
/// time, size) and its payload. `n` messages are expected.
fn split_batch(
    body: &[u8],
    n: usize,
) -> Result<Vec<(pulsar::message::proto::SingleMessageMetadata, Vec<u8>)>, String> {
    use prost::Message as _;
    let mut out = Vec::with_capacity(n.min(1000));
    let mut at = 0usize;
    for i in 0..n {
        let size_bytes: [u8; 4] = body
            .get(at..at + 4)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| format!("message {} of {n}: cut short", i + 1))?;
        let size = u32::from_be_bytes(size_bytes) as usize;
        at += 4;
        let meta_bytes = body
            .get(at..at + size)
            .ok_or_else(|| format!("message {} of {n}: its header is cut short", i + 1))?;
        let meta = pulsar::message::proto::SingleMessageMetadata::decode(meta_bytes)
            .map_err(|e| format!("message {} of {n}: {e}", i + 1))?;
        at += size;
        let len = meta.payload_size.max(0) as usize;
        let payload = body
            .get(at..at + len)
            .ok_or_else(|| format!("message {} of {n}: its payload is cut short", i + 1))?
            .to_vec();
        at += len;
        out.push((meta, payload));
    }
    Ok(out)
}

/// One entry as the admin API's examinemessage hands it back: the payload in the body, the rest in
/// `X-Pulsar-*` headers (names arrive lower-cased). A batch entry is split into its messages, each
/// with its own key and properties; one that cannot be split stays whole, and says why.
fn peek_entry(pos: i64, headers: &HashMap<String, String>, body: &[u8]) -> Vec<Value> {
    let h = |k: &str| headers.get(k).cloned();
    let mut props = serde_json::Map::new();
    // the admin API sends them as one JSON object in `X-Pulsar-PROPERTY` (older brokers: plural)
    for name in ["x-pulsar-property", "x-pulsar-properties"] {
        if let Some(Value::Object(m)) = h(name).and_then(|s| serde_json::from_str(&s).ok()) {
            props.extend(m);
        }
    }
    for (k, v) in headers {
        if let Some(name) = k.strip_prefix("x-pulsar-property-") {
            props.insert(name.to_string(), Value::String(v.clone()));
        }
    }
    let batch: Option<usize> = h("x-pulsar-num-batch-message").and_then(|n| n.trim().parse().ok());
    let one = |payload: &[u8], note: Option<String>| {
        let mut view = bytes_view(Some(payload));
        if let Some(n) = note {
            let before = view["note"]
                .as_str()
                .map(|b| format!(" {b}"))
                .unwrap_or_default();
            view["note"] = json!(format!("{n}.{before}"));
        }
        json!({
            "pos": pos,
            "payload": view["text"],
            "payloadEncoding": view["encoding"],
            "payloadNote": view.get("note"),
            "messageId": h("x-pulsar-message-id"),
            "publishTime": h("x-pulsar-publish-time"),
            "eventTime": h("x-pulsar-event-time"),
            "key": h("x-pulsar-partition-key"),
            "batchSize": batch,
            "properties": props,
        })
    };
    let Some(n) = batch.filter(|n| *n >= 1) else {
        return vec![one(body, None)];
    };
    match split_batch(body, n) {
        Ok(msgs) => msgs
            .into_iter()
            .enumerate()
            .map(|(i, (meta, payload))| {
                let view = bytes_view(Some(&payload));
                let props: serde_json::Map<String, Value> = meta
                    .properties
                    .iter()
                    .map(|kv| (kv.key.clone(), Value::String(kv.value.clone())))
                    .collect();
                json!({
                    "pos": pos,
                    "batchIndex": i,
                    "payload": view["text"],
                    "payloadEncoding": view["encoding"],
                    "payloadNote": view.get("note"),
                    "messageId": h("x-pulsar-message-id").map(|id| format!("{id} #{i}")),
                    "publishTime": h("x-pulsar-publish-time"),
                    "eventTime": meta.event_time.filter(|t| *t > 0),
                    "key": meta.partition_key,
                    "batchSize": n,
                    "properties": props,
                })
            })
            .collect(),
        Err(e) => {
            let codec = h("x-pulsar-compression")
                .filter(|c| !c.eq_ignore_ascii_case("none"))
                .map(|c| format!(", compressed with {c}"))
                .unwrap_or_default();
            vec![one(
                body,
                Some(format!(
                    "a batch of {n} shown raw{codec}: it could not be split ({e})"
                )),
            )]
        }
    }
}

/// Whether `m` was already read: past the last message examinemessage keeps answering with the
/// last one, so a repeated id is the end of the topic.
fn repeats(read: &[Value], m: &Value) -> bool {
    m["messageId"]
        .as_str()
        .is_some_and(|id| read.iter().any(|r| r["messageId"].as_str() == Some(id)))
}

/// Why a peek ended before `wanted` messages, once `got` were read: a failure that is not the end
/// of the topic.
fn stopped_early(got: usize, wanted: i64, failed_pos: i64, error: &str) -> String {
    format!("Stopped after {got} of {wanted}: message #{failed_pos} could not be read ({error}).")
}

/// A header value as text: UTF-8 when it is, otherwise Latin-1, the charset the broker's HTTP
/// server writes (so one byte outside ASCII does not lose the whole header).
fn header_text(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// Whether an examinemessage refusal at `position` (1 is the first message from the start asked
/// for) means it is past the retained messages: 412 when the topic holds none, and BookKeeper's
/// "Incorrect parameter input error code: -14" when it holds fewer than the position asked for,
/// which can only be past a first message. Any other ledger failure (a fenced ledger, too few
/// bookies) is a real error, not the end.
fn past_the_end(status: Option<u64>, error: &str, position: i64) -> bool {
    match status {
        Some(412) => true,
        Some(500) if position > 1 => {
            let e = error.to_ascii_lowercase();
            e.contains("error code: -14") || e.contains("incorrect parameter input")
        }
        _ => false,
    }
}

/// The note a peek adds when a property value it shows may have lost characters: the admin API
/// hands a message's properties over in an HTTP header, and the broker writes every character
/// outside Latin-1 there as a space (a batch's properties come in its body, exactly). Only when a
/// value has spaces text seldom has: at its start or end, or two in a row (a Chinese word is a
/// space per character), so `hello world` adds no note. A single such character between two
/// others reads as an ordinary space and is not told.
fn header_properties_note(messages: &[Value]) -> Option<String> {
    let odd = |s: &str| s.starts_with(' ') || s.ends_with(' ') || s.contains("  ");
    let suspect = messages.iter().any(|m| {
        m.get("batchIndex").is_none()
            && m["properties"]
                .as_object()
                .is_some_and(|p| p.values().any(|v| v.as_str().is_some_and(odd)))
    });
    suspect.then(|| {
        "A peek reads properties from the admin API's HTTP headers, where the broker turns characters outside Latin-1 (Chinese, emoji) into spaces: Consume shows them exactly.".to_string()
    })
}

/// A peek's note: what it found when that was fewer than asked, then any caveat about its
/// properties.
fn peek_note(fewer: Option<String>, messages: &[Value]) -> Option<String> {
    let parts: Vec<String> = fewer
        .into_iter()
        .chain(header_properties_note(messages))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// What a peek that found fewer messages than asked says: all there are, shown.
fn fewer_than_asked(got: usize, wanted: i64, position: &str, partitions: u32) -> String {
    let across = if partitions > 0 {
        format!(" across its {partitions} partitions")
    } else {
        String::new()
    };
    let held = match got {
        0 => "No messages are retained".to_string(),
        1 => "Only 1 message is retained".to_string(),
        n => format!("Only {n} messages are retained"),
    };
    format!("{held}{across}, fewer than the {wanted} asked: every one from the {position} end is shown.")
}

/// An admin API refusal as a person reads it: the `reason` of its JSON body, and of a Java
/// exception only its message, not the stack trace the broker puts in.
fn admin_reason(text: &str) -> String {
    let reason = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v["reason"].as_str().map(str::to_string))
        .unwrap_or_else(|| text.to_string());
    if let Some(line) = reason
        .lines()
        .find_map(|l| l.trim().strip_prefix("Message:"))
    {
        return line.trim().to_string();
    }
    let first = reason
        .split("Stacktrace:")
        .next()
        .unwrap_or("")
        .trim()
        .trim_start_matches("--- An unexpected error occurred in the server ---")
        .trim();
    snip(first, 300)
}

/// The most partitions of a partitioned topic one peek reads.
const PEEK_PARTITIONS_MAX: u32 = 32;

/// What one topic (or one part of a partitioned one) gave a peek: its messages, a warning when a
/// failure (not the end of the topic) stopped it early, and the record of its last call.
struct Peeked {
    messages: Vec<Value>,
    warning: Option<String>,
    log: Value,
}

/// Up to `n` messages of one (non-partitioned, or one part of a partitioned) topic from
/// `position`: entries are read one by one and split into their messages (a batch entry holds
/// several) until `n` are in hand. Reaching the end of what the topic retains is not an error: it
/// holds fewer than `n`.
async fn peek_one(admin: &Admin, topic: &str, position: &str, n: i64) -> Result<Peeked, Value> {
    let mut messages: Vec<Value> = Vec::new();
    let mut warning: Option<String> = None;
    let mut log = Value::Null;
    let wanted = n.max(0) as usize;
    // every entry holds at least one message, so `n` entries are always enough
    for i in 1..=n {
        if messages.len() >= wanted {
            break;
        }
        let path = format!(
            "/admin/v2/{}/examinemessage?initialPosition={}&messagePosition={}",
            topic_path(topic),
            urlencode(position),
            i
        );
        match admin.call(&path, reqwest::Method::GET).await {
            Ok(r) => {
                let ms = peek_entry(i, &r.headers, &r.body);
                if ms.first().is_some_and(|m| repeats(&messages, m)) {
                    break;
                }
                messages.extend(ms);
                log = r.log;
            }
            Err(f) => {
                let error = f["error"].as_str().unwrap_or("");
                let end = past_the_end(f["log"]["response"]["status"].as_u64(), error, i);
                if messages.is_empty() && !end {
                    return Err(f);
                }
                // the end of the topic keeps the record of the last message read: the refusal
                // that marks it (a broker stack trace) explains nothing
                if !end {
                    warning = Some(stopped_early(messages.len(), n, i, error));
                    log = f["log"].clone();
                }
                break;
            }
        }
    }
    messages.truncate(wanted);
    Ok(Peeked {
        messages,
        warning,
        log,
    })
}

/// A partitioned topic's peek put together from each part's: the newest (or, from `earliest`,
/// oldest) `n` messages of them all, tagged with their partition. A part that does not exist yet
/// (404: no producer has written to it) holds nothing; any other failure of a part, or one that
/// stopped early, is a warning, and then no note claims every retained message is shown.
fn merge_parts(
    got: Vec<(u32, Result<Peeked, Value>)>,
    n: i64,
    position: &str,
    parts: u32,
    read: u32,
) -> (Vec<Value>, Option<String>, Option<String>, Value) {
    let mut all: Vec<Value> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut log = Value::Null;
    for (i, got) in got {
        match got {
            Ok(p) => {
                all.extend(p.messages.into_iter().map(|mut m| {
                    m["partition"] = json!(i);
                    m
                }));
                if let Some(w) = p.warning {
                    warnings.push(format!("partition {i}: {w}"));
                }
                log = p.log;
            }
            Err(f) if f["log"]["response"]["status"].as_u64() == Some(404) => {}
            Err(f) => warnings.push(format!(
                "partition {i}: {}",
                f["error"].as_str().unwrap_or("could not be read")
            )),
        }
    }
    let newest_first = position != "earliest";
    all.sort_by(|a, b| {
        let t = |m: &Value| m["publishTime"].as_str().unwrap_or("").to_string();
        if newest_first {
            t(b).cmp(&t(a))
        } else {
            t(a).cmp(&t(b))
        }
    });
    let found = all.len();
    all.truncate(n.max(0) as usize);
    if parts > read {
        warnings.push(format!(
            "only the first {read} of its {parts} partitions were read"
        ));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
    let fewer = (warning.is_none() && (found as i64) < n)
        .then(|| fewer_than_asked(found, n, position, parts));
    let note = peek_note(fewer, &all);
    (all, warning, note, log)
}

async fn peek(Json(b): Json<PeekReq>) -> Json<Value> {
    if let Some(f) = need_topic(&b.topic) {
        return Json(f);
    }
    let position = b.position.unwrap_or_else(|| "latest".into());
    let count = b
        .count
        .as_ref()
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(5);
    let n = count.clamp(1, 20);
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    let parts = match admin.partitions(&b.topic).await {
        Ok(p) => p,
        Err(f) => return Json(f),
    };
    if parts == 0 {
        return match peek_one(&admin, &b.topic, &position, n).await {
            Ok(p) => {
                // fewer than asked is what the topic holds, not a failure: a note, not a warning
                let fewer = (p.warning.is_none() && (p.messages.len() as i64) < n)
                    .then(|| fewer_than_asked(p.messages.len(), n, &position, 0));
                let note = peek_note(fewer, &p.messages);
                Json(
                    json!({ "ok": true, "messages": p.messages, "warning": p.warning, "note": note, "position": position, "log": p.log }),
                )
            }
            Err(f) => Json(f),
        };
    }
    // a partitioned topic: each part read on its own, the newest (or oldest) `n` of them all kept
    let read = parts.min(PEEK_PARTITIONS_MAX);
    let topic = b.topic.trim().to_string();
    let looks = (0..read).map(|i| {
        let part = format!("{topic}-partition-{i}");
        let (admin, position) = (&admin, position.as_str());
        async move { (i, peek_one(admin, &part, position, n).await) }
    });
    let got = futures_util::future::join_all(looks).await;
    let (all, warning, note, log) = merge_parts(got, n, &position, parts, read);
    Json(
        json!({ "ok": true, "messages": all, "warning": warning, "note": note, "position": position, "partitions": parts, "log": log }),
    )
}

#[derive(Deserialize)]
struct StatsReq {
    #[serde(flatten)]
    conn: AdminConn,
    #[serde(default)]
    topic: String,
}

async fn stats(Json(b): Json<StatsReq>) -> Json<Value> {
    if let Some(f) = need_topic(&b.topic) {
        return Json(f);
    }
    let admin = match Admin::new(&b.conn).await {
        Ok(a) => a,
        Err(f) => return Json(f),
    };
    match topic_stats(&admin, &b.topic).await {
        Ok((stats, log, partitions)) => {
            Json(json!({ "ok": true, "stats": stats, "partitions": partitions, "log": log }))
        }
        Err(f) => Json(f),
    }
}

#[derive(Deserialize, Clone)]
struct OAuthCfg {
    #[serde(rename = "issuerUrl", default)]
    issuer_url: String,
    #[serde(rename = "clientId", default)]
    client_id: String,
    #[serde(rename = "clientSecret", default)]
    client_secret: String,
    #[serde(default)]
    audience: String,
}

#[derive(Deserialize, Clone)]
struct ConnConfig {
    #[serde(rename = "serviceUrl")]
    service_url: String,
    #[serde(rename = "authType")]
    auth_type: String,
    token: Option<String>,
    oauth: Option<OAuthCfg>,
    #[serde(flatten)]
    tls: Tls,
}

/// The OAuth2 client-credentials document as a `data:` URL, so the secret never touches the disk.
fn oauth_credentials_url(client_id: &str, client_secret: &str, issuer_url: &str) -> String {
    let creds = json!({
        "type": "client_credentials",
        "issuer_url": issuer_url,
        "client_id": client_id,
        "client_secret": client_secret,
    });
    format!(
        "data:application/json;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(creds.to_string())
    )
}

/// A connected client, or where it stopped (`connect` or `timeout`) and the cause chain of why.
/// Why a service URL cannot be a broker's, before anything is sent: the client would only say
/// "error looking up URL".
fn service_url_problem(url: &str) -> Option<String> {
    let u = url.trim();
    if u.is_empty() {
        return Some("Enter the service URL first, e.g. pulsar://localhost:6650.".into());
    }
    let Some((scheme, rest)) = u.split_once("://") else {
        return Some(format!("\"{u}\" is not a service URL: it starts with pulsar:// or pulsar+ssl://, e.g. pulsar://localhost:6650."));
    };
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "pulsar" | "pulsar+ssl"
    ) {
        return Some(format!("A service URL starts with pulsar:// or pulsar+ssl://, not {scheme}://. The admin API's http:// address goes in Admin URL."));
    }
    if broker_targets(rest, 6650).is_empty() {
        return Some(format!("\"{u}\" names no host it can read: use pulsar://host:6650 (several: pulsar://a:6650,b:6650)."));
    }
    None
}

/// Whether a failure stopped before anything went out (a bad URL, an unreadable CA file).
fn not_sent_stage(stage: &str) -> bool {
    stage == "config"
}

async fn build_client(
    conn: &ConnConfig,
) -> Result<Pulsar<TokioExecutor>, (&'static str, Vec<String>)> {
    if let Some(why) = service_url_problem(&conn.service_url) {
        return Err(("config", vec![why]));
    }
    let default_port = if conn
        .service_url
        .trim()
        .to_ascii_lowercase()
        .starts_with("pulsar+ssl")
    {
        6651
    } else {
        6650
    };
    let targets = broker_targets(&conn.service_url, default_port);
    let mut builder = Pulsar::builder(conn.service_url.trim().to_string(), TokioExecutor);
    match conn.auth_type.as_str() {
        "token" => {
            if let Some(t) = conn.token.clone().filter(|s| !s.is_empty()) {
                builder = builder.with_auth(Authentication {
                    name: "token".to_string(),
                    data: t.into_bytes(),
                });
            }
        }
        "oauth2" => {
            if let Some(o) = conn.oauth.clone() {
                use pulsar::authentication::oauth2::{OAuth2Authentication, OAuth2Params};
                let credentials_url =
                    oauth_credentials_url(&o.client_id, &o.client_secret, &o.issuer_url);
                builder = builder.with_auth_provider(OAuth2Authentication::client_credentials(
                    OAuth2Params {
                        issuer_url: o.issuer_url,
                        credentials_url,
                        audience: Some(o.audience),
                        scope: None,
                    },
                ));
            }
        }
        _ => {}
    }
    if let Some(path) = conn.tls.ca() {
        builder = builder.with_certificate_chain_file(path).map_err(|e| {
            (
                "config",
                vec![format!("the CA file {path} cannot be read ({e})")],
            )
        })?;
    }
    if conn.tls.allow_insecure {
        builder = builder
            .with_allow_insecure_connection(true)
            .with_tls_hostname_verification_enabled(false);
    }
    // a refused port is said at once: the client would retry it until the timeout
    match tokio::time::timeout(CONNECT_TIMEOUT, unless_refused(targets, builder.build())).await {
        Ok(Ok(Ok(client))) => Ok(client),
        Ok(Ok(Err(e))) => Err(("connect", chain(&e))),
        Ok(Err(refused)) => Err(("connect", refused)),
        Err(_) => Err(("timeout", vec![connect_timed_out("the broker")])),
    }
}

/// Why a connect step gave up: nothing answered within [`CONNECT_TIMEOUT`].
fn connect_timed_out(what: &str) -> String {
    format!(
        "no answer from {what} within {} s",
        CONNECT_TIMEOUT.as_secs()
    )
}

#[derive(Deserialize)]
struct ProduceReq {
    conn: ConnConfig,
    topic: String,
    payload: String,
    /// the payload is the base64 of the bytes to send (binary data)
    #[serde(rename = "payloadBase64", default)]
    payload_base64: bool,
    properties: Option<HashMap<String, String>>,
    key: Option<String>,
    #[serde(rename = "deliverAfterMs")]
    deliver_after_ms: Option<i64>,
}

/// A message id in every form a person may need: the parts, and the `ledger:entry:partition`
/// (`:batchIndex` for a message inside a batch) string other Pulsar tools print and accept.
fn message_id_json(ledger: u64, entry: u64, partition: Option<i32>, batch: Option<i32>) -> Value {
    let p = partition.unwrap_or(-1);
    let batch = batch.filter(|b| *b >= 0);
    let id = match batch {
        Some(b) => format!("{ledger}:{entry}:{p}:{b}"),
        None => format!("{ledger}:{entry}:{p}"),
    };
    json!({ "id": id, "ledgerId": ledger, "entryId": entry, "partition": p, "batchIndex": batch })
}

/// Connect, create a producer, send `msg` and wait for the receipt: the message id, or where it
/// stopped and why.
async fn send_one(
    conn: &ConnConfig,
    topic: &str,
    msg: producer::Message,
) -> Result<Value, (&'static str, Vec<String>)> {
    let client = build_client(conn).await?;
    let mut producer = client
        .producer()
        .with_topic(topic)
        .build()
        .await
        .map_err(|e| ("producer", chain(&e)))?;
    let result = async {
        let fut = producer
            .send_non_blocking(msg)
            .await
            .map_err(|e| chain(&e))?;
        fut.await.map_err(|e| chain(&e))
    }
    .await;
    let _ = producer.close().await;
    let receipt = result.map_err(|c| ("send", c))?;
    Ok(match receipt.message_id {
        Some(m) => message_id_json(m.ledger_id, m.entry_id, m.partition, m.batch_index),
        None => Value::Null,
    })
}

async fn produce(Json(b): Json<ProduceReq>) -> Json<Value> {
    // the key goes out exactly as typed; only an empty one means "no key"
    let key = b.key.filter(|s| !s.is_empty());
    let properties = b.properties.unwrap_or_default();
    let deliver_at_time = match b.deliver_after_ms {
        Some(ms) if ms > 0 => Some(chrono::Utc::now().timestamp_millis() + ms),
        _ => None,
    };
    let topic = b.topic.trim().to_string();
    let attempt = Attempt::start(
        "PRODUCE (Pulsar)",
        &redact_url(&b.conn.service_url),
        HashMap::new(),
        json!({
            "topic": topic,
            "auth": b.conn.auth_type,
            "key": key,
            "properties": properties,
            "deliverAtTime": deliver_at_time,
            "payload": b.payload,
            "payloadBase64": b.payload_base64,
        }),
        b.payload.len(),
    );
    let payload = if b.payload_base64 {
        match base64::engine::general_purpose::STANDARD.decode(b.payload.trim()) {
            Ok(p) => p,
            Err(e) => {
                let (error, log) =
                    attempt.not_sent("config", &format!("the payload is not base64 ({e})"));
                return Json(failure(error, log, 0));
            }
        }
    } else {
        b.payload.into_bytes()
    };
    let msg = producer::Message {
        payload,
        properties,
        partition_key: key,
        deliver_at_time,
        ..Default::default()
    };
    let timeout_ms = PRODUCE_TIMEOUT.as_millis() as u64;
    match tokio::time::timeout(PRODUCE_TIMEOUT, send_one(&b.conn, &topic, msg)).await {
        Ok(Ok(id)) => {
            let body = json!({ "messageId": id });
            let bytes = body.to_string().len();
            let log = attempt.succeeded(Reply {
                status: 0,
                headers: &HashMap::new(),
                trailers: None,
                body,
                bytes,
            });
            Json(json!({
                "ok": true,
                "messageId": id["id"],
                "id": id,
                "durationMs": attempt.elapsed_ms(),
                "log": log,
            }))
        }
        Ok(Err((stage, chain))) if not_sent_stage(stage) => {
            let (error, log) = attempt.not_sent(stage, &chain.join(": "));
            Json(failure(error, log, attempt.elapsed_ms()))
        }
        Ok(Err((stage, chain))) => {
            // the connect step has its own, shorter limit
            let timed_out = stage == "timeout";
            let limit = if timed_out {
                CONNECT_TIMEOUT.as_millis() as u64
            } else {
                timeout_ms
            };
            let (error, log) = attempt.failed_with(stage, chain, timed_out, limit).await;
            Json(failure(error, log, attempt.elapsed_ms()))
        }
        Err(_) => {
            let chain = vec![format!("no receipt within {timeout_ms} ms")];
            let (error, log) = attempt
                .failed_with("timeout", chain, true, timeout_ms)
                .await;
            Json(failure(error, log, attempt.elapsed_ms()))
        }
    }
}

#[derive(Deserialize)]
struct ConsumeQuery {
    /// the ticket `/consume-open` gave for these settings
    id: Option<String>,
}

#[derive(Deserialize)]
struct ConsumeParams {
    conn: ConnConfig,
    #[serde(default)]
    topic: String,
    #[serde(default)]
    subscription: String,
    #[serde(rename = "type", default)]
    sub_type: String,
    #[serde(default)]
    position: String,
    /// the person agreed to join the existing subscription they named
    #[serde(rename = "confirmJoin", default)]
    confirm_join: bool,
    /// decode payloads as a Protobuf message
    #[serde(default)]
    proto: ProtoAsk,
}

/// The subscription a consumer uses. A blank name gets a fresh `conduit-<ms>` that nobody else
/// reads. A typed name joins that subscription as it is on the broker and acks what it receives,
/// which takes those messages from its live consumers, so it is refused unless `confirmed`.
fn pick_subscription(typed: Option<&str>, confirmed: bool, now_ms: i64) -> Result<String, String> {
    match typed.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(format!("conduit-{now_ms}")),
        Some(name) if confirmed => Ok(name.to_string()),
        Some(name) => Err(format!(
            "Not connected: \"{name}\" is an existing subscription name. Joining it acks the messages it receives, so they are taken from its live consumers. Tick the confirmation, or leave the name blank for a new subscription."
        )),
    }
}

/// A generated subscription is non-durable: the broker drops it when the consumer leaves, so
/// browsing a topic leaves no `conduit-<ms>` subscription (and backlog) behind.
fn consumer_options(position: InitialPosition, generated: bool) -> pulsar::ConsumerOptions {
    let opts = pulsar::ConsumerOptions::default().with_initial_position(position);
    if generated {
        opts.durable(false)
    } else {
        opts
    }
}

fn map_sub_type(s: &str) -> SubType {
    match s {
        "Exclusive" => SubType::Exclusive,
        "Failover" => SubType::Failover,
        "KeyShared" | "Key_Shared" => SubType::KeyShared,
        _ => SubType::Shared,
    }
}

/// The topics of a tenant's namespace, as the panel lists them, through the saved connection's
/// own admin URL and its own sign-in (a token only for Token auth; OAuth2 through its issuer).
pub(crate) async fn topics_of(
    conn: Value,
    tenant: &str,
    namespace: &str,
) -> Result<Vec<String>, String> {
    let conn: AdminConn = serde_json::from_value(conn)
        .map_err(|e| format!("the saved Pulsar connection could not be read ({e})"))?;
    let reason = |f: Value| {
        f["error"]
            .as_str()
            .unwrap_or("the admin API did not answer")
            .to_string()
    };
    let admin = Admin::new(&conn).await.map_err(reason)?;
    admin
        .topics(tenant, namespace)
        .await
        .map(|(t, _, _)| t)
        .map_err(reason)
}

/// The first message on `topic` after now whose key, payload or a property contains
/// `contains`, waited for up to `timeout`, and how many others arrived. The subscription is a
/// fresh non-durable one: the broker drops it when this returns, so nothing is left behind and
/// no other consumer loses a message.
pub(crate) async fn wait_message(
    conn: Value,
    topic: String,
    contains: Option<String>,
    timeout: std::time::Duration,
) -> Result<(Option<Value>, usize), String> {
    let conn: ConnConfig = serde_json::from_value(conn)
        .map_err(|e| format!("the saved Pulsar connection could not be read ({e})"))?;
    let client = build_client(&conn)
        .await
        .map_err(|(_, chain)| chain.join(": "))?;
    let subscription = format!("conduit-ai-{}", uuid::Uuid::new_v4());
    let mut consumer: pulsar::Consumer<Vec<u8>, _> = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client
            .consumer()
            .with_topic(&topic)
            .with_subscription(&subscription)
            .with_subscription_type(SubType::Exclusive)
            .with_options(consumer_options(InitialPosition::Latest, true))
            .build(),
    )
    .await
    .map_err(|_| connect_timed_out("the broker to the subscribe request"))?
    .map_err(|e| describe(&e))?;
    let found = next_matching(&mut consumer, contains.as_deref(), timeout).await;
    // closed, not only dropped: the broker removes the non-durable subscription at once
    let _ = consumer.close().await;
    found
}

/// The first message from `consumer` that matches `contains`, within `timeout`.
async fn next_matching(
    consumer: &mut pulsar::Consumer<Vec<u8>, TokioExecutor>,
    contains: Option<&str>,
    timeout: std::time::Duration,
) -> Result<(Option<Value>, usize), String> {
    let mut others = 0;
    let mut failures = 0;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let msg = match tokio::time::timeout_at(deadline, consumer.next()).await {
            Err(_) => return Ok((None, others)),
            Ok(None) => return Err("the broker closed the subscription".into()),
            // one message that cannot be read (a codec, a corrupt batch) is skipped; errors in a
            // row are the connection's, and reported
            Ok(Some(Err(e))) => {
                failures += 1;
                if failures >= 3 {
                    return Err(describe(&e));
                }
                others += 1;
                continue;
            }
            Ok(Some(Ok(m))) => {
                failures = 0;
                m
            }
        };
        let _ = consumer.ack(&msg).await;
        let meta = &msg.payload.metadata;
        let props: HashMap<String, String> = meta
            .properties
            .iter()
            .map(|kv| (kv.key.clone(), kv.value.clone()))
            .collect();
        let payload = bytes_view(Some(&msg.payload.data));
        let key = msg.key();
        // matched as the assistant would read it (secrets masked), so a guess cannot find out a
        // masked value one character at a time
        let found = contains.is_none_or(|c| {
            let shown = crate::server::ai::mask::mask_for_ai(
                json!({ "payload": payload["text"], "key": key, "properties": props }),
            );
            crate::server::ai::mask::has_text(&shown, c)
        });
        if !found {
            others += 1;
            continue;
        }
        let mid = msg.message_id();
        let id = message_id_json(mid.ledger_id, mid.entry_id, mid.partition, mid.batch_index);
        return Ok((
            Some(json!({
                "topic": msg.topic,
                "messageId": id["id"],
                "publishTime": meta.publish_time,
                "key": key,
                "properties": props,
                "payload": payload["text"],
                "payloadEncoding": payload["encoding"],
            })),
            others,
        ));
    }
}

/// A consumed message as the panel reads it.
fn message_json(msg: &pulsar::consumer::Message<Vec<u8>>, proto: Option<&ProtoDecoder>) -> Value {
    let meta = &msg.payload.metadata;
    let mut props: HashMap<String, String> = HashMap::new();
    for kv in &meta.properties {
        props.insert(kv.key.clone(), kv.value.clone());
    }
    let mid = msg.message_id();
    let id = message_id_json(mid.ledger_id, mid.entry_id, mid.partition, mid.batch_index);
    let data = &msg.payload.data;
    let mut payload = bytes_view(Some(data));
    if let Some(d) = proto {
        payload = d.apply(Some(data), payload);
    }
    json!({
        "at": chrono::Utc::now().to_rfc3339(),
        "topic": msg.topic,
        "messageId": id["id"],
        "id": id,
        "publishTime": meta.publish_time,
        "eventTime": meta.event_time.filter(|t| *t > 0),
        "key": msg.key(),
        "properties": props,
        "payload": payload["text"],
        "payloadEncoding": payload["encoding"],
        "payloadNote": payload.get("note"),
        "schemaId": payload.get("schemaId"),
    })
}

/// How many read errors in a row, with no message between, end a stream: by then it is the
/// connection failing, not one message that could not be read.
const STREAM_ERRORS_MAX: u32 = 10;

/// Open a consumer stream: POST its settings to `/consume-open` for a ticket, then GET
/// `/consume?id=…`, so no token or secret travels in a URL.
async fn consume(
    Query(q): Query<ConsumeQuery>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = async_stream::stream! {
        // a refusal before anything is sent: the same `{error, detail}` shape as every failure
        let refused = |message: &str| {
            let f = not_sent(message);
            json!({ "error": f["error"], "detail": f["detail"] }).to_string()
        };
        let params = q.id.as_deref().and_then(crate::server::stream_ticket::take).and_then(|v| serde_json::from_value::<ConsumeParams>(v).ok());
        let Some(p) = params else {
            yield Ok(Event::default().event("error").data(refused("The connection settings did not arrive intact: connect again.")));
            return;
        };
        let conn = p.conn.clone();
        let topic = p.topic.trim().to_string();
        if topic.is_empty() {
            yield Ok(Event::default().event("error").data(refused("Enter a topic first.")));
            return;
        }
        let typed = p.subscription.trim().to_string();
        let generated = typed.is_empty();
        let subscription = match pick_subscription(Some(&typed), p.confirm_join, chrono::Utc::now().timestamp_millis()) {
            Ok(s) => s,
            Err(message) => {
                yield Ok(Event::default().event("error").data(refused(&message)));
                return;
            }
        };
        let sub_type = map_sub_type(if p.sub_type.is_empty() { "Exclusive" } else { &p.sub_type });
        let position = if p.position == "earliest" {
            InitialPosition::Earliest
        } else {
            InitialPosition::Latest
        };
        // a failed subscription says why, as every other call does: an `error` event carrying
        // the message, the full explanation and the record
        let attempt = Attempt::start(
            "SUBSCRIBE (Pulsar)",
            &redact_url(&conn.service_url),
            HashMap::new(),
            json!({ "topic": topic, "subscription": subscription }),
            0,
        );
        let failure = |(error, log): (Value, Value)| {
            json!({ "error": error["message"], "detail": error, "log": log }).to_string()
        };
        let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
        let proto = if p.proto.asked() {
            let ask = p.proto.clone();
            match tokio::task::spawn_blocking(move || ProtoDecoder::load(&ask)).await.unwrap_or_else(|e| Err(e.to_string())) {
                Ok(d) => Some(d),
                Err(e) => {
                    yield Ok(Event::default().event("error").data(failure(attempt.not_sent("config", &e))));
                    return;
                }
            }
        } else {
            None
        };
        let client = match build_client(&conn).await {
            Ok(c) => c,
            Err((stage, chain)) if not_sent_stage(stage) => {
                yield Ok(Event::default().event("error").data(failure(attempt.not_sent(stage, &chain.join(": ")))));
                return;
            }
            Err((stage, chain)) => {
                let timed_out = stage == "timeout";
                yield Ok(Event::default().event("error").data(failure(attempt.failed_with(stage, chain, timed_out, connect_ms).await)));
                return;
            }
        };

        let built = tokio::time::timeout(
            CONNECT_TIMEOUT,
            client
                .consumer()
                .with_topic(&topic)
                .with_subscription(&subscription)
                .with_subscription_type(sub_type)
                .with_options(consumer_options(position, generated))
                .build(),
        )
        .await;
        let mut consumer: pulsar::Consumer<Vec<u8>, _> = match built {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                yield Ok(Event::default().event("error").data(failure(attempt.failed("subscribe", &e, false, connect_ms).await)));
                return;
            }
            Err(_) => {
                let chain = vec![connect_timed_out("the broker to the subscribe request")];
                yield Ok(Event::default().event("error").data(failure(attempt.failed_with("timeout", chain, true, connect_ms).await)));
                return;
            }
        };

        yield Ok(Event::default().event("ready").data(format!("{topic} · {subscription}")));

        let mut errors_in_a_row = 0;
        loop {
            match consumer.next().await {
                Some(Ok(msg)) => {
                    errors_in_a_row = 0;
                    // every message is streamed and acked alike: the panel's filter only decides
                    // what is shown, never what is acked
                    let data = message_json(&msg, proto.as_ref());
                    yield Ok(Event::default().event("message").data(data.to_string()));
                    if let Err(e) = consumer.ack(&msg).await {
                        let warning = json!({
                            "at": chrono::Utc::now().to_rfc3339(),
                            "warning": format!("ack failed for {}: {} (the broker will redeliver it)", data["messageId"].as_str().unwrap_or(""), describe(&e)),
                        });
                        yield Ok(Event::default().event("warning").data(warning.to_string()));
                    }
                }
                Some(Err(e)) => {
                    // one message that cannot be read (a codec this build lacks, a corrupt batch):
                    // said, and the stream goes on. It is not acked, so a named subscription
                    // keeps it for its own consumers.
                    errors_in_a_row += 1;
                    if errors_in_a_row >= STREAM_ERRORS_MAX {
                        yield Ok(Event::default().event("error").data(failure(attempt.failed("stream", &e, false, 0).await)));
                        break;
                    }
                    let warning = json!({
                        "at": chrono::Utc::now().to_rfc3339(),
                        "warning": format!("a message could not be read and was skipped: {}", describe(&e)),
                    });
                    yield Ok(Event::default().event("warning").data(warning.to_string()));
                }
                None => {
                    // the broker closed the consumer (topic deleted, subscription removed, unload)
                    yield Ok(Event::default().event("close").data("Disconnected by the broker"));
                    break;
                }
            }
        }
    };
    Sse::new(stream).keep_alive(crate::server::keep_alive())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_id_carries_partition_and_batch_index() {
        let plain = message_id_json(12, 34, None, None);
        assert_eq!(plain["id"], "12:34:-1");
        assert_eq!(plain["batchIndex"], Value::Null);
        let batched = message_id_json(12, 34, Some(2), Some(5));
        assert_eq!(batched["id"], "12:34:2:5");
        // a batch index of -1 means "not in a batch"
        assert_eq!(message_id_json(1, 2, Some(0), Some(-1))["id"], "1:2:0");
    }

    #[test]
    fn two_messages_of_one_batch_get_different_ids() {
        let a = message_id_json(7, 8, Some(-1), Some(0));
        let b = message_id_json(7, 8, Some(-1), Some(1));
        assert_ne!(a["id"], b["id"]);
    }

    #[test]
    fn a_peeked_message_reads_its_metadata_from_the_headers() {
        let headers: HashMap<String, String> = [
            ("x-pulsar-message-id", "5:6"),
            ("x-pulsar-publish-time", "2026-10-28T01:02:03.000Z"),
            ("x-pulsar-partition-key", "order-1"),
            ("x-pulsar-property-source", "conduit"),
            ("content-type", "application/octet-stream"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let m = &peek_entry(3, &headers, b"{\"a\":1}")[0];
        assert_eq!(m["pos"], 3);
        assert_eq!(m["messageId"], "5:6");
        assert_eq!(m["key"], "order-1");
        assert_eq!(m["properties"]["source"], "conduit");
        assert_eq!(m["payload"], "{\"a\":1}");
        assert_eq!(m["eventTime"], Value::Null);
    }

    #[test]
    fn a_peek_stops_at_the_first_repeated_message() {
        let read = vec![
            json!({ "messageId": "5:6:-1" }),
            json!({ "messageId": "5:7:-1" }),
        ];
        assert!(repeats(&read, &json!({ "messageId": "5:7:-1" })));
        assert!(!repeats(&read, &json!({ "messageId": "5:8:-1" })));
        assert!(!repeats(&read, &json!({ "messageId": null })));
    }

    #[test]
    fn only_a_generated_subscription_is_non_durable() {
        assert_eq!(
            consumer_options(InitialPosition::Latest, true).durable,
            Some(false)
        );
        assert_eq!(
            consumer_options(InitialPosition::Latest, false).durable,
            None
        );
    }

    #[test]
    fn a_peek_that_stops_early_says_how_far_it_got_and_why() {
        let w = stopped_early(2, 5, 3, "HTTP 404: not found");
        assert!(
            w.contains("2 of 5") && w.contains("#3") && w.contains("HTTP 404"),
            "{w}"
        );
    }

    /// What a Pulsar 3 broker answers (seen against the sandbox): the properties in one
    /// `X-Pulsar-PROPERTY` JSON header, past the end a 500 with a Java stack trace, and 412 on an
    /// empty topic.
    #[test]
    fn a_peeked_message_has_the_properties_consume_shows() {
        let headers: HashMap<String, String> = [
            ("x-pulsar-message-id", "271:0"),
            ("x-pulsar-property", "{\"k\":\"v\",\"trace\":\"t1\"}"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let m = &peek_entry(1, &headers, b"a")[0];
        assert_eq!(m["properties"]["k"], "v");
        assert_eq!(m["properties"]["trace"], "t1");
    }

    #[test]
    fn a_peek_past_the_last_message_is_the_end_not_a_stack_trace() {
        let body = "{\"reason\":\"\\n --- An unexpected error occurred in the server ---\\n\\nMessage: Incorrect parameter input error code: -14\\n\\nStacktrace:\\n\\norg.apache.bookkeeper.mledger.ManagedLedgerException: Incorrect parameter input error code: -14\\n\"}";
        let reason = admin_reason(body);
        assert_eq!(reason, "Incorrect parameter input error code: -14");
        assert!(past_the_end(Some(500), &format!("HTTP 500: {reason}"), 3));
        assert!(past_the_end(
            Some(412),
            "HTTP 412: Could not examine messages due to the total message is zero",
            1
        ));
        // a refusal that is not about the end is still an error
        assert!(!past_the_end(Some(401), "HTTP 401: Unauthorized", 2));
        assert!(!past_the_end(Some(500), "HTTP 500: Internal error", 2));
        // a storage failure is a ManagedLedgerException too, and not the end
        assert!(!past_the_end(
            Some(500),
            "HTTP 500: org.apache.bookkeeper.mledger.ManagedLedgerException$ManagedLedgerFencedException",
            2
        ));
        assert!(!past_the_end(
            Some(500),
            "HTTP 500: ManagedLedgerException: Not enough non-faulty bookies available",
            2
        ));
        // the first message cannot be past the end: -14 there is a failure to say
        assert!(!past_the_end(Some(500), &format!("HTTP 500: {reason}"), 1));
        let w = fewer_than_asked(2, 5, "latest", 0);
        assert_eq!(
            w,
            "Only 2 messages are retained, fewer than the 5 asked: every one from the latest end is shown."
        );
        assert!(fewer_than_asked(1, 5, "earliest", 3)
            .starts_with("Only 1 message is retained across its 3 partitions"));
        assert!(!w.contains("Stacktrace"));
        assert_eq!(
            admin_reason("{\"reason\":\"Topic not found\"}"),
            "Topic not found"
        );
    }

    fn peeked(n: usize, at: &str) -> Peeked {
        Peeked {
            messages: (0..n)
                .map(|i| json!({ "publishTime": format!("{at}{i}"), "properties": {} }))
                .collect(),
            warning: None,
            log: Value::Null,
        }
    }

    fn refused(status: u64, error: &str) -> Value {
        json!({ "ok": false, "error": error, "log": { "response": { "status": status } } })
    }

    /// One partition failing is said, and then the peek does not claim it showed every retained
    /// message; a partition no producer has made yet (404) holds nothing and is no warning.
    #[test]
    fn a_partition_that_failed_is_never_called_complete() {
        let (all, warning, note, _) = merge_parts(
            vec![
                (0, Ok(peeked(1, "a"))),
                (1, Err(refused(401, "HTTP 401: Unauthorized"))),
            ],
            5,
            "latest",
            2,
            2,
        );
        assert_eq!(all.len(), 1);
        assert_eq!(
            warning.as_deref(),
            Some("partition 1: HTTP 401: Unauthorized")
        );
        assert_eq!(note, None);
        // a part that stopped early is a warning too
        let mut early = peeked(1, "b");
        early.warning = Some(stopped_early(1, 5, 2, "HTTP 500: bookies"));
        let (_, warning, note, _) = merge_parts(
            vec![(0, Ok(peeked(1, "a"))), (1, Ok(early))],
            5,
            "latest",
            2,
            2,
        );
        assert!(warning
            .unwrap()
            .starts_with("partition 1: Stopped after 1 of 5"));
        assert_eq!(note, None);
        // a missing part is empty: the rest is all there is
        let (all, warning, note, _) = merge_parts(
            vec![
                (0, Ok(peeked(2, "a"))),
                (1, Err(refused(404, "HTTP 404: Topic not found"))),
            ],
            5,
            "latest",
            2,
            2,
        );
        assert_eq!((all.len(), warning), (2, None));
        assert!(note
            .unwrap()
            .starts_with("Only 2 messages are retained across its 2 partitions"));
        // the newest n of all parts are kept, newest first
        let (all, _, note, _) = merge_parts(
            vec![(0, Ok(peeked(3, "a"))), (1, Ok(peeked(3, "b")))],
            4,
            "latest",
            2,
            2,
        );
        assert_eq!(all.len(), 4);
        assert_eq!(all[0]["publishTime"], "b2");
        assert_eq!(note, None);
    }

    /// "Fewer than asked" counts messages: a batch entry holds several, so one entry of ten
    /// is not "only 1 message".
    #[test]
    fn fewer_than_asked_counts_messages_not_entries() {
        let headers: HashMap<String, String> = [("x-pulsar-num-batch-message", "3")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut body = Vec::new();
        for p in [b"a", b"b", b"c"] {
            use prost::Message as _;
            let meta = pulsar::message::proto::SingleMessageMetadata {
                payload_size: 1,
                ..Default::default()
            };
            let m = meta.encode_to_vec();
            body.extend((m.len() as u32).to_be_bytes());
            body.extend(m);
            body.extend(p);
        }
        let ms = peek_entry(1, &headers, &body);
        assert_eq!(ms.len(), 3);
        let p = Peeked {
            messages: ms,
            warning: None,
            log: Value::Null,
        };
        let (all, _, note, _) = merge_parts(vec![(0, Ok(p))], 5, "latest", 1, 1);
        assert_eq!(all.len(), 3);
        assert!(note.unwrap().starts_with("Only 3 messages are retained"));
    }

    /// The broker writes a property value outside Latin-1 as spaces in the header a peek reads:
    /// the peek says so, and a header byte outside ASCII does not lose the whole header.
    #[test]
    fn a_peek_warns_that_header_properties_may_have_lost_characters() {
        let headers: HashMap<String, String> = [
            ("x-pulsar-message-id", "348:0"),
            ("x-pulsar-property", "{\"a\":\"b\",\"zh\":\"  \"}"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ms = peek_entry(1, &headers, b"a");
        let note = peek_note(None, &ms).unwrap();
        assert!(note.contains("Consume shows them exactly"), "{note}");
        // ordinary text with a space in it is no sign of lost characters
        for props in ["{\"a\":\"b\"}", "{\"greeting\":\"hello world\"}"] {
            let plain: HashMap<String, String> =
                [("x-pulsar-property".to_string(), props.to_string())].into();
            assert_eq!(
                peek_note(None, &peek_entry(1, &plain, b"a")),
                None,
                "{props}"
            );
        }
        let lost: HashMap<String, String> = [(
            "x-pulsar-property".to_string(),
            "{\"city\":\"  100\"}".to_string(),
        )]
        .into();
        assert!(peek_note(None, &peek_entry(1, &lost, b"a")).is_some());
        assert_eq!(header_text("caf\u{e9}".as_bytes()), "caf\u{e9}");
        assert_eq!(header_text(&[b'c', b'a', b'f', 0xe9]), "caf\u{e9}");
    }

    #[test]
    fn a_service_url_without_its_scheme_says_which_it_needs() {
        let bad = service_url_problem("notaurl").unwrap();
        assert!(
            bad.contains("pulsar://") && bad.contains("pulsar+ssl://"),
            "{bad}"
        );
        let http = service_url_problem("http://localhost:8080").unwrap();
        assert!(http.contains("Admin URL"), "{http}");
        assert!(service_url_problem("pulsar://").is_some());
        assert!(service_url_problem("pulsar://localhost:6650").is_none());
        assert!(service_url_problem(" pulsar+ssl://a:6651,b:6651 ").is_none());
    }

    #[test]
    fn oauth_credentials_never_touch_the_disk() {
        let url = oauth_credentials_url("id", "s3cret", "https://issuer.test");
        let b64 = url
            .strip_prefix("data:application/json;base64,")
            .expect(&url);
        let doc: Value = serde_json::from_slice(
            &base64::engine::general_purpose::STANDARD
                .decode(b64)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(doc["client_secret"], "s3cret");
        assert_eq!(doc["type"], "client_credentials");
    }

    #[test]
    fn the_token_is_never_logged() {
        let h = logged_headers(Some("eyJsecret"));
        assert_eq!(h["authorization"], "Bearer •••");
        assert!(logged_headers(Some("")).is_empty());
        assert!(logged_headers(None).is_empty());
    }

    #[test]
    fn topic_paths_encode_each_segment() {
        assert_eq!(
            topic_path("persistent://t/ns/orders"),
            "persistent/t/ns/orders"
        );
        assert_eq!(
            topic_path("non-persistent://t/ns/a b"),
            "non-persistent/t/ns/a%20b"
        );
        assert_eq!(topic_path("orders"), "persistent/public/default/orders");
        assert_eq!(
            topic_path("persistent://t/ns/q?x#y"),
            "persistent/t/ns/q%3Fx%23y"
        );
    }

    #[test]
    fn a_typed_subscription_needs_confirmation() {
        assert_eq!(pick_subscription(None, false, 7), Ok("conduit-7".into()));
        assert_eq!(
            pick_subscription(Some("  "), false, 7),
            Ok("conduit-7".into())
        );
        assert!(pick_subscription(Some("billing"), false, 7)
            .unwrap_err()
            .contains("billing"));
        assert_eq!(
            pick_subscription(Some("billing"), true, 7),
            Ok("billing".into())
        );
    }

    #[tokio::test]
    async fn an_empty_admin_url_is_refused_before_sending() {
        let conn = AdminConn {
            admin_url: "  ".into(),
            ..Default::default()
        };
        let f = Admin::new(&conn).await.err().expect("refused");
        assert_eq!(f["ok"], false);
        assert_eq!(f["detail"]["kind"], "request");
        assert!(f["error"].as_str().unwrap().contains("Admin URL"));
    }

    #[test]
    fn a_missing_topic_is_refused() {
        assert!(need_topic(" ").is_some());
        assert!(need_topic("orders").is_none());
    }

    #[test]
    fn a_binary_peeked_payload_is_base64() {
        let m = &peek_entry(1, &HashMap::new(), &[0xff, 0x00])[0];
        assert_eq!(m["payloadEncoding"], "base64");
        assert!(m["payloadNote"].as_str().unwrap().contains("2 bytes"));
    }

    #[test]
    fn admin_status_codes_get_a_plain_hint() {
        assert!(http_hints(401, "token")[0].contains("Token"));
        assert!(http_hints(401, "oauth2")[0].contains("OAuth2"));
        assert!(http_hints(401, "none")[0].contains("choose Token or OAuth2"));
        assert!(http_hints(404, "none")[0].contains("8080"));
        assert!(http_hints(500, "token").is_empty());
    }

    #[tokio::test]
    async fn the_token_goes_only_with_token_auth() {
        let with = |auth: &str| AdminConn {
            admin_url: "http://a".into(),
            auth_type: auth.into(),
            token: Some("stale".into()),
            ..Default::default()
        };
        assert_eq!(
            with("token").bearer().await.unwrap().as_deref(),
            Some("stale")
        );
        assert_eq!(
            with("none").bearer().await.unwrap(),
            None,
            "a token left from Token auth went with None"
        );
        assert!(
            with("oauth2").bearer().await.is_err(),
            "OAuth2 without its settings"
        );
    }

    /// An OAuth2 connection's admin calls sign in with a token got from its issuer, as its broker
    /// connection does (they used to send the Token field, which OAuth2 leaves empty: a 401).
    #[tokio::test]
    async fn oauth2_admin_calls_get_their_token_from_the_issuer() {
        use axum::routing::{get, post};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let issuer = base.clone();
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        let app = axum::Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || {
                    let issuer = issuer.clone();
                    async move { Json(json!({ "issuer": issuer, "token_endpoint": format!("{issuer}/token") })) }
                }),
            )
            .route(
                "/token",
                post(move |body: String| {
                    let count = count.clone();
                    async move {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if body.contains("client_secret=s3cret") && body.contains("audience=urn%3Apulsar") && body.contains("grant_type=client_credentials") {
                            Json(json!({ "access_token": "tok-1", "expires_in": 3600 }))
                        } else {
                            Json(json!({ "error": "invalid_client" }))
                        }
                    }
                }),
            )
            .route(
                "/admin/v2/tenants",
                get(|h: axum::http::HeaderMap| async move {
                    match h.get("authorization").and_then(|v| v.to_str().ok()) {
                        Some("Bearer tok-1") => (axum::http::StatusCode::OK, Json(json!(["public"]))),
                        _ => (axum::http::StatusCode::UNAUTHORIZED, Json(json!({ "reason": "no" }))),
                    }
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let oauth = OAuthCfg {
            issuer_url: base.clone(),
            client_id: "c".into(),
            client_secret: "s3cret".into(),
            audience: "urn:pulsar".into(),
        };
        let conn = AdminConn {
            admin_url: base.clone(),
            auth_type: "oauth2".into(),
            token: Some("stale".into()),
            oauth: Some(oauth.clone()),
            ..Default::default()
        };
        let Json(r) = tenants(Json(TenantsReq { conn: conn.clone() })).await;
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["tenants"], json!(["public"]));
        let _ = tenants(Json(TenantsReq { conn })).await;
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the token is reused until it expires"
        );
        let bad = AdminConn {
            admin_url: base.clone(),
            auth_type: "oauth2".into(),
            oauth: Some(OAuthCfg {
                client_secret: "wrong".into(),
                ..oauth
            }),
            ..Default::default()
        };
        let Json(r) = tenants(Json(TenantsReq { conn: bad })).await;
        assert_eq!(r["ok"], false);
        assert!(
            r["error"].as_str().unwrap().contains("invalid_client"),
            "{r}"
        );
    }

    #[test]
    fn a_partitioned_topic_is_listed_once_by_its_own_name() {
        let plain = vec![
            "persistent://t/n/orders-partition-0".to_string(),
            "persistent://t/n/orders-partition-1".to_string(),
            "persistent://t/n/plain".to_string(),
            "persistent://t/n/odd-partition-x".to_string(),
        ];
        let partitioned = vec!["persistent://t/n/orders".to_string()];
        assert_eq!(
            merge_topics(plain, &partitioned),
            vec![
                "persistent://t/n/odd-partition-x",
                "persistent://t/n/orders",
                "persistent://t/n/plain"
            ]
        );
    }

    #[test]
    fn a_batch_entry_is_split_into_its_messages() {
        use prost::Message as _;
        use pulsar::message::proto::{KeyValue, SingleMessageMetadata};
        let mut body = Vec::new();
        for (key, payload) in [("k1", &b"first"[..]), ("k2", &b"{\"n\":2}"[..])] {
            let meta = SingleMessageMetadata {
                partition_key: Some(key.into()),
                payload_size: payload.len() as i32,
                properties: vec![KeyValue {
                    key: "src".into(),
                    value: key.into(),
                }],
                ..Default::default()
            };
            let m = meta.encode_to_vec();
            body.extend((m.len() as u32).to_be_bytes());
            body.extend(m);
            body.extend(payload);
        }
        let headers: HashMap<String, String> = [
            ("x-pulsar-num-batch-message", "2"),
            ("x-pulsar-message-id", "5:6"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let ms = peek_entry(1, &headers, &body);
        assert_eq!(ms.len(), 2);
        assert_eq!(ms[0]["payload"], "first");
        assert_eq!(ms[0]["key"], "k1");
        assert_eq!(ms[1]["payload"], "{\"n\":2}");
        assert_eq!(ms[1]["properties"]["src"], "k2");
        assert_eq!(ms[1]["messageId"], "5:6 #1");
        // one that cannot be split stays whole and says so
        let ms = peek_entry(1, &headers, &body[..7]);
        assert_eq!(ms.len(), 1);
        assert!(
            ms[0]["payloadNote"]
                .as_str()
                .unwrap()
                .contains("a batch of 2 shown raw"),
            "{}",
            ms[0]
        );
    }

    /// Messages producers compressed (Java clients often use LZ4) are read, with every codec
    /// pulsar-rs offers. Against the sandbox broker: listed as ignored, not passed, until run with
    /// `-- --ignored` and CONDUIT_E2E_PULSAR naming it.
    #[tokio::test]
    #[ignore = "needs a Pulsar broker: set CONDUIT_E2E_PULSAR and run with -- --ignored"]
    async fn compressed_messages_are_read() {
        use pulsar::compression::*;
        let url = std::env::var("CONDUIT_E2E_PULSAR")
            .expect("CONDUIT_E2E_PULSAR names the sandbox broker (pulsar://127.0.0.1:6650)");
        let topic = format!(
            "persistent://public/default/conduit-codecs-{}",
            uuid::Uuid::new_v4().simple()
        );
        let conn = json!({ "serviceUrl": url, "authType": "none" });
        let client = Pulsar::builder(url.clone(), TokioExecutor)
            .build()
            .await
            .unwrap();
        for (name, codec) in [
            ("lz4", Compression::Lz4(CompressionLz4::default())),
            ("zlib", Compression::Zlib(CompressionZlib::default())),
            ("zstd", Compression::Zstd(CompressionZstd::default())),
            ("snappy", Compression::Snappy(CompressionSnappy::default())),
        ] {
            let waiting = tokio::spawn(wait_message(
                conn.clone(),
                topic.clone(),
                Some(format!("via {name}")),
                Duration::from_secs(30),
            ));
            tokio::time::sleep(Duration::from_secs(2)).await;
            let mut producer = client
                .producer()
                .with_topic(&topic)
                .with_options(pulsar::ProducerOptions {
                    compression: Some(codec),
                    ..Default::default()
                })
                .build()
                .await
                .unwrap();
            // big enough to be worth compressing, so the codec is really used
            let body = format!("sent via {name} {}", "x".repeat(2000));
            producer
                .send_non_blocking(body.clone())
                .await
                .unwrap()
                .await
                .unwrap();
            let (found, _) = waiting.await.unwrap().unwrap();
            assert_eq!(found.expect(name)["payload"], body, "{name}");
            let _ = producer.close().await;
        }
        // nothing left on the sandbox: the topic goes through the admin API (port 8080)
        let admin = url
            .replace("pulsar://", "http://")
            .rsplit_once(':')
            .map(|(h, _)| format!("{h}:8080"))
            .unwrap();
        let path = topic.replace("persistent://", "persistent/");
        let gone = reqwest::Client::new()
            .delete(format!("{admin}/admin/v2/{path}?force=true"))
            .send()
            .await
            .unwrap();
        assert!(
            gone.status().is_success(),
            "the topic was left behind: {}",
            gone.status()
        );
    }
}
