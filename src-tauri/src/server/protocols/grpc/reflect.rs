use std::collections::{HashMap, HashSet};

use crate::server::attempt::{Attempt, Reply};
use axum::{routing::post, Json, Router};
use bytes::{Buf, BufMut};
use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, Kind, MessageDescriptor, SerializeOptions};
use prost_types::FileDescriptorProto;
use serde::Deserialize;
use serde_json::{json, Value};
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
use tonic::{Request, Status};

use tonic_reflection::pb::v1::server_reflection_client::ServerReflectionClient as V1Client;
use tonic_reflection::pb::v1::server_reflection_request::MessageRequest as V1Req;
use tonic_reflection::pb::v1::server_reflection_response::MessageResponse as V1Resp;
use tonic_reflection::pb::v1::ServerReflectionRequest as V1Request;
use tonic_reflection::pb::v1alpha::server_reflection_client::ServerReflectionClient as AlphaClient;
use tonic_reflection::pb::v1alpha::server_reflection_request::MessageRequest as AlphaReq;
use tonic_reflection::pb::v1alpha::server_reflection_response::MessageResponse as AlphaResp;
use tonic_reflection::pb::v1alpha::ServerReflectionRequest as AlphaRequest;

pub fn routes() -> Router {
    Router::new()
        .route("/reflect", post(reflect))
        .route("/reflect/call", post(reflect_call))
        .route("/health", post(health))
}

fn is_internal(name: &str) -> bool {
    name.starts_with("grpc.reflection.")
        || name.starts_with("grpc.health.")
        || name.starts_with("grpc.channelz.")
}

fn endpoint_uri(target: &str, plaintext: Option<bool>) -> String {
    let t = target.trim();
    let scheme = if plaintext == Some(false) {
        "https"
    } else {
        "http"
    };
    if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("{scheme}://{t}")
    }
}

/// How long a connection may take before the target counts as unreachable.
const CONNECT_TIMEOUT_MS: u64 = 8000;

/// A channel to `target`. A bad target or TLS setup is refused before anything is sent; a
/// failed connection keeps the error's whole cause chain, outermost first: tonic's own text is
/// only "transport error", the reason (refused, timed out, no such host) is in its sources.
async fn connect(
    target: &str,
    plaintext: Option<bool>,
    tls: &super::TlsOpts,
) -> Result<tonic::transport::Channel, UnaryErr> {
    use super::ChannelErr;
    // a host that never answers would otherwise hold the request for the OS connect timeout
    super::open_channel(
        target,
        plaintext != Some(false),
        tls,
        std::time::Duration::from_millis(CONNECT_TIMEOUT_MS),
        None,
    )
    .await
    .map_err(|e| match e {
        ChannelErr::NotSent(m) => UnaryErr::NotSent(m),
        ChannelErr::Failed { chain, timed_out } => UnaryErr::Failed { chain, timed_out },
    })
}

/// The response for a call that did not get an answer from the server: refused before it was
/// sent, or broken on the way (with the cause chain, hints, a probe of the target), each with
/// the attempt's record. A server status is not one of these: see [`failed`].
async fn unreachable(attempt: &Attempt, e: UnaryErr, timeout_ms: u64) -> Value {
    let duration_ms = attempt.elapsed_ms();
    let (stage, error, log) = match e {
        UnaryErr::NotSent(message) => {
            let (error, log) = attempt.not_sent("request", &message);
            ("request", error, log)
        }
        UnaryErr::Failed { chain, timed_out } => {
            let stage = if timed_out { "timeout" } else { "network" };
            let (error, log) = attempt
                .failed_with(stage, chain, timed_out, timeout_ms)
                .await;
            (stage, error, log)
        }
        UnaryErr::Status { code, details, .. } => {
            let (error, log) =
                attempt.server_refused("call", vec![format!("{code}: {details}")], "reply");
            ("call", error, log)
        }
    };
    json!({
        "ok": false,
        "stage": stage,
        "error": hint(error["message"].as_str().unwrap_or_default()),
        "detail": error,
        "durationMs": duration_ms,
        "log": log,
    })
}

enum ReflectItem {
    Files(Vec<Vec<u8>>),
    Services(Vec<String>),
    Error(String),
}

/// One reflection question. The request's metadata goes with it: a server that guards
/// reflection behind auth answers UNAUTHENTICATED without it.
async fn reflect_query(
    channel: tonic::transport::Channel,
    req: V1Req,
    headers: &HashMap<String, String>,
) -> Result<ReflectItem, String> {
    match reflect_query_v1(channel.clone(), req.clone(), headers).await {
        Ok(item) => Ok(item),
        Err(e) if is_unimplemented(&e) => {
            reflect_query_alpha(channel, to_alpha(req), headers).await
        }
        Err(e) => Err(e),
    }
}

/// A reflection request carrying the caller's metadata.
fn with_metadata<T>(body: T, headers: &HashMap<String, String>) -> Result<Request<T>, String> {
    let mut r = Request::new(body);
    super::apply_metadata(r.metadata_mut(), headers)?;
    Ok(r)
}

fn is_unimplemented(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("unimplemented") || m.contains("not found") || m.contains("not implemented")
}

fn to_alpha(req: V1Req) -> AlphaReq {
    match req {
        V1Req::FileByFilename(s) => AlphaReq::FileByFilename(s),
        V1Req::FileContainingSymbol(s) => AlphaReq::FileContainingSymbol(s),
        V1Req::ListServices(s) => AlphaReq::ListServices(s),
        V1Req::AllExtensionNumbersOfType(s) => AlphaReq::AllExtensionNumbersOfType(s),
        V1Req::FileContainingExtension(e) => {
            AlphaReq::FileContainingExtension(tonic_reflection::pb::v1alpha::ExtensionRequest {
                containing_type: e.containing_type,
                extension_number: e.extension_number,
            })
        }
    }
}

