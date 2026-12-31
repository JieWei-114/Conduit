pub mod ai;
pub mod attempt;
pub mod data;
pub mod keychain;
pub mod notify;
pub mod observe;
pub mod operate;
pub mod protocols;
#[cfg(test)]
pub mod scratch;
pub mod settings;
pub mod static_files;
pub mod store;
pub mod stream_ticket;
pub mod streams;
pub mod text;

use std::future::IntoFuture;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::OnceLock;

use axum::{
    extract::Request,
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};

/// The keep-alive every event stream sends while it has nothing else to send. A client that
/// closes its connection is noticed at once. One that goes away without closing (a proxy that
/// keeps its side open) is only noticed when a write fails, and on a quiet topic no write would
/// ever come, leaving a consumer attached; the keep-alive is that write. A peer that vanished from
/// the network entirely is noticed only when TCP gives up on the write, which takes minutes.
pub(crate) fn keep_alive() -> axum::response::sse::KeepAlive {
    axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(5))
}

/// The port this process serves on, once `serve` has bound it.
static PORT: OnceLock<u16> = OnceLock::new();

/// The port this process serves on (7788 before `serve` runs, as in tests).
pub fn port() -> u16 {
    PORT.get().copied().unwrap_or(7788)
}

/// Whether `serve` has bound its port: from then on connections queue until it answers.
pub fn listening() -> bool {
    PORT.get().is_some()
}

/// The webhook receiver's port once it listens, or why it does not.
static RECEIVER: OnceLock<Result<u16, String>> = OnceLock::new();

/// The webhook receiver's port, or why it is not listening.
pub fn receiver_port() -> Result<u16, String> {
    RECEIVER
        .get()
        .cloned()
        .unwrap_or_else(|| Err("the webhook receiver has not started".into()))
}

/// The webhook receiver: the capture routes and nothing else, on a port of its own. It is the one
/// part of Conduit meant for callers elsewhere (through a tunnel pointed at this port), so it
/// takes any request; everything else, on the main port, answers only this machine.
fn receiver_app() -> Router {
    Router::new().nest("/api/webhook", protocols::webhook::receiver_routes())
}

/// The name and port of a `Host` value or an origin's authority, read strictly: a loopback
/// name (`localhost`, `127.0.0.1`, `[::1]`, any case) and, after a colon, digits only. Anything
/// else (`localhost:1@evil.com`, `[::1]evil.com`, `localhost.`, a subdomain) is `None`: stricter
/// than browsers and DNS, and nothing legitimate sends one.
fn loopback_authority(authority: &str) -> Option<Option<u16>> {
    let (name, port) = match authority.strip_prefix('[') {
        Some(rest) => {
            let (inside, after) = rest.split_once(']')?;
            (inside, after)
        }
        None => match authority.split_once(':') {
            Some((n, _)) => (n, &authority[n.len()..]),
            None => (authority, ""),
        },
    };
    let name = name.to_ascii_lowercase();
    if !matches!(name.as_str(), "localhost" | "127.0.0.1" | "::1") {
        return None;
    }
    if port.is_empty() {
        return Some(None);
    }
    let digits = port.strip_prefix(':')?;
    if digits.is_empty() || digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(Some(digits.parse().ok()?))
}

/// Whether the request was addressed to this machine by a loopback name. A page that rebinds its
/// own domain to 127.0.0.1 still sends that domain here.
fn loopback_host(headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| loopback_authority(h).is_some())
}

/// The Vite dev server's port: in a development build the UI is served from there.
const DEV_PORT: u16 = 5188;

/// Whether `origin` is Conduit's own page: `http(s)://localhost:<this port>` (or the Vite dev
/// server's, in a development build), exactly, with nothing after it. A page on another local
/// port is another program's: browsers count it the same site and would send it the session
/// cookie.
fn own_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    match loopback_authority(rest) {
        Some(Some(p)) => p == port() || (cfg!(debug_assertions) && p == DEV_PORT),
        _ => false,
    }
}

