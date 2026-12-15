use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::{
    extract::{ConnectInfo, OriginalUri, Request},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, Sse},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use base64::Engine;
use futures_util::stream::Stream;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

use crate::server::ai::mask::MASK;
use crate::server::text::shell_quote;

const CAP_MAX: usize = 200;
/// Bytes of a captured body kept; the rest is counted, not stored.
const BODY_KEEP: usize = 1024 * 1024;
/// Body bytes a hit's inline cURL commands carry; past it they are cut and `curlTruncated` is
/// set, and `GET /curl?id=` builds the whole command.
const CURL_BODY_MAX: usize = 64 * 1024;
/// Bytes all kept hits may hold together; the oldest are dropped past it.
const STORE_MAX: usize = 64 * 1024 * 1024;
/// How much of a binary body is shown as lossy text next to its base64.
const LOSSY_PREVIEW: usize = 4 * 1024;
/// Marker after a header value that was not valid UTF-8 and is shown lossily.
const LOSSY_MARK: &str = " [not UTF-8, shown lossily]";
/// Body bytes read off the wire at most: past it reading stops and the caller gets 413, so a
/// caller through a tunnel cannot stream into the receiver forever.
const BODY_READ_MAX: usize = 64 * 1024 * 1024;
/// How long a caller gets to send the whole body before it gets 408.
const BODY_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Body text a hit carries in the list and the live stream; the whole kept body comes from
/// `GET /hit?id=`, so 200 calls of 1 MB each are not sent (and drawn) on every load.
const PREVIEW_BYTES: usize = 4 * 1024;
/// The longest delay a saved response may wait before it answers.
const DELAY_MAX_MS: u64 = 60_000;
/// Where the window keeps the saved response, so it outlives a restart.
const SAVED_KEY: &str = "conduit.webhook.response.v1";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Captured {
    id: u64,
    at: String,
    method: String,
    /// The path after the capture URL as people read it (see [`readable_path`]): `/订单`.
    path: String,
    /// The path as received, still percent-encoded: what rules match and a replay sends.
    raw_path: String,
    /// The query string as received, still percent-encoded.
    raw_query: String,
    /// Decoded query; a key sent more than once keeps every value, in order.
    query: Vec<(String, String)>,
    /// Headers in arrival order; a repeated header appears once per value.
    headers: Vec<(String, String)>,
    /// Names of headers whose value was not UTF-8 (shown lossily, with a marker).
    lossy_headers: Vec<String>,
    /// The kept body as text; for a body that is not UTF-8 only a lossy preview (see `body_base64`).
    body: String,
    /// The body's full size on the wire, kept or not.
    body_bytes: usize,
    /// How many bytes of it were kept (at most [`BODY_KEEP`]).
    body_kept_bytes: usize,
    /// Only the first [`BODY_KEEP`] bytes were kept.
    body_truncated: bool,
    /// The body was not valid UTF-8 and is shown lossily.
    body_lossy: bool,
    /// The kept bytes as base64, for a body that is not UTF-8.
    #[serde(skip_serializing_if = "Option::is_none")]
    body_base64: Option<String>,
    /// Reading the body failed part way: what is kept is only what arrived before that.
    body_error: Option<String>,
    /// The `Content-Encoding` undone to show the body (`gzip`); the cURL commands still send the
    /// bytes as they came, with that header.
    #[serde(skip_serializing_if = "Option::is_none")]
    body_encoding: Option<String>,
    /// Why a body with a `Content-Encoding` is shown as it came, or only in part.
    #[serde(skip_serializing_if = "Option::is_none")]
    body_decode_error: Option<String>,
    /// The peer address, when the server records it, or what a proxy header claims.
    source: Option<String>,
    response: SentResponse,
    /// A cURL command that sends this request again to the address it came in on.
    curl: String,
    /// [`Self::curl`] with credential headers and query values blanked: the one to share.
    curl_masked: String,
    /// The cURL commands carry only the first [`CURL_BODY_MAX`] bytes of the body.
    curl_truncated: bool,
    #[serde(skip)]
    raw: Replay,
}

/// What a full cURL command is built from on request.
#[derive(Clone, Default)]
struct Replay {
    url: String,
    masked_url: String,
    body: Vec<u8>,
}

impl Captured {
    /// Bytes this hit holds, roughly.
    fn weight(&self) -> usize {
        self.body.len()
            + self.body_base64.as_ref().map_or(0, String::len)
            + self.curl.len()
            + self.curl_masked.len()
            + self.raw.body.len()
            + self
                .headers
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
    }

    /// The cURL command with the whole kept body, masked or not.
    fn full_curl(&self, masked: bool) -> String {
        let url = if masked {
            &self.raw.masked_url
        } else {
            &self.raw.url
        };
        let headers = if masked {
            mask_headers(&self.headers)
        } else {
            self.headers.clone()
        };
        curl_command(&self.method, url, &headers, &self.raw.body)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SentResponse {
    status: u16,
    content_type: String,
    body: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    headers: Vec<(String, String)>,
    #[serde(skip_serializing_if = "is_zero")]
    delay_ms: u64,
    /// The rule that chose this response (`POST /retry`), when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One response a capture answers with.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Resp {
    status: u16,
    content_type: String,
    /// Extra response headers, in order (CORS for a browser caller, a `Retry-After`).
    headers: Vec<(String, String)>,
    /// How long to wait before answering, to try a caller's timeout.
    delay_ms: u64,
    body: String,
}

impl Default for Resp {
    fn default() -> Self {
        Self {
            status: 200,
            content_type: "application/json".into(),
            headers: Vec::new(),
            delay_ms: 0,
            body: "{\"ok\":true}".into(),
        }
    }
}

/// A response for the calls one method and path pick out; the first rule that matches answers.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    /// Upper case; empty for any method.
    method: String,
    /// The path after the capture URL (`/retry`); ending in `*` it is a prefix.
    path: String,
    #[serde(flatten)]
    resp: Resp,
}

impl Rule {
    /// Whether a call of `method` to `raw_path` (as received, still encoded) is this rule's. Both
    /// are compared in one spelling ([`canonical_path`]), so `/订单` matches the call to
    /// `/%E8%AE%A2%E5%8D%95`, and an escaped `/` stays apart from a real one.
    fn matches(&self, method: &str, raw_path: &str) -> bool {
        let path = canonical_path(raw_path);
        (self.method.is_empty() || self.method == method)
            && match self.path.strip_suffix('*') {
                Some(prefix) => path.starts_with(&canonical_path(prefix)),
                None => canonical_path(&self.path) == path,
            }
    }

    fn label(&self) -> String {
        let m = if self.method.is_empty() {
            "any"
        } else {
            &self.method
        };
        format!("{m} {}", self.path)
    }
}

/// What every capture answers: the first matching rule's response, else the default one.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RespConfig {
    #[serde(flatten)]
    default: Resp,
    rules: Vec<Rule>,
}

impl RespConfig {
    /// The response for a call of `method` to `raw_path` (as received, still encoded).
    fn pick(&self, method: &str, raw_path: &str) -> (&Resp, Option<String>) {
        match self.rules.iter().find(|r| r.matches(method, raw_path)) {
            Some(r) => (&r.resp, Some(r.label())),
            None => (&self.default, None),
        }
    }
}

static CAPTURED: Lazy<Mutex<Vec<Arc<Captured>>>> = Lazy::new(|| Mutex::new(Vec::new()));
static SEQ: AtomicU64 = AtomicU64::new(0);
/// The response saved in the window, read back at start; the default until one is saved.
static CONFIG: Lazy<Mutex<RespConfig>> = Lazy::new(|| Mutex::new(saved_config()));

/// The response the window saved last ([`SAVED_KEY`]), when it is there and still valid.
fn saved_config() -> RespConfig {
    crate::server::store::saved_now()
        .and_then(|all| {
            let text = all.get(SAVED_KEY)?.as_str()?.to_string();
            serde_json::from_str::<Value>(&text).ok()
        })
        .and_then(|v| parse_config(&v).ok())
        .unwrap_or_default()
}
static TX: Lazy<broadcast::Sender<Arc<Captured>>> = Lazy::new(|| broadcast::channel(64).0);