async fn reflect_query_v1(
    channel: tonic::transport::Channel,
    req: V1Req,
    headers: &HashMap<String, String>,
) -> Result<ReflectItem, String> {
    let mut client = V1Client::new(channel);
    let request = V1Request {
        host: String::new(),
        message_request: Some(req),
    };
    let stream = tokio_stream::iter(vec![request]);
    let resp = client
        .server_reflection_info(with_metadata(stream, headers)?)
        .await
        .map_err(|s| status_string(&s))?;
    let mut inbound = resp.into_inner();
    while let Some(msg) = inbound.message().await.map_err(|s| status_string(&s))? {
        match msg.message_response {
            Some(V1Resp::FileDescriptorResponse(f)) => {
                return Ok(ReflectItem::Files(f.file_descriptor_proto))
            }
            Some(V1Resp::ListServicesResponse(l)) => {
                return Ok(ReflectItem::Services(
                    l.service.into_iter().map(|s| s.name).collect(),
                ))
            }
            Some(V1Resp::ErrorResponse(e)) => {
                return Ok(ReflectItem::Error(format!(
                    "{}: {}",
                    e.error_code, e.error_message
                )))
            }
            _ => continue,
        }
    }
    Err("empty reflection response".into())
}

async fn reflect_query_alpha(
    channel: tonic::transport::Channel,
    req: AlphaReq,
    headers: &HashMap<String, String>,
) -> Result<ReflectItem, String> {
    let mut client = AlphaClient::new(channel);
    let request = AlphaRequest {
        host: String::new(),
        message_request: Some(req),
    };
    let stream = tokio_stream::iter(vec![request]);
    let resp = client
        .server_reflection_info(with_metadata(stream, headers)?)
        .await
        .map_err(|s| status_string(&s))?;
    let mut inbound = resp.into_inner();
    while let Some(msg) = inbound.message().await.map_err(|s| status_string(&s))? {
        match msg.message_response {
            Some(AlphaResp::FileDescriptorResponse(f)) => {
                return Ok(ReflectItem::Files(f.file_descriptor_proto))
            }
            Some(AlphaResp::ListServicesResponse(l)) => {
                return Ok(ReflectItem::Services(
                    l.service.into_iter().map(|s| s.name).collect(),
                ))
            }
            Some(AlphaResp::ErrorResponse(e)) => {
                return Ok(ReflectItem::Error(format!(
                    "{}: {}",
                    e.error_code, e.error_message
                )))
            }
            _ => continue,
        }
    }
    Err("empty reflection response".into())
}

/// A failed reflection call as one line, with the transport's cause chain when the status was
/// made on this side (a timeout, a reset connection), not sent by the server.
fn status_string(s: &Status) -> String {
    match super::local_failure(s) {
        Some((chain, _)) => format!("{:?}: {}", s.code(), chain.join(": ")),
        None => format!("{:?}: {}", s.code(), s.message()),
    }
}

async fn collect_pool(
    channel: &tonic::transport::Channel,
    symbol: &str,
    headers: &HashMap<String, String>,
) -> Result<DescriptorPool, String> {
    let mut by_name: HashMap<String, FileDescriptorProto> = HashMap::new();
    let mut pending: HashSet<String> = HashSet::new();

    let first = reflect_query(
        channel.clone(),
        V1Req::FileContainingSymbol(symbol.to_string()),
        headers,
    )
    .await?;
    ingest(first, &mut by_name, &mut pending)?;

    let mut guard = 0;
    while !pending.is_empty() && guard < 512 {
        guard += 1;
        let name = pending.iter().next().cloned().unwrap();
        pending.remove(&name);
        if by_name.contains_key(&name) {
            continue;
        }
        let item = reflect_query(
            channel.clone(),
            V1Req::FileByFilename(name.clone()),
            headers,
        )
        .await?;
        ingest(item, &mut by_name, &mut pending)?;
    }

    let mut pool = DescriptorPool::new();
    let files: Vec<FileDescriptorProto> = by_name.into_values().collect();
    pool.add_file_descriptor_protos(files)
        .map_err(|e| crate::server::attempt::describe(&e))?;
    Ok(pool)
}

fn ingest(
    item: ReflectItem,
    by_name: &mut HashMap<String, FileDescriptorProto>,
    pending: &mut HashSet<String>,
) -> Result<(), String> {
    match item {
        ReflectItem::Files(raw) => {
            for bytes in raw {
                let fdp = FileDescriptorProto::decode(bytes.as_slice())
                    .map_err(|e| crate::server::attempt::describe(&e))?;
                let name = fdp.name().to_string();
                for dep in &fdp.dependency {
                    if !by_name.contains_key(dep) {
                        pending.insert(dep.clone());
                    }
                }
                by_name.insert(name, fdp);
            }
            Ok(())
        }
        ReflectItem::Error(e) => Err(e),
        ReflectItem::Services(_) => Ok(()),
    }
}

fn build_template(md: &MessageDescriptor, depth: usize) -> Value {
    let mut obj = serde_json::Map::new();
    if depth > 4 {
        return Value::Object(obj);
    }
    // only one member of a oneof may be set: the template fills the first, so it sends as written
    let mut oneofs_seen: HashSet<String> = HashSet::new();
    for f in md.fields() {
        if let Some(o) = f.containing_oneof() {
            // proto3 `optional` is a oneof of one field: not a choice
            let synthetic = o.fields().len() == 1 && f.field_descriptor_proto().proto3_optional();
            if !synthetic && !oneofs_seen.insert(o.name().to_string()) {
                continue;
            }
        }
        let v = if f.is_map() {
            json!({})
        } else if f.is_list() {
            Value::Array(vec![sample(&f.kind(), depth)])
        } else {
            sample(&f.kind(), depth)
        };
        // the proto3 JSON name (`fString` for `f_string`), as the response is shown, so a request
        // and its answer name a field one way (the server takes either)
        obj.insert(f.json_name().to_string(), v);
    }
    Value::Object(obj)
}