/// Headers an HTTP tunnel or proxy (ngrok, cloudflared, a reverse proxy) adds; a request carrying
/// one came from outside this machine, whatever its `Host` says.
const FORWARDED: [&str; 16] = [
    "forwarded",
    "via",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-forwarded-port",
    "x-forwarded-server",
    "x-original-host",
    "x-original-forwarded-for",
    "x-real-ip",
    "x-client-ip",
    "x-cluster-client-ip",
    "cf-connecting-ip",
    "true-client-ip",
    "fastly-client-ip",
    "x-envoy-external-address",
];

/// Why a request to the main port is refused, or `None` when it may go on. It answers only
/// requests addressed to a loopback name that did not come through an HTTP tunnel, and refuses
/// any request a browser marks as coming from another web site, so neither a page the user has
/// open nor a tunnel pointed here by mistake can use the console (its HTTP proxy, databases,
/// settings or the MCP endpoint). Callers elsewhere reach only the webhook receiver, on its own
/// port.
///
/// A raw TCP tunnel (`ngrok tcp`, `ssh -R`) adds no header, so a caller through one who writes
/// `Host: localhost` passes this check; without the session key it still reaches only the UI's
/// own files. A cross-site request that carries no `Origin` (older browsers) is stopped the same
/// way: the session cookie is `SameSite=Strict`, so a browser never sends it cross-site.
fn refusal(headers: &HeaderMap) -> Option<&'static str> {
    if !loopback_host(headers) {
        return Some(
            "Conduit answers only on localhost; callers elsewhere reach only the webhook receiver port",
        );
    }
    if FORWARDED.iter().any(|h| headers.contains_key(*h)) {
        return Some(
            "refused: the request came through a tunnel or proxy; point the tunnel at the webhook receiver port",
        );
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        if !origin.to_str().is_ok_and(own_origin) {
            return Some("refused: the request comes from another web site");
        }
    }
    // Conduit's own page (same-origin), the user typing the address (none), or the dev server's
    // page on its own port (same-site, with that page's Origin, checked above); same-site with
    // no Origin is a page on another local port loading this one (an image, a link)
    if let Some(site) = headers.get("sec-fetch-site") {
        let site = site.to_str().unwrap_or("").to_ascii_lowercase();
        let ok = match site.as_str() {
            "same-origin" | "none" => true,
            "same-site" => headers.contains_key(header::ORIGIN),
            _ => false,
        };
        if !ok {
            return Some("refused: the request comes from another web site");
        }
    }
    None
}

/// The cookie Conduit's own window carries, set there by the desktop shell (see `main.rs`).
pub const SESSION_COOKIE: &str = "conduit_session";

/// This launch's session key: random, kept in memory only, and handed to Conduit's own window
/// by the desktop shell, never over HTTP. The API answers only requests that carry it, so a
/// program on this machine (a shell an AI assistant runs, a script, a browser tab) cannot use
/// the API to run queries or commands, or to read saved connections; an assistant goes through
/// `/mcp`, whose tools keep to what the user allows.
///
/// Known gap: a program running as the user can still read Conduit's files directly: the
/// settings file (saved passwords in plain text), the webview's storage and the MCP token. Left
/// so because files of the user's own account are readable by the user's programs; keeping
/// secrets out of those files (a keychain) is the remedy, planned separately.
pub fn session_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| {
        format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
    })
}

/// The value of cookie `name` in a `Cookie` header, if any.
fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// What a route of the window's answers: `{ ok, value }`, or `{ ok: false, error }`.
pub(crate) fn answer<T: serde::Serialize>(r: Result<T, String>) -> axum::Json<serde_json::Value> {
    axum::Json(match r {
        Ok(v) => serde_json::json!({ "ok": true, "value": v }),
        Err(e) => serde_json::json!({ "ok": false, "error": e }),
    })
}

/// Whether the request carries this launch's session key. Compared in constant time.
fn has_session(headers: &HeaderMap) -> bool {
    cookie(headers, SESSION_COOKIE).is_some_and(|given| {
        let key = session_key().as_bytes();
        given.len() == key.len()
            && given
                .as_bytes()
                .iter()
                .zip(key)
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
    })
}

/// Whether `path` needs the session key: the whole API does; the UI's own files (which hold
/// nothing private) and the MCP endpoint (it has its own token) do not. Webhooks are captured on
/// the receiver port only.
pub(crate) fn needs_session(path: &str) -> bool {
    // what Claude Code's hooks and Henchmen call: they carry an MCP token instead (see `ai::mcp::hook`)
    path.starts_with("/api/") && !matches!(path, "/api/ai/now" | "/api/ai/event" | "/api/ai/waits") && !path.starts_with("/api/ai/files/")
}