/// `m` locked, even when a thread panicked while holding it: the data is a list and a config,
/// still usable, and a capture endpoint that panics on every later call helps no one.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A path as people read it, from the path as received (still percent-encoded): the escapes of
/// text decoded (`/%E8%AE%A2%E5%8D%95` reads `/订单`), while an escaped `/`, `?`, `#`, `%` or `*`,
/// a control character and bytes that are not UTF-8 stay escaped, so what is shown is never
/// ambiguous: `/a%2Fb` does not read as `/a/b`, nor `%3F` as the start of a query, nor `%2A` as a
/// rule's wildcard. What it decodes, [`canonical_path`] decodes too, so a rule copied from what is
/// shown matches the call it was shown for.
fn readable_path(raw: &str) -> String {
    let b = raw.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < b.len() {
        // a run of `%XX` escapes, read together: one character can take several
        let mut run: Vec<(u8, &str)> = Vec::new();
        while i + 2 < b.len() && b[i] == b'%' {
            let (Some(hi), Some(lo)) = (hex(b[i + 1]), hex(b[i + 2])) else {
                break;
            };
            run.push((hi << 4 | lo, &raw[i..i + 3]));
            i += 3;
        }
        if run.is_empty() {
            let c = raw[i..].chars().next().unwrap_or('\u{fffd}');
            out.push(c);
            i += c.len_utf8().max(1);
            continue;
        }
        let bytes: Vec<u8> = run.iter().map(|r| r.0).collect();
        let mut k = 0;
        while k < bytes.len() {
            let (good, bad) = match std::str::from_utf8(&bytes[k..]) {
                Ok(_) => (bytes.len() - k, 0),
                Err(e) => (
                    e.valid_up_to(),
                    e.error_len().unwrap_or(bytes.len() - k - e.valid_up_to()),
                ),
            };
            let text = std::str::from_utf8(&bytes[k..k + good]).unwrap_or_default();
            let mut at = k;
            for c in text.chars() {
                let n = c.len_utf8();
                if KEPT_ESCAPED.contains(&(c as u32)) || c.is_control() {
                    run[at..at + n].iter().for_each(|r| out.push_str(r.1));
                } else {
                    out.push(c);
                }
                at += n;
            }
            k += good;
            run[k..k + bad].iter().for_each(|r| out.push_str(r.1));
            k += bad;
        }
    }
    out
}

/// The characters a path keeps escaped when it is shown, and compares escaped: decoded, each would
/// read as something else (a separator, the start of a query or fragment, an escape, a wildcard).
const KEPT_ESCAPED: [u32; 5] = ['/' as u32, '?' as u32, '#' as u32, '%' as u32, '*' as u32];

/// A path in one spelling, for comparing a rule with a call: the escape of every printable ASCII
/// character but those [`readable_path`] keeps escaped undone, as it is undone when the path is
/// shown (`%3B` is `;`, `%40` is `@`, `%65` is `e`); what a URL cannot carry as it is (non-ASCII
/// text, a space, a quote) escaped, each `%XX` in upper case; a `%` that starts no escape is
/// `%25`, as a rule written for the decoded path (`/100%`) meant. So `/订单`,
/// `/%e8%ae%a2%e5%8d%95` and `/%E8%AE%A2%E5%8D%95` are one path, as are `/u/a@b` and
/// `/u/a%40b`, while `/a%2Fb` stays apart from `/a/b`.
fn canonical_path(p: &str) -> String {
    let b = p.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let as_written = |c: u8, out: &mut String| {
        if c.is_ascii_graphic() && !b"\"<>\\^`{|}".contains(&c) {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    };
    let mut out = String::with_capacity(p.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'%' {
            let escape = (i + 2 < b.len())
                .then(|| hex(b[i + 1]).zip(hex(b[i + 2])))
                .flatten();
            match escape {
                Some((hi, lo)) => {
                    let byte = hi << 4 | lo;
                    if byte.is_ascii_graphic() && !KEPT_ESCAPED.contains(&(byte as u32)) {
                        as_written(byte, &mut out);
                    } else {
                        out.push_str(&format!("%{byte:02X}"));
                    }
                    i += 3;
                }
                None => {
                    out.push_str("%25");
                    i += 1;
                }
            }
            continue;
        }
        as_written(c, &mut out);
        i += 1;
    }
    out
}

fn is_sensitive(name: &str) -> bool {
    crate::server::attempt::is_secret_name(name)
}

fn mask_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                if is_sensitive(k) {
                    MASK.to_string()
                } else {
                    v.clone()
                },
            )
        })
        .collect()
}

/// `raw` (a query string, still encoded) with the values of credential-looking keys blanked.
fn mask_query(raw: &str) -> String {
    // the key is judged decoded (`api%5Fkey` is `api_key`) and written back as it came
    let decoded = |k: &str| -> String {
        url::form_urlencoded::parse(k.as_bytes())
            .map(|(k, _)| k.into_owned())
            .collect()
    };
    raw.split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, _)) if is_sensitive(&decoded(k)) => format!("{k}={MASK}"),
            _ => pair.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// The webhook panel's own routes, on the main port. Captures arrive on the receiver port only
/// (`receiver_routes`), so a program on this machine cannot push hits through the main port.
pub fn routes() -> Router {
    Router::new()
        .route("/receiver", get(receiver))
        .route("/list", get(list))
        .route("/hit", get(hit))
        .route("/curl", get(curl))
        .route("/clear", post(clear))
        .route("/config", get(get_config).post(set_config))
        .route("/stream", get(stream))
}

/// The capture routes alone, under `/api/webhook`: everything the receiver port serves.
pub fn receiver_routes() -> Router {
    Router::new()
        .route("/in", any(capture))
        // the capture URL the panel shows ends in `/`, which `/in/*rest` does not match
        .route("/in/", any(capture))
        .route("/in/*rest", any(capture))
}

/// Where callers elsewhere should send their requests: the receiver port, or why it is not
/// listening.
/// Whether a hit on `path` is kept; for tests.
#[cfg(test)]
pub(crate) fn captured_path(path: &str) -> bool {
    lock(&CAPTURED).iter().any(|h| h.path == path)
}