fn sample(kind: &Kind, depth: usize) -> Value {
    match kind {
        Kind::Message(m) => build_template(m, depth + 1),
        Kind::Enum(e) => e
            .values()
            .next()
            .map(|v| Value::String(v.name().to_string()))
            .unwrap_or_else(|| json!(0)),
        Kind::String | Kind::Bytes => Value::String(String::new()),
        Kind::Bool => Value::Bool(false),
        _ => json!(0),
    }
}

#[derive(Deserialize)]
struct ReflectReq {
    target: Option<String>,
    plaintext: Option<bool>,
    /// The request's metadata (its auth among it): reflection is often behind the same guard.
    headers: Option<HashMap<String, String>>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    tls: super::TlsOpts,
}

/// How long a whole listing may take when the caller names no timeout: a server that accepts and
/// then stalls must not leave "Reflecting…" up for good.
const REFLECT_TIMEOUT_MS: u64 = 20_000;

/// The descriptors each service's reflection gave, kept so a call does not ask for them again
/// every time. A listing (Reflect, Refresh) always asks afresh and replaces them.
static POOLS: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<String, (std::time::Instant, DescriptorPool)>>,
> = once_cell::sync::Lazy::new(Default::default);

/// How long kept descriptors are used before a call asks the server again.
const POOL_TTL: std::time::Duration = std::time::Duration::from_secs(300);

fn pool_key(target: &str, plaintext: Option<bool>, tls: &super::TlsOpts, service: &str) -> String {
    format!(
        "{}|{}|{}|{}|{service}",
        target.trim(),
        plaintext != Some(false),
        tls.skip_verify,
        tls.authority.as_deref().unwrap_or("").trim()
    )
}

fn keep_pool(key: String, pool: &DescriptorPool) {
    if let Ok(mut m) = POOLS.lock() {
        m.retain(|_, (at, _)| at.elapsed() < POOL_TTL);
        m.insert(key, (std::time::Instant::now(), pool.clone()));
    }
}

fn kept_pool(key: &str) -> Option<DescriptorPool> {
    let m = POOLS.lock().ok()?;
    m.get(key)
        .filter(|(at, _)| at.elapsed() < POOL_TTL)
        .map(|(_, p)| p.clone())
}

async fn reflect(Json(req): Json<ReflectReq>) -> Json<Value> {
    let target = req.target.unwrap_or_default();
    let headers = req.headers.unwrap_or_default();
    let timeout_ms = req
        .timeout_ms
        .filter(|&t| t > 0)
        .unwrap_or(REFLECT_TIMEOUT_MS);
    let url = format!(
        "{}/grpc.reflection.v1.ServerReflection/ServerReflectionInfo",
        endpoint_uri(&target, req.plaintext).trim_end_matches('/')
    );
    let attempt = Attempt::start(
        "POST (gRPC reflect)",
        &url,
        headers.clone(),
        json!({ "listServices": "" }),
        0,
    );
    if target.trim().is_empty() {
        let e = UnaryErr::NotSent("target host:port required".into());
        return Json(unreachable(&attempt, e, CONNECT_TIMEOUT_MS).await);
    }
    let channel = match connect(&target, req.plaintext, &req.tls).await {
        Ok(c) => c,
        Err(e) => return Json(unreachable(&attempt, e, CONNECT_TIMEOUT_MS).await),
    };

    let attempt = &attempt;
    let listing_failed = move |e: String| async move {
        let duration_ms = attempt.elapsed_ms();
        let (error, log) = attempt
            .failed_with("reflection", vec![e.clone()], false, CONNECT_TIMEOUT_MS)
            .await;
        Json(
            json!({ "ok": false, "stage": "reflection", "error": hint(&e), "detail": error, "durationMs": duration_ms, "log": log }),
        )
    };
    let listing = async {
        let names = match reflect_query(
            channel.clone(),
            V1Req::ListServices(String::new()),
            &headers,
        )
        .await
        {
            Ok(ReflectItem::Services(n)) => n,
            Ok(ReflectItem::Error(e)) | Err(e) => return Err(e),
            Ok(_) => return Err("unexpected reflection response".to_string()),
        };
        let mut services = Vec::new();
        for svc in names.into_iter().filter(|s| !is_internal(s)) {
            match collect_pool(&channel, &svc, &headers).await {
                Ok(pool) => {
                    keep_pool(pool_key(&target, req.plaintext, &req.tls, &svc), &pool);
                    services.push(service_json(&pool, &svc));
                }
                Err(e) => {
                    services.push(json!({ "service": svc, "methods": [], "error": hint(&e) }))
                }
            }
        }
        Ok(services)
    };
    let services =
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), listing).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return listing_failed(e).await,
            Err(_) => {
                let e = UnaryErr::conduit_timeout("full reflection answer", timeout_ms);
                return Json(unreachable(attempt, e, timeout_ms).await);
            }
        };
    Json(json!({ "ok": true, "services": services }))
}

