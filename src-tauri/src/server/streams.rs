//! One WebSocket, `/api/streams`, carries every stream the window keeps open (a Kafka or Pulsar
//! consumer, Redis Pub/Sub, a followed log, a rollout watch, the assistant's events). A browser
//! keeps at most six HTTP/1.1 connections to one host, and an `EventSource` or a streamed `fetch`
//! holds one for as long as it is open: with a few streams open, a DB query, a store save or a
//! toggle queued behind them and never ran. WebSockets are outside that pool, and all streams share
//! this one socket.
//!
//! Each stream is a channel on the socket. Opening one names an ordinary request (method, path,
//! headers, body), which goes through the same router as any other request, so the session check,
//! the cross-site refusal and the locked-secret refusal apply to it exactly as they would over
//! HTTP; the response's head and then its body come back on the channel as they are produced.
//! Closing a channel drops the response, which ends its stream on the server as a closed
//! connection would.
//!
//! Frames: the window sends text `{"op":"open","ch":1,"method":"GET","path":"/api/…",
//! "headers":{…},"body":"…"}`, `{"op":"close","ch":1}` and `{"op":"more","ch":1,"n":65536}`; the
//! server sends text `{"ch":1,"t":"head","status":200,"headers":{…}}`, then binary frames (the
//! channel as 4 bytes, big-endian, then a piece of the body), then text `{"ch":1,"t":"end"}`, or
//! `{"ch":1,"t":"fail","error":"…"}` when the body broke off.
//!
//! One channel never holds up or breaks the others:
//! - Flow control is per channel. A channel may have at most [`WINDOW`] bytes of body sent and not
//!   yet read by the page; the page grants more with `more` as its reader takes them. A reader that
//!   stops (a `streamFetch` body nobody reads) pauses only its own stream, on the server, as a full
//!   TCP connection would; the browser never piles it up in memory.
//! - Each channel has a small queue of its own, and one writer task takes from them in turn, so a
//!   firehose (a busy Kafka topic) cannot sit in front of another stream's head, and reading the
//!   window's frames (an `open`, a `close`) never waits for the socket to take a write.
//! - What one channel gets wrong (a frame the server cannot read, a request it cannot build, too
//!   many channels) is refused on that channel only. The page never sends a frame larger than the
//!   socket accepts ([`MAX_MESSAGE`]); it fails that one request instead.
//! - The server pings the window; a socket that has said nothing for [`DEAD_AFTER`] is closed, so a
//!   window that vanished without closing (a sleeping laptop, a dropped network) does not keep its
//!   streams and their upstream calls running until TCP gives up.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    response::Response,
    Router,
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, Semaphore};
use tokio::time::Instant;
use tokio_stream::{wrappers::ReceiverStream, StreamMap};
use tower::ServiceExt;

/// The router channels are served by: the one `serve` runs, so state built with it (the MCP
/// sessions) is the same one; tests, which never call `serve`, build their own.
static ROUTER: OnceLock<Router> = OnceLock::new();

/// Record the router `serve` runs, for the channels to go through.
pub fn set_router(router: Router) {
    let _ = ROUTER.set(router);
}

fn router() -> Router {
    ROUTER.get().cloned().unwrap_or_else(super::app)
}

/// At most this many channels open on one socket: far more than the panels open, and a page that
/// leaked them cannot hold the server's memory.
const MAX_CHANNELS: usize = 128;

/// Refusals (a channel over [`MAX_CHANNELS`], a request that cannot be built) waiting to be written.
/// Past this, the server stops reading the window's frames until some are written: a page that
/// keeps opening channels and never reads cannot grow the server's memory.
const REFUSING: usize = 32;

/// Frames waiting in one channel's queue for the writer.
const PER_CHANNEL: usize = 16;

/// Bytes of one channel's body the server sends before the page says it read them (`more`).
pub const WINDOW: usize = 1024 * 1024;

/// The largest piece of body in one binary frame: well under [`WINDOW`], so a channel always has
/// room for its next piece once the page has read part of what it has.
const PIECE: usize = 64 * 1024;