/// Log a refused request: a few lines every ten seconds, then one line counting the rest, so a
/// program that keeps knocking cannot flood the log (and bury what else it says).
fn log_refusal(line: String) {
    const WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
    const LINES: u32 = 5;
    // the window's start, the lines logged in it, and the ones left out
    static STATE: std::sync::Mutex<Option<(std::time::Instant, u32, u64)>> =
        std::sync::Mutex::new(None);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let (start, logged, left_out) = state.get_or_insert((now, 0, 0));
    if now.duration_since(*start) >= WINDOW {
        if *left_out > 0 {
            eprintln!(
                "refused {left_out} more request(s) without the session key in the last {} s",
                WINDOW.as_secs()
            );
        }
        (*start, *logged, *left_out) = (now, 0, 0);
    }
    if *logged < LINES {
        *logged += 1;
        eprintln!("{line}");
    } else {
        *left_out += 1;
    }
}

async fn guard(request: Request, next: Next) -> Response {
    if let Some(why) = refusal(request.headers()) {
        // what the guard judged by, so a refusal of Conduit's own window can be told apart
        let h = |name: &str| {
            request
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .chars()
                .take(100)
                .collect::<String>()
        };
        log_refusal(format!(
            "refused {} {} ({why}): host {}, origin {}, sec-fetch-site {}",
            request.method(),
            request.uri().path(),
            h("host"),
            h("origin"),
            h("sec-fetch-site")
        ));
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    if needs_session(request.uri().path()) && !has_session(request.headers()) {
        log_refusal(format!(
            "refused {} {}: no session key (only Conduit's own window may use the API)",
            request.method(),
            request.uri().path()
        ));
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({
                "ok": false,
                "error": "this page is not Conduit's own window, so it cannot use Conduit. Open the Conduit app instead.",
            })),
        )
            .into_response();
    }
    let request = match locked_secret(request).await {
        Ok(r) => r,
        Err(refused) => return refused,
    };
    next.run(request).await
}

/// A request that would send a secret the keychain did not give (the window holds a locked
/// stand-in for it) is refused, so the stand-in never goes out as a password. The store's own
/// routes take it, to keep it saved. A file for the AI panel is kept as it is and sent nowhere:
/// it goes through unread (it may be hundreds of MB, and this holds a body whole).
async fn locked_secret(request: Request) -> Result<Request, Response> {
    let path = request.uri().path();
    if !path.starts_with("/api/") || path.starts_with("/api/store") || matches!(path, "/api/ai-panel/sources" | "/api/ai/files/add") {
        return Ok(request);
    }
    let refuse = || {
        (
            StatusCode::LOCKED,
            axum::Json(serde_json::json!({
                "ok": false,
                "error": "this uses a secret that could not be read from the Keychain, so nothing was sent. Unlock the Keychain or allow Conduit, then reopen Conduit.",
            })),
        )
            .into_response()
    };
    if keychain::carries_marker(request.uri().to_string().as_bytes()) {
        return Err(refuse());
    }
    if !matches!(request.method().as_str(), "POST" | "PUT" | "PATCH") {
        return Ok(request);
    }
    const LIMIT: usize = 64 * 1024 * 1024;
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, LIMIT)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "the request is too large").into_response())?;
    if keychain::carries_marker(&bytes) {
        return Err(refuse());
    }
    Ok(Request::from_parts(parts, axum::body::Body::from(bytes)))
}