/// A service and its methods as the panel lists them, each with a request template.
fn service_json(pool: &DescriptorPool, svc: &str) -> Value {
    let Some(sd) = pool.get_service_by_name(svc) else {
        return json!({ "service": svc, "methods": [], "error": "service not found in descriptors" });
    };
    let methods: Vec<Value> = sd
        .methods()
        .map(|m| {
            let input = m.input();
            let template = serde_json::to_string_pretty(&build_template(&input, 0))
                .unwrap_or_else(|_| "{}".into());
            json!({
                "name": m.name(),
                "path": format!("/{}/{}", svc, m.name()),
                "requestType": input.full_name(),
                "responseType": m.output().full_name(),
                "requestStream": m.is_client_streaming(),
                "responseStream": m.is_server_streaming(),
                "template": template,
            })
        })
        .collect();
    json!({ "service": svc, "methods": methods })
}

fn hint(msg: &str) -> String {
    let m = msg.to_lowercase();
    if is_unimplemented(msg) {
        format!("{msg} — the server does not have gRPC reflection enabled")
    } else if m.contains("unavailable")
        || m.contains("connect")
        || m.contains("refused")
        || m.contains("transport error")
    {
        format!("{msg} — cannot reach the target (check host:port / plaintext-vs-TLS)")
    } else {
        msg.to_string()
    }
}

#[derive(Clone, Default)]
struct BytesCodec;

impl Codec for BytesCodec {
    type Encode = Vec<u8>;
    type Decode = Vec<u8>;
    type Encoder = BytesCodec;
    type Decoder = BytesCodec;
    fn encoder(&mut self) -> Self::Encoder {
        BytesCodec
    }
    fn decoder(&mut self) -> Self::Decoder {
        BytesCodec
    }
}

impl Encoder for BytesCodec {
    type Item = Vec<u8>;
    type Error = Status;
    fn encode(&mut self, item: Self::Item, dst: &mut EncodeBuf<'_>) -> Result<(), Self::Error> {
        dst.put_slice(&item);
        Ok(())
    }
}

impl Decoder for BytesCodec {
    type Item = Vec<u8>;
    type Error = Status;
    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Self::Error> {
        let mut out = vec![0u8; src.remaining()];
        src.copy_to_slice(&mut out);
        Ok(Some(out))
    }
}

struct UnaryOk {
    resp: Vec<u8>,
    headers: HashMap<String, String>,
    trailers: HashMap<String, String>,
}

/// How a call failed.
pub(super) enum UnaryErr {
    /// Refused before anything was sent: a bad target, the TLS setup, a bad method path.
    NotSent(String),
    /// Broke in Conduit or on the way, never answered by the server: the cause chain, and
    /// whether it was Conduit's own timeout.
    Failed { chain: Vec<String>, timed_out: bool },
    /// A status the server sent.
    Status {
        code: i32,
        details: String,
        trailers: HashMap<String, String>,
        /// `grpc-status-details-bin`, when the server attached a `google.rpc.Status`.
        status_bin: Vec<u8>,
    },
}

impl UnaryErr {
    fn from_status(status: &Status) -> Self {
        if let Some((chain, timed_out)) = super::local_failure(status) {
            return Self::Failed { chain, timed_out };
        }
        Self::Status {
            code: status.code() as i32,
            details: if status.message().is_empty() {
                format!("{:?}", status.code())
            } else {
                status.message().to_string()
            },
            trailers: md_to_map(status.metadata()),
            status_bin: status.details().to_vec(),
        }
    }

    /// Conduit's own deadline ran out before the server answered.
    fn conduit_timeout(what: &str, timeout_ms: u64) -> Self {
        Self::Failed {
            chain: vec![format!(
                "no {what} within {timeout_ms} ms (Conduit's timeout)"
            )],
            timed_out: true,
        }
    }
}

/// The messages of a server-streaming call, with its headers and trailers.
pub(super) struct StreamOk {
    pub messages: Vec<Vec<u8>>,
    pub headers: HashMap<String, String>,
    pub trailers: HashMap<String, String>,
    /// Why the stream was cut short, when it was: a cap, or the deadline on an open stream.
    pub note: Option<String>,
}

/// More messages, or more bytes, than any interactive look needs; the rest is dropped.
pub(super) const STREAM_MAX: usize = 500;
pub(super) const STREAM_MAX_BYTES: usize = 8 * 1024 * 1024;

fn md_to_map(md: &tonic::metadata::MetadataMap) -> HashMap<String, String> {
    super::md_to_obj(md)
}

/// A request carrying `payload`, the caller's headers as metadata, and the deadline.
fn build_request(
    payload: Vec<u8>,
    headers: &HashMap<String, String>,
    timeout_ms: u64,
) -> Result<Request<Vec<u8>>, UnaryErr> {
    let mut request = Request::new(payload);
    super::apply_metadata(request.metadata_mut(), headers).map_err(UnaryErr::NotSent)?;
    request.set_timeout(std::time::Duration::from_millis(timeout_ms));
    Ok(request)
}

/// A ready client and the call path.
async fn client(
    channel: tonic::transport::Channel,
    path: &str,
) -> Result<
    (
        tonic::client::Grpc<tonic::transport::Channel>,
        http::uri::PathAndQuery,
    ),
    UnaryErr,
> {
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.map_err(|e| UnaryErr::Failed {
        chain: crate::server::attempt::chain(&e),
        timed_out: super::conduit_timed_out(&e),
    })?;
    // `from_maybe_shared` requires `'static`, and `path` is a borrowed `&str`,
    // so the allocation is load-bearing. Clippy does not weigh that bound and
    // suggests passing the reference, which does not compile.
    #[allow(clippy::unnecessary_to_owned)]
    let path = http::uri::PathAndQuery::from_maybe_shared(path.to_string()).map_err(|e| {
        UnaryErr::NotSent(format!(
            "bad method path {path:?}: {}",
            crate::server::attempt::describe(&e)
        ))
    })?;
    Ok((grpc, path))
}

