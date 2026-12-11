use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{routing::post, Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::server::attempt::{Attempt, Reply};

const BODY_MAX: usize = 2_000_000;
/// The most redirects followed, as browsers and curl stop too.
const REDIRECTS_MAX: usize = 10;
/// How much of a text request body the attempt's record keeps.
const LOGGED_BODY_MAX: usize = 20_000;

pub fn routes() -> Router {
    Router::new().route("/send", post(send))
}

#[derive(Deserialize)]
struct FormField {
    key: String,
    value: String,
}

#[derive(Deserialize)]
struct FilePart {
    field: String,
    name: String,
    #[serde(rename = "contentB64")]
    content_b64: String,
}

#[derive(Deserialize)]
struct SendReq {
    url: Option<String>,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    #[serde(rename = "bodyKind")]
    body_kind: Option<String>,
    body: Option<String>,
    form: Option<Vec<FormField>>,
    files: Option<Vec<FilePart>>,
    /// A number, whole or not; one below 1 ms (or not finite) means the default.
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<f64>,
    /// Follow redirects (the default), or answer with the redirect itself.
    #[serde(rename = "followRedirects")]
    follow_redirects: Option<bool>,
    /// Send even when the server's certificate cannot be verified (a self-signed dev server).
    insecure: Option<bool>,
}

async fn send(Json(req): Json<SendReq>) -> Json<Value> {
    let url = req.url.unwrap_or_default();
    let method = req.method.unwrap_or_else(|| "GET".into()).to_uppercase();
    let body_kind = req.body_kind.unwrap_or_else(|| "raw".into());
    let timeout_ms = req
        .timeout_ms
        .filter(|t| t.is_finite() && *t >= 1.0)
        .map(|t| t as u64)
        .unwrap_or(15000);
    let follow = req.follow_redirects.unwrap_or(true);

    // caller headers, lowercased; a caller content-type wins over auto ones
    let mut h: HashMap<String, String> = HashMap::new();
    for (k, v) in req.headers.unwrap_or_default() {
        if !v.is_empty() {
            h.insert(k.to_lowercase(), v);
        }
    }
    h.entry("user-agent".into()).or_insert_with(user_agent);

    // refused before sending: the same failure shape (and record) as a failed send
    let not_sent = |message: &str| {
        let attempt = Attempt::start(&method, &url, h.clone(), Value::Null, 0);
        let (error, log) = attempt.not_sent("request", message);
        Json(
            json!({ "ok": false, "stage": "request", "error": message, "detail": error, "durationMs": 0, "log": log }),
        )
    };
    if url.trim().is_empty() {
        return not_sent("missing url");
    }

    // each redirect followed, so a 302 to a login page does not pass for the page itself
    let hops: Arc<Mutex<Vec<Value>>> = Arc::default();
    let policy = if follow {
        let hops = hops.clone();
        reqwest::redirect::Policy::custom(move |a| {
            if a.previous().len() >= REDIRECTS_MAX {
                return a.error(format!("more than {REDIRECTS_MAX} redirects"));
            }
            hops.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(json!({ "status": a.status().as_u16(), "url": a.url().as_str() }));
            a.follow()
        })
    } else {
        reqwest::redirect::Policy::none()
    };
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(policy)
        .danger_accept_invalid_certs(req.insecure.unwrap_or(false))
        .build()
    {
        Ok(c) => c,
        Err(e) => return not_sent(&crate::server::attempt::describe(&e)),
    };

    let method_parsed = match reqwest::Method::from_bytes(method.as_bytes()) {
        Ok(m) => m,
        Err(e) => return not_sent(&format!("bad method {method:?}: {e}")),
    };
    let mut rb = client.request(method_parsed, &url);

    // What the record shows of the body, and its size on the wire (multipart: its parts).
    let mut logged_body = Value::Null;
    let mut body_bytes = 0usize;
    let no_body = method == "GET" || method == "HEAD";
    if !no_body && body_kind != "none" {
        match body_kind.as_str() {
            "form" => {
                let pairs: Vec<(String, String)> = req
                    .form
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|f| !f.key.is_empty())
                    .map(|f| (f.key, f.value))
                    .collect();
                body_bytes = pairs.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
                logged_body = json!(pairs.iter().cloned().collect::<HashMap<_, _>>());
                rb = rb.form(&pairs);
                h.remove("content-type"); // reqwest sets it
            }
            "multipart" => {
                let mut mp = reqwest::multipart::Form::new();
                let mut fields = HashMap::new();
                let mut files = Vec::new();
                for f in req.form.unwrap_or_default() {
                    if !f.key.is_empty() {
                        body_bytes += f.value.len();
                        fields.insert(f.key.clone(), f.value.clone());
                        mp = mp.text(f.key, f.value);
                    }
                }
                for f in req.files.unwrap_or_default() {
                    if f.field.is_empty() || f.name.is_empty() {
                        continue;
                    }
                    // a file that cannot be decoded is refused, never uploaded as an empty one
                    let bytes = match base64::engine::general_purpose::STANDARD
                        .decode(f.content_b64.as_bytes())
                    {
                        Ok(b) => b,
                        Err(e) => {
                            return not_sent(&format!(
                                "file {:?} (field {:?}) could not be read: bad base64: {e}",
                                f.name, f.field
                            ))
                        }
                    };
                    body_bytes += bytes.len();
                    files.push(json!({ "field": f.field, "name": f.name, "bytes": bytes.len() }));
                    // typed from the file name, as curl and browsers do: some servers refuse an untyped part
                    let mime = mime_guess::from_path(&f.name).first_or_octet_stream();
                    let part = reqwest::multipart::Part::bytes(bytes).file_name(f.name);
                    let part = match part.mime_str(mime.as_ref()) {
                        Ok(p) => p,
                        Err(e) => return not_sent(&format!("file type {mime}: {e}")),
                    };
                    mp = mp.part(f.field, part);
                }
                logged_body = json!({ "fields": fields, "files": files });
                rb = rb.multipart(mp);
                h.remove("content-type"); // reqwest sets boundary
            }
            _ => {
                let raw = req.body.unwrap_or_default();
                body_bytes = raw.len();
                logged_body = Value::String(logged_text(&raw));
                rb = rb.body(raw); // raw
            }
        }
    }

    for (k, v) in &h {
        rb = rb.header(k, v);
    }

    let attempt = Attempt::start(&method, &url, h.clone(), logged_body, body_bytes);
    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            let dur = attempt.elapsed_ms();
            let timed_out = e.is_timeout();
            let stage = if timed_out { "timeout" } else { "network" };
            let (error, log) = attempt
                .failed(stage, &e.without_url(), timed_out, timeout_ms)
                .await;
            return Json(
                json!({ "ok": false, "stage": error["stage"], "error": error["message"], "detail": error, "durationMs": dur, "log": log }),
            );
        }
    };

    let mut resp = resp;
    let status = resp.status();
    let final_url = resp.url().to_string();
    let redirects = std::mem::take(&mut *hops.lock().unwrap_or_else(|e| e.into_inner()));
    let status_text = status.canonical_reason().unwrap_or("").to_string();
    let mut resp_headers: HashMap<String, String> = HashMap::new();
    for (k, v) in resp.headers() {
        resp_headers.insert(k.as_str().to_string(), header_text(v.as_bytes()));
    }
    let ct = resp_headers
        .get("content-type")
        .cloned()
        .unwrap_or_default()
        .to_lowercase();

    // read up to BODY_MAX and stop: an endless or multi-GB answer never fills memory
    let declared = resp.content_length();
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                let room = BODY_MAX - buf.len();
                if c.len() > room {
                    buf.extend_from_slice(&c[..room]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&c);
            }
            Ok(None) => break,
            Err(e) => {
                let dur = attempt.elapsed_ms();
                let timed_out = e.is_timeout();
                let (error, log) = attempt
                    .failed("body", &e.without_url(), timed_out, timeout_ms)
                    .await;
                return Json(
                    json!({ "ok": false, "stage": error["stage"], "error": error["message"], "detail": error, "durationMs": dur, "log": log }),
                );
            }
        }
    }
    let duration_ms = attempt.elapsed_ms();
    // the whole size when the server declared it; a cut body without one is "at least" this
    let size = if truncated {
        declared.map_or(buf.len(), |n| n as usize)
    } else {
        buf.len()
    };
    let size_known = !truncated || declared.is_some();
    let moved =
        (!redirects.is_empty()).then(|| json!({ "finalUrl": final_url, "redirects": redirects }));

    // no content type: the bytes themselves say whether it is text
    let textual = if ct.is_empty() {
        looks_textual(&buf)
    } else {
        is_textual(&ct)
    };
    if !textual {
        let log = attempt.succeeded(Reply {
            status: status.as_u16(),
            headers: &resp_headers,
            trailers: None,
            body: json!(format!(
                "<{size} bytes of {}>",
                if ct.is_empty() { "binary" } else { &ct }
            )),
            bytes: size,
        });
        let mut out = json!({
            "log": log,
            "ok": true,
            "status": status.as_u16(),
            "statusText": status_text,
            "headers": resp_headers,
            "binary": true,
            "contentType": ct,
            "bodyBase64": base64::engine::general_purpose::STANDARD.encode(&buf),
            "bodyText": "",
            "truncated": truncated,
            "durationMs": duration_ms,
            "size": size,
            "sizeKnown": size_known,
        });
        merge(&mut out, moved);
        return Json(out);
    }

    // a cut in the middle of a character drops that character, not a U+FFFD in its place
    let end = match std::str::from_utf8(&buf) {
        Err(e) if truncated && e.error_len().is_none() => e.valid_up_to(),
        _ => buf.len(),
    };
    let shown = String::from_utf8_lossy(&buf[..end]).into_owned();
    let log = attempt.succeeded(Reply {
        status: status.as_u16(),
        headers: &resp_headers,
        trailers: None,
        body: logged_response(&shown),
        bytes: size,
    });
    let mut out = json!({
        "log": log,
        "ok": true,
        "status": status.as_u16(),
        "statusText": status_text,
        "headers": resp_headers,
        "bodyText": shown,
        "truncated": truncated,
        "durationMs": duration_ms,
        "size": size,
        "sizeKnown": size_known,
    });
    merge(&mut out, moved);
    Json(out)
}