/// The largest frame or message the socket reads. The page refuses to send a larger one (see
/// `MAX_OPEN` in `src/lib/streams.ts`, 48 MiB, the HTTP request body limit), so a request the server
/// would refuse anyway never reaches this limit, which would close the whole socket.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// How often the server pings the window.
const PING_EVERY: Duration = Duration::from_secs(15);

/// A window that has sent nothing (not even a pong) for this long is gone.
const DEAD_AFTER: Duration = Duration::from_secs(45);

/// The upgrade's own headers a channel's request keeps: who is asking is the socket's caller, so
/// the session cookie, the host and the origin cannot be changed per channel.
const FROM_SOCKET: [&str; 5] = ["cookie", "host", "origin", "sec-fetch-site", "user-agent"];

/// Headers a channel may not set: the ones taken from the socket, and what only the transport
/// decides.
fn settable(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    !FROM_SOCKET.contains(&n.as_str())
        && !n.starts_with("sec-")
        && !matches!(
            n.as_str(),
            "connection" | "upgrade" | "content-length" | "transfer-encoding" | "te" | "referer"
        )
}

pub async fn upgrade(headers: HeaderMap, ws: WebSocketUpgrade) -> Response {
    let mut kept = HeaderMap::new();
    for name in FROM_SOCKET {
        if let Some(v) = headers.get(name) {
            kept.insert(HeaderName::from_static(name), v.clone());
        }
    }
    ws.max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(socket, kept))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Op {
    Open {
        ch: u32,
        #[serde(default)]
        method: Option<String>,
        path: String,
        #[serde(default)]
        headers: Map<String, Value>,
        #[serde(default)]
        body: Option<String>,
    },
    Close {
        ch: u32,
    },
    /// the page read `n` more bytes of the channel's body
    More {
        ch: u32,
        n: u64,
    },
}

/// A frame for the window, from one channel's queue.
enum Out {
    Text(String),
    Data(u32, Bytes),
}

/// What the reader tells the writer.
enum Ctl {
    /// a channel (its opening number second) and its queue; replaces the queue of an earlier
    /// opening under the same number, and with it every frame of that one not written yet
    Add(u32, u64, mpsc::Receiver<Out>),
    /// a closed channel: its frames not written yet are dropped
    Remove(u32),
    Ping,
}

/// What the writer takes from a channel's queue: a frame, then, once the queue is empty and its
/// task is over, the channel's end (with its opening number).
enum Item {
    Frame(Out),
    Over(u64),
}

/// One open channel, as the reader keeps it.
struct Chan {
    /// which opening of the channel number this is
    n: u64,
    /// the task running its request; `None` for a refusal waiting to be written
    task: Option<tokio::task::JoinHandle<()>>,
    /// bytes the channel may still send before the page reads more
    credit: Arc<Semaphore>,
}

impl Drop for Chan {
    fn drop(&mut self) {
        if let Some(t) = &self.task {
            t.abort();
        }
    }
}