async fn unary(
    channel: tonic::transport::Channel,
    path: &str,
    payload: Vec<u8>,
    headers: &HashMap<String, String>,
    timeout_ms: u64,
) -> Result<UnaryOk, UnaryErr> {
    let (mut grpc, path) = client(channel, path).await?;
    let request = build_request(payload, headers, timeout_ms)?;
    // the deadline is also sent to the server, but one that ignores it must not hold the call open
    let call = grpc.unary(request, path, BytesCodec);
    let Ok(answer) = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), call).await
    else {
        return Err(UnaryErr::conduit_timeout("answer", timeout_ms));
    };
    match answer {
        Ok(resp) => {
            let headers = md_to_map(resp.metadata());
            Ok(UnaryOk {
                resp: resp.into_inner(),
                headers,
                trailers: HashMap::new(),
            })
        }
        Err(status) => Err(UnaryErr::from_status(&status)),
    }
}

/// A server-streaming call: every message until the stream ends, up to `STREAM_MAX`. The
/// deadline covers the whole stream. With `live`, each message is also passed on as it arrives,
/// and reading stops once the window no longer reads.
pub(super) async fn server_stream(
    channel: tonic::transport::Channel,
    path: &str,
    payload: Vec<u8>,
    headers: &HashMap<String, String>,
    timeout_ms: u64,
    live: Option<&super::Live>,
) -> Result<StreamOk, UnaryErr> {
    let (mut grpc, path) = client(channel, path).await?;
    let request = build_request(payload, headers, timeout_ms)?;
    // the deadline is also sent to the server, but one that ignores it must not hold the call open
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let resp = tokio::time::timeout_at(deadline, grpc.server_streaming(request, path, BytesCodec))
        .await
        .map_err(|_| UnaryErr::conduit_timeout("answer", timeout_ms))?
        .map_err(|s| UnaryErr::from_status(&s))?;
    let headers = md_to_map(resp.metadata());
    let mut stream = resp.into_inner();
    let mut messages: Vec<Vec<u8>> = Vec::new();
    let mut bytes = 0;
    loop {
        if messages.len() >= STREAM_MAX || bytes >= STREAM_MAX_BYTES {
            // stop reading: asking for the trailers would wait for the rest of the stream
            let note = format!(
                "stopped after {} messages ({} KB); the stream had more",
                messages.len(),
                bytes / 1024
            );
            return Ok(StreamOk {
                messages,
                headers,
                trailers: HashMap::new(),
                note: Some(note),
            });
        }
        let Ok(next) = tokio::time::timeout_at(deadline, stream.message()).await else {
            if messages.is_empty() {
                return Err(UnaryErr::conduit_timeout("message", timeout_ms));
            }
            let note = format!(
                "stopped at the {timeout_ms} ms timeout with the stream still open; showing the {} message(s) received",
                messages.len()
            );
            return Ok(StreamOk {
                messages,
                headers,
                trailers: HashMap::new(),
                note: Some(note),
            });
        };
        match next {
            Ok(Some(m)) => {
                bytes += m.len();
                let read_on = live.is_none_or(|l| l.push(messages.len() + 1, &m));
                messages.push(m);
                if !read_on {
                    return Ok(StreamOk {
                        messages,
                        headers,
                        trailers: HashMap::new(),
                        note: Some(super::LIVE_CLOSED.into()),
                    });
                }
            }
            Ok(None) => break,
            // a stream that stays open (watch / subscribe) ends at the deadline: keep what came
            Err(status)
                if !messages.is_empty()
                    && matches!(
                        status.code(),
                        tonic::Code::DeadlineExceeded | tonic::Code::Cancelled
                    ) =>
            {
                let note = format!(
                    "the stream was still open at the timeout; showing the {} message(s) received",
                    messages.len()
                );
                return Ok(StreamOk {
                    messages,
                    headers,
                    trailers: HashMap::new(),
                    note: Some(note),
                });
            }
            Err(status) => {
                let after = format!("after {} message(s)", messages.len());
                return Err(match UnaryErr::from_status(&status) {
                    UnaryErr::Status {
                        code,
                        details,
                        trailers,
                        status_bin,
                    } => UnaryErr::Status {
                        code,
                        details: format!("{details} ({after})"),
                        trailers,
                        status_bin,
                    },
                    UnaryErr::Failed {
                        mut chain,
                        timed_out,
                    } => {
                        if let Some(last) = chain.last_mut() {
                            *last = format!("{last} ({after})");
                        }
                        UnaryErr::Failed { chain, timed_out }
                    }
                    other => other,
                });
            }
        }
    }
    let trailers = match stream.trailers().await {
        Ok(Some(md)) => md_to_map(&md),
        _ => HashMap::new(),
    };
    Ok(StreamOk {
        messages,
        headers,
        trailers,
        note: None,
    })
}

#[derive(Deserialize)]
struct CallReq {
    target: Option<String>,
    plaintext: Option<bool>,
    #[serde(flatten)]
    tls: super::TlsOpts,
    service: Option<String>,
    method: Option<String>,
    #[serde(rename = "requestJson")]
    request_json: Option<String>,
    headers: Option<HashMap<String, String>>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<u64>,
    /// Answer as NDJSON, each server-stream message as it arrives (see [`super::streamed`]).
    #[serde(default)]
    stream: bool,
}

async fn reflect_call(Json(req): Json<CallReq>) -> axum::response::Response {
    use axum::response::IntoResponse;
    if req.stream {
        return super::streamed(move |tx| async move { reflect_call_in(req, Some(tx)).await.0 });
    }
    reflect_call_in(req, None).await.into_response()
}

/// One copy of a burst (see `burst.rs`): what `/reflect/call` takes and answers.
pub(crate) async fn one(req: Value) -> Value {
    match serde_json::from_value(req) {
        Ok(r) => reflect_call_in(r, None).await.0,
        Err(e) => json!({ "ok": false, "stage": "request", "error": e.to_string() }),
    }
}