pub fn app() -> Router {
    Router::new()
        .nest("/api/db", data::db::routes())
        .nest("/api/diag", observe::diag::routes())
        .nest(
            "/api/grpc",
            protocols::grpc::routes().merge(protocols::grpc::reflect::routes()),
        )
        // files go base64 in the JSON body, and the UI allows 25 MB of them
        .nest(
            "/api/http",
            protocols::http::routes().layer(axum::extract::DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .nest("/api/safety", observe::safety::routes())
        .nest("/api/load", operate::load::routes())
        .nest("/api/burst", operate::burst::routes())
        .nest("/api/kafka", data::kafka::routes())
        .nest("/api/logs", observe::logs::routes())
        .nest("/api/metrics", observe::metrics::routes())
        .nest("/api/deploy/k8s", operate::kube::routes())
        .nest("/api/notify", notify::routes())
        .nest("/api/open", notify::open_routes())
        .nest("/api/deploy/ci", operate::ci::routes())
        .nest("/api/ops", operate::recipes::routes())
        .nest("/api/pulsar", data::pulsar::routes())
        .nest("/api/redis", data::redis::routes())
        .nest("/api/sse", protocols::sse::routes())
        .nest("/api/mcp", ai::mcp::info_routes())
        .nest(
            "/api/ai",
            ai::assistant::routes().merge(ai::mcp::hook_routes()),
        )
        .nest("/api/ai/files", ai::mcp::file_routes())
        .nest("/api/ai/waits", ai::mcp::wait_routes())
        .nest("/api/commands", operate::commands::routes())
        .nest("/api/config", observe::config::routes())
        .nest("/api/settings", settings::routes())
        .nest("/api/store", store::routes())
        .nest("/api/ai-panel", ai::panel::routes())
        .nest("/api/code", ai::code::routes())
        .nest("/api/claude", ai::claude::routes())
        .nest("/api/clients", ai::clients::routes())
        .nest("/api/webhook", protocols::webhook::routes())
        .nest("/api/ws", protocols::ws::routes())
        // every stream the window keeps open, on one WebSocket (see streams.rs)
        .route("/api/streams", axum::routing::get(streams::upgrade))
        .merge(ai::mcp::routes())
        // An MCP client told 401 may look for OAuth metadata here; the UI's fallback would answer
        // with its page, which reads as a broken server rather than "no OAuth".
        .route(
            "/.well-known/*rest",
            axum::routing::get(|| async { StatusCode::NOT_FOUND }),
        )
        .fallback(static_files::handler)
        .layer(middleware::from_fn(guard))
}

/// Serve the webhook receiver on loopback `port`, both stacks; on a failed bind, record why and
/// leave the rest of Conduit running.
async fn serve_receiver(port: u16) {
    let bind = || async {
        let l4 =
            tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await?;
        let l6 =
            tokio::net::TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await?;
        std::io::Result::Ok((l4, l6))
    };
    // right after a restart the process being replaced may still hold the port for a moment
    let began = std::time::Instant::now();
    let bound = loop {
        match bind().await {
            Err(e)
                if e.kind() == std::io::ErrorKind::AddrInUse
                    && began.elapsed() < std::time::Duration::from_millis(2500) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            other => break other,
        }
    };
    let (l4, l6) = match bound {
        Ok(l) => l,
        Err(e) => {
            let why =
                format!("port {port} is not free ({e}); choose another webhook port in Settings");
            eprintln!("webhook receiver: {why}");
            let _ = RECEIVER.set(Err(why));
            return;
        }
    };
    let _ = RECEIVER.set(Ok(port));
    println!("conduit webhook receiver on http://127.0.0.1:{port}/api/webhook/in/");
    let app = receiver_app();
    let s4 = axum::serve(
        l4,
        app.clone()
            .into_make_service_with_connect_info::<SocketAddr>(),
    );
    let s6 = axum::serve(l6, app.into_make_service_with_connect_info::<SocketAddr>());
    if let Err(e) = tokio::try_join!(s4.into_future(), s6.into_future()) {
        eprintln!("webhook receiver stopped: {e}");
    }
}

pub async fn serve(port: u16) -> std::io::Result<()> {
    // Both ring and aws-lc are compiled in, so rustls cannot pick a provider by itself: any TLS
    // use (Redis, Postgres, HTTP) before this line, or in a program that skips `serve`, panics.
    // ring, deprecated by rustls for having no post-quantum key exchange: aws-lc's default sends
    // a larger ClientHello that some older servers and middleboxes mishandle, and a debugging
    // tool has to reach those
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // secrets an older Conduit left in the data file go to the keychain before anything reads it,
    // on a blocking thread: the keychain may be slow to answer, or wait for the user
    if let Err(e) = tokio::task::spawn_blocking(store::move_secrets_out).await {
        eprintln!("settings: the data file was not checked for secrets at start ({e})");
    }
    // the old to-do list becomes the AI panel's tasks, once
    if let Err(e) = ai::panel::tasks::import_old_list() {
        eprintln!("ai panel: the to-do list was not imported ({e})");
        store::notice_at_start(format!(
            "The to-do list could not be moved into the AI panel's tasks: {e}"
        ));
    }
    // sessions a Conduit that stopped left open have ended; old history goes as the rules say
    if let Err(e) = ai::panel::sessions::end_left_open() {
        eprintln!("ai panel: sessions left open were not ended ({e})");
    }
    if let Err(e) = ai::panel::media::cut_short() {
        eprintln!("ai panel: pictures left half made were not marked ({e})");
    }
    tokio::spawn(async {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            every.tick().await;
            tokio::task::spawn_blocking(ai::panel::trim_to_rules);
        }
    });
    // notes found by meaning: what changed is read again (nothing while the user has it off)
    tokio::spawn(ai::panel::meaning::follow());
    ai::panel::sources::read_on();
    tokio::spawn(operate::ci_guard::follow());
    // an assistant whose client went away without closing its connection (killed, cut off):
    // its session ends within a minute or so, not after the idle limit
    tokio::spawn(async {
        let mut every = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            every.tick().await;
            ai::mcp::close_gone_connections().await;
            // and one that keeps no stream open, once it has been quiet a while
            ai::mcp::end_quiet_connections().await;
            // a connection's other conversations that went quiet are let go
            tokio::task::spawn_blocking(|| {
                ai::mcp::let_go_idle_conversations(ai::panel::sessions::QUIET)
            });
        }
    });
    tokio::spawn(async {
        let mut every = tokio::time::interval(ai::panel::sessions::HEARTBEAT);
        loop {
            every.tick().await;
            tokio::task::spawn_blocking(|| {
                ai::panel::sessions::heartbeat();
                ai::panel::sessions::end_idle(&ai::mcp::held_sessions());
            });
        }
    });

    // Bind both loopback stacks so `localhost` works whether it resolves to
    // 127.0.0.1 or ::1 (macOS prefers IPv6).
    let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    let l4 = tokio::net::TcpListener::bind(v4).await?;
    let l6 = tokio::net::TcpListener::bind(v6).await?;
    let _ = PORT.set(port);
    // where the hook helper finds this Conduit, now that it listens
    ai::mcp::publish_hook_file(port);
    let receiver = settings::running().webhook_port;
    tokio::spawn(serve_receiver(receiver));
    println!(
        "conduit rust server on http://{v4} and http://[{}]:{port}",
        Ipv6Addr::LOCALHOST
    );

    // One router for both listeners, so state built with it (MCP sessions) is shared: a client
    // may reach `localhost` over either.
    let app = app();
    streams::set_router(app.clone());
    let s4 = axum::serve(
        l4,
        app.clone()
            .into_make_service_with_connect_info::<SocketAddr>(),
    );
    let s6 = axum::serve(l6, app.into_make_service_with_connect_info::<SocketAddr>());
    tokio::try_join!(s4.into_future(), s6.into_future())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    /// The status of a request as Conduit's own window sends it (with the session cookie).
    async fn status(method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
        let session = format!("{SESSION_COOKIE}={}", session_key());
        let mut all: Vec<(&str, &str)> = headers.to_vec();
        all.push(("cookie", &session));
        bare_status(method, path, &all).await
    }

    /// The status of a request as any other local program sends it (no session cookie).
    async fn bare_status(method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
        let mut request = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        app()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn the_api_answers_only_conduits_own_window() {
        for (method, path) in [
            ("GET", "/api/store"),
            ("GET", "/api/ops/catalog"),
            ("POST", "/api/redis/cmd"),
            ("POST", "/api/db/query"),
            ("GET", "/api/mcp/info"),
            ("GET", "/api/ai-panel/tasks"),
            ("POST", "/api/commands/run"),
            ("POST", "/api/commands/start"),
            ("GET", "/api/commands/stream?id=x"),
            ("POST", "/api/ai/result"),
        ] {
            assert_eq!(
                bare_status(method, path, &[HOST]).await,
                StatusCode::UNAUTHORIZED,
                "{path}"
            );
            let wrong = [HOST, ("cookie", "conduit_session=0000")];
            assert_eq!(
                bare_status(method, path, &wrong).await,
                StatusCode::UNAUTHORIZED,
                "{path}"
            );
        }
        let other_cookies = format!("theme=dark; {SESSION_COOKIE}={}; x=1", session_key());
        assert_eq!(
            bare_status("GET", PURE, &[HOST, ("cookie", &other_cookies)]).await,
            StatusCode::OK,
            "found among other cookies"
        );
        // Not the API: the window's own files, the MCP endpoint (own token), local webhooks.
        assert_ne!(
            bare_status("GET", "/", &[HOST]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            bare_status("POST", "/api/webhook/in/x", &[HOST]).await,
            StatusCode::UNAUTHORIZED,
            "no capture route on the main port, and no exemption from the key"
        );
        let mcp = bare_status("POST", "/mcp", &[HOST]).await;
        assert_eq!(
            mcp,
            StatusCode::UNAUTHORIZED,
            "refused by its own token check"
        );
    }

    const HOST: (&str, &str) = ("host", "localhost:7788");
    /// A route with no side effect and no state, for requests that should get through.
    const PURE: &str = "/api/ops/catalog";

    #[test]
    fn loopback_names_and_origins() {
        for h in [
            "localhost:7788",
            "127.0.0.1:7788",
            "[::1]:7788",
            "localhost",
            "LocalHost:1",
        ] {
            assert!(loopback_authority(h).is_some(), "{h}");
        }
        for h in [
            "evil.example:7788",
            "127.0.0.1.evil.example",
            "localhost.evil.example:7788",
            "localhost.",
            "localhost.:7788",
            "a.localhost",
            "",
            "localhost:1@evil.com",
            "localhost:evil.com",
            "localhost:",
            "localhost:123456",
            "localhost:7788:1",
            "[::1]evil.com",
            "[::1",
            "[0:0:0:0:0:0:0:1]:7788",
            "127.0.0.1.nip.io:7788",
        ] {
            assert!(loopback_authority(h).is_none(), "{h}");
        }
        // 7788 is this process's port in tests
        for o in [
            "http://localhost:7788",
            "https://[::1]:7788",
            "http://127.0.0.1:7788",
        ] {
            assert!(own_origin(o), "{o}");
        }
        assert_eq!(own_origin("http://localhost:5188"), cfg!(debug_assertions));
        for o in [
            "null",
            "http://evil.example",
            "http://localhost.evil.example",
            "file://",
            "http://localhost/x",
            "http://localhost:7788/x",
            "http://localhost:7788?x",
            "http://localhost:7788#x",
            "http://localhost:7788@evil.com",
            "http://localhost:3000",
            "http://localhost",
        ] {
            assert!(!own_origin(o), "{o}");
        }
    }

    #[tokio::test]
    async fn the_main_port_refuses_a_request_not_addressed_to_localhost() {
        let rebound = ("host", "evil.example:7788");
        for (method, path) in [
            ("GET", "/api/ai-panel/tasks"),
            ("GET", "/api/mcp/info"),
            ("POST", "/api/store"),
            ("GET", "/"),
            ("POST", "/mcp"),
            ("GET", "/api/webhook/list"),
            ("POST", "/api/webhook/in/github"),
        ] {
            assert_eq!(
                status(method, path, &[rebound]).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        assert_eq!(
            status("GET", PURE, &[]).await,
            StatusCode::FORBIDDEN,
            "no Host at all"
        );
    }

    #[tokio::test]
    async fn the_main_port_does_not_capture_webhooks() {
        let path = format!("/main-port-{}", uuid::Uuid::new_v4().simple());
        let _ = status("POST", &format!("/api/webhook/in{path}"), &[HOST]).await;
        let _ = bare_status("POST", &format!("/api/webhook/in{path}"), &[HOST]).await;
        assert!(
            !protocols::webhook::captured_path(&path),
            "captures arrive on the receiver port only"
        );
    }

    async fn receiver_status(method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
        let mut request = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            request = request.header(*k, *v);
        }
        receiver_app()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn the_receiver_port_takes_any_caller_and_serves_nothing_else() {
        let tunnel = [
            ("host", "abc.ngrok.app"),
            ("x-forwarded-for", "203.0.113.9"),
        ];
        assert_eq!(
            receiver_status("POST", "/api/webhook/in/github", &tunnel).await,
            StatusCode::OK
        );
        assert_eq!(
            receiver_status("GET", "/api/webhook/in", &tunnel).await,
            StatusCode::OK
        );
        let spoofed = [HOST];
        for path in [
            "/api/store",
            "/api/ai-panel/tasks",
            "/api/mcp/info",
            "/mcp",
            "/",
            "/api/webhook/list",
            "/api/ops/catalog",
        ] {
            assert_eq!(
                receiver_status("GET", path, &spoofed).await,
                StatusCode::NOT_FOUND,
                "{path}"
            );
            assert_eq!(
                receiver_status("GET", path, &tunnel).await,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        // The router does not resolve dot segments, so these stay inside the receiver.
        for path in ["/api/webhook/in/../store", "/api/webhook/in/%2e%2e/store"] {
            assert_eq!(
                receiver_status("GET", path, &tunnel).await,
                StatusCode::OK,
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn a_request_through_an_http_tunnel_is_refused_on_the_main_port_even_with_a_localhost_host(
    ) {
        for h in FORWARDED {
            assert_eq!(
                status("GET", PURE, &[HOST, (h, "203.0.113.9")]).await,
                StatusCode::FORBIDDEN,
                "{h}"
            );
            assert_eq!(
                status("POST", "/api/webhook/in/x", &[HOST, (h, "203.0.113.9")]).await,
                StatusCode::FORBIDDEN,
                "{h}: tunnels go to the receiver port"
            );
        }
    }

    #[tokio::test]
    async fn a_request_from_another_web_site_is_refused() {
        let evil = ("origin", "http://evil.example");
        assert_eq!(
            status("POST", "/api/ai-panel/tasks", &[HOST, evil]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status("POST", "/api/store", &[HOST, evil]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status("GET", "/api/ws", &[HOST, evil]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status("GET", PURE, &[HOST, ("sec-fetch-site", "cross-site")]).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            status("POST", "/api/store", &[HOST, ("origin", "null")]).await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn requests_from_the_ui_its_dev_server_and_tools_get_through() {
        let cases: [&[(&str, &str)]; 6] = [
            &[
                HOST,
                ("origin", "http://localhost:7788"),
                ("sec-fetch-site", "same-origin"),
            ],
            &[
                ("host", "localhost:5188"),
                ("origin", "http://localhost:5188"),
                ("sec-fetch-site", "same-origin"),
            ],
            &[("host", "[::1]:7788"), ("origin", "http://[::1]:7788")],
            &[("host", "LOCALHOST:7788")],
            &[
                HOST,
                ("origin", "http://127.0.0.1:5188"),
                ("sec-fetch-site", "same-site"),
            ],
            &[("host", "127.0.0.1:7788")],
        ];
        for headers in cases {
            assert_eq!(
                status("GET", PURE, headers).await,
                StatusCode::OK,
                "{headers:?}"
            );
        }
        let post = status(
            "POST",
            "/api/ops/run",
            &[HOST, ("origin", "http://localhost:5188")],
        )
        .await;
        assert_ne!(post, StatusCode::FORBIDDEN, "a POST from the dev server");
        let upgrade = status(
            "GET",
            "/api/ws",
            &[
                HOST,
                ("origin", "http://localhost:7788"),
                ("connection", "upgrade"),
                ("upgrade", "websocket"),
            ],
        )
        .await;
        assert_ne!(upgrade, StatusCode::FORBIDDEN, "a WebSocket from the UI");
    }

    #[tokio::test]
    async fn the_mcp_endpoint_needs_its_token_and_nothing_else_does() {
        assert_eq!(
            status("POST", "/mcp", &[HOST]).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status("GET", "/mcp", &[HOST]).await,
            StatusCode::UNAUTHORIZED
        );
        let page = status("GET", "/", &[HOST, ("sec-fetch-site", "same-origin")]).await;
        assert_ne!(
            page,
            StatusCode::UNAUTHORIZED,
            "the UI is not behind the token"
        );
        assert_ne!(page, StatusCode::FORBIDDEN);
    }
}