async fn run(socket: WebSocket, socket_headers: HeaderMap) {
    let (sink, mut source) = socket.split();
    let (ctl, ctl_rx) = mpsc::unbounded_channel::<Ctl>();
    let (over_tx, mut over_rx) = mpsc::unbounded_channel::<(u32, u64)>();
    let mut writer = tokio::spawn(write(sink, ctl_rx, over_tx));
    let mut writer_over = false;
    // dropping a `Chan` aborts its task: every stream ends when the socket does, as each
    // connection closing would
    let mut open: HashMap<u32, Chan> = HashMap::new();
    let mut opened = 0u64;
    let mut seen = Instant::now();
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            incoming = source.next(), if open.len() < MAX_CHANNELS + REFUSING => {
                let text = match incoming {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {
                        seen = Instant::now();
                        continue;
                    }
                };
                seen = Instant::now();
                let op = match serde_json::from_str::<Op>(&text) {
                    Ok(op) => op,
                    Err(e) => {
                        // answered on its channel when it names one; the others carry on
                        let ch = serde_json::from_str::<Value>(&text)
                            .ok()
                            .and_then(|v| v.get("ch").and_then(Value::as_u64))
                            .and_then(|c| u32::try_from(c).ok());
                        match ch {
                            // a channel that is open is never ended by a frame about it that
                            // cannot be read (only a client bug sends one): it carries on
                            Some(ch) if open.contains_key(&ch) => {
                                eprintln!("streams: a frame for open channel {ch} was not understood ({e}); the channel carries on");
                            }
                            Some(ch) => {
                                opened += 1;
                                let why = format!("the stream's request was not understood ({e})");
                                refuse(&mut open, &ctl, ch, opened, StatusCode::BAD_REQUEST, why);
                            }
                            None => eprintln!("streams: a frame from the window was not understood ({e})"),
                        }
                        continue;
                    }
                };
                match op {
                    Op::Open { ch, method, path, headers, body } => {
                        open.remove(&ch);
                        opened += 1;
                        let live = open.values().filter(|c| c.task.is_some()).count();
                        if live >= MAX_CHANNELS {
                            let why = format!("at most {MAX_CHANNELS} streams can be open at once; close some first");
                            refuse(&mut open, &ctl, ch, opened, StatusCode::TOO_MANY_REQUESTS, why);
                            continue;
                        }
                        let request = match build(&socket_headers, method, &path, &headers, body) {
                            Ok(r) => r,
                            Err(why) => {
                                refuse(&mut open, &ctl, ch, opened, StatusCode::BAD_REQUEST, why);
                                continue;
                            }
                        };
                        let (tx, rx) = mpsc::channel(PER_CHANNEL);
                        let credit = Arc::new(Semaphore::new(WINDOW));
                        let task = tokio::spawn(serve_channel(ch, request, tx, credit.clone()));
                        open.insert(ch, Chan { n: opened, task: Some(task), credit });
                        let _ = ctl.send(Ctl::Add(ch, opened, rx));
                    }
                    Op::Close { ch } => {
                        if open.remove(&ch).is_some() {
                            let _ = ctl.send(Ctl::Remove(ch));
                        }
                    }
                    Op::More { ch, n } => {
                        if let Some(c) = open.get(&ch) {
                            grant(&c.credit, n);
                        }
                    }
                }
            }
            Some((ch, n)) = over_rx.recv() => {
                // written to the end: its slot is free, unless the number was opened again since
                if open.get(&ch).is_some_and(|c| c.n == n) {
                    open.remove(&ch);
                }
            }
            _ = &mut writer => {
                // the socket would not take a write: the window is gone
                writer_over = true;
                break;
            }
            _ = ping.tick() => {
                if quiet_too_long(open.len() >= MAX_CHANNELS + REFUSING, &mut seen) {
                    eprintln!("streams: the window sent nothing for {}s, closing its socket", DEAD_AFTER.as_secs());
                    break;
                }
                let _ = ctl.send(Ctl::Ping);
            }
        }
    }
    drop(open);
    drop(ctl);
    if !writer_over {
        let _ = writer.await;
    }
}

/// Whether the window has sent nothing for longer than [`DEAD_AFTER`]. While every slot is taken
/// the socket is not read (`gated`), so its silence says nothing: the clock starts again then, and
/// the window gets its full time once it is read again.
fn quiet_too_long(gated: bool, seen: &mut Instant) -> bool {
    if gated {
        *seen = Instant::now();
        return false;
    }
    seen.elapsed() > DEAD_AFTER
}

/// The page read `n` more bytes: let the channel send that many more, never past [`WINDOW`] in all.
fn grant(credit: &Semaphore, n: u64) {
    let room = WINDOW.saturating_sub(credit.available_permits());
    let n = usize::try_from(n).unwrap_or(usize::MAX).min(room);
    if n > 0 {
        credit.add_permits(n);
    }
}