async fn reflect_call_in(req: CallReq, live_tx: Option<super::LiveTx>) -> Json<Value> {
    let target = req.target.unwrap_or_default();
    let service = req.service.unwrap_or_default();
    let method = req.method.unwrap_or_default();

    let path = format!("/{service}/{method}");
    let url = format!(
        "{}{path}",
        endpoint_uri(&target, req.plaintext).trim_end_matches('/')
    );
    let headers = req.headers.clone().unwrap_or_default();
    let raw = req.request_json.unwrap_or_default();
    let timeout_ms = req.timeout_ms.filter(|&t| t > 0).unwrap_or(15000);
    let record = |bytes: usize| {
        Attempt::start(
            "POST (gRPC reflect)",
            &url,
            headers.clone(),
            Value::String(raw.clone()),
            bytes,
        )
    };

    // nothing is encoded before the server's descriptors arrive, so a connect failure sent 0 bytes
    let connecting = record(0);
    if target.trim().is_empty() || service.is_empty() || method.is_empty() {
        let e = UnaryErr::NotSent("target, service and method are required".into());
        return Json(unreachable(&connecting, e, CONNECT_TIMEOUT_MS).await);
    }
    let channel = match connect(&target, req.plaintext, &req.tls).await {
        Ok(c) => c,
        Err(e) => return Json(unreachable(&connecting, e, CONNECT_TIMEOUT_MS).await),
    };
    // connected, but the call is never sent: the method is unknown or the body does not encode
    let not_sent = |message: String| {
        let (error, log) = connecting.not_sent("encode", &message);
        let ms = connecting.elapsed_ms();
        Json(
            json!({ "ok": false, "stage": "encode", "error": message, "detail": error, "durationMs": ms, "log": log }),
        )
    };

    // the descriptors a listing kept, else asked for now, within the call's own timeout
    let key = pool_key(&target, req.plaintext, &req.tls, &service);
    let pool = match kept_pool(&key) {
        Some(p) => p,
        None => match tokio::time::timeout(
            std::time::Duration::from_millis(timeout_ms),
            collect_pool(&channel, &service, &headers),
        )
        .await
        {
            Ok(Ok(p)) => {
                keep_pool(key, &p);
                p
            }
            Ok(Err(e)) => return not_sent(e),
            Err(_) => {
                let e = UnaryErr::conduit_timeout("reflection answer", timeout_ms);
                return Json(unreachable(&connecting, e, timeout_ms).await);
            }
        },
    };

    let sd = match pool.get_service_by_name(&service) {
        Some(s) => s,
        None => return not_sent(format!("service {service} not found")),
    };
    let md = match sd.methods().find(|m| m.name() == method) {
        Some(m) => m,
        None => return not_sent(format!("method {method} not found on {service}")),
    };
    if md.is_client_streaming() {
        return not_sent("client and bidirectional streaming are not supported here — unary and server streaming only".to_string());
    }

    let input = md.input();
    let output = md.output();

    let payload = match encode_request(&input, &raw) {
        Ok(p) => p,
        Err(e) => return not_sent(e),
    };

    let attempt = record(payload.len());
    if md.is_server_streaming() {
        let live = live_tx.map(|tx| {
            let output = output.clone();
            super::Live::new(tx, move |m: &[u8]| {
                decode_response(&output, m).unwrap_or_else(|e| format!("<decode failed: {e}>"))
            })
        });
        let result =
            server_stream(channel, &path, payload, &headers, timeout_ms, live.as_ref()).await;
        let duration_ms = attempt.elapsed_ms() as u64;
        return Json(match result {
            Err(e) => failed(e, &pool, &attempt, timeout_ms, &req.headers).await,
            Ok(ok) => {
                let total = ok.messages.len();
                let raw_bytes: usize = ok.messages.iter().map(Vec::len).sum();
                let decoded: Vec<String> = ok
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        let text = decode_response(&output, m)
                            .unwrap_or_else(|e| format!("<decode failed: {e}>"));
                        format!("──── message {} of {total} ────\n{text}", i + 1)
                    })
                    .collect();
                let decoded = if total == 0 {
                    "(the stream ended without a message)".to_string()
                } else {
                    decoded.join("\n")
                };
                let log = attempt.succeeded(Reply {
                    status: 200,
                    headers: &ok.headers,
                    trailers: Some(&ok.trailers),
                    body: Value::String(decoded.clone()),
                    bytes: raw_bytes,
                });
                json!({
                    "ok": true,
                    "httpStatus": 200,
                    "grpcStatus": "0",
                    "grpcMessage": ok.note.clone().unwrap_or_default(),
                    "decoded": decoded,
                    "frames": total,
                    "rawBytes": raw_bytes,
                    "durationMs": duration_ms,
                    "reqHeaders": req.headers,
                    "headers": ok.headers,
                    "trailers": ok.trailers,
                    "log": log,
                })
            }
        });
    }
    // connected already: a copy of a burst waits here for the others
    crate::server::operate::burst::ready().await;
    let result = unary(channel, &path, payload, &headers, timeout_ms).await;
    let duration_ms = attempt.elapsed_ms() as u64;

    match result {
        Err(e) => Json(failed(e, &pool, &attempt, timeout_ms, &req.headers).await),
        Ok(ok) => {
            let raw_bytes = ok.resp.len();
            let decoded = match decode_response(&output, &ok.resp) {
                Ok(s) => s,
                Err(e) => format!("<decode failed: {e}>"),
            };
            let log = attempt.succeeded(Reply {
                status: 200,
                headers: &ok.headers,
                trailers: Some(&ok.trailers),
                body: Value::String(decoded.clone()),
                bytes: raw_bytes,
            });
            Json(json!({
                "ok": true,
                "httpStatus": 200,
                "grpcStatus": "0",
                "grpcMessage": "",
                "decoded": decoded,
                "frames": 1,
                "rawBytes": raw_bytes,
                "durationMs": duration_ms,
                "reqHeaders": req.headers,
                "headers": ok.headers,
                "trailers": ok.trailers,
                "log": log,
            }))
        }
    }
}