/// `extra`'s fields added to `out`.
fn merge(out: &mut Value, extra: Option<Value>) {
    if let (Some(o), Some(Value::Object(e))) = (out.as_object_mut(), extra) {
        o.extend(e);
    }
}

/// Whether a body sent without a content type reads as text: no NUL byte and valid UTF-8 (a
/// character cut at the end of what was read still counts).
fn looks_textual(buf: &[u8]) -> bool {
    let head = &buf[..buf.len().min(8192)];
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

/// The User-Agent sent when the caller sets none: some servers refuse requests without one.
pub(crate) fn user_agent() -> String {
    format!("conduit/{}", env!("CARGO_PKG_VERSION"))
}

/// A header value as text: bytes that are not UTF-8 become U+FFFD instead of blanking the value.
pub(crate) fn header_text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// `text` cut to [`LOGGED_BODY_MAX`] bytes at a character boundary.
fn logged_text(text: &str) -> String {
    if text.len() <= LOGGED_BODY_MAX {
        return text.to_string();
    }
    let mut end = LOGGED_BODY_MAX;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes in all)", &text[..end], text.len())
}

/// A response body for the record: parsed when it is JSON and within [`LOGGED_BODY_MAX`], so it
/// reads as a tree, else its text cut like any other.
fn logged_response(text: &str) -> Value {
    if text.len() <= LOGGED_BODY_MAX {
        if let Ok(v) = serde_json::from_str(text) {
            return v;
        }
    }
    Value::String(logged_text(text))
}