/// Write the channels' frames to the socket, taking from each channel's queue in turn.
async fn write<S: Sink<Message> + Unpin>(
    mut sink: S,
    mut ctl: mpsc::UnboundedReceiver<Ctl>,
    over: mpsc::UnboundedSender<(u32, u64)>,
) {
    type Queue = Pin<Box<dyn Stream<Item = Item> + Send>>;
    // StreamMap polls its streams in turn (from a random one each time), so each channel gets its
    // share of the socket
    let mut chans: StreamMap<u32, Queue> = StreamMap::new();
    loop {
        let msg = tokio::select! {
            biased;
            c = ctl.recv() => match c {
                None => break,
                Some(Ctl::Add(ch, n, rx)) => {
                    let frames = ReceiverStream::new(rx)
                        .map(Item::Frame)
                        .chain(futures_util::stream::once(async move { Item::Over(n) }));
                    chans.insert(ch, Box::pin(frames));
                    continue;
                }
                Some(Ctl::Remove(ch)) => {
                    chans.remove(&ch);
                    continue;
                }
                Some(Ctl::Ping) => Message::Ping(Vec::new()),
            },
            Some((ch, item)) = chans.next(), if !chans.is_empty() => match item {
                Item::Frame(Out::Text(t)) => Message::Text(t),
                Item::Frame(Out::Data(ch, bytes)) => {
                    let mut frame = Vec::with_capacity(4 + bytes.len());
                    frame.extend_from_slice(&ch.to_be_bytes());
                    frame.extend_from_slice(&bytes);
                    Message::Binary(frame)
                }
                Item::Over(n) => {
                    let _ = over.send((ch, n));
                    continue;
                }
            },
        };
        if sink.send(msg).await.is_err() {
            break;
        }
    }
    let _ = sink.close().await;
}

/// Answer channel `ch` as refused before its request ran: `status` with the reason as a JSON body,
/// like the API's own refusals. Its frames go straight into a queue of its own (no task), and it
/// holds a slot until they are written; see [`REFUSING`].
fn refuse(
    open: &mut HashMap<u32, Chan>,
    ctl: &mpsc::UnboundedSender<Ctl>,
    ch: u32,
    n: u64,
    status: StatusCode,
    why: String,
) {
    let (tx, rx) = mpsc::channel(PER_CHANNEL);
    let body = json!({ "ok": false, "error": why }).to_string();
    let head = json!({ "ch": ch, "t": "head", "status": status.as_u16(),
        "headers": { "content-type": "application/json" } });
    for out in [
        Out::Text(head.to_string()),
        Out::Data(ch, Bytes::from(body)),
        Out::Text(json!({ "ch": ch, "t": "end" }).to_string()),
    ] {
        // a fresh queue with room for all three
        let _ = tx.try_send(out);
    }
    open.insert(
        ch,
        Chan {
            n,
            task: None,
            credit: Arc::new(Semaphore::new(0)),
        },
    );
    let _ = ctl.send(Ctl::Add(ch, n, rx));
}

/// The request a channel names, as the socket's caller would send it over HTTP.
fn build(
    socket_headers: &HeaderMap,
    method: Option<String>,
    path: &str,
    headers: &Map<String, Value>,
    body: Option<String>,
) -> Result<Request<Body>, String> {
    if !path.starts_with("/api/") || path.starts_with("/api/streams") {
        return Err(format!("{path:?} is not a stream Conduit serves"));
    }
    let method = Method::from_bytes(method.as_deref().unwrap_or("GET").as_bytes())
        .map_err(|_| "the method is not valid".to_string())?;
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .map_err(|e| format!("{path:?} is not a valid request: {e}"))?;
    let h = request.headers_mut();
    for (k, v) in headers {
        if !settable(k) {
            continue;
        }
        let (Ok(name), Some(Ok(value))) = (
            HeaderName::from_bytes(k.as_bytes()),
            v.as_str().map(HeaderValue::from_str),
        ) else {
            return Err(format!("the header {k:?} is not valid"));
        };
        h.insert(name, value);
    }
    for (name, value) in socket_headers {
        h.insert(name.clone(), value.clone());
    }
    Ok(request)
}

/// Run one channel's request and send its response back on the socket.
async fn serve_channel(
    ch: u32,
    request: Request<Body>,
    tx: mpsc::Sender<Out>,
    credit: Arc<Semaphore>,
) {
    let response = match router().oneshot(request).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    forward(ch, response, &tx, &credit).await;
}