/// The response for a call that failed: one that was not sent or never got an answer as that
/// failure (see [`unreachable`]); one the server answered with an error status as that status,
/// with its rich error details decoded against the server's descriptors when it sent any.
async fn failed(
    e: UnaryErr,
    pool: &DescriptorPool,
    attempt: &Attempt,
    timeout_ms: u64,
    req_headers: &Option<HashMap<String, String>>,
) -> Value {
    let UnaryErr::Status {
        code,
        details,
        trailers,
        status_bin,
    } = e
    else {
        return unreachable(attempt, e, timeout_ms).await;
    };
    let log = attempt.succeeded(Reply {
        status: 200,
        headers: &HashMap::new(),
        trailers: Some(&trailers),
        body: json!({ "grpcStatus": code.to_string(), "grpcMessage": details }),
        bytes: 0,
    });
    json!({
        "ok": true,
        "httpStatus": 200,
        "grpcStatus": code.to_string(),
        "grpcMessage": details,
        "decoded": "",
        "frames": 0,
        "rawBytes": 0,
        "durationMs": attempt.elapsed_ms() as u64,
        "reqHeaders": req_headers,
        "trailers": trailers,
        "statusDetails": super::status::decode(&status_bin, Some(pool)),
        "log": log,
    })
}

#[derive(Deserialize)]
struct HealthReq {
    target: Option<String>,
    plaintext: Option<bool>,
    #[serde(flatten)]
    tls: super::TlsOpts,
    /// The service to ask about; empty asks about the server as a whole.
    #[serde(default)]
    service: String,
    headers: Option<HashMap<String, String>>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<u64>,
}

/// `grpc.health.v1.HealthCheckResponse.ServingStatus` by number.
fn serving_status(n: u64) -> &'static str {
    match n {
        1 => "SERVING",
        2 => "NOT_SERVING",
        3 => "SERVICE_UNKNOWN",
        _ => "UNKNOWN",
    }
}

/// `grpc.health.v1.Health/Check`. Its two messages are one field each, so they are written
/// and read by hand rather than through reflection, which a server may not offer.
async fn health(Json(req): Json<HealthReq>) -> Json<Value> {
    const PATH: &str = "/grpc.health.v1.Health/Check";
    let target = req.target.unwrap_or_default();
    let headers = req.headers.unwrap_or_default();
    let timeout_ms = req.timeout_ms.filter(|&t| t > 0).unwrap_or(5000);
    // HealthCheckRequest { string service = 1; }
    let mut payload = Vec::new();
    if !req.service.is_empty() {
        payload.push(0x0a);
        prost::encoding::encode_varint(req.service.len() as u64, &mut payload);
        payload.extend_from_slice(req.service.as_bytes());
    }
    let url = format!(
        "{}{PATH}",
        endpoint_uri(&target, req.plaintext).trim_end_matches('/')
    );
    let attempt = Attempt::start(
        "POST (gRPC health)",
        &url,
        headers.clone(),
        json!({ "service": req.service }),
        payload.len(),
    );
    if target.trim().is_empty() {
        let e = UnaryErr::NotSent("target host:port required".into());
        return Json(unreachable(&attempt, e, CONNECT_TIMEOUT_MS).await);
    }
    let channel = match connect(&target, req.plaintext, &req.tls).await {
        Ok(c) => c,
        Err(e) => return Json(unreachable(&attempt, e, CONNECT_TIMEOUT_MS).await),
    };
    let result = unary(channel, PATH, payload, &headers, timeout_ms).await;
    let duration_ms = attempt.elapsed_ms() as u64;
    Json(match result {
        // HealthCheckResponse { ServingStatus status = 1; } — absent means 0, UNKNOWN
        Ok(ok) => {
            let status = super::status::wire_dump(&ok.resp)
                .get("1")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let log = attempt.succeeded(Reply {
                status: 200,
                headers: &ok.headers,
                trailers: Some(&ok.trailers),
                body: json!({ "status": serving_status(status) }),
                bytes: ok.resp.len(),
            });
            json!({ "ok": true, "status": serving_status(status), "durationMs": duration_ms, "log": log })
        }
        // the server answered with an error status: the network worked, so nothing is probed
        Err(UnaryErr::Status { code, details, .. }) => {
            let (error, log) =
                attempt.server_refused("health", vec![health_refusal(code, &details)], "reply");
            json!({
                "ok": false,
                "stage": "health",
                "error": error["message"],
                "detail": error,
                "durationMs": duration_ms,
                "log": log,
            })
        }
        Err(e) => unreachable(&attempt, e, timeout_ms).await,
    })
}

/// What a health check's error status means, in words.
fn health_refusal(code: i32, details: &str) -> String {
    match code {
        12 => "the server does not implement the gRPC health service (grpc.health.v1.Health)"
            .to_string(),
        5 => format!("the server has no health status for this service ({details})"),
        _ => format!("{code}: {details}"),
    }
}

fn encode_request(input: &MessageDescriptor, raw: &str) -> Result<Vec<u8>, String> {
    let msg = if raw.trim().is_empty() {
        DynamicMessage::new(input.clone())
    } else {
        let mut de = serde_json::Deserializer::from_str(raw);
        DynamicMessage::deserialize(input.clone(), &mut de)
            .map_err(|e| format!("bad request JSON: {e}"))?
    };
    Ok(msg.encode_to_vec())
}

