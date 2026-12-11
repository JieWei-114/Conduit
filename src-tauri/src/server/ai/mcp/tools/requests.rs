//! Requests prepared for the user to send: HTTP, gRPC, WebSocket/SSE, webhook responses, network
//! checks; and the webhook calls already captured.

use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::json;

use std::collections::BTreeMap;

use crate::server::ai::{assistant, mask};

use super::panels::FieldNeed;
use crate::server::ai::mcp::answer::{for_ai, refused, result};
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct HttpPrepareArgs {
    /// GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS or any other method (PURGE…). Default GET.
    method: Option<String>,
    /// The full URL; `{{name}}` for an environment variable (connections) and anything secret.
    url: String,
    /// Name to value; a secret as `{{token}}`, never its value.
    headers: Option<BTreeMap<String, String>>,
    /// The body as text; JSON is shown as JSON.
    body: Option<String>,
    /// Query parameters, in order (or write them into the URL).
    query: Option<Vec<KeyValue>>,
    /// json, text, form (fields in `form`) or none. Default: from the body.
    body_type: Option<String>,
    /// Form fields, in order, when body_type is form.
    form: Option<Vec<KeyValue>>,
    /// Milliseconds before the request is given up. Default 15000.
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    vars: VarsArgs,
    /// One short line for the user: what this request is for.
    note: Option<String>,
    /// Fields you could not fill, each marked red with your note for the user ("URL", "Body", a header's name).
    needs: Option<Vec<FieldNeed>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WebhookPrepareArgs {
    /// The HTTP status every captured call gets back (100–599). Left out: kept as it is.
    status: Option<u16>,
    /// Its Content-Type (e.g. application/json). Left out: kept as it is.
    content_type: Option<String>,
    /// Its body. Left out: kept as it is.
    body: Option<String>,
    /// Extra response headers (e.g. access-control-allow-origin). Left out: kept as they are.
    headers: Option<BTreeMap<String, String>>,
    /// Wait this long before answering (at most 60000). Left out: kept as it is.
    delay_ms: Option<u64>,
    /// One short line for the user: why this response.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WebhookReadArgs {
    /// How many of the latest calls, newest first. Default 5, at most 20.
    count: Option<usize>,
    /// Only calls containing this text.
    contains: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DiagPrepareArgs {
    /// tcp (is a port open), tls (a certificate: chain, expiry), dns (records) or health (which
    /// URLs answer, and how).
    check: String,
    /// tcp, tls, dns: the host (a name or an address; from a URL or `host:port`, the host is taken
    /// and the port too).
    host: Option<String>,
    /// tcp: the port (needed); tls: the port (default 443).
    port: Option<u16>,
    /// health: http(s) URLs.
    urls: Option<Vec<String>>,
    /// One short line for the user: what this check is for.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct WsPrepareArgs {
    /// websocket, socketio or sse. Default websocket.
    protocol: Option<String>,
    /// wss:// or ws:// (WebSocket), the server's root such as https://host (Socket.IO), an
    /// https:// stream (SSE).
    url: String,
    /// Handshake headers; a secret as `{{token}}`, never its value.
    headers: Option<BTreeMap<String, String>>,
    /// SSE: GET (default), or POST and the like for a stream opened with a body.
    method: Option<String>,
    /// SSE: the request body (JSON is sent as JSON), with a method other than GET.
    body: Option<String>,
    /// WebSocket: subprotocols, comma-separated.
    subprotocols: Option<String>,
    /// WebSocket: the first frame to send, put in Message for the user to send.
    message: Option<String>,
    /// Socket.IO: the mount path (default /socket.io).
    path: Option<String>,
    /// Socket.IO: the namespace (default /).
    namespace: Option<String>,
    /// Socket.IO: extra query on the handshake (e.g. room=1).
    query: Option<String>,
    /// Socket.IO: the JSON of the CONNECT packet (its auth).
    auth: Option<String>,
    /// Socket.IO: the event to emit.
    event: Option<String>,
    /// Socket.IO: the event's JSON argument.
    payload: Option<String>,
    #[serde(flatten)]
    vars: VarsArgs,
    /// One short line for the user: what this connection is for.
    note: Option<String>,
    /// Fields you could not fill, marked red for the user ("Headers", "Handshake query", …).
    needs: Option<Vec<FieldNeed>>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
struct KeyValue {
    /// The name (a header's, a query parameter's, a metadata key).
    key: String,
    /// Its value; `{{name}}` takes a variable.
    value: String,
}

/// The Variables of a prepared request (see conduit_guide, HTTP): `{{name}}` in it is filled in
/// just before it is sent.
#[derive(Debug, Default, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub(super) struct VarsArgs {
    /// Variables for this request only, over the environment's. A secret one gets no value from you: it is marked for the user.
    pub(super) variables: Option<Vec<VarArg>>,
    /// Values a saved recipe (Utils, Recipe) works out before each send, e.g. a signature.
    pub(super) computed: Option<Vec<ComputedArg>>,
    /// Values saved into the active environment from a successful response, for the next request.
    pub(super) extract: Option<Vec<ExtractArg>>,
    /// The environment it is meant for (connections); another active one is marked for the user to switch.
    pub(super) environment: Option<String>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub(super) struct VarArg {
    /// Letters, digits, `_`, `-`, `.`.
    pub(super) name: String,
    /// Its value; none for a secret (the user fills it).
    value: Option<String>,
    /// Masked, and kept out of history. Default false.
    pub(super) secret: Option<bool>,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub(super) struct ComputedArg {
    /// The variable it fills (`{{name}}` in the request).
    name: String,
    /// A recipe saved in Utils (by its name).
    recipe: String,
}

#[derive(Debug, Deserialize, serde::Serialize, schemars::JsonSchema)]
pub(super) struct ExtractArg {
    /// The environment variable to write.
    name: String,
    /// json (a path into the body) or header.
    from: String,
    /// A JSON path such as data.token, or a header's name.
    path: String,
    /// Kept secret. Default false; always for a credential (token, password, Authorization, Set-Cookie).
    secret: Option<bool>,
}

impl VarsArgs {
    /// An extract rule that takes a credential (by its path, header or name) keeps it secret
    /// whatever was asked: as a plain variable `connections` would show the value, which the
    /// assistant only ever saw blanked in the response.
    fn credentials_kept_secret(mut self) -> Self {
        for x in self.extract.iter_mut().flatten() {
            let field = x
                .path
                .rsplit(['.', '[', ']'])
                .find(|p| !p.is_empty())
                .unwrap_or(&x.path);
            if mask::credential_field(field)
                || mask::credential_field(&x.name)
                || (x.from == "header" && mask::credential_field(&x.path))
                || x.path.eq_ignore_ascii_case("authorization")
            {
                x.secret = Some(true);
            }
        }
        self
    }
}

/// What is wrong with a prepared request's variables, if anything.
pub(super) fn vars_problem(v: &VarsArgs) -> Option<String> {
    let good = |n: &str| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
    };
    let names = v
        .variables
        .iter()
        .flatten()
        .map(|x| x.name.as_str())
        .chain(v.computed.iter().flatten().map(|x| x.name.as_str()))
        .chain(v.extract.iter().flatten().map(|x| x.name.as_str()));
    for n in names {
        if !good(n) {
            return Some(format!(
                "{n:?} is no variable name: letters, digits, _, - and . only"
            ));
        }
    }
    if let Some(x) = v
        .variables
        .iter()
        .flatten()
        .find(|x| x.secret == Some(true) && x.value.as_deref().is_some_and(|s| !s.is_empty()))
    {
        return Some(format!(
            "{} is secret: leave its value out, and the user fills it",
            x.name
        ));
    }
    if let Some(x) = v
        .extract
        .iter()
        .flatten()
        .find(|x| x.from != "json" && x.from != "header")
    {
        return Some(format!("extract {}: from is json or header", x.name));
    }
    None
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct GrpcPrepareArgs {
    /// "reflection": ask a server that has reflection for its methods (direct only).
    /// "proto": use .proto files from a folder on this machine.
    source: String,
    /// "direct": native gRPC to host:port. "gateway": gRPC-Web through an HTTP gateway (proto
    /// only). Default direct.
    transport: Option<String>,
    /// Direct: the server's host.
    host: Option<String>,
    /// Direct: the server's port.
    port: Option<String>,
    /// Direct: true for no TLS (a local server, a port-forward). Default true, as in the panel.
    plaintext: Option<bool>,
    /// Direct over TLS: true to accept any certificate (a self-signed dev server).
    skip_verify: Option<bool>,
    /// Direct: the host name to ask for (`:authority`, TLS name) when it differs from host.
    authority: Option<String>,
    /// Gateway: the base URL.
    base: Option<String>,
    /// Gateway: the path prefix put before /package.Service/Method.
    prefix: Option<String>,
    /// Proto: the folder holding the .proto files.
    root: Option<String>,
    /// Proto: the .proto file, relative to that folder.
    proto: Option<String>,
    /// The method, "package.Service/Method" ("Service/Method" also works).
    method: String,
    /// Metadata name to value; `{{name}}` for anything secret.
    headers: Option<BTreeMap<String, String>>,
    /// The request message as JSON (proto3 JSON names); with .proto files protobuf text
    /// (`name: "value"`) also works.
    body: Option<String>,
    /// Direct: "grpc" (default) or "connect".
    protocol: Option<String>,
    /// Gateway: "proto" (default) or "json" on the wire.
    encoding: Option<String>,
    /// Milliseconds before the call is given up. Default 15000.
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    vars: VarsArgs,
    /// One short line for the user: what this call is for.
    note: Option<String>,
    /// Fields you could not fill, each marked red with your note ("Request body", a metadata name…).
    needs: Option<Vec<FieldNeed>>,
}

#[tool_router(router = requests_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "Open an HTTP request in a new HTTP tab for the user to check and send. Secrets go in as `{{name}}` variables the user fills."
    )]
    async fn http_prepare(
        &self,
        Parameters(a): Parameters<HttpPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let method = a.method.unwrap_or_else(|| "GET".into()).to_uppercase();
        // any method HTTP allows (a token), as the panel sends any
        let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c);
        if method.is_empty() || !method.chars().all(token) {
            return refused(
                "http_prepare",
                format!("method {method:?} is not one word of letters (GET, PURGE…)"),
                json!({ "url": a.url }),
            );
        }
        if let Some(t) = a
            .body_type
            .as_deref()
            .filter(|t| !["json", "text", "form", "none"].contains(t))
        {
            return refused(
                "http_prepare",
                format!("body_type {t:?}: json, text, form or none"),
                json!({ "url": a.url }),
            );
        }
        if let Some(why) = vars_problem(&a.vars) {
            return refused("http_prepare", why, json!({ "url": a.url }));
        }
        let data = json!({
            "method": method,
            "url": a.url,
            "headers": a.headers.unwrap_or_default(),
            "body": a.body.unwrap_or_default(),
            "query": a.query,
            "bodyType": a.body_type,
            "form": a.form,
            "timeoutMs": a.timeout_ms,
            "vars": a.vars.credentials_kept_secret(),
            "note": a.note,
            "needs": a.needs,
        });
        let summary = format!("Prepared {method} {}", a.url);
        match assistant::prepare("http", data.clone()) {
            Ok(id) => {
                assistant::record("http_prepare", &summary, true, data);
                result(Ok(
                    json!({ "id": id, "status": "opened in the HTTP panel; the user checks it and presses Send" }),
                ))
            }
            Err(e) => refused("http_prepare", e, data),
        }
    }

    #[tool(
        description = "Fill the Webhook panel's canned response (status, content type, headers, delay, body) for the user to check and save. read_result says whether it was saved, and as what."
    )]
    async fn webhook_prepare(
        &self,
        Parameters(a): Parameters<WebhookPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let headers: Option<Vec<(String, String)>> = a.headers.map(|h| h.into_iter().collect());
        let data = json!({ "status": a.status, "contentType": a.content_type, "body": a.body, "headers": headers, "delayMs": a.delay_ms, "note": a.note });
        if a.status.is_none()
            && a.content_type.is_none()
            && a.body.is_none()
            && headers.is_none()
            && a.delay_ms.is_none()
        {
            return refused(
                "webhook_prepare",
                "give the status, the content type, the headers, the delay or the body".into(),
                data,
            );
        }
        if let Some(s) = a.status.filter(|s| !(100..=599).contains(s)) {
            return refused(
                "webhook_prepare",
                format!("status {s}: give one from 100 to 599"),
                data,
            );
        }
        if let Some(Err(e)) = a
            .content_type
            .as_deref()
            .map(crate::server::protocols::webhook::check_content_type)
        {
            return refused("webhook_prepare", e, data);
        }
        if let Some(Err(e)) = headers
            .iter()
            .flatten()
            .map(|(k, v)| crate::server::protocols::webhook::check_header(k, v))
            .find(Result::is_err)
        {
            return refused("webhook_prepare", e, data);
        }
        if let Some(d) = a.delay_ms.filter(|d| *d > 60_000) {
            return refused(
                "webhook_prepare",
                format!("delay_ms {d}: give one from 0 to 60000"),
                data,
            );
        }
        match assistant::prepare("webhook", data.clone()) {
            Ok(id) => {
                assistant::record(
                    "webhook_prepare",
                    "Prepared the webhook's canned response",
                    true,
                    json!({ "status": a.status, "contentType": a.content_type }),
                );
                result(Ok(
                    json!({ "id": id, "status": "filled in the Webhook panel, Canned response; the user checks it and presses Save response" }),
                ))
            }
            Err(e) => refused("webhook_prepare", e, data),
        }
    }

    #[tool(
        description = "The latest webhook calls already captured, newest first, without waiting (needs AI can read on the Webhook panel); secrets masked, each body cut to 4 KB. To wait for one, watch."
    )]
    async fn webhook_read(
        &self,
        Parameters(a): Parameters<WebhookReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let contains = a.contains.filter(|c| !c.is_empty());
        let detail = json!({ "count": a.count, "contains": contains });
        if let Err(e) = assistant::webhook_readable() {
            return refused("webhook_read", e, detail);
        }
        let (calls, kept) = crate::server::protocols::webhook::recent(
            a.count.unwrap_or(5).clamp(1, 20),
            contains.as_deref(),
        );
        assistant::record(
            "webhook_read",
            &format!(
                "Read {} of the captured webhook calls",
                counted(calls.len(), "call")
            ),
            true,
            detail,
        );
        result(Ok(for_ai(json!({ "calls": calls, "kept": kept }))))
    }

    #[tool(
        description = "Open a network check in Diag for the user to run: tcp (port open, time), tls (chain verdict, days left, names), dns (A, AAAA, CNAME, MX) or health (each URL's status and time)."
    )]
    async fn diag_prepare(
        &self,
        Parameters(a): Parameters<DiagPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        // a pasted URL or `host:port` as the panel reads it: the host, and the port it names
        let split = a
            .host
            .as_deref()
            .map(crate::server::observe::diag::split_target);
        let host = split
            .as_ref()
            .map(|(h, _)| h.as_str())
            .filter(|h| !h.is_empty());
        let port = a.port.or_else(|| {
            split
                .as_ref()
                .and_then(|(_, p)| *p)
                .filter(|_| a.check != "dns")
        });
        let urls: Vec<String> = a
            .urls
            .unwrap_or_default()
            .into_iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
        let bad = match a.check.as_str() {
            "tcp" if host.is_none() || port.is_none() => {
                Some("tcp needs host and port".to_string())
            }
            "tcp" | "tls" if port == Some(0) => {
                Some("port 0: give one from 1 to 65535".to_string())
            }
            "tls" | "dns" if host.is_none() => Some(format!("{} needs host", a.check)),
            "health" if urls.is_empty() => Some("health needs urls".to_string()),
            "health" => urls
                .iter()
                .find(|u| {
                    let l = u.to_ascii_lowercase();
                    !l.starts_with("http://") && !l.starts_with("https://")
                })
                .map(|u| format!("{u} is no http(s) URL")),
            "tcp" | "tls" | "dns" => None,
            other => Some(format!("check {other:?}: tcp, tls, dns or health")),
        };
        if let Some(why) = bad {
            return refused("diag_prepare", why, json!({ "check": a.check }));
        }
        let data =
            json!({ "check": a.check, "host": host, "port": port, "urls": urls, "note": a.note });
        let what = match a.check.as_str() {
            "health" => counted(urls.len(), "URL"),
            _ => format!(
                "{}{}",
                host.unwrap_or_default(),
                port.map(|p| format!(":{p}")).unwrap_or_default()
            ),
        };
        match assistant::prepare("diag", data.clone()) {
            Ok(id) => {
                assistant::record(
                    "diag_prepare",
                    &format!("Prepared a {} check of {what}", a.check),
                    true,
                    data,
                );
                result(Ok(
                    json!({ "id": id, "status": "opened in the Diag panel; the user presses Check; read_result gives the result" }),
                ))
            }
            Err(e) => refused("diag_prepare", e, data),
        }
    }

    #[tool(
        description = "Open a WebSocket, Socket.IO or SSE connection in a new WS/SSE tab for the user to connect: WebSocket with its first `message` ready, Socket.IO with an `event` and `payload`, SSE receive-only (a `method` and `body` for POST streams). Secrets go in as `{{name}}` variables. read_result gives the tab's state and latest messages (masked), refreshed while it stays open."
    )]
    async fn ws_prepare(
        &self,
        Parameters(a): Parameters<WsPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let protocol = a.protocol.unwrap_or_else(|| "websocket".into());
        let mode = match protocol.as_str() {
            "websocket" => "ws",
            "socketio" => "sio",
            "sse" => "sse",
            other => {
                return refused(
                    "ws_prepare",
                    format!("protocol {other:?}: websocket, socketio or sse"),
                    json!({ "url": a.url }),
                );
            }
        };
        if mode != "sse" && (a.method.is_some() || a.body.is_some()) {
            return refused(
                "ws_prepare",
                "method and body are for sse only".into(),
                json!({ "url": a.url }),
            );
        }
        if a.vars.extract.as_ref().is_some_and(|x| !x.is_empty()) {
            return refused(
                "ws_prepare",
                "extract is for http_prepare and grpc_prepare: a stream has no single response"
                    .into(),
                json!({ "url": a.url }),
            );
        }
        if let Some(why) = vars_problem(&a.vars) {
            return refused("ws_prepare", why, json!({ "url": a.url }));
        }
        let data = json!({
            "mode": mode,
            "url": a.url,
            "headers": a.headers.unwrap_or_default(),
            "sseMethod": a.method.map(|m| m.to_uppercase()),
            "sseBody": a.body,
            "vars": a.vars.credentials_kept_secret(),
            "protocols": a.subprotocols,
            "message": a.message,
            "sioPath": a.path,
            "sioNamespace": a.namespace,
            "sioQuery": a.query,
            "sioAuth": a.auth,
            "sioEvent": a.event,
            "sioPayload": a.payload,
            "note": a.note,
            "needs": a.needs,
        });
        match assistant::prepare("ws", data.clone()) {
            Ok(id) => {
                assistant::record(
                    "ws_prepare",
                    &format!("Prepared a {protocol} connection to {}", a.url),
                    true,
                    data,
                );
                result(Ok(
                    json!({ "id": id, "status": "opened in the WS/SSE panel; the user connects and sends; read_result gives the tab's messages" }),
                ))
            }
            Err(e) => refused("ws_prepare", e, data),
        }
    }

    #[tool(
        description = "Open a gRPC call in a new gRPC tab for the user to check and send (by reflection, or from .proto files, direct or through a gateway)."
    )]
    async fn grpc_prepare(
        &self,
        Parameters(a): Parameters<GrpcPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let transport = a.transport.unwrap_or_else(|| "direct".into());
        let bad = match (a.source.as_str(), transport.as_str()) {
            ("reflection", "direct") | ("proto", "direct") => {
                (a.host.is_none() || a.port.is_none()).then_some("direct needs host and port")
            }
            ("proto", "gateway") => a.base.is_none().then_some("gateway needs base"),
            ("reflection", _) => Some("reflection works only with transport direct"),
            _ => Some("source is reflection or proto; transport is direct or gateway"),
        }
        .or_else(|| {
            (a.source == "proto" && (a.root.is_none() || a.proto.is_none()))
                .then_some("proto needs root and proto")
        });
        let bad = bad
            .map(str::to_string)
            .or_else(|| {
                a.protocol
                    .as_deref()
                    .filter(|p| !["grpc", "connect"].contains(p))
                    .map(|p| format!("protocol {p:?}: grpc or connect"))
            })
            .or_else(|| {
                a.encoding
                    .as_deref()
                    .filter(|e| !["proto", "json"].contains(e))
                    .map(|e| format!("encoding {e:?}: proto or json"))
            })
            .or_else(|| {
                // Service and method both named: "pkg.Svc/Method"; a bare name matches nothing
                let m = a.method.trim();
                match m.rsplit_once('/') {
                    Some((svc, meth))
                        if !svc.trim_start_matches('/').is_empty() && !meth.is_empty() =>
                    {
                        None
                    }
                    _ => Some(format!("method {m:?}: write it as package.Service/Method")),
                }
            })
            .or_else(|| vars_problem(&a.vars));
        if let Some(why) = bad {
            return refused("grpc_prepare", why, json!({ "method": a.method }));
        }
        let data = json!({
            "source": a.source,
            "transport": transport,
            "host": a.host,
            "port": a.port,
            "plaintext": a.plaintext.unwrap_or(true),
            "skipVerify": a.skip_verify.unwrap_or(false),
            "authority": a.authority,
            "base": a.base,
            "prefix": a.prefix,
            "root": a.root,
            "proto": a.proto,
            "method": a.method.trim().trim_start_matches('/'),
            "headers": a.headers.unwrap_or_default(),
            "body": a.body.unwrap_or_default(),
            "protocol": a.protocol,
            "encoding": a.encoding,
            "timeoutMs": a.timeout_ms,
            "vars": a.vars.credentials_kept_secret(),
            "note": a.note,
            "needs": a.needs,
        });
        let summary = format!("Prepared gRPC {}", a.method);
        let status = if a.source == "reflection" {
            "opened in the gRPC panel; the user loads the server's methods, checks the call and presses Send"
        } else {
            "opened in the gRPC panel; the user checks it and presses Send"
        };
        match assistant::prepare("grpc", data.clone()) {
            Ok(id) => {
                assistant::record("grpc_prepare", &summary, true, data);
                result(Ok(json!({ "id": id, "status": status })))
            }
            Err(e) => refused("grpc_prepare", e, data),
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn an_extracted_credential_stays_secret_whatever_the_assistant_asks() {
        let rule = |name: &str, from: &str, path: &str| super::ExtractArg {
            name: name.into(),
            from: from.into(),
            path: path.into(),
            secret: Some(false),
        };
        let v = super::VarsArgs {
            extract: Some(vec![
                rule("x", "json", "data.access_token"),
                rule("x2", "header", "Set-Cookie"),
                rule("auth", "json", "data.id"),
                rule("orderId", "json", "data.items[0].id"),
            ]),
            ..Default::default()
        }
        .credentials_kept_secret();
        let secret: Vec<bool> = v
            .extract
            .unwrap()
            .iter()
            .map(|x| x.secret == Some(true))
            .collect();
        assert_eq!(secret, [true, true, true, false]);
    }

    #[test]
    fn prepared_variables_are_checked_before_anything_opens() {
        let var = |name: &str| super::VarArg {
            name: name.into(),
            value: Some("v".into()),
            secret: None,
        };
        let ok = super::VarsArgs {
            variables: Some(vec![var("base_url"), var("tenant.id")]),
            ..Default::default()
        };
        assert_eq!(super::vars_problem(&ok), None);
        for bad in ["has space", "a{{b}}", ""] {
            let v = super::VarsArgs {
                variables: Some(vec![var(bad)]),
                ..Default::default()
            };
            assert!(super::vars_problem(&v).is_some(), "{bad:?} let through");
        }
    }
}