async fn forward(ch: u32, response: Response, tx: &mpsc::Sender<Out>, credit: &Semaphore) {
    let (parts, body) = response.into_parts();
    let mut headers = Map::new();
    for (k, v) in &parts.headers {
        headers.insert(
            k.as_str().to_string(),
            Value::String(String::from_utf8_lossy(v.as_bytes()).into_owned()),
        );
    }
    let head =
        json!({ "ch": ch, "t": "head", "status": parts.status.as_u16(), "headers": headers });
    if tx.send(Out::Text(head.to_string())).await.is_err() {
        return;
    }
    let mut stream = body.into_data_stream();
    while let Some(piece) = stream.next().await {
        match piece {
            Ok(mut bytes) => {
                while !bytes.is_empty() {
                    let part = bytes.split_to(bytes.len().min(PIECE));
                    // waits until the page has read enough of what was sent before
                    match credit.acquire_many(part.len() as u32).await {
                        Ok(p) => p.forget(),
                        Err(_) => return,
                    }
                    if tx.send(Out::Data(ch, part)).await.is_err() {
                        return;
                    }
                }
            }
            Err(e) => {
                let fail = json!({ "ch": ch, "t": "fail", "error": e.to_string() });
                let _ = tx.send(Out::Text(fail.to_string())).await;
                return;
            }
        }
    }
    let _ = tx
        .send(Out::Text(json!({ "ch": ch, "t": "end" }).to_string()))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{session_key, SESSION_COOKIE};
    use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

    /// Conduit on a free port, as `serve` runs it (connect info included).
    async fn served() -> std::net::SocketAddr {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = super::super::app();
        tokio::spawn(async move {
            axum::serve(
                l,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
        });
        addr
    }

    async fn socket(
        addr: std::net::SocketAddr,
        cookie: Option<String>,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tungstenite::Error,
    > {
        let mut req = format!("ws://127.0.0.1:{}/api/streams", addr.port())
            .into_client_request()
            .unwrap();
        let h = req.headers_mut();
        h.insert(
            "host",
            format!("localhost:{}", addr.port()).parse().unwrap(),
        );
        if let Some(c) = cookie {
            h.insert("cookie", c.parse().unwrap());
        }
        tokio_tungstenite::connect_async(req).await.map(|(s, _)| s)
    }

    /// The text frames of channel `ch` until its end, and its body.
    async fn answer(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        ch: u32,
        until_end: bool,
    ) -> (Value, Vec<u8>) {
        let mut head = Value::Null;
        let mut body = Vec::new();
        while let Some(Ok(m)) = ws.next().await {
            match m {
                tungstenite::Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["ch"] != ch {
                        continue;
                    }
                    match v["t"].as_str() {
                        Some("head") => {
                            head = v;
                            if !until_end {
                                break;
                            }
                        }
                        Some("end") | Some("fail") => break,
                        _ => {}
                    }
                }
                tungstenite::Message::Binary(b)
                    if u32::from_be_bytes(b[..4].try_into().unwrap()) == ch =>
                {
                    body.extend_from_slice(&b[4..]);
                }
                _ => {}
            }
        }
        (head, body)
    }

    #[tokio::test]
    async fn the_socket_needs_the_session_key_like_the_rest_of_the_api() {
        let addr = served().await;
        match socket(addr, None).await {
            Err(tungstenite::Error::Http(r)) => assert_eq!(r.status(), 401),
            other => panic!("opened without the session key: {:?}", other.map(|_| ())),
        }
    }

    #[tokio::test]
    async fn a_channel_carries_a_request_through_the_router_and_back() {
        let addr = served().await;
        let cookie = format!("{SESSION_COOKIE}={}", session_key());
        let mut ws = socket(addr, Some(cookie)).await.unwrap();
        // a plain answer: head, body, end
        let open = json!({ "op": "open", "ch": 1, "path": "/api/ops/catalog" });
        ws.send(tungstenite::Message::Text(open.to_string()))
            .await
            .unwrap();
        let (head, body) = answer(&mut ws, 1, true).await;
        assert_eq!(head["status"], 200);
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(v.is_object(), "{v}");

        // a stream: its head comes at once, and closing the channel is accepted
        let open = json!({ "op": "open", "ch": 2, "path": "/api/ai/events" });
        ws.send(tungstenite::Message::Text(open.to_string()))
            .await
            .unwrap();
        let (head, _) = answer(&mut ws, 2, false).await;
        assert_eq!(head["status"], 200);
        assert!(head["headers"]["content-type"]
            .as_str()
            .unwrap()
            .starts_with("text/event-stream"));
        let close = json!({ "op": "close", "ch": 2 });
        ws.send(tungstenite::Message::Text(close.to_string()))
            .await
            .unwrap();

        // only the API, and never the socket itself
        for (ch, path) in [(3, "/index.html"), (4, "/api/streams"), (5, "/mcp")] {
            let open = json!({ "op": "open", "ch": ch, "path": path });
            ws.send(tungstenite::Message::Text(open.to_string()))
                .await
                .unwrap();
            let (head, _) = answer(&mut ws, ch, true).await;
            assert_eq!(head["status"], 400, "{path}");
        }
    }

    #[tokio::test]
    async fn one_channel_s_bad_frame_never_closes_the_socket_for_the_others() {
        let addr = served().await;
        let cookie = format!("{SESSION_COOKIE}={}", session_key());
        let mut ws = socket(addr, Some(cookie)).await.unwrap();
        // larger than tungstenite's default 16 MiB frame, which closed the socket before
        let body = "x".repeat(17 * 1024 * 1024);
        let open = json!({ "op": "open", "ch": 1, "method": "POST", "path": "/api/ops/catalog", "body": body });
        ws.send(tungstenite::Message::Text(open.to_string()))
            .await
            .unwrap();
        let (head, _) = answer(&mut ws, 1, true).await;
        assert!(head["status"].is_u64(), "channel 1 got no answer: {head}");
        // a frame the server cannot read is refused on the channel it names
        ws.send(tungstenite::Message::Text(
            r#"{"op":"open","ch":2,"path":7}"#.into(),
        ))
        .await
        .unwrap();
        let (head, body) = answer(&mut ws, 2, true).await;
        assert_eq!(head["status"], 400);
        assert!(String::from_utf8_lossy(&body).contains("not understood"));
        // and the socket still carries the next stream
        let open = json!({ "op": "open", "ch": 3, "path": "/api/ops/catalog" });
        ws.send(tungstenite::Message::Text(open.to_string()))
            .await
            .unwrap();
        let (head, _) = answer(&mut ws, 3, true).await;
        assert_eq!(head["status"], 200);
    }

    #[tokio::test]
    async fn a_bad_frame_about_an_open_channel_leaves_it_open() {
        let addr = served().await;
        let cookie = format!("{SESSION_COOKIE}={}", session_key());
        let mut ws = socket(addr, Some(cookie)).await.unwrap();
        let open = json!({ "op": "open", "ch": 4, "path": "/api/ai/events" });
        ws.send(tungstenite::Message::Text(open.to_string()))
            .await
            .unwrap();
        let (head, _) = answer(&mut ws, 4, false).await;
        assert_eq!(head["status"], 200);
        // a `more` the server cannot read, naming the live channel
        ws.send(tungstenite::Message::Text(
            r#"{"op":"more","ch":4,"n":"lots"}"#.into(),
        ))
        .await
        .unwrap();
        // no refusal replaces it: nothing for channel 4 says it ended
        let quiet = tokio::time::timeout(Duration::from_millis(500), async {
            while let Some(Ok(m)) = ws.next().await {
                if let tungstenite::Message::Text(t) = m {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["ch"] == 4 && v["t"] != "data" {
                        return v;
                    }
                }
            }
            Value::Null
        })
        .await;
        assert!(quiet.is_err(), "channel 4 was ended: {quiet:?}");
    }

    #[test]
    fn a_socket_not_read_while_every_slot_is_taken_is_not_taken_for_dead() {
        let mut seen = Instant::now() - DEAD_AFTER - Duration::from_secs(1);
        assert!(
            !quiet_too_long(true, &mut seen),
            "gated: its silence says nothing"
        );
        assert!(
            !quiet_too_long(false, &mut seen),
            "read again: the clock started over"
        );
        let mut long_ago = Instant::now() - DEAD_AFTER - Duration::from_secs(1);
        assert!(quiet_too_long(false, &mut long_ago));
    }

    #[tokio::test]
    async fn a_channel_sends_no_more_than_its_window_until_the_page_reads_it() {
        let body = vec![b'a'; 3 * WINDOW];
        let response = Response::new(Body::from(body));
        let (tx, mut rx) = mpsc::channel(PER_CHANNEL);
        let credit = Arc::new(Semaphore::new(WINDOW));
        let c = credit.clone();
        tokio::spawn(async move { forward(9, response, &tx, &c).await });
        let mut got = 0usize;
        let drain = |rx: &mut mpsc::Receiver<Out>| {
            let mut n = 0;
            while let Ok(out) = rx.try_recv() {
                if let Out::Data(ch, b) = out {
                    assert_eq!(ch, 9);
                    assert!(b.len() <= PIECE);
                    n += b.len();
                }
            }
            n
        };
        // the reader takes every frame at once, but the page has read nothing
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            got += drain(&mut rx);
        }
        assert_eq!(
            got,
            WINDOW,
            "sent past the window without a `more` (credit left {})",
            credit.available_permits()
        );
        // the page read half of it: that much more comes, and no more
        grant(&credit, (WINDOW / 2) as u64);
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(5)).await;
            got += drain(&mut rx);
        }
        assert_eq!(got, WINDOW + WINDOW / 2);
        // a page cannot grant itself more than the window at once
        let fresh = Semaphore::new(WINDOW / 2);
        grant(&fresh, u64::MAX);
        assert_eq!(fresh.available_permits(), WINDOW);
    }

    /// What the writer put on the socket for `ctl`, sent before it starts.
    async fn written(ctl: Vec<Ctl>) -> Vec<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        for c in ctl {
            tx.send(c).ok();
        }

        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = got.clone();
        let sink = Box::pin(futures_util::sink::unfold((), move |(), m: Message| {
            let into = into.clone();
            async move {
                into.lock().unwrap().push(m);
                Ok::<_, ()>(())
            }
        }));
        let (over, _over_rx) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write(sink, rx, over));
        tokio::time::sleep(Duration::from_millis(100)).await;
        // the socket closing: the writer stops
        drop(tx);
        writer.await.unwrap();
        let got = got.lock().unwrap();
        got.iter()
            .filter_map(|m| match m {
                Message::Text(t) => Some(t.clone()),
                Message::Binary(b) => Some(String::from_utf8_lossy(&b[4..]).into_owned()),
                _ => None,
            })
            .collect()
    }

    fn queue(frames: &[&str]) -> mpsc::Receiver<Out> {
        let (tx, rx) = mpsc::channel(PER_CHANNEL);
        for f in frames {
            tx.try_send(Out::Text(f.to_string())).ok();
        }
        rx
    }

    #[tokio::test]
    async fn a_channel_opened_again_or_closed_gets_none_of_its_old_frames() {
        // channel 1 opened twice: the first opening's frames not yet written are dropped
        let got = written(vec![
            Ctl::Add(1, 1, queue(&["old head", "old data"])),
            Ctl::Add(1, 2, queue(&["new head", "new end"])),
            Ctl::Add(2, 3, queue(&["closed head"])),
            Ctl::Remove(2),
        ])
        .await;
        assert_eq!(got, ["new head", "new end"]);
    }

    #[test]
    fn a_channel_cannot_change_who_is_asking() {
        let mut socket_headers = HeaderMap::new();
        socket_headers.insert("cookie", "conduit_session=real".parse().unwrap());
        socket_headers.insert("host", "localhost:7788".parse().unwrap());
        let mut asked = Map::new();
        for (k, v) in [
            ("Cookie", "conduit_session=forged"),
            ("host", "evil.example"),
            ("origin", "https://evil.example"),
            ("sec-fetch-site", "cross-site"),
            ("last-event-id", "7"),
        ] {
            asked.insert(k.into(), Value::String(v.into()));
        }
        let r = build(&socket_headers, None, "/api/ai/events", &asked, None).unwrap();
        let h = r.headers();
        assert_eq!(h["cookie"], "conduit_session=real");
        assert_eq!(h["host"], "localhost:7788");
        assert!(h.get("origin").is_none());
        assert!(h.get("sec-fetch-site").is_none());
        assert_eq!(h["last-event-id"], "7");
    }
}