fn is_textual(ct: &str) -> bool {
    if ct.starts_with("text/") {
        return true;
    }
    let head = ct.split(';').next().unwrap_or(ct);
    if head.ends_with("+json") || head.ends_with("+xml") {
        return true;
    }
    matches!(
        head,
        "application/json"
            | "application/xml"
            | "application/javascript"
            | "application/x-www-form-urlencoded"
            | "application/graphql"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_with_bad_base64_is_refused_not_sent_empty() {
        // Arrange
        let req: SendReq = serde_json::from_value(json!({
            "url": "http://127.0.0.1:9/upload",
            "method": "POST",
            "bodyKind": "multipart",
            "files": [{ "field": "doc", "name": "a.pdf", "contentB64": "not base64!!" }],
        }))
        .unwrap();
        // Act
        let Json(out) = send(Json(req)).await;
        // Assert
        assert_eq!(out["ok"], false);
        assert_eq!(out["detail"]["kind"], "request");
        assert!(out["error"].as_str().unwrap().contains("a.pdf"), "{out}");
    }

    #[test]
    fn a_large_json_reply_is_cut_in_the_record_like_any_text() {
        let big = format!("[{}]", vec!["1"; 30_000].join(","));
        let logged = logged_response(&big);
        let s = logged.as_str().expect("cut to text");
        assert!(
            s.len() < LOGGED_BODY_MAX + 100
                && s.ends_with(&format!("({} bytes in all)", big.len())),
            "{}",
            &s[s.len() - 40..]
        );
        assert_eq!(logged_response("{\"a\":1}"), json!({ "a": 1 }));
    }

    #[tokio::test]
    async fn a_user_agent_is_sent_unless_the_caller_sets_one() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/",
            axum::routing::get(|h: axum::http::HeaderMap| async move {
                h.get("user-agent")
                    .map(|v| v.to_str().unwrap_or("").to_string())
                    .unwrap_or_default()
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ask = |headers: Value| {
            let req: SendReq = serde_json::from_value(
                json!({ "url": format!("http://{addr}/"), "headers": headers }),
            )
            .unwrap();
            send(Json(req))
        };
        let Json(out) = ask(json!({})).await;
        assert_eq!(out["bodyText"], user_agent());
        assert!(user_agent().starts_with("conduit/"));
        let Json(out) = ask(json!({ "User-Agent": "mine/1" })).await;
        assert_eq!(out["bodyText"], "mine/1");
    }

    #[tokio::test]
    async fn a_failed_send_never_records_the_url_query_in_its_chain() {
        let req: SendReq =
            serde_json::from_value(json!({ "url": "http://127.0.0.1:9/x?token=s3cret" })).unwrap();
        let Json(out) = send(Json(req)).await;
        assert_eq!(out["ok"], false);
        assert!(
            !out["detail"]["chain"].to_string().contains("s3cret"),
            "{}",
            out["detail"]["chain"]
        );
        assert!(
            !out["error"].to_string().contains("s3cret"),
            "{}",
            out["error"]
        );
    }

    /// A local server for the tests below, at the address returned.
    async fn serve(app: Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    }

    async fn ask(body: Value) -> Value {
        let req: SendReq = serde_json::from_value(body).unwrap();
        send(Json(req)).await.0
    }

    #[tokio::test]
    async fn redirects_are_listed_and_can_be_left_unfollowed() {
        use axum::response::Redirect;
        let addr = serve(
            Router::new()
                .route(
                    "/a",
                    axum::routing::get(|| async { Redirect::to("/login") }),
                )
                .route("/login", axum::routing::get(|| async { "login page" })),
        )
        .await;
        let url = format!("http://{addr}/a");
        // followed: the answer says where it ended up and how
        let out = ask(json!({ "url": url })).await;
        assert_eq!(out["status"], 200);
        assert_eq!(out["finalUrl"], format!("http://{addr}/login"));
        assert_eq!(out["redirects"][0]["status"], 303);
        // not followed: the redirect itself is the answer
        let out = ask(json!({ "url": url, "followRedirects": false })).await;
        assert_eq!(out["status"], 303);
        assert_eq!(out["headers"]["location"], "/login");
        assert!(out.get("finalUrl").is_none());
    }

    #[tokio::test]
    async fn a_long_body_is_read_only_up_to_the_cap() {
        let addr =
            serve(Router::new().route("/", axum::routing::get(|| async { "é".repeat(BODY_MAX) })))
                .await;
        let out = ask(json!({ "url": format!("http://{addr}/") })).await;
        assert_eq!(out["truncated"], true);
        assert_eq!(out["size"], 2 * BODY_MAX, "declared length is the size");
        let text = out["bodyText"].as_str().unwrap();
        assert!(text.len() <= BODY_MAX && !text.contains('\u{fffd}'));
    }

    #[tokio::test]
    async fn a_body_without_a_content_type_is_judged_by_its_bytes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        assert!(looks_textual(b"plain words"));
        assert!(!looks_textual(&[0xff, 0xfe, b'a', b'b']));
        assert!(looks_textual("caf\u{e9}".as_bytes()));
        // a server that sends no content type at all (axum would add one)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let n = sock.read(&mut req).await.unwrap_or(0);
                let body: &[u8] = if req[..n].starts_with(b"GET /bin") {
                    &[0, 159, 146, 150]
                } else {
                    b"plain words"
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(body).await;
            }
        });
        let out = ask(json!({ "url": format!("http://{addr}/bin") })).await;
        assert_eq!(out["binary"], true, "{out}");
        assert_eq!(out["bodyBase64"], "AJ+Slg==");
        let out = ask(json!({ "url": format!("http://{addr}/txt") })).await;
        assert!(out.get("binary").is_none(), "{out}");
        assert_eq!(out["bodyText"], "plain words");
    }

    #[tokio::test]
    async fn a_file_part_is_typed_from_its_name_and_a_fractional_timeout_is_taken() {
        let addr = serve(Router::new().route(
            "/up",
            axum::routing::post(|body: axum::body::Bytes| async move {
                String::from_utf8_lossy(&body).into_owned()
            }),
        ))
        .await;
        let out = ask(json!({
            "url": format!("http://{addr}/up"),
            "method": "POST",
            "bodyKind": "multipart",
            "timeoutMs": 1500.5,
            "files": [{ "field": "doc", "name": "a.pdf", "contentB64": "JVBERi0=" }],
        }))
        .await;
        assert_eq!(out["ok"], true, "{out}");
        assert!(
            out["bodyText"]
                .as_str()
                .unwrap()
                .contains("Content-Type: application/pdf"),
            "{}",
            out["bodyText"]
        );
    }

    #[test]
    fn a_non_ascii_header_value_is_kept() {
        assert_eq!(header_text("café".as_bytes()), "café");
        assert_eq!(header_text(&[b'a', 0xff]), "a\u{fffd}");
    }
}