async fn receiver() -> Json<Value> {
    match crate::server::receiver_port() {
        Ok(port) => Json(json!({ "ok": true, "port": port })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

async fn capture(req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let uri = parts
        .extensions
        .get::<OriginalUri>()
        .map(|o| o.0.clone())
        .unwrap_or_else(|| parts.uri.clone());
    // kept as it came, for rules to match and a replay to send; shown readable (`/订单` rather
    // than `/%E8%AE%A2%E5%8D%95`) where that is not ambiguous
    let raw_path = match uri.path().strip_prefix("/api/webhook/in") {
        Some(rest) if !rest.is_empty() => rest.to_string(),
        _ => "/".to_string(),
    };
    let path = readable_path(&raw_path);
    let raw_query = uri.query().unwrap_or("").to_string();
    let (headers, lossy_headers) = header_list(&parts.headers);
    let peer = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip().to_string());
    let source = source_of(peer, &parts.headers);

    let (kept, body_bytes, body_error, refused) = match tokio::time::timeout(
        BODY_READ_TIMEOUT,
        read_capped(body, BODY_KEEP, BODY_READ_MAX),
    )
    .await
    {
        Ok(Read {
            kept,
            total,
            error,
            over,
        }) => (
            kept,
            total,
            error,
            over.then_some((
                StatusCode::PAYLOAD_TOO_LARGE,
                "the body is larger than 64 MB",
            )),
        ),
        // what had arrived is not at hand once the read is dropped: the hit says why it is empty
        Err(_) => (
            Vec::new(),
            0,
            Some(format!(
                "the body did not arrive within {} s: answered 408",
                BODY_READ_TIMEOUT.as_secs()
            )),
            Some((
                StatusCode::REQUEST_TIMEOUT,
                "the body did not arrive in time",
            )),
        ),
    };
    // a compressed body is shown decoded; the kept bytes stay as they came for the cURL replay
    let wire_cut = body_bytes > BODY_KEEP;
    // a header sent more than once is one list (RFC 9110 §5.3): `gzip` twice is two layers
    let coding = parts
        .headers
        .get_all("content-encoding")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ");
    let (shown, shown_cut, body_encoding, body_decode_error) = shown_body(&coding, &kept, wire_cut);
    let body_lossy = std::str::from_utf8(&shown).is_err() && !(shown_cut && utf8_prefix_ok(&shown));
    let (body, body_base64) = if body_lossy {
        let preview =
            String::from_utf8_lossy(&shown[..shown.len().min(LOSSY_PREVIEW)]).into_owned();
        (
            preview,
            Some(base64::engine::general_purpose::STANDARD.encode(&shown)),
        )
    } else {
        (String::from_utf8_lossy(&shown).into_owned(), None)
    };

    let cfg = lock(&CONFIG).clone();
    let method = parts.method.as_str().to_string();
    let (picked, rule) = cfg.pick(&method, &raw_path);
    let picked = match refused {
        // the receiver's own answer, not the saved one: the caller should know its call was cut
        Some((code, why)) => Resp {
            status: code.as_u16(),
            content_type: "text/plain".into(),
            headers: Vec::new(),
            delay_ms: 0,
            body: format!("conduit webhook receiver: {why}"),
        },
        None => picked.clone(),
    };
    let rule = if refused.is_some() { None } else { rule };
    // sent again to the receiver itself, never to the Host the caller named (anyone reaching the
    // receiver chooses that, `localhost@evil.example` included)
    // (a call arrives only through the receiver, so its port is known; the port it is set to
    // listen on otherwise, never a bare host that means port 80)
    let receiver = format!(
        "localhost:{}",
        crate::server::receiver_port()
            .unwrap_or_else(|_| crate::server::settings::running().webhook_port)
    );
    let replay_url = |q: &str| {
        format!(
            "http://{receiver}{}{}",
            uri.path(),
            if q.is_empty() {
                String::new()
            } else {
                format!("?{q}")
            }
        )
    };
    let url = replay_url(&raw_query);
    let masked_url = replay_url(&mask_query(&raw_query));
    let curl_truncated = kept.len() > CURL_BODY_MAX;
    let inline = &kept[..kept.len().min(CURL_BODY_MAX)];
    let curl = curl_command(&method, &url, &headers, inline);
    let curl_masked = curl_command(&method, &masked_url, &mask_headers(&headers), inline);

    let rec = Arc::new(Captured {
        id: SEQ.fetch_add(1, Ordering::SeqCst),
        at: chrono::Utc::now().to_rfc3339(),
        method,
        path,
        raw_path,
        query: parse_query(&raw_query),
        raw_query,
        headers,
        lossy_headers,
        body,
        body_bytes,
        body_kept_bytes: kept.len(),
        body_truncated: body_bytes > BODY_KEEP,
        body_lossy,
        body_base64,
        body_error,
        body_encoding,
        body_decode_error,
        source,
        response: SentResponse {
            status: picked.status,
            content_type: picked.content_type.clone(),
            body: picked.body.clone(),
            headers: picked.headers.clone(),
            delay_ms: picked.delay_ms,
            rule,
        },
        curl,
        curl_masked,
        curl_truncated,
        raw: Replay {
            url,
            masked_url,
            body: if curl_truncated { kept } else { Vec::new() },
        },
    });

    keep(&mut lock(&CAPTURED), rec.clone());
    let _ = TX.send(rec);

    // shown at once, answered after the delay: the caller's wait is what is being tried
    if picked.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(picked.delay_ms)).await;
    }
    respond(&picked)
}

/// `r` as an HTTP answer. Status, content type and headers were checked when saved; one that
/// still does not fit is left out rather than failing the answer.
fn respond(r: &Resp) -> Response {
    let mut res = (
        StatusCode::from_u16(r.status).unwrap_or(StatusCode::OK),
        r.body.clone(),
    )
        .into_response();
    let h = res.headers_mut();
    if let Ok(v) = axum::http::HeaderValue::from_str(&r.content_type) {
        h.insert(axum::http::header::CONTENT_TYPE, v);
    }
    for (k, v) in &r.headers {
        if let (Ok(k), Ok(v)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            axum::http::HeaderValue::from_str(v),
        ) {
            h.append(k, v);
        }
    }
    res
}

/// `rec` first in `list`, then the oldest dropped past [`CAP_MAX`] hits or [`STORE_MAX`] bytes.
fn keep(list: &mut Vec<Arc<Captured>>, rec: Arc<Captured>) {
    list.insert(0, rec);
    let mut total = 0usize;
    let mut n = 0usize;
    for (i, r) in list.iter().enumerate() {
        total += r.weight();
        if i > 0 && (i >= CAP_MAX || total > STORE_MAX) {
            break;
        }
        n = i + 1;
    }
    list.truncate(n);
}

/// What reading a body came to.
struct Read {
    /// The first bytes, at most the `keep` asked for.
    kept: Vec<u8>,
    /// Bytes that arrived in all.
    total: usize,
    /// Why reading stopped early, if it did.
    error: Option<String>,
    /// More than the hard limit arrived: reading stopped there.
    over: bool,
}

/// The first `keep` bytes of `body`, its whole size, and why reading stopped early if it did:
/// the rest is read and counted so an oversize request still shows up (as truncated) instead of
/// being refused, and a body cut off mid-way is marked rather than stored as complete. Past
/// `limit` bytes reading stops, so no caller holds the receiver with an endless body.
async fn read_capped(body: axum::body::Body, keep: usize, limit: usize) -> Read {
    let mut kept = Vec::new();
    let mut total = 0usize;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                let why = format!(
                    "the body stopped after {total} bytes: {}",
                    crate::server::attempt::describe(&e)
                );
                return Read {
                    kept,
                    total,
                    error: Some(why),
                    over: false,
                };
            }
        };
        total += chunk.len();
        if kept.len() < keep {
            let room = keep - kept.len();
            kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        if total > limit {
            let why = format!(
                "the body is larger than {} MB: stopped reading there and answered 413",
                limit / (1024 * 1024)
            );
            return Read {
                kept,
                total,
                error: Some(why),
                over: true,
            };
        }
    }
    Read {
        kept,
        total,
        error: None,
        over: false,
    }
}