fn decode_response(output: &MessageDescriptor, bytes: &[u8]) -> Result<String, String> {
    let msg = DynamicMessage::decode(output.clone(), bytes)
        .map_err(|e| crate::server::attempt::describe(&e))?;
    let opts = SerializeOptions::new().skip_default_fields(false);
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::pretty(&mut buf);
    msg.serialize_with_options(&mut ser, &opts)
        .map_err(|e| crate::server::attempt::describe(&e))?;
    String::from_utf8(buf).map_err(|e| crate::server::attempt::describe(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conduits_own_deadline_is_a_timeout_failure() {
        match UnaryErr::conduit_timeout("answer", 500) {
            UnaryErr::Failed { chain, timed_out } => {
                assert!(timed_out);
                assert!(chain[0].contains("500 ms"), "{chain:?}");
            }
            _ => panic!("expected a failure on this side"),
        }
    }

    #[test]
    fn a_server_status_and_a_transport_error_are_told_apart() {
        assert!(matches!(
            UnaryErr::from_status(&Status::unimplemented("x")),
            UnaryErr::Status { code: 12, .. }
        ));
        let io = std::io::Error::new(std::io::ErrorKind::BrokenPipe, "broken pipe");
        assert!(matches!(
            UnaryErr::from_status(&Status::from_error(Box::new(io))),
            UnaryErr::Failed {
                timed_out: false,
                ..
            }
        ));
    }

    #[test]
    fn health_refusals_read_as_sentences() {
        assert!(health_refusal(12, "").contains("does not implement"));
        assert!(health_refusal(5, "svc").contains("(svc)"));
        assert_eq!(health_refusal(7, "denied"), "7: denied");
    }

    #[tokio::test]
    async fn a_bad_target_is_refused_before_sending() {
        let Json(out) = health(Json(
            serde_json::from_value(json!({ "target": "bad host:1" })).unwrap(),
        ))
        .await;
        assert_eq!(out["ok"], false);
        assert_eq!(out["detail"]["kind"], "request");
        assert!(out["log"].is_object());
    }

    #[test]
    fn a_template_fills_one_member_of_each_oneof() {
        use prost_types::{
            field_descriptor_proto::{Label, Type},
            DescriptorProto, FieldDescriptorProto, OneofDescriptorProto,
        };
        // Arrange: oneof by { name, id } and a proto3 `optional` note
        let field =
            |name: &str, n: i32, ty: Type, oneof: Option<i32>, opt: bool| FieldDescriptorProto {
                name: Some(name.into()),
                number: Some(n),
                label: Some(Label::Optional as i32),
                r#type: Some(ty as i32),
                oneof_index: oneof,
                proto3_optional: opt.then_some(true),
                ..Default::default()
            };
        let file = FileDescriptorProto {
            name: Some("t.proto".into()),
            package: Some("t".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("Req".into()),
                field: vec![
                    field("name", 1, Type::String, Some(0), false),
                    field("id", 2, Type::Int64, Some(0), false),
                    field("note", 3, Type::String, Some(1), true),
                ],
                oneof_decl: vec![
                    OneofDescriptorProto {
                        name: Some("by".into()),
                        ..Default::default()
                    },
                    OneofDescriptorProto {
                        name: Some("_note".into()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut pool = DescriptorPool::new();
        pool.add_file_descriptor_protos([file]).unwrap();
        // Act
        let t = build_template(&pool.get_message_by_name("t.Req").unwrap(), 0);
        // Assert
        assert_eq!(t, json!({ "name": "", "note": "" }));
    }

    #[test]
    fn a_template_and_its_answer_name_a_field_the_same_way() {
        use prost_types::{field_descriptor_proto::Type, DescriptorProto, FieldDescriptorProto};
        let file = FileDescriptorProto {
            name: Some("n.proto".into()),
            package: Some("n".into()),
            syntax: Some("proto3".into()),
            message_type: vec![DescriptorProto {
                name: Some("M".into()),
                field: vec![FieldDescriptorProto {
                    name: Some("f_string".into()),
                    json_name: Some("fString".into()),
                    number: Some(1),
                    r#type: Some(Type::String as i32),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut pool = DescriptorPool::new();
        pool.add_file_descriptor_protos([file]).unwrap();
        let md = pool.get_message_by_name("n.M").unwrap();
        assert_eq!(build_template(&md, 0), json!({ "fString": "" }));
        let answer: Value =
            serde_json::from_str(&decode_response(&md, b"\x0a\x01x").unwrap()).unwrap();
        assert_eq!(answer, json!({ "fString": "x" }));
        // what the template says is what the server is sent
        assert_eq!(
            encode_request(&md, r#"{"fString":"x"}"#).unwrap(),
            b"\x0a\x01x"
        );
    }

    #[test]
    fn kept_descriptors_are_per_target_and_tls_choice() {
        let tls = crate::server::protocols::grpc::TlsOpts::default();
        let skip = crate::server::protocols::grpc::TlsOpts {
            skip_verify: true,
            authority: None,
        };
        assert_ne!(
            pool_key("h:1", None, &tls, "a.S"),
            pool_key("h:1", None, &skip, "a.S")
        );
        assert_ne!(
            pool_key("h:1", Some(false), &tls, "a.S"),
            pool_key("h:1", None, &tls, "a.S")
        );
        keep_pool(pool_key("h:1", None, &tls, "a.S"), &DescriptorPool::new());
        assert!(kept_pool(&pool_key("h:1", None, &tls, "a.S")).is_some());
        assert!(kept_pool(&pool_key("h:2", None, &tls, "a.S")).is_none());
    }
}