/// Whether `bytes` is valid UTF-8 apart from a character cut off at the very end (a body
/// truncated mid-character is still text).
fn utf8_prefix_ok(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// The body as the panel shows it: `kept` with its `Content-Encoding` undone (capped at what a hit
/// keeps), whether that is cut short, the coding undone, and why it is shown as it came or only in
/// part. A body cut at [`BODY_KEEP`] on the wire decodes as far as it goes.
fn shown_body(
    coding: &str,
    kept: &[u8],
    wire_cut: bool,
) -> (Vec<u8>, bool, Option<String>, Option<String>) {
    if super::encoding::codings(coding).is_none() {
        return (kept.to_vec(), wire_cut, None, None);
    }
    match super::encoding::decode(coding, kept, BODY_KEEP) {
        Ok(d) => {
            let why = if d.cut {
                Some(format!(
                    "decoded, it is longer than {} MB: the first part is shown",
                    BODY_KEEP / (1024 * 1024)
                ))
            } else if wire_cut {
                Some("only the first part arrived in full: what it decodes to is shown".into())
            } else {
                d.error
            };
            (
                d.bytes,
                wire_cut || d.cut,
                Some(coding.trim().to_string()),
                why,
            )
        }
        Err(e) => (kept.to_vec(), wire_cut, None, Some(e)),
    }
}

/// A query string decoded (`+` as space, `%XX` escapes), every pair kept in order.
fn parse_query(raw: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Headers in order, repeated ones kept; a value that is not UTF-8 is shown lossily with a
/// marker, and its name listed.
fn header_list(headers: &HeaderMap) -> (Vec<(String, String)>, Vec<String>) {
    let mut out = Vec::new();
    let mut lossy = Vec::new();
    for (k, v) in headers {
        let name = k.as_str().to_string();
        match v.to_str() {
            Ok(s) => out.push((name, s.to_string())),
            Err(_) => {
                out.push((
                    name.clone(),
                    format!("{}{LOSSY_MARK}", String::from_utf8_lossy(v.as_bytes())),
                ));
                if !lossy.contains(&name) {
                    lossy.push(name);
                }
            }
        }
    }
    (out, lossy)
}

/// Where the request came from: the peer address when known, followed by what a proxy header
/// (`x-forwarded-for`, `x-real-ip`) claims, labelled as such.
fn source_of(peer: Option<String>, headers: &HeaderMap) -> Option<String> {
    let claimed = ["x-forwarded-for", "x-real-ip"].iter().find_map(|h| {
        headers
            .get(*h)
            .and_then(|v| v.to_str().ok())
            .map(|v| format!("{v} (per {h})"))
    });
    match (peer, claimed) {
        (Some(p), Some(c)) => Some(format!("{p}, {c}")),
        (Some(p), None) => Some(p),
        (None, c) => c,
    }
}

/// A cURL command sending `method` `url` with `headers` and `body`, one option per line joined
/// by `\` continuations. Headers cURL sets itself from the request (host, length, transfer
/// encoding, connection) are left out.
fn curl_command(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> String {
    const SKIP: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];
    // the method came from the caller: quoted like everything else, so it cannot run commands
    let mut parts = vec![format!(
        "curl -X {} {}",
        shell_quote(method),
        shell_quote(url)
    )];
    for (k, v) in headers {
        if SKIP.contains(&k.to_ascii_lowercase().as_str()) {
            continue;
        }
        let v = v.strip_suffix(LOSSY_MARK).unwrap_or(v);
        parts.push(format!("-H {}", shell_quote(&format!("{k}: {v}"))));
    }
    let mut prefix = String::new();
    match std::str::from_utf8(body) {
        Ok("") => {}
        Ok(text) => parts.push(format!("--data-binary {}", shell_quote(text))),
        // a cut-off character at the end is still text
        Err(e) if e.error_len().is_none() => parts.push(format!(
            "--data-binary {}",
            shell_quote(&String::from_utf8_lossy(&body[..e.valid_up_to()]))
        )),
        Err(_) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(body);
            prefix = format!("printf %s {} | base64 --decode | ", shell_quote(&b64));
            parts.push("--data-binary @-".into());
        }
    }
    format!("{prefix}{}", parts.join(" \\\n  "))
}

impl Captured {
    /// The hit as the list and the live stream carry it: the body cut to [`PREVIEW_BYTES`]
    /// (`bodyPreview` says so), without its base64 and cURL commands, which `GET /hit` gives.
    fn summary(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            for k in ["curl", "curlMasked", "bodyBase64"] {
                o.remove(k);
            }
            if self.body.len() > PREVIEW_BYTES {
                o.insert("body".into(), json!(cut_text(&self.body, PREVIEW_BYTES)));
                o.insert("bodyPreview".into(), json!(true));
            }
        }
        v
    }

    /// Whether the panel's filter finds `needle` (lower case) in it: method, path, query,
    /// headers or the whole kept body.
    fn has(&self, needle: &str) -> bool {
        self.method.to_lowercase().contains(needle)
            || self.path.to_lowercase().contains(needle)
            || self.raw_path.to_lowercase().contains(needle)
            || self.raw_query.to_lowercase().contains(needle)
            || self.body.to_lowercase().contains(needle)
            || self
                .headers
                .iter()
                .any(|(k, v)| format!("{k}: {v}").to_lowercase().contains(needle))
    }
}

/// At most the first `max` bytes of `s`, cut on a character boundary.
fn cut_text(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[derive(Deserialize)]
struct ListQuery {
    /// Only hits containing this (any case), searched in their whole kept body.
    q: Option<String>,
}

async fn list(axum::extract::Query(lq): axum::extract::Query<ListQuery>) -> Json<Value> {
    let buf: Vec<Arc<Captured>> = lock(&CAPTURED).clone();
    let needle =
        lq.q.map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty());
    let hits: Vec<Value> = buf
        .iter()
        .filter(|h| needle.as_deref().is_none_or(|n| h.has(n)))
        .map(|h| h.summary())
        .collect();
    Json(
        json!({ "ok": true, "captured": hits, "bodyKeepBytes": BODY_KEEP, "previewBytes": PREVIEW_BYTES }),
    )
}

#[derive(Deserialize)]
struct HitQuery {
    id: u64,
}

/// One kept hit whole: its kept body, base64 and cURL commands.
async fn hit(axum::extract::Query(q): axum::extract::Query<HitQuery>) -> Response {
    match lock(&CAPTURED).iter().find(|r| r.id == q.id).cloned() {
        Some(h) => {
            let mut v = serde_json::to_value(h.as_ref()).unwrap_or_default();
            v["ok"] = json!(true);
            Json(v).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no such hit: it was cleared or dropped" })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct CurlQuery {
    id: u64,
    masked: Option<String>,
}

/// The whole cURL command for a kept hit, masked unless `masked=0`.
async fn curl(axum::extract::Query(q): axum::extract::Query<CurlQuery>) -> Response {
    let hit = lock(&CAPTURED).iter().find(|r| r.id == q.id).cloned();
    match hit {
        Some(h) => {
            let masked = q.masked.as_deref() != Some("0");
            let curl = if h.curl_truncated {
                h.full_curl(masked)
            } else if masked {
                h.curl_masked.clone()
            } else {
                h.curl.clone()
            };
            Json(json!({ "ok": true, "id": h.id, "masked": masked, "curl": curl })).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no such hit: it was cleared or dropped" })),
        )
            .into_response(),
    }
}

async fn clear() -> Json<Value> {
    lock(&CAPTURED).clear();
    Json(json!({ "ok": true }))
}

async fn get_config() -> Json<Value> {
    config_json(&lock(&CONFIG))
}

fn config_json(cfg: &RespConfig) -> Json<Value> {
    let mut v = serde_json::to_value(cfg).unwrap_or_default();
    v["ok"] = json!(true);
    Json(v)
}

/// The status a saved response uses: absent or blank means 200; anything else must be an HTTP
/// status code (100–599).
fn parse_status(v: Option<&Value>) -> Result<u16, String> {
    let n = match v {
        None | Some(Value::Null) => return Ok(200),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(200),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(Value::Number(n)) => n.as_u64(),
        _ => None,
    };
    match n {
        Some(n) if (100..=599).contains(&n) => Ok(n as u16),
        _ => Err(format!(
            "status must be a number from 100 to 599, got {}",
            v.map(|v| v.to_string()).unwrap_or_default()
        )),
    }
}

/// A content type that can go out as a header: a newline or other control character in it would
/// make every capture fail to answer.
pub(crate) fn check_content_type(ct: &str) -> Result<(), String> {
    axum::http::HeaderValue::from_str(ct)
        .map(|_| ())
        .map_err(|_| format!("the content type {ct:?} is not a valid header value (no line breaks or control characters)"))
}

/// Headers a response may set: valid names and values, and none that would break how the answer
/// is framed (its length, encoding or connection), which the receiver sets itself.
pub(crate) fn check_header(name: &str, value: &str) -> Result<(), String> {
    const OWN: [&str; 5] = [
        "content-length",
        "transfer-encoding",
        "connection",
        "content-type",
        "host",
    ];
    if axum::http::HeaderName::from_bytes(name.trim().as_bytes()).is_err() {
        return Err(format!("{name:?} is not a valid header name"));
    }
    if OWN.contains(&name.trim().to_ascii_lowercase().as_str()) {
        return Err(format!(
            "{} is set by the receiver{}",
            name.trim(),
            if name.trim().eq_ignore_ascii_case("content-type") {
                "; use Content type"
            } else {
                ""
            }
        ));
    }
    if axum::http::HeaderValue::from_str(value).is_err() {
        return Err(format!(
            "the value of {} is not a valid header value (no line breaks or control characters)",
            name.trim()
        ));
    }
    Ok(())
}

/// Response headers as sent: `[[name, value], …]` or `{name: value}`; blank names dropped.
fn parse_headers(v: Option<&Value>) -> Result<Vec<(String, String)>, String> {
    let pairs: Vec<(String, String)> = match v {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|p| match p.as_array().map(Vec::as_slice) {
                Some([Value::String(k), Value::String(v)]) => Ok((k.clone(), v.clone())),
                _ => Err("headers must be [name, value] pairs".to_string()),
            })
            .collect::<Result<_, _>>()?,
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect(),
        Some(_) => return Err("headers must be [name, value] pairs".into()),
    };
    let mut out = Vec::new();
    for (k, v) in pairs {
        if k.trim().is_empty() {
            continue;
        }
        check_header(&k, &v)?;
        out.push((k.trim().to_string(), v));
    }
    Ok(out)
}

/// One response from its JSON fields; `what` names it in an error ("rule 2").
fn parse_resp(v: &Value, what: &str) -> Result<Resp, String> {
    let at = |e: String| {
        if what.is_empty() {
            e
        } else {
            format!("{what}: {e}")
        }
    };
    let status = parse_status(v.get("status")).map_err(at)?;
    let content_type = v
        .get("contentType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/json")
        .to_string();
    check_content_type(&content_type).map_err(at)?;
    let headers = parse_headers(v.get("headers")).map_err(at)?;
    let delay_ms = match v.get("delayMs") {
        None | Some(Value::Null) => 0,
        Some(Value::String(s)) if s.trim().is_empty() => 0,
        Some(d) => d
            .as_u64()
            .or_else(|| d.as_str().and_then(|s| s.trim().parse().ok()))
            .filter(|n| *n <= DELAY_MAX_MS)
            .ok_or_else(|| {
                at(format!(
                    "the delay must be whole milliseconds from 0 to {DELAY_MAX_MS}, got {d}"
                ))
            })?,
    };
    let body = v
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Resp {
        status,
        content_type,
        headers,
        delay_ms,
        body,
    })
}

/// A saved response and its rules from the JSON the panel sends (and keeps), checked.
fn parse_config(v: &Value) -> Result<RespConfig, String> {
    let default = parse_resp(v, "")?;
    let mut rules = Vec::new();
    if let Some(list) = v.get("rules").filter(|r| !r.is_null()) {
        let list = list.as_array().ok_or("rules must be a list")?;
        for (i, r) in list.iter().enumerate() {
            let what = format!("rule {}", i + 1);
            let method = r
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_uppercase();
            let method = if method == "ANY" || method == "*" {
                String::new()
            } else {
                method
            };
            if !method.is_empty() && axum::http::Method::from_bytes(method.as_bytes()).is_err() {
                return Err(format!("{what}: {method:?} is not an HTTP method"));
            }
            let path = r
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !path.starts_with('/') {
                return Err(format!("{what}: the path must start with / (the part after the capture URL, e.g. /retry or /orders/*)"));
            }
            rules.push(Rule {
                method,
                path,
                resp: parse_resp(r, &what)?,
            });
        }
    }
    Ok(RespConfig { default, rules })
}

async fn set_config(Json(b): Json<Value>) -> Response {
    let cfg = match parse_config(&b) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    };
    *lock(&CONFIG) = cfg.clone();
    config_json(&cfg).into_response()
}

/// A hit as the AI assistant reads it: credential headers and query values blanked, the body
/// cut to what it is sent.
fn for_ai(h: &Captured) -> Value {
    for_ai_cut(h, crate::server::ai::assistant::RESULT_BODY_MAX)
}

/// [`for_ai`] with the body cut to `max` bytes; also the status it was answered with.
fn for_ai_cut(h: &Captured, max: usize) -> Value {
    let body = cut_text(&h.body, max);
    let cut = body.len() < h.body.len();
    json!({
        "at": h.at,
        "method": h.method,
        "path": h.path,
        "rawPath": h.raw_path,
        "query": mask_query(&h.raw_query),
        "headers": mask_headers(&h.headers),
        "body": body,
        "bodyCut": cut || h.body_truncated,
        "bodyLossy": h.body_lossy,
        "answered": h.response.status,
    })
}

/// Body bytes each hit carries in [`recent`]: a list is for finding a call, `watch` reads one whole.
const RECENT_BODY_MAX: usize = 4 * 1024;

/// The latest `count` hits kept, newest first, the ones containing `contains` only (in what the
/// assistant reads of them, secrets masked), each body cut to [`RECENT_BODY_MAX`]; and how many
/// are kept in all.
pub(crate) fn recent(count: usize, contains: Option<&str>) -> (Vec<Value>, usize) {
    let kept: Vec<Arc<Captured>> = lock(&CAPTURED).clone();
    let hits = kept
        .iter()
        .filter(|h| hit_matches(h, contains))
        .take(count)
        .map(|h| crate::server::ai::mask::mask_for_ai(for_ai_cut(h, RECENT_BODY_MAX)))
        .collect();
    (hits, kept.len())
}

/// Whether a hit is the one waited for: `contains` found in what the assistant reads of it
/// (secrets masked), so a guess cannot find out a masked value one character at a time.
fn hit_matches(h: &Captured, contains: Option<&str>) -> bool {
    contains.is_none_or(|c| {
        crate::server::ai::mask::has_text(&crate::server::ai::mask::mask_for_ai(for_ai(h)), c)
    })
}

/// A hit that matches `contains`: the latest one kept from the last `look_back`, else the next
/// to arrive within `timeout`. Also how many others arrived meanwhile.
/// The kept list is newest first, so the first match in it is the latest.
pub(crate) async fn wait_hit(
    contains: Option<&str>,
    look_back: std::time::Duration,
    timeout: std::time::Duration,
) -> (Option<Value>, usize) {
    // subscribed first, so a hit arriving while the kept ones are searched is not missed
    let mut rx = TX.subscribe();
    let since = chrono::Utc::now() - chrono::Duration::from_std(look_back).unwrap_or_default();
    let kept: Vec<Arc<Captured>> = lock(&CAPTURED).clone();
    let recent = kept.iter().find(|h| {
        chrono::DateTime::parse_from_rfc3339(&h.at).is_ok_and(|t| t >= since)
            && hit_matches(h, contains)
    });
    if let Some(h) = recent {
        return (Some(for_ai(h)), 0);
    }
    let mut others = 0;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(h)) if hit_matches(&h, contains) => return (Some(for_ai(&h)), others),
            Ok(Ok(_)) => others += 1,
            Ok(Err(broadcast::error::RecvError::Lagged(n))) => others += n as usize,
            Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => return (None, others),
        }
    }
}

async fn stream() -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = TX.subscribe();
    let ready = tokio_stream::once(Ok(Event::default().event("ready").data("listening")));
    let hits = BroadcastStream::new(rx).map(|res| {
        Ok(match res {
            Ok(rec) => Event::default()
                .event("hit")
                .data(rec.summary().to_string()),
            // this listener fell behind; the hits are still in the list
            Err(BroadcastStreamRecvError::Lagged(n)) => Event::default()
                .event("lagged")
                .data(json!({ "dropped": n }).to_string()),
        })
    });
    Sse::new(ready.chain(hits)).keep_alive(crate::server::keep_alive())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by the tests that subscribe to new hits, so one does not see another's subscription.
    static TX_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A stream whose client went away is dropped promptly, even with nothing to send, and
    /// releases what it held (here, its subscription to new hits).
    #[tokio::test]
    async fn a_stream_whose_client_left_is_dropped_within_one_keep_alive() {
        let _serial = TX_TESTS.lock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, routes()).await.unwrap() });
        let before = TX.receiver_count();
        let mut res = reqwest::get(format!("http://{addr}/stream")).await.unwrap();
        let _first = res.chunk().await.unwrap();
        assert_eq!(
            TX.receiver_count(),
            before + 1,
            "subscribed while connected"
        );
        drop(res);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        while TX.receiver_count() > before && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(
            TX.receiver_count(),
            before,
            "released after the client left"
        );
    }

    #[test]
    fn a_query_is_decoded_and_keeps_repeated_keys() {
        let q = parse_query("a=1&a=2&name=J%C3%BCrgen+M&empty&x=%2B");
        assert_eq!(
            q,
            vec![
                ("a".into(), "1".into()),
                ("a".into(), "2".into()),
                ("name".into(), "Jürgen M".into()),
                ("empty".into(), "".into()),
                ("x".into(), "+".into()),
            ]
        );
    }

    #[test]
    fn repeated_and_non_utf8_headers_are_kept() {
        let mut h = HeaderMap::new();
        h.append("x-tag", "a".parse().unwrap());
        h.append("x-tag", "b".parse().unwrap());
        h.append(
            "x-raw",
            axum::http::HeaderValue::from_bytes(b"caf\xe9").unwrap(),
        );
        let (list, lossy) = header_list(&h);
        assert_eq!(list.iter().filter(|(k, _)| k == "x-tag").count(), 2);
        let raw = &list.iter().find(|(k, _)| k == "x-raw").unwrap().1;
        assert!(raw.ends_with(LOSSY_MARK), "{raw}");
        assert_eq!(lossy, vec!["x-raw".to_string()]);
    }

    #[test]
    fn a_status_is_checked_not_replaced() {
        assert_eq!(parse_status(None), Ok(200));
        assert_eq!(parse_status(Some(&json!(""))), Ok(200));
        assert_eq!(parse_status(Some(&json!(404))), Ok(404));
        assert_eq!(parse_status(Some(&json!("201"))), Ok(201));
        assert!(parse_status(Some(&json!(0))).is_err());
        assert_eq!(parse_status(Some(&json!(599))), Ok(599));
        assert!(parse_status(Some(&json!(600))).is_err());
        assert!(parse_status(Some(&json!(1000))).is_err());
        assert!(parse_status(Some(&json!("abc"))).is_err());
    }

    #[test]
    fn a_hostile_method_is_quoted_not_run() {
        let c = curl_command("GET`touch /tmp/x`|$(id)", "http://h/", &[], b"");
        assert!(c.starts_with("curl -X 'GET`touch /tmp/x`|$(id)' "), "{c}");
    }

    #[test]
    fn curl_quotes_everything_and_has_no_blank_lines() {
        let c = curl_command(
            "POST",
            "http://localhost:1420/api/webhook/in/x?a=1&b=it's",
            &[
                ("host".into(), "localhost".into()),
                ("content-type".into(), "application/json".into()),
                ("x-quote".into(), "it's".into()),
            ],
            b"{\"a\":1}\n\n{\"b\":2}",
        );
        assert!(!c.contains("\n\n"), "{c}");
        assert!(c.lines().all(|l| !l.trim().is_empty()), "{c}");
        assert!(c.contains("'x-quote: it'\\''s'"), "{c}");
        assert!(
            c.contains("--data-binary $'{\"a\":1}\\n\\n{\"b\":2}'"),
            "{c}"
        );
        assert!(!c.to_lowercase().contains("-h 'host:"), "{c}");
        let lines: Vec<&str> = c.lines().collect();
        for l in &lines[..lines.len() - 1] {
            assert!(l.ends_with(" \\"), "continuation missing: {l}");
        }
    }

    #[test]
    fn a_proxy_claim_is_labelled() {
        let mut h = HeaderMap::new();
        assert_eq!(
            source_of(Some("10.0.0.2".into()), &h),
            Some("10.0.0.2".into())
        );
        h.insert("x-forwarded-for", "1.2.3.4".parse().unwrap());
        assert_eq!(
            source_of(None, &h),
            Some("1.2.3.4 (per x-forwarded-for)".into())
        );
    }

    #[test]
    fn a_body_cut_mid_character_is_still_text() {
        let s = "añb".as_bytes();
        assert!(utf8_prefix_ok(&s[..2]));
        assert!(!utf8_prefix_ok(b"a\xffb"));
    }

    #[tokio::test]
    async fn an_oversize_body_is_kept_in_part_and_counted() {
        let body = axum::body::Body::from(vec![b'x'; 25]);
        let r = read_capped(body, 10, 100).await;
        assert_eq!(r.kept.len(), 10);
        assert_eq!(r.total, 25);
        assert!(r.error.is_none() && !r.over);
    }

    #[tokio::test]
    async fn a_body_past_the_hard_limit_stops_being_read() {
        let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
            (0..10).map(|_| Ok(vec![b'x'; 10])).collect();
        let body = axum::body::Body::from_stream(futures_util::stream::iter(chunks));
        let r = read_capped(body, 5, 25).await;
        assert!(r.over, "past the limit");
        assert_eq!(r.total, 30, "stopped at the first chunk past it");
        assert!(r.error.unwrap().contains("answered 413"));
    }

    #[tokio::test]
    async fn a_body_that_breaks_off_is_marked() {
        let chunks: Vec<Result<&'static [u8], std::io::Error>> = vec![
            Ok(b"abc"),
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset",
            )),
        ];
        let body = axum::body::Body::from_stream(futures_util::stream::iter(chunks));
        let r = read_capped(body, 10, 100).await;
        assert_eq!((r.kept.as_slice(), r.total), (&b"abc"[..], 3));
        let err = r.error.expect("a body error");
        assert!(
            err.contains("after 3 bytes") && err.contains("connection reset"),
            "{err}"
        );
    }

    #[test]
    fn credentials_are_masked_in_the_shared_curl() {
        assert!(
            is_sensitive("Authorization")
                && is_sensitive("x-hub-signature-256")
                && is_sensitive("cookie")
        );
        assert!(!is_sensitive("content-type"));
        assert_eq!(
            mask_query("a=1&access_token=s3cret&api%5Fkey=k"),
            "a=1&access_token=•••&api%5Fkey=•••"
        );
        assert_eq!(mask_query(""), "");
    }

    fn hit(id: u64, body: usize) -> Arc<Captured> {
        Arc::new(Captured {
            id,
            at: String::new(),
            method: "POST".into(),
            path: "/".into(),
            raw_path: "/".into(),
            raw_query: String::new(),
            query: vec![],
            headers: vec![],
            lossy_headers: vec![],
            body: "x".repeat(body),
            body_bytes: body,
            body_kept_bytes: body,
            body_truncated: false,
            body_lossy: false,
            body_base64: None,
            body_error: None,
            body_encoding: None,
            body_decode_error: None,
            source: None,
            response: SentResponse {
                status: 200,
                content_type: String::new(),
                body: String::new(),
                headers: vec![],
                delay_ms: 0,
                rule: None,
            },
            curl: String::new(),
            curl_masked: String::new(),
            curl_truncated: false,
            raw: Replay::default(),
        })
    }

    #[test]
    fn kept_hits_are_bounded_by_count_and_by_bytes() {
        let mut list = Vec::new();
        for i in 0..(CAP_MAX as u64 + 5) {
            keep(&mut list, hit(i, 10));
        }
        assert_eq!(list.len(), CAP_MAX);
        assert_eq!(list[0].id, CAP_MAX as u64 + 4);
        let mut list = Vec::new();
        for i in 0..100 {
            keep(&mut list, hit(i, BODY_KEEP));
        }
        assert!(
            list.iter().map(|r| r.weight()).sum::<usize>() <= STORE_MAX,
            "{}",
            list.len()
        );
        assert_eq!(list[0].id, 99);
        let mut list = Vec::new();
        keep(&mut list, hit(0, STORE_MAX * 2));
        assert_eq!(list.len(), 1, "the newest hit is always kept");
    }

    #[tokio::test]
    async fn a_large_or_binary_body_is_capped_and_its_curl_built_on_request() {
        let app = Router::new().nest("/api/webhook", routes().merge(receiver_routes()));
        let addr = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            addr
        };
        let client = reqwest::Client::new();
        let big = vec![b'a'; BODY_KEEP + 10];
        client
            .post(format!("http://{addr}/api/webhook/in/big?token=t1"))
            .header("authorization", "Bearer s3cret")
            .body(big)
            .send()
            .await
            .unwrap();
        let bin = vec![0xffu8, 0x00, 0x10];
        client
            .post(format!("http://{addr}/api/webhook/in/bin"))
            .body(bin)
            .send()
            .await
            .unwrap();

        let list: Value = client
            .get(format!("http://{addr}/api/webhook/list"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        let hits = list["captured"].as_array().unwrap();
        let big = hits.iter().find(|h| h["path"] == "/big").unwrap();
        assert_eq!(
            (
                big["bodyBytes"].as_u64(),
                big["bodyKeptBytes"].as_u64(),
                big["bodyTruncated"].as_bool()
            ),
            (
                Some(BODY_KEEP as u64 + 10),
                Some(BODY_KEEP as u64),
                Some(true)
            )
        );
        assert_eq!(big["curlTruncated"], true);
        assert_eq!(
            big["body"].as_str().unwrap().len(),
            PREVIEW_BYTES,
            "the list carries a preview"
        );
        assert!(big.get("bodyBase64").is_none());
        // the whole hit comes on request
        let whole = |path: &'static str| {
            let id = hits.iter().find(|h| h["path"] == path).unwrap()["id"]
                .as_u64()
                .unwrap();
            let client = client.clone();
            async move {
                client
                    .get(format!("http://{addr}/api/webhook/hit?id={id}"))
                    .send()
                    .await
                    .unwrap()
                    .bytes()
                    .await
                    .map(|b| serde_json::from_slice::<Value>(&b).unwrap())
                    .unwrap()
            }
        };
        let big_whole = whole("/big").await;
        assert_eq!(big_whole["body"].as_str().unwrap().len(), BODY_KEEP);
        assert!(big_whole["curl"].as_str().unwrap().len() < CURL_BODY_MAX + 1024);
        let bin = whole("/bin").await;
        assert_eq!(bin["bodyLossy"], true);
        assert_eq!(bin["bodyBase64"], "/wAQ");
        assert!(
            bin["curl"]
                .as_str()
                .unwrap()
                .starts_with("printf %s '/wAQ' | base64 --decode | curl"),
            "{}",
            bin["curl"]
        );

        let id = big["id"].as_u64().unwrap();
        let full: Value = client
            .get(format!("http://{addr}/api/webhook/curl?id={id}"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        let c = full["curl"].as_str().unwrap();
        assert!(
            c.len() > BODY_KEEP && !c.contains("s3cret") && !c.contains("t1"),
            "masked by default"
        );
        let raw: Value = client
            .get(format!("http://{addr}/api/webhook/curl?id={id}&masked=0"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        assert!(raw["curl"].as_str().unwrap().contains("s3cret"));
        let missing = client
            .get(format!("http://{addr}/api/webhook/curl?id=999999999"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);
    }

    #[tokio::test]
    async fn a_look_back_wait_returns_the_latest_matching_call() {
        let _serial = TX_TESTS.lock().await;
        let tag = format!("lookback-{}", std::process::id());
        for (i, word) in ["older", "newer"].iter().enumerate() {
            let mut h = (*hit(9_000_000 + i as u64, 0)).clone();
            h.at = chrono::Utc::now().to_rfc3339();
            h.body = format!("{tag} {word}");
            keep(&mut lock(&CAPTURED), Arc::new(h));
        }
        let (found, _) = wait_hit(
            Some(&tag),
            std::time::Duration::from_secs(60),
            std::time::Duration::from_millis(10),
        )
        .await;
        assert_eq!(found.unwrap()["body"], format!("{tag} newer"));
        let (list, _) = recent(5, Some(&tag));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["body"], format!("{tag} newer"), "newest first");
    }

    #[test]
    fn a_saved_response_is_checked_whole() {
        let ok = parse_config(&json!({
            "status": "201", "contentType": "text/plain", "body": "hi", "delayMs": 250,
            "headers": [["access-control-allow-origin", "*"], ["", "dropped"]],
            "rules": [{ "method": "post", "path": "/retry", "status": 500, "body": "later" },
                      { "method": "any", "path": "/orders/*", "status": 404 }],
        }))
        .unwrap();
        assert_eq!((ok.default.status, ok.default.delay_ms), (201, 250));
        assert_eq!(
            ok.default.headers,
            vec![("access-control-allow-origin".to_string(), "*".to_string())]
        );
        assert_eq!(ok.pick("POST", "/retry").0.status, 500);
        assert_eq!(ok.pick("POST", "/retry").1.as_deref(), Some("POST /retry"));
        assert_eq!(
            ok.pick("GET", "/retry").0.status,
            201,
            "another method: the default"
        );
        assert_eq!(ok.pick("GET", "/orders/7").0.status, 404, "a prefix rule");
        for (bad, why) in [
            (
                json!({ "contentType": "text/plain\r\nx-evil: 1" }),
                "not a valid header value",
            ),
            (
                json!({ "headers": [["content-length", "9"]] }),
                "set by the receiver",
            ),
            (
                json!({ "headers": [["bad name", "v"]] }),
                "not a valid header name",
            ),
            (
                json!({ "headers": [["x-a", "v\nw"]] }),
                "not a valid header value",
            ),
            (json!({ "delayMs": 999_999 }), "from 0 to 60000"),
            (
                json!({ "rules": [{ "path": "retry" }] }),
                "must start with /",
            ),
            (
                json!({ "rules": [{ "path": "/x", "status": 42 }] }),
                "rule 1: status",
            ),
        ] {
            let e = parse_config(&bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        let empty = parse_config(&json!({})).unwrap();
        assert_eq!(
            (
                empty.default.status,
                empty.default.content_type.as_str(),
                empty.default.body.as_str()
            ),
            (200, "application/json", "")
        );
    }

    #[test]
    fn an_answer_carries_its_headers_and_content_type() {
        let r = respond(&Resp {
            status: 503,
            content_type: "text/plain".into(),
            headers: vec![
                ("retry-after".into(), "5".into()),
                ("x-a".into(), "1".into()),
                ("x-a".into(), "2".into()),
            ],
            delay_ms: 0,
            body: "busy".into(),
        });
        assert_eq!(r.status(), 503);
        assert_eq!(r.headers()["content-type"], "text/plain");
        assert_eq!(r.headers()["retry-after"], "5");
        assert_eq!(
            r.headers().get_all("x-a").iter().count(),
            2,
            "a repeated header is kept"
        );
    }

    #[test]
    fn the_list_carries_a_preview_and_the_hit_route_the_whole_body() {
        let big = hit(1, PREVIEW_BYTES * 3);
        let s = big.summary();
        assert_eq!(s["body"].as_str().unwrap().len(), PREVIEW_BYTES);
        assert_eq!(s["bodyPreview"], true);
        assert!(s.get("curl").is_none() && s.get("curlMasked").is_none());
        assert!(big.has("xxx") && !big.has("nothing-like-this"));
        let small = hit(2, 10).summary();
        assert!(small.get("bodyPreview").is_none());
    }

    #[test]
    fn a_poisoned_lock_still_opens() {
        let m = std::sync::Arc::new(Mutex::new(1));
        let m2 = m.clone();
        let _ = std::thread::spawn(move || {
            let _g = m2.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(m.is_poisoned());
        assert_eq!(*lock(&m), 1);
    }
    #[tokio::test]
    async fn the_capture_url_as_shown_a_decoded_path_and_a_gzip_body() {
        use std::io::Write;
        let app = Router::new().nest("/api/webhook", routes().merge(receiver_routes()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let tag = format!("shown-{}", std::process::id());
        // the URL the panel shows and copies ends in `/`: it must answer and be captured
        let res = client
            .post(format!("http://{addr}/api/webhook/in/?tag={tag}"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        // a path in Chinese is shown decoded, like the query
        client
            .get(format!(
                "http://{addr}/api/webhook/in/%E8%AE%A2%E5%8D%95/7?tag={tag}"
            ))
            .send()
            .await
            .unwrap();
        // a gzip body is shown decoded; its cURL still sends the bytes that came
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(br#"{"order":7}"#).unwrap();
        client
            .post(format!("http://{addr}/api/webhook/in/gz?tag={tag}"))
            .header("content-encoding", "gzip")
            .body(e.finish().unwrap())
            .send()
            .await
            .unwrap();
        let list: Value = client
            .get(format!("http://{addr}/api/webhook/list?q={tag}"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        let hits = list["captured"].as_array().unwrap();
        assert!(hits.iter().any(|h| h["path"] == "/"), "{list}");
        assert!(hits.iter().any(|h| h["path"] == "/订单/7"), "{list}");
        let gz = hits.iter().find(|h| h["path"] == "/gz").unwrap();
        assert_eq!(gz["body"], r#"{"order":7}"#);
        assert_eq!(gz["bodyEncoding"], "gzip");
        assert_eq!(gz["bodyLossy"], false);
        let id = gz["id"].as_u64().unwrap();
        let curl: Value = client
            .get(format!("http://{addr}/api/webhook/curl?id={id}&masked=0"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .map(|b| serde_json::from_slice(&b).unwrap())
            .unwrap();
        let c = curl["curl"].as_str().unwrap();
        assert!(
            c.starts_with("printf %s ") && c.contains("content-encoding: gzip"),
            "{c}"
        );
    }

    #[test]
    fn a_path_reads_decoded_only_where_that_is_not_ambiguous() {
        assert_eq!(readable_path("/%E8%AE%A2%E5%8D%95/7"), "/订单/7");
        // an escaped separator, `%` itself, a control character and bytes that are not UTF-8 stay
        // escaped; plain text escapes are decoded
        assert_eq!(
            readable_path("/a%3Fb/c%2Fd/%2e%2e/%FF/%25/%0A/%23x%20y"),
            "/a%3Fb/c%2Fd/../%FF/%25/%0A/%23x y"
        );
        // a character cut in the middle keeps its escapes; one whole after it is decoded
        assert_eq!(readable_path("/%E8%AE%E8%AE%A2"), "/%E8%AE订");
        assert_eq!(readable_path("/100%/%zz"), "/100%/%zz");
    }

    #[test]
    fn a_rule_matches_the_path_as_received_in_one_spelling() {
        let rule = |path: &str| Rule {
            method: String::new(),
            path: path.into(),
            resp: Resp::default(),
        };
        // a rule typed in Chinese, or escaped in either case, matches the call as it came
        for typed in ["/订单", "/%e8%ae%a2%e5%8d%95", "/%E8%AE%A2%E5%8D%95"] {
            assert!(rule(typed).matches("GET", "/%E8%AE%A2%E5%8D%95"), "{typed}");
        }
        // an escaped `/` is not a real one: not under `/a/*`, and matched by a rule written so
        assert!(!rule("/a/*").matches("GET", "/a%2Fb"));
        assert!(rule("/a/*").matches("GET", "/a/b"));
        assert!(rule("/a%2Fb").matches("GET", "/a%2fb"));
        assert!(!rule("/a/b").matches("GET", "/a%2Fb"));
        // the escape of a plain letter is that letter
        assert!(rule("/retry").matches("POST", "/r%65try"));
        // a rule written as the path is shown, or as an older Conduit saved it decoded, matches
        // the call that escaped what it shows decoded
        for (raw, shown) in [
            ("/a%3Bb", "/a;b"),
            ("/u/a%40b.com", "/u/a@b.com"),
            ("/x%3Ay%2Cz%24%21%28%29%27%3D%26%2B", "/x:y,z$!()'=&+"),
        ] {
            assert_eq!(readable_path(raw), shown);
            assert!(rule(shown).matches("GET", raw), "{shown}");
            assert!(rule(raw).matches("GET", shown), "{raw}");
        }
        // an escaped `*` is shown and compared escaped: copied into a rule it is no wildcard
        assert_eq!(readable_path("/a%2A"), "/a%2A");
        assert!(rule("/a%2A").matches("GET", "/a%2a"));
        assert!(!rule("/a%2A").matches("GET", "/ab"));
        // a `%` that starts no escape, as an older Conduit saved a rule for `/100%25`
        assert!(rule("/100%").matches("GET", "/100%25"));
        assert!(!rule("/100%").matches("GET", "/100"));
    }

    #[tokio::test]
    async fn a_call_keeps_its_raw_path_and_is_replayed_to_the_receiver_not_its_host() {
        use std::io::Write;
        let app = Router::new().nest("/api/webhook", routes().merge(receiver_routes()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        let tag = format!("raw-{}", std::process::id());
        client
            .post(format!(
                "http://{addr}/api/webhook/in/a%3Fb/c%2Fd?tag={tag}"
            ))
            .header("host", "localhost@evil.example")
            .send()
            .await
            .unwrap();
        // empty, though it says gzip (a HEAD or an empty POST from a server that compresses all)
        client
            .post(format!("http://{addr}/api/webhook/in/empty?tag={tag}"))
            .header("content-encoding", "gzip")
            .send()
            .await
            .unwrap();
        // gzip applied twice, in two headers
        let gz = |b: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(b).unwrap();
            e.finish().unwrap()
        };
        client
            .post(format!("http://{addr}/api/webhook/in/twice?tag={tag}"))
            .header("content-encoding", "gzip")
            .header("content-encoding", "gzip")
            .body(gz(&gz(b"unwrapped twice")))
            .send()
            .await
            .unwrap();
        let get = |url: String| {
            let client = client.clone();
            async move {
                let b = client.get(url).send().await.unwrap().bytes().await.unwrap();
                serde_json::from_slice::<Value>(&b).unwrap()
            }
        };
        let list = get(format!("http://{addr}/api/webhook/list?q={tag}")).await;
        let hits = list["captured"].as_array().unwrap();
        let odd = hits
            .iter()
            .find(|h| h["rawPath"] == "/a%3Fb/c%2Fd")
            .expect("raw path kept");
        assert_eq!(
            odd["path"], "/a%3Fb/c%2Fd",
            "nothing in it reads as a separator"
        );
        let empty = hits.iter().find(|h| h["path"] == "/empty").unwrap();
        assert!(empty.get("bodyDecodeError").is_none(), "{empty}");
        let twice = hits.iter().find(|h| h["path"] == "/twice").unwrap();
        assert_eq!(twice["body"], "unwrapped twice", "{twice}");
        let id = odd["id"].as_u64().unwrap();
        let curl = get(format!("http://{addr}/api/webhook/curl?id={id}&masked=0")).await;
        let c = curl["curl"].as_str().unwrap();
        assert!(
            c.contains("'http://localhost") && c.contains("/api/webhook/in/a%3Fb/c%2Fd?tag="),
            "{c}"
        );
        assert!(!c.contains("evil.example"), "{c}");
    }

    #[test]
    fn a_body_that_is_not_in_its_coding_is_shown_as_it_came() {
        let (shown, _, coding, why) = shown_body("gzip", b"plain", false);
        assert_eq!((shown.as_slice(), coding), (&b"plain"[..], None));
        assert!(why.unwrap().contains("could not decode gzip"));
        let (shown, cut, coding, why) = shown_body("", b"plain", false);
        assert_eq!(
            (shown.as_slice(), cut, coding, why),
            (&b"plain"[..], false, None, None)
        );
    }
}
