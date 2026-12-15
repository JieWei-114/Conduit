use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use futures_util::stream::Stream;
use serde::Deserialize;
use serde_json::{json, Value};

use rdkafka::client::ClientContext;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer, ConsumerContext, StreamConsumer};
use rdkafka::message::{Headers, Message, Timestamp};
use rdkafka::producer::{FutureProducer, FutureRecord};

use super::broker_payload::{broker_targets, bytes_view, unless_refused, ProtoAsk, ProtoDecoder};
use crate::server::attempt::{chain, describe, failure, Attempt, Reply};
use crate::server::text::counted;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// How long a metadata fetch (list topics, the consumer's reachability check) may take.
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a produced record may wait for the broker's acknowledgement.
const PRODUCE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize, Clone, Default)]
struct Cfg {
    brokers: String,
    ssl: Option<bool>,
    #[serde(rename = "saslUser")]
    sasl_user: Option<String>,
    #[serde(rename = "saslPass")]
    sasl_pass: Option<String>,
    #[serde(rename = "saslMechanism")]
    sasl_mechanism: Option<String>,
    /// A PEM file of CAs to trust instead of the system bundle.
    #[serde(rename = "sslCaLocation")]
    ssl_ca_location: Option<String>,
    /// A client certificate (PEM) for brokers that ask for one, with its key.
    #[serde(rename = "sslCertLocation")]
    ssl_certificate_location: Option<String>,
    #[serde(rename = "sslKeyLocation")]
    ssl_key_location: Option<String>,
    #[serde(rename = "sslKeyPassword")]
    ssl_key_password: Option<String>,
    /// Opt-in only: accept any broker certificate.
    #[serde(rename = "sslSkipVerify")]
    ssl_skip_verify: Option<bool>,
}

fn given(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl Cfg {
    fn has_sasl(&self) -> bool {
        self.sasl_user.as_deref().is_some_and(|s| !s.is_empty())
            && self.sasl_pass.as_deref().is_some_and(|s| !s.is_empty())
    }

    /// The first broker, `host:port`: where a failure is probed and what a record names.
    fn first_broker(&self) -> String {
        self.brokers
            .split(',')
            .map(str::trim)
            .find(|b| !b.is_empty())
            .unwrap_or_default()
            .to_string()
    }

    /// The connection as a record shows it: never the password.
    fn logged(&self) -> Value {
        json!({
            "brokers": self.brokers,
            "ssl": self.ssl.unwrap_or(false),
            "saslUser": self.sasl_user.as_deref().filter(|s| !s.is_empty()),
            "saslMechanism": if self.has_sasl() { sasl_mechanism(self.sasl_mechanism.as_deref()).ok() } else { None },
            "sslCaLocation": given(&self.ssl_ca_location),
            "sslCertLocation": given(&self.ssl_certificate_location),
            "sslKeyLocation": given(&self.ssl_key_location),
            "sslSkipVerify": self.ssl_skip_verify.unwrap_or(false),
        })
    }
}

/// The SASL mechanism to use: PLAIN when none is chosen.
fn sasl_mechanism(chosen: Option<&str>) -> Result<&'static str, String> {
    match chosen.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok("PLAIN"),
        Some(s) => match s.to_ascii_uppercase().as_str() {
            "PLAIN" => Ok("PLAIN"),
            "SCRAM-SHA-256" => Ok("SCRAM-SHA-256"),
            "SCRAM-SHA-512" => Ok("SCRAM-SHA-512"),
            _ => Err(format!(
                "unsupported SASL mechanism \"{s}\": use PLAIN, SCRAM-SHA-256 or SCRAM-SHA-512"
            )),
        },
    }
}

fn base_config(cfg: &Cfg) -> Result<ClientConfig, String> {
    let brokers: Vec<String> = cfg
        .brokers
        .split(',')
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .collect();

    let mut c = ClientConfig::new();
    c.set("client.id", "conduit");
    c.set("bootstrap.servers", brokers.join(","));
    c.set("socket.timeout.ms", "15000");

    let has_sasl = cfg.has_sasl();
    let ssl = cfg.ssl.unwrap_or(false);

    let protocol = match (ssl, has_sasl) {
        (true, true) => "sasl_ssl",
        (true, false) => "ssl",
        (false, true) => "sasl_plaintext",
        (false, false) => "plaintext",
    };
    c.set("security.protocol", protocol);

    if has_sasl {
        c.set(
            "sasl.mechanism",
            sasl_mechanism(cfg.sasl_mechanism.as_deref())?,
        );
        c.set("sasl.username", cfg.sasl_user.clone().unwrap_or_default());
        c.set("sasl.password", cfg.sasl_pass.clone().unwrap_or_default());
    }
    if ssl {
        let file = |what: &str, v: &Option<String>| -> Result<Option<String>, String> {
            match given(v) {
                Some(path) if !std::path::Path::new(path).is_file() => {
                    Err(format!("{what} {path:?} is not a readable file"))
                }
                other => Ok(other.map(str::to_string)),
            }
        };
        match file("the CA file (sslCaLocation)", &cfg.ssl_ca_location)? {
            Some(path) => {
                c.set("ssl.ca.location", path);
            }
            // the OpenSSL built into conduit has no CA directory of its own: use the system's
            // bundle (Windows reads its certificate store by default)
            None if !cfg!(windows) => {
                c.set("ssl.ca.location", "probe");
            }
            None => {}
        }
        match (
            file(
                "the client certificate (sslCertLocation)",
                &cfg.ssl_certificate_location,
            )?,
            file("the client key (sslKeyLocation)", &cfg.ssl_key_location)?,
        ) {
            (Some(cert), Some(key)) => {
                c.set("ssl.certificate.location", cert);
                c.set("ssl.key.location", key);
                if let Some(pw) = given(&cfg.ssl_key_password) {
                    c.set("ssl.key.password", pw);
                }
            }
            (None, None) => {}
            _ => {
                return Err(
                    "a client certificate needs both sslCertLocation and sslKeyLocation".into(),
                )
            }
        }
        if cfg.ssl_skip_verify == Some(true) {
            c.set("enable.ssl.certificate.verification", "false");
            c.set("ssl.endpoint.identification.algorithm", "none");
        }
    }

    Ok(c)
}

/// What librdkafka reported on its own while a call ran. A broker that fails the TLS handshake
/// or refuses the credentials says why only here; the call itself fails with "transport failure".
/// Clones share one list: the future producer wraps its context, so the caller keeps a clone.
#[derive(Clone, Default)]
struct Heard(Arc<std::sync::Mutex<Vec<String>>>);

/// Reasons kept per client: enough to explain a failure, bounded while it retries.
const HEARD_MAX: usize = 8;

impl Heard {
    /// `chain` with what was heard appended, skipping repeats.
    fn explain(&self, mut chain: Vec<String>) -> Vec<String> {
        let heard = self.0.lock().map(|h| h.clone()).unwrap_or_default();
        for r in heard {
            if !chain.contains(&r) {
                chain.push(r);
            }
        }
        chain
    }

    fn note(&self, reason: &str) {
        // `… (after 3ms in state CONNECT)` and `, 2 identical error(s) suppressed` vary per retry
        let reason = reason
            .split(" (after ")
            .next()
            .unwrap_or(reason)
            .trim()
            .to_string();
        if let Ok(mut h) = self.0.lock() {
            if !reason.is_empty() && !h.contains(&reason) && h.len() < HEARD_MAX {
                h.push(reason);
            }
        }
    }
}

impl ClientContext for Heard {
    fn error(&self, error: rdkafka::error::KafkaError, reason: &str) {
        self.note(&if reason.is_empty() {
            error.to_string()
        } else {
            reason.to_string()
        });
    }
}

impl ConsumerContext for Heard {}

/// Hints for a client the configuration refused to create.
fn config_hints(message: &str) -> Vec<String> {
    let m = message.to_ascii_lowercase();
    if m.contains("ssl.ca.location") || m.contains("ca cert") {
        vec!["No CA bundle was found on this machine to check the brokers' certificates: install the system CA certificates (ca-certificates).".into()]
    } else {
        vec![]
    }
}

/// Whether a librdkafka cause chain describes a timeout.
fn is_timeout(chain: &[String]) -> bool {
    chain.iter().any(|c| {
        let c = c.to_ascii_lowercase();
        c.contains("timed out") || c.contains("timedout")
    })
}

/// Where a Kafka call stopped: before anything was sent (`config`), or on the way.
enum Stop {
    Config(String),
    Failed(&'static str, Vec<String>),
}

impl Stop {
    async fn into_failure(self, attempt: &Attempt, timeout_ms: u64) -> Value {
        match self {
            Stop::Config(message) => {
                let (mut error, log) = attempt.not_sent("config", &message);
                error["hints"] = json!(config_hints(&message));
                failure(error, log, attempt.elapsed_ms())
            }
            Stop::Failed(stage, chain) => {
                let timed_out = is_timeout(&chain);
                let stage = if timed_out { "timeout" } else { stage };
                let verify = chain
                    .iter()
                    .any(|c| c.to_ascii_lowercase().contains("certificate verify failed"));
                let (mut error, mut log) = attempt
                    .failed_with(stage, chain, timed_out, timeout_ms)
                    .await;
                if verify {
                    if let Some(h) = error["hints"].as_array_mut() {
                        h.retain(|x| x.as_str() != Some(crate::server::attempt::CERT_HINT));
                        h.push(json!("The broker's certificate is not signed by a CA this machine trusts: give its CA file (sslCaLocation), or, for a test broker only, turn off certificate verification (sslSkipVerify)."));
                    }
                    log["error"] = error.clone();
                }
                failure(error, log, attempt.elapsed_ms())
            }
        }
    }
}

/// Run a call to the brokers, unless every broker address refuses connections first: then the
/// refusal is said at once, as the probe says it, instead of after librdkafka's retries end in a
/// timeout.
async fn or_refused<T>(
    cfg: &Cfg,
    op: impl std::future::Future<Output = Result<T, Stop>>,
) -> Result<T, Stop> {
    match unless_refused(broker_targets(&cfg.brokers, 9092), op).await {
        Ok(r) => r,
        Err(chain) => Err(Stop::Failed("connect", chain)),
    }
}

/// The record of a Kafka call that worked: there is no HTTP status, so it is 0, and the bytes
/// are those of the answer as the record holds it.
fn kafka_reply(attempt: &Attempt, body: Value) -> Value {
    let bytes = body.to_string().len();
    attempt.succeeded(Reply {
        status: 0,
        headers: &HashMap::new(),
        trailers: None,
        body,
        bytes,
    })
}

pub fn routes() -> Router {
    Router::new()
        .route("/topics", post(topics))
        .route("/produce", post(produce))
        .route("/groups", post(groups))
        .route("/group-lag", post(group_lag))
        .route("/consume-open", post(crate::server::stream_ticket::open))
        .route("/consume", get(consume))
}

async fn topics(Json(cfg): Json<Cfg>) -> Json<Value> {
    let attempt = Attempt::start(
        "METADATA (Kafka)",
        &cfg.first_broker(),
        HashMap::new(),
        cfg.logged(),
        0,
    );
    let c = cfg.clone();
    let result = or_refused(&cfg, async {
        tokio::task::spawn_blocking(move || list_topics(&c, METADATA_TIMEOUT))
            .await
            .unwrap_or_else(|e| Err(Stop::Failed("metadata", vec![e.to_string()])))
    })
    .await;
    match result {
        Ok(list) => {
            let log = kafka_reply(&attempt, json!({ "topics": list }));
            Json(
                json!({ "ok": true, "topics": list, "durationMs": attempt.elapsed_ms(), "log": log }),
            )
        }
        Err(stop) => Json(
            stop.into_failure(&attempt, METADATA_TIMEOUT.as_millis() as u64)
                .await,
        ),
    }
}

/// A client that only reads metadata, offsets and groups, with the connection's settings. A
/// plain consumer, not an admin client, because only a client that is polled hears why a broker
/// connection failed.
fn metadata_client(cfg: &Cfg) -> Result<BaseConsumer<Heard>, Stop> {
    base_config(cfg)
        .map_err(Stop::Config)?
        .create_with_context(Heard::default())
        .map_err(|e| Stop::Config(describe(&e)))
}

/// Why a blocking call failed, with what the client heard meanwhile (it is polled a little so
/// a refused handshake or credentials get said).
fn heard_failure(
    client: &BaseConsumer<Heard>,
    stage: &'static str,
    e: &rdkafka::error::KafkaError,
) -> Stop {
    for _ in 0..5 {
        let _ = client.poll(Duration::from_millis(100));
    }
    Stop::Failed(stage, client.context().explain(chain(e)))
}

/// Blocking: librdkafka's metadata call waits on its own thread.
fn list_topics(cfg: &Cfg, limit: Duration) -> Result<Vec<String>, Stop> {
    let client = metadata_client(cfg)?;
    let meta = client
        .fetch_metadata(None, limit)
        .map_err(|e| heard_failure(&client, "metadata", &e))?;
    let mut names: Vec<String> = meta.topics().iter().map(|t| t.name().to_string()).collect();
    names.sort();
    Ok(names)
}

/// A topic only the cluster itself uses (`__consumer_offsets`, `_schemas`, `_confluent-…`):
/// hidden from lists unless asked for.
pub(crate) fn is_internal_topic(name: &str) -> bool {
    name.starts_with('_')
}

/// Record headers as sent: a `{name: value}` map (each name once), or an ordered list of
/// `[name, value]` pairs where a name may repeat and a value may be null.
#[derive(Deserialize)]
#[serde(untagged)]
enum HeadersIn {
    List(Vec<(String, Option<String>)>),
    Map(HashMap<String, String>),
}

impl HeadersIn {
    fn pairs(self) -> Vec<(String, Option<String>)> {
        match self {
            HeadersIn::List(l) => l,
            HeadersIn::Map(m) => {
                let mut l: Vec<_> = m.into_iter().map(|(k, v)| (k, Some(v))).collect();
                l.sort();
                l
            }
        }
    }
}

#[derive(Deserialize)]
struct ProduceReq {
    #[serde(flatten)]
    cfg: Cfg,
    topic: String,
    key: Option<String>,
    /// null: a tombstone, a record with no value at all (compacted topics delete its key)
    value: Option<String>,
    /// the value is the base64 of the bytes to send (binary data)
    #[serde(rename = "valueBase64", default)]
    value_base64: bool,
    /// a partition chosen by hand; left out, the key (or the producer) picks it
    partition: Option<i32>,
    headers: Option<HeadersIn>,
}

/// The bytes a record's value carries, or none for a tombstone.
fn value_bytes(value: Option<&str>, base64: bool) -> Result<Option<Vec<u8>>, String> {
    match value {
        None => Ok(None),
        Some(v) if base64 => base64::engine::general_purpose::STANDARD
            .decode(v.trim())
            .map(Some)
            .map_err(|e| format!("the value is not base64 ({e})")),
        Some(v) => Ok(Some(v.as_bytes().to_vec())),
    }
}

async fn produce(Json(req): Json<ProduceReq>) -> Json<Value> {
    let headers = req.headers.map(HeadersIn::pairs).unwrap_or_default();
    let mut sent = req.cfg.logged();
    sent["topic"] = json!(req.topic);
    sent["key"] = json!(req.key.as_deref().filter(|k| !k.is_empty()));
    sent["partition"] = json!(req.partition);
    sent["headers"] = json!(headers);
    sent["value"] = json!(req.value);
    if req.value_base64 {
        sent["valueBase64"] = json!(true);
    }
    let attempt = Attempt::start(
        "PRODUCE (Kafka)",
        &req.cfg.first_broker(),
        HashMap::new(),
        sent,
        req.value.as_deref().map_or(0, str::len),
    );
    let value = match value_bytes(req.value.as_deref(), req.value_base64) {
        Ok(v) => v,
        Err(e) => return Json(Stop::Config(e).into_failure(&attempt, 0).await),
    };
    let out = or_refused(
        &req.cfg,
        do_produce(&req.cfg, &req.topic, req.key, value, req.partition, headers),
    )
    .await;
    match out {
        Ok(v) => {
            let log = kafka_reply(&attempt, v.clone());
            Json(json!({ "ok": true, "result": v, "durationMs": attempt.elapsed_ms(), "log": log }))
        }
        Err(stop) => Json(
            stop.into_failure(&attempt, PRODUCE_TIMEOUT.as_millis() as u64)
                .await,
        ),
    }
}

async fn do_produce(
    cfg: &Cfg,
    topic: &str,
    key: Option<String>,
    value: Option<Vec<u8>>,
    partition: Option<i32>,
    headers: Vec<(String, Option<String>)>,
) -> Result<Value, Stop> {
    let mut conf = base_config(cfg).map_err(Stop::Config)?;
    conf.set(
        "message.timeout.ms",
        PRODUCE_TIMEOUT.as_millis().to_string(),
    );
    let heard = Heard::default();
    let producer: FutureProducer<Heard> = conf
        .create_with_context(heard.clone())
        .map_err(|e| Stop::Config(describe(&e)))?;

    let key = key.filter(|k| !k.is_empty());
    let mut record: FutureRecord<'_, String, Vec<u8>> = FutureRecord::to(topic);
    if let Some(ref v) = value {
        record = record.payload(v);
    }
    if let Some(ref k) = key {
        record = record.key(k);
    }
    if let Some(p) = partition {
        record = record.partition(p);
    }
    if !headers.is_empty() {
        let mut owned = rdkafka::message::OwnedHeaders::new();
        for (k, v) in &headers {
            owned = owned.insert(rdkafka::message::Header {
                key: k,
                value: v.as_deref(),
            });
        }
        record = record.headers(owned);
    }

    match producer.send(record, PRODUCE_TIMEOUT).await {
        Ok((partition, offset)) => Ok(json!({ "partition": partition, "offset": offset })),
        Err((e, _)) => Err(Stop::Failed("send", heard.explain(chain(&e)))),
    }
}

// ---------- consumer groups ----------

/// A group's members, none for an empty group. rdkafka 0.36's `GroupInfo::members` builds its
/// slice from the C pointer even when there are none, and that pointer is null then: undefined
/// behaviour, which a debug build stops by aborting the whole process (an Empty group is common:
/// every group whose consumers have stopped).
fn members_of(g: &rdkafka::groups::GroupInfo) -> &[rdkafka::groups::GroupMemberInfo] {
    // SAFETY: `GroupInfo` is a newtype over `rd_kafka_group_info` (its only field), and rdkafka
    // itself reads the C array of them as `GroupInfo`s by the same cast (`GroupList::groups`).
    let raw = unsafe {
        &*(g as *const rdkafka::groups::GroupInfo as *const rdkafka::types::RDKafkaGroupInfo)
    };
    if raw.member_cnt <= 0 || raw.members.is_null() {
        &[]
    } else {
        g.members()
    }
}

/// The topics and partitions in a consumer group member's assignment (Kafka's consumer protocol:
/// a version, then each topic with its partitions, then user data).
fn decode_assignment(b: &[u8]) -> Vec<(String, Vec<i32>)> {
    fn read<const N: usize>(b: &[u8], at: &mut usize) -> Option<[u8; N]> {
        let s = b.get(*at..*at + N)?;
        *at += N;
        s.try_into().ok()
    }
    let mut at = 0;
    let mut out = Vec::new();
    let parse = |out: &mut Vec<(String, Vec<i32>)>, at: &mut usize| -> Option<()> {
        read::<2>(b, at)?; // version
        let topics = i32::from_be_bytes(read::<4>(b, at)?);
        for _ in 0..topics.max(0) {
            let len = i16::from_be_bytes(read::<2>(b, at)?).max(0) as usize;
            let name = String::from_utf8_lossy(b.get(*at..*at + len)?).into_owned();
            *at += len;
            let n = i32::from_be_bytes(read::<4>(b, at)?);
            let mut parts = Vec::new();
            for _ in 0..n.max(0) {
                parts.push(i32::from_be_bytes(read::<4>(b, at)?));
            }
            out.push((name, parts));
        }
        Some(())
    };
    // a cut-short assignment keeps what was read
    let _ = parse(&mut out, &mut at);
    out
}

async fn groups(Json(cfg): Json<Cfg>) -> Json<Value> {
    let attempt = Attempt::start(
        "LIST GROUPS (Kafka)",
        &cfg.first_broker(),
        HashMap::new(),
        cfg.logged(),
        0,
    );
    let c = cfg.clone();
    let listed = tokio::task::spawn_blocking(move || -> Result<Vec<Value>, Stop> {
        let client = metadata_client(&c)?;
        let list = client
            .fetch_group_list(None, METADATA_TIMEOUT)
            .map_err(|e| heard_failure(&client, "groups", &e))?;
        let mut out: Vec<Value> = list
            .groups()
            .iter()
            .map(|g| {
                let mut topics: Vec<String> = Vec::new();
                let members: Vec<Value> = members_of(g)
                    .iter()
                    .map(|m| {
                        let assigned = if g.protocol_type() == "consumer" {
                            m.assignment().map(decode_assignment).unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        for (t, _) in &assigned {
                            if !topics.contains(t) {
                                topics.push(t.clone());
                            }
                        }
                        json!({
                            "clientId": m.client_id(),
                            "host": m.client_host(),
                            "assigned": assigned.iter().map(|(t, p)| json!({ "topic": t, "partitions": p })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                topics.sort();
                json!({
                    "name": g.name(),
                    "state": g.state(),
                    "protocolType": g.protocol_type(),
                    "protocol": g.protocol(),
                    "members": members,
                    "topics": topics,
                })
            })
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        committed_topics(&c, &client, &mut out);
        Ok(out)
    });
    let result = or_refused(&cfg, async {
        listed
            .await
            .unwrap_or_else(|e| Err(Stop::Failed("groups", vec![e.to_string()])))
    })
    .await;
    match result {
        Ok(list) => {
            let log = kafka_reply(&attempt, json!({ "groups": list.len() }));
            Json(
                json!({ "ok": true, "groups": list, "durationMs": attempt.elapsed_ms(), "log": log }),
            )
        }
        Err(stop) => Json(
            stop.into_failure(&attempt, METADATA_TIMEOUT.as_millis() as u64)
                .await,
        ),
    }
}

/// The most member-less groups whose committed topics one list looks up: each is one offset
/// request over every topic's partitions.
const COMMITTED_GROUPS_MAX: usize = 20;

/// How many of those look-ups run at once: each is a FindCoordinator and an OffsetFetch, so a
/// list does not open twenty consumers at the same moment.
const COMMITTED_PARALLEL: usize = 5;

/// How long all the look-ups of one list may take together, the metadata read included: a slow
/// or missing coordinator then costs the list this, not ten seconds a group.
const COMMITTED_DEADLINE: Duration = Duration::from_secs(12);

/// What one look-up of [`look_up_all`] gave: its answer, or that the deadline came first.
#[derive(Debug, PartialEq)]
enum Lookup<T> {
    Done(Result<T, String>),
    Late,
}

/// Blocking. `f(name, timeout)` for each name, [`COMMITTED_PARALLEL`] at a time, answered by
/// `deadline` whatever the look-ups do: each gets what is left of it (at most
/// [`METADATA_TIMEOUT`]), one not started with under a second left is [`Lookup::Late`], and so is
/// one still running at the deadline (a consumer's create or drop, which no timeout bounds, may
/// take longer: it finishes on its own thread, unwaited). Answers come back in the order of `names`.
fn look_up_all<T: Send + 'static>(
    names: &[String],
    deadline: std::time::Instant,
    f: impl Fn(&str, Duration) -> Result<T, String> + Send + Sync + 'static,
) -> Vec<Lookup<T>> {
    use std::sync::atomic::AtomicUsize;
    let f = Arc::new(f);
    let all: Arc<Vec<String>> = Arc::new(names.to_vec());
    let next = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Lookup<T>)>();
    for _ in 0..COMMITTED_PARALLEL.min(names.len()) {
        let (f, all, next, tx) = (f.clone(), all.clone(), next.clone(), tx.clone());
        std::thread::spawn(move || loop {
            let i = next.fetch_add(1, Ordering::SeqCst);
            let Some(name) = all.get(i) else { break };
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let got = if left < Duration::from_secs(1) {
                Lookup::Late
            } else {
                Lookup::Done(f(name, left.min(METADATA_TIMEOUT)))
            };
            if tx.send((i, got)).is_err() {
                // answered without this one: the rest are not started
                break;
            }
        });
    }
    drop(tx);
    let mut out: Vec<Option<Lookup<T>>> = (0..names.len()).map(|_| None).collect();
    let mut answered = 0;
    while answered < names.len() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok((i, got)) => {
                out[i] = Some(got);
                answered += 1;
            }
            // the deadline, or every look-up over
            Err(_) => break,
        }
    }
    out.into_iter().map(|g| g.unwrap_or(Lookup::Late)).collect()
}

/// Blocking. A group with no live members has no assignment to name its topics by: fill in the
/// topics it has committed offsets on (`topicsFrom: "committed"`), read with an OffsetFetch under
/// its id as Lag does, so no group is joined. Up to [`COMMITTED_GROUPS_MAX`] groups are looked
/// up, several at once and all within [`COMMITTED_DEADLINE`]; one past the cap or the deadline,
/// or whose offsets cannot be read, says so in `topicsNote` rather than showing none.
fn committed_topics(cfg: &Cfg, client: &BaseConsumer<Heard>, groups: &mut [Value]) {
    use rdkafka::{Offset, TopicPartitionList};
    let deadline = std::time::Instant::now() + COMMITTED_DEADLINE;
    let idle: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            g["topics"].as_array().is_some_and(Vec::is_empty)
                && matches!(g["protocolType"].as_str(), Some("consumer" | ""))
        })
        .map(|(i, _)| i)
        .collect();
    if idle.is_empty() {
        return;
    }
    let meta = match client.fetch_metadata(None, METADATA_TIMEOUT) {
        Ok(m) => m,
        Err(e) => {
            for &i in &idle {
                groups[i]["topicsNote"] =
                    json!(format!("its committed topics could not be read ({e})"));
            }
            return;
        }
    };
    let mut tpl = TopicPartitionList::new();
    let mut counted = 0;
    'topics: for t in meta.topics() {
        if is_internal_topic(t.name()) {
            continue;
        }
        for p in t.partitions() {
            if counted >= LAG_PARTITIONS_MAX {
                break 'topics;
            }
            tpl.add_partition(t.name(), p.id());
            counted += 1;
        }
    }
    for &i in idle.iter().skip(COMMITTED_GROUPS_MAX) {
        groups[i]["topicsNote"] = json!("not looked up: press Lag to see what it committed");
    }
    let looked: Vec<usize> = idle.iter().copied().take(COMMITTED_GROUPS_MAX).collect();
    let names: Vec<String> = looked
        .iter()
        .map(|&i| groups[i]["name"].as_str().unwrap_or("").to_string())
        .collect();
    let cfg = cfg.clone();
    let answers = look_up_all(&names, deadline, move |name, timeout| {
        let mut conf = base_config(&cfg)?;
        conf.set("group.id", name);
        conf.set("enable.auto.commit", "false");
        conf.set("enable.auto.offset.store", "false");
        let reader: BaseConsumer<Heard> = conf
            .create_with_context(Heard::default())
            .map_err(|e| describe(&e))?;
        let committed = reader
            .committed_offsets(tpl.clone(), timeout)
            .map_err(|e| describe(&e))?;
        let mut topics: Vec<String> = Vec::new();
        for e in committed.elements() {
            if matches!(e.offset(), Offset::Offset(_)) && !topics.iter().any(|t| t == e.topic()) {
                topics.push(e.topic().to_string());
            }
        }
        topics.sort();
        Ok(topics)
    });
    for (&i, answer) in looked.iter().zip(answers) {
        match answer {
            Lookup::Done(Ok(topics)) => {
                groups[i]["topics"] = json!(topics);
                groups[i]["topicsFrom"] = json!("committed");
            }
            Lookup::Done(Err(e)) => {
                groups[i]["topicsNote"] =
                    json!(format!("its committed topics could not be read ({e})"));
            }
            Lookup::Late => {
                groups[i]["topicsNote"] = json!(
                    "not looked up: the group coordinator answered too slowly. Press Lag to see what it committed"
                );
            }
        }
    }
}

#[derive(Deserialize)]
struct LagReq {
    #[serde(flatten)]
    cfg: Cfg,
    group: String,
    /// The topics to measure; the group's members' assignment is added. None known (a group
    /// with no live members): every topic it has committed offsets on.
    #[serde(default)]
    topics: Vec<String>,
}

/// The most partitions one lag look measures: each needs a request for its end offset.
const LAG_PARTITIONS_MAX: usize = 2000;

/// How far behind one partition is: its end offset less the group's committed one; with nothing
/// committed, everything still retained.
fn lag_of(committed: Option<i64>, low: i64, high: i64) -> i64 {
    match committed {
        Some(c) => (high - c.max(low)).max(0),
        None => (high - low).max(0),
    }
}

async fn group_lag(Json(req): Json<LagReq>) -> Json<Value> {
    let mut sent = req.cfg.logged();
    sent["group"] = json!(req.group);
    sent["topics"] = json!(req.topics);
    let attempt = Attempt::start(
        "GROUP LAG (Kafka)",
        &req.cfg.first_broker(),
        HashMap::new(),
        sent,
        0,
    );
    let group = req.group.trim().to_string();
    if group.is_empty() {
        let (error, log) = attempt.not_sent("request", "Pick a group first.");
        return Json(failure(error, log, 0));
    }
    let LagReq { cfg, topics, .. } = req;
    let c = cfg.clone();
    let result = or_refused(&cfg, async {
        tokio::task::spawn_blocking(move || measure_lag(&c, &group, topics))
            .await
            .unwrap_or_else(|e| Err(Stop::Failed("lag", vec![e.to_string()])))
    })
    .await;
    match result {
        Ok(v) => {
            let log = kafka_reply(
                &attempt,
                json!({ "partitions": v["partitions"].as_array().map_or(0, Vec::len) }),
            );
            let mut v = v;
            v["ok"] = json!(true);
            v["durationMs"] = json!(attempt.elapsed_ms());
            v["log"] = log;
            Json(v)
        }
        Err(stop) => Json(
            stop.into_failure(&attempt, METADATA_TIMEOUT.as_millis() as u64)
                .await,
        ),
    }
}

/// Blocking. The group's committed offsets are read with an OffsetFetch under its id: the group
/// is never joined and nothing is committed, so its consumers are not disturbed.
fn measure_lag(cfg: &Cfg, group: &str, mut topics: Vec<String>) -> Result<Value, Stop> {
    use rdkafka::{Offset, TopicPartitionList};
    let client = metadata_client(cfg)?;
    // who owns which partition now
    let mut owner: HashMap<(String, i32), String> = HashMap::new();
    let mut state = String::new();
    if let Ok(list) = client.fetch_group_list(Some(group), METADATA_TIMEOUT) {
        if let Some(g) = list.groups().first() {
            state = g.state().to_string();
            for m in members_of(g) {
                if g.protocol_type() != "consumer" {
                    continue;
                }
                for (t, parts) in m.assignment().map(decode_assignment).unwrap_or_default() {
                    if !topics.contains(&t) {
                        topics.push(t.clone());
                    }
                    for p in parts {
                        owner.insert(
                            (t.clone(), p),
                            format!("{} ({})", m.client_id(), m.client_host()),
                        );
                    }
                }
            }
        }
    }
    let meta = client
        .fetch_metadata(None, METADATA_TIMEOUT)
        .map_err(|e| heard_failure(&client, "metadata", &e))?;
    // no topic known: every topic the group may have committed on
    let scan_all = topics.is_empty();
    let mut tpl = TopicPartitionList::new();
    let mut counted = 0;
    let mut cut = false;
    for t in meta.topics() {
        let named = topics.iter().any(|x| x == t.name());
        if !(named || (scan_all && !is_internal_topic(t.name()))) {
            continue;
        }
        for p in t.partitions() {
            if counted >= LAG_PARTITIONS_MAX {
                cut = true;
                break;
            }
            tpl.add_partition(t.name(), p.id());
            counted += 1;
        }
    }
    let missing: Vec<&String> = topics
        .iter()
        .filter(|t| !meta.topics().iter().any(|m| m.name() == t.as_str()))
        .collect();
    let mut conf = base_config(cfg).map_err(Stop::Config)?;
    conf.set("group.id", group);
    conf.set("enable.auto.commit", "false");
    conf.set("enable.auto.offset.store", "false");
    let reader: BaseConsumer<Heard> = conf
        .create_with_context(Heard::default())
        .map_err(|e| Stop::Config(describe(&e)))?;
    let committed = reader
        .committed_offsets(tpl, METADATA_TIMEOUT)
        .map_err(|e| heard_failure(&reader, "committed offsets", &e))?;
    let mut rows: Vec<Value> = Vec::new();
    for e in committed.elements() {
        let c = match e.offset() {
            Offset::Offset(o) => Some(o),
            _ => None,
        };
        // scanning every topic: only the partitions the group has committed on
        if scan_all && c.is_none() {
            continue;
        }
        let (low, high) = client
            .fetch_watermarks(e.topic(), e.partition(), METADATA_TIMEOUT)
            .map_err(|err| heard_failure(&client, "watermarks", &err))?;
        rows.push(json!({
            "topic": e.topic(),
            "partition": e.partition(),
            "committed": c,
            "low": low,
            "high": high,
            "lag": lag_of(c, low, high),
            "owner": owner.get(&(e.topic().to_string(), e.partition())),
        }));
    }
    rows.sort_by(|a, b| {
        (a["topic"].as_str(), a["partition"].as_i64())
            .cmp(&(b["topic"].as_str(), b["partition"].as_i64()))
    });
    let total: i64 = rows.iter().filter_map(|r| r["lag"].as_i64()).sum();
    // close without leaving the group (it never joined): the drop only frees the client
    drop(reader);
    Ok(json!({
        "group": group,
        "state": state,
        "partitions": rows,
        "totalLag": total,
        "cut": cut.then_some(LAG_PARTITIONS_MAX),
        "missingTopics": missing,
    }))
}

// ---------- consuming ----------

/// Where a consumer starts reading.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Start {
    /// only records written after it connects
    Latest,
    /// the oldest record still retained
    Earliest,
    /// the first record at or after this time (ms since the epoch)
    Time(i64),
    /// one partition, from this offset
    Offset(i32, i64),
}

impl Start {
    fn describe(&self) -> String {
        match self {
            Start::Latest => "from now on".into(),
            Start::Earliest => "from the earliest retained record".into(),
            Start::Time(ms) => format!(
                "from {}",
                chrono::DateTime::from_timestamp_millis(*ms)
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    .unwrap_or_else(|| ms.to_string())
            ),
            Start::Offset(p, o) => format!("partition {p} from offset {o}"),
        }
    }
}

#[derive(Deserialize, Default)]
struct ConsumeParams {
    #[serde(default)]
    cfg: Cfg,
    #[serde(default)]
    topic: String,
    #[serde(default)]
    group: String,
    /// latest (default), earliest, time or offset
    #[serde(default)]
    start: String,
    /// `start: time`: ms since the epoch
    at: Option<i64>,
    /// `start: offset`: the partition and the offset in it
    partition: Option<i32>,
    offset: Option<i64>,
    /// commit offsets for a group the person named
    #[serde(default)]
    commit: bool,
    /// the person agreed to join the group they named
    #[serde(rename = "confirmJoin", default)]
    confirm_join: bool,
    /// decode values (and keys) as a Protobuf message
    #[serde(default)]
    proto: ProtoAsk,
}

#[derive(Deserialize)]
struct ConsumeQuery {
    /// the ticket `/consume-open` gave for these settings
    id: Option<String>,
}

/// Where a read starts, as asked, or why it cannot. A named group resumes from its committed
/// offsets, so only latest and earliest (where it starts with none) apply to it.
fn start_of(p: &ConsumeParams, named_group: bool) -> Result<Start, String> {
    let s = match p.start.as_str() {
        "" | "latest" => Start::Latest,
        "earliest" => Start::Earliest,
        "time" => Start::Time(p.at.ok_or("Pick the time to start at first.")?),
        "offset" => Start::Offset(
            p.partition
                .ok_or("Enter the partition to start in first.")?,
            p.offset.ok_or("Enter the offset to start at first.")?,
        ),
        other => {
            return Err(format!(
                "unknown start {other:?}: latest, earliest, time or offset"
            ))
        }
    };
    if named_group && matches!(s, Start::Time(_) | Start::Offset(..)) {
        return Err("A named group resumes from its committed offsets: starting at a time or an offset reads without a group. Clear the group name.".into());
    }
    Ok(s)
}

/// A typed group is a real one: joining it rebalances its live consumers, so it is refused
/// unless the person confirmed; a blank one is not a group at all (partitions are assigned).
fn join_refusal(typed: Option<&str>, confirmed: bool) -> Option<String> {
    match typed {
        Some(name) if !confirmed => Some(format!(
            "Not connected: joining the group \"{name}\" rebalances its live consumers. Tick the confirmation, or leave the group blank to read without one."
        )),
        _ => None,
    }
}

/// A group id no one else uses, for a client that must have one but never joins it.
fn rand_group() -> String {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("conduit-{:x}{:x}", t & 0xffffffff, n)
}

/// A record's timestamp and what kind it is.
fn timestamp_json(ts: Timestamp) -> (Value, Value) {
    match ts {
        Timestamp::NotAvailable => (Value::Null, Value::Null),
        Timestamp::CreateTime(ms) => (json!(ms), json!("create")),
        Timestamp::LogAppendTime(ms) => (json!(ms), json!("logAppend")),
    }
}

/// A record as the panel and the assistant read it. Headers are an ordered list of
/// `[name, value]` pairs: a name may repeat, a value may be null (binary ones as `base64:…`).
fn record_json<M: Message>(m: &M, proto: Option<&ProtoDecoder>) -> Value {
    let view = |b: Option<&[u8]>| {
        let v = bytes_view(b);
        match proto {
            Some(d) => d.apply(b, v),
            None => v,
        }
    };
    let key = bytes_view(m.key());
    let payload = view(m.payload());
    let mut headers: Vec<Value> = Vec::new();
    if let Some(hs) = m.headers() {
        for h in hs.iter() {
            let v = bytes_view(h.value);
            let shown = match v["encoding"].as_str() {
                Some("base64") => json!(format!("base64:{}", v["text"].as_str().unwrap_or(""))),
                _ => v["text"].clone(),
            };
            headers.push(json!([h.key, shown]));
        }
    }
    let (timestamp, timestamp_type) = timestamp_json(m.timestamp());
    json!({
        "at": chrono::Utc::now().to_rfc3339(),
        "partition": m.partition(),
        "offset": m.offset(),
        "timestamp": timestamp,
        "timestampType": timestamp_type,
        "key": key["text"],
        "keyEncoding": key["encoding"],
        "keyNote": key.get("note"),
        "headers": headers,
        "payload": payload["text"],
        "payloadEncoding": payload["encoding"],
        "payloadNote": payload.get("note"),
        "schemaId": payload.get("schemaId"),
    })
}

/// Holds `T` and drops it on the blocking pool: closing a `StreamConsumer` waits for the broker
/// (leaving the group, committing), which must not stall a runtime worker.
struct DropOffRuntime<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> std::ops::Deref for DropOffRuntime<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("held until dropped")
    }
}

impl<T: Send + 'static> Drop for DropOffRuntime<T> {
    fn drop(&mut self) {
        if let Some(v) = self.0.take() {
            match tokio::runtime::Handle::try_current() {
                Ok(rt) => {
                    rt.spawn_blocking(move || drop(v));
                }
                Err(_) => drop(v),
            }
        }
    }
}

/// Whether a record is the one waited for: `contains` in its key, value or a header, as the
/// assistant would read them (secrets masked), so a guess cannot find out a masked value one
/// character at a time.
fn record_matches(rec: &Value, contains: Option<&str>) -> bool {
    let Some(c) = contains else { return true };
    let shown = crate::server::ai::mask::mask_for_ai(json!({
        "key": rec["key"],
        "payload": rec["payload"],
        "headers": rec["headers"],
    }));
    crate::server::ai::mask::has_text(&shown, c)
}

/// The topics of a saved connection's brokers, for the assistant.
pub(crate) async fn topics_of(cfg: Value) -> Result<Vec<String>, String> {
    let cfg: Cfg = serde_json::from_value(cfg)
        .map_err(|e| format!("the saved Kafka connection could not be read ({e})"))?;
    tokio::task::spawn_blocking(move || list_topics(&cfg, METADATA_TIMEOUT))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|s| match s {
            Stop::Config(e) => e,
            Stop::Failed(what, chain) => format!("{what}: {}", chain.join(": ")),
        })
}

/// What a topic's metadata says about reading it.
#[derive(Debug, PartialEq)]
enum TopicState {
    /// its partitions
    Ready(Vec<i32>),
    /// it does not exist yet (or is being created): its records show once it is
    NotYet(String),
    /// the broker refused, for this reason
    Refused(String),
}

fn topic_state(err: Option<rdkafka::error::RDKafkaErrorCode>, parts: Vec<i32>) -> TopicState {
    use rdkafka::error::RDKafkaErrorCode as E;
    match err {
        None if parts.is_empty() => TopicState::NotYet("it has no partitions yet".into()),
        None => TopicState::Ready(parts),
        Some(e @ (E::UnknownTopicOrPartition | E::UnknownTopic | E::LeaderNotAvailable)) => {
            TopicState::NotYet(describe(&e))
        }
        Some(E::TopicAuthorizationFailed) => TopicState::Refused(
            "this connection may not read the topic (TopicAuthorizationFailed): its user needs Read and Describe on it (an ACL)".into(),
        ),
        Some(e) => TopicState::Refused(describe(&e)),
    }
}

/// Blocking: the topic's state from the brokers' metadata.
fn read_topic_state<C: Consumer<X>, X: ConsumerContext>(
    c: &C,
    topic: &str,
) -> Result<TopicState, rdkafka::error::KafkaError> {
    let md = c.fetch_metadata(Some(topic), METADATA_TIMEOUT)?;
    Ok(match md.topics().iter().find(|t| t.name() == topic) {
        None => TopicState::NotYet("the brokers did not list it".into()),
        Some(t) => topic_state(
            t.error().map(rdkafka::error::RDKafkaErrorCode::from),
            t.partitions().iter().map(|p| p.id()).collect(),
        ),
    })
}

/// Blocking: each partition's first offset for `start`, fixed now. A partition's end is fixed
/// now too rather than left to librdkafka (`End`), which would resolve it only when fetching
/// starts and skip a record sent meanwhile. Also a note when an offset had to move.
fn plan_offsets<C: Consumer<X>, X: ConsumerContext>(
    c: &C,
    topic: &str,
    parts: &[i32],
    start: Start,
) -> Result<(rdkafka::TopicPartitionList, Option<String>), String> {
    use rdkafka::{Offset, TopicPartitionList};
    let mut out = TopicPartitionList::new();
    let mut note = None;
    let high = |p: i32| -> Result<i64, String> {
        c.fetch_watermarks(topic, p, METADATA_TIMEOUT)
            .map(|(_, h)| h)
            .map_err(|e| describe(&e))
    };
    match start {
        Start::Latest => {
            for &p in parts {
                out.add_partition_offset(topic, p, Offset::Offset(high(p)?))
                    .map_err(|e| describe(&e))?;
            }
        }
        Start::Earliest => {
            for &p in parts {
                out.add_partition_offset(topic, p, Offset::Beginning)
                    .map_err(|e| describe(&e))?;
            }
        }
        Start::Time(ms) => {
            let mut ask = TopicPartitionList::new();
            for &p in parts {
                ask.add_partition_offset(topic, p, Offset::Offset(ms))
                    .map_err(|e| describe(&e))?;
            }
            let found = c
                .offsets_for_times(ask, METADATA_TIMEOUT)
                .map_err(|e| describe(&e))?;
            for e in found.elements() {
                let o = match e.offset() {
                    Offset::Offset(o) => o,
                    // nothing that new: from its current end
                    _ => high(e.partition())?,
                };
                out.add_partition_offset(topic, e.partition(), Offset::Offset(o))
                    .map_err(|e| describe(&e))?;
            }
        }
        Start::Offset(p, o) => {
            if !parts.contains(&p) {
                return Err(format!(
                    "the topic has no partition {p}: it has partitions 0 to {}",
                    parts.iter().max().copied().unwrap_or(0)
                ));
            }
            let (low, high) = c
                .fetch_watermarks(topic, p, METADATA_TIMEOUT)
                .map_err(|e| describe(&e))?;
            let (from, why) = clamp_offset(o, low, high);
            note = why;
            out.add_partition_offset(topic, p, Offset::Offset(from))
                .map_err(|e| describe(&e))?;
        }
    }
    Ok((out, note))
}

/// An offset asked for, moved into what the partition holds (`low` is the oldest retained,
/// `high` the next to be written), and why it moved.
fn clamp_offset(o: i64, low: i64, high: i64) -> (i64, Option<String>) {
    if o < low {
        (
            low,
            Some(format!(
                "offset {o} is no longer retained: starting at the oldest, {low}"
            )),
        )
    } else if o > high {
        (
            high,
            Some(format!(
                "offset {o} is past the end: starting at the end, {high}"
            )),
        )
    } else {
        (o, None)
    }
}

/// How long to wait after a consumer error before reading again: a second, doubled while the
/// same error repeats, at most half a minute, so one that never clears does not hammer the
/// brokers. The count is how many times in a row it came.
#[derive(Default)]
struct Backoff {
    last: String,
    count: u32,
}

impl Backoff {
    fn next(&mut self, error: &str) -> (Duration, u32) {
        if self.last == error {
            self.count += 1;
        } else {
            self.last = error.to_string();
            self.count = 1;
        }
        let secs = 1u64 << (self.count - 1).min(5);
        (Duration::from_secs(secs.min(30)), self.count)
    }

    fn reset(&mut self) {
        self.count = 0;
        self.last.clear();
    }
}

/// The first record on `topic` that matches `contains`, read from `look_back` ago onwards and
/// waited for up to `timeout`, and how many others were read. No consumer group is joined and
/// nothing is committed: the partitions are assigned directly, so a look leaves nothing behind
/// on the broker and starts at once (no rebalance).
pub(crate) async fn wait_record(
    cfg: Value,
    topic: String,
    contains: Option<String>,
    look_back: Duration,
    timeout: Duration,
) -> Result<(Option<Value>, usize), String> {
    let cfg: Cfg = serde_json::from_value(cfg)
        .map_err(|e| format!("the saved Kafka connection could not be read ({e})"))?;
    let consumer = Arc::new(DropOffRuntime(Some(reader(&cfg).map_err(|s| match s {
        Stop::Config(e) => e,
        Stop::Failed(_, c) => c.join(": "),
    })?)));
    let start_ms = chrono::Utc::now().timestamp_millis() - look_back.as_millis() as i64;
    let c = Arc::clone(&consumer);
    let t = topic.clone();
    // metadata and offsets are blocking calls
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let parts = match read_topic_state(&**c, &t).map_err(|e| describe(&e))? {
            TopicState::Ready(p) => p,
            TopicState::NotYet(_) => {
                return Err(format!(
                    "the topic {t} does not exist, or this connection cannot see it"
                ))
            }
            TopicState::Refused(why) => return Err(format!("the topic {t}: {why}")),
        };
        let (from, _) = plan_offsets(&**c, &t, &parts, Start::Time(start_ms))?;
        c.assign(&from).map_err(|e| describe(&e))
    })
    .await
    .map_err(|e| e.to_string())??;

    let mut others = 0;
    let mut failures = 0;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, consumer.recv()).await {
            Err(_) => return Ok((None, others)),
            Ok(Err(e)) => {
                // librdkafka reconnects by itself after a blip; one that keeps failing (no
                // permission on the topic, say) is reported rather than waited out
                failures += 1;
                if failures >= 3 {
                    return Err(describe(&e));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Ok(Ok(m)) => {
                failures = 0;
                let rec = record_json(&m, None);
                if record_matches(&rec, contains.as_deref()) {
                    return Ok((Some(rec), others));
                }
                others += 1;
            }
        }
    }
}

/// A consumer that is assigned partitions and never joins a group: its id is a random one it
/// must have to fetch, and it commits nothing, so reading leaves nothing on the brokers (no
/// group for lag monitors to alert on).
fn reader(cfg: &Cfg) -> Result<StreamConsumer<Heard>, Stop> {
    let mut conf = base_config(cfg).map_err(Stop::Config)?;
    conf.set("group.id", rand_group());
    conf.set("enable.auto.commit", "false");
    conf.set("enable.auto.offset.store", "false");
    // an offset that falls out of retention while reading: on from the oldest
    conf.set("auto.offset.reset", "earliest");
    conf.create_with_context(Heard::default())
        .map_err(|e| Stop::Config(describe(&e)))
}

/// How often a consumer looks for a topic it subscribed to before the topic existed.
const TOPIC_REFRESH_MS: &str = "1000";
/// How often a reader without a group looks again at its topic: for the topic to appear, or for
/// partitions added since.
const RECHECK_WAITING: Duration = Duration::from_secs(1);
const RECHECK_PARTITIONS: Duration = Duration::from_secs(30);

/// Where a named group without committed offsets starts. A topic that does not exist yet when
/// it connects holds only records published after that, so it reads them all.
fn offset_reset(from_beginning: bool, topic_missing: bool) -> &'static str {
    if from_beginning || topic_missing {
        "earliest"
    } else {
        "latest"
    }
}

/// Before saying "listening": the topic's metadata, so an unreachable broker, refused
/// credentials, a refused topic or a timeout show as an error instead of a stream that never
/// delivers. A failure comes back in the failure shape, with what a polled client heard.
async fn check_topic(
    consumer: Arc<StreamConsumer<Heard>>,
    cfg: &Cfg,
    topic: &str,
    attempt: &Attempt,
) -> Result<TopicState, Value> {
    let t = topic.to_string();
    let read = async {
        tokio::task::spawn_blocking(move || {
            read_topic_state(&*consumer, &t).map_err(|e| consumer.context().explain(chain(&e)))
        })
        .await
        .unwrap_or_else(|e| Err(vec![e.to_string()]))
    };
    let limit = METADATA_TIMEOUT.as_millis() as u64;
    // a refused port is said at once, without the polled client's retries
    let result = match unless_refused(broker_targets(&cfg.brokers, 9092), read).await {
        Ok(r) => r,
        Err(refused) => {
            return Err(Stop::Failed("connect", refused)
                .into_failure(attempt, limit)
                .await)
        }
    };
    match result {
        Ok(TopicState::Refused(why)) => Err(Stop::Failed("metadata", vec![why])
            .into_failure(attempt, limit)
            .await),
        Ok(state) => Ok(state),
        Err(mut c) => {
            // the stream consumer is not polled here, so it heard nothing: ask a polled client why
            let c2 = cfg.clone();
            let heard = tokio::task::spawn_blocking(move || {
                match list_topics(&c2, Duration::from_secs(3)) {
                    Err(Stop::Failed(_, why)) => why,
                    _ => vec![],
                }
            })
            .await
            .unwrap_or_default();
            for h in heard {
                if !c.contains(&h) {
                    c.push(h);
                }
            }
            Err(Stop::Failed("metadata", c)
                .into_failure(attempt, limit)
                .await)
        }
    }
}

/// Open a consumer stream: POST its settings to `/consume-open` for a ticket, then GET
/// `/consume?id=…`, so no password travels in a URL.
async fn consume(
    Query(q): Query<ConsumeQuery>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let stream = async_stream::stream! {
        // every failure before the stream starts is the `{error, detail, log}` shape
        let event = |f: Value| {
            Event::default()
                .event("error")
                .data(json!({ "error": f["error"], "detail": f["detail"], "log": f["log"] }).to_string())
        };
        let refuse = |why: &str| {
            let attempt = Attempt::start("SUBSCRIBE (Kafka)", "", HashMap::new(), Value::Null, 0);
            let (error, log) = attempt.not_sent("request", why);
            event(failure(error, log, 0))
        };
        let params = q.id.as_deref().and_then(crate::server::stream_ticket::take).and_then(|v| serde_json::from_value::<ConsumeParams>(v).ok());
        let Some(p) = params else {
            yield Ok(refuse("The connection settings did not arrive intact: open the stream again."));
            return;
        };
        let topic = p.topic.trim().to_string();
        let typed_group = Some(p.group.trim().to_string()).filter(|g| !g.is_empty());
        if let Some(why) = join_refusal(typed_group.as_deref(), p.confirm_join) {
            yield Ok(refuse(&why));
            return;
        }
        let start = match start_of(&p, typed_group.is_some()) {
            Ok(s) => s,
            Err(why) => { yield Ok(refuse(&why)); return; }
        };
        let cfg = p.cfg.clone();
        let mut sent = cfg.logged();
        sent["topic"] = json!(topic);
        sent["group"] = json!(typed_group);
        sent["start"] = json!(start.describe());
        sent["commitOffsets"] = json!(typed_group.is_some() && p.commit);
        let attempt = Attempt::start("SUBSCRIBE (Kafka)", &cfg.first_broker(), HashMap::new(), sent, 0);
        let limit = METADATA_TIMEOUT.as_millis() as u64;
        if topic.is_empty() {
            let (error, log) = attempt.not_sent("request", "Enter a topic first.");
            yield Ok(event(failure(error, log, 0)));
            return;
        }
        // the .proto is parsed once, off the async workers
        let proto = if p.proto.asked() {
            let ask = p.proto.clone();
            match tokio::task::spawn_blocking(move || ProtoDecoder::load(&ask)).await {
                Ok(Ok(d)) => Some(Arc::new(d)),
                Ok(Err(e)) => { yield Ok(event(Stop::Config(e).into_failure(&attempt, limit).await)); return; }
                Err(e) => { yield Ok(event(Stop::Config(e.to_string()).into_failure(&attempt, limit).await)); return; }
            }
        } else {
            None
        };

        let consumer: DropOffRuntime<Arc<StreamConsumer<Heard>>>;
        // with no group: the partitions assigned so far, and whether the topic is still awaited
        let mut assigned: Vec<i32> = Vec::new();
        let mut waiting = false;
        let ready: String;
        if let Some(group) = typed_group.clone() {
            let mut conf = match base_config(&cfg) {
                Ok(c) => c,
                Err(e) => { yield Ok(event(Stop::Config(e).into_failure(&attempt, limit).await)); return; }
            };
            conf.set("group.id", &group);
            conf.set("enable.auto.commit", if p.commit { "true" } else { "false" });
            conf.set("topic.metadata.refresh.interval.ms", TOPIC_REFRESH_MS);
            let make = |reset: &str| {
                let mut conf = conf.clone();
                conf.set("auto.offset.reset", reset);
                conf.create_with_context::<Heard, StreamConsumer<Heard>>(Heard::default())
                    .map(|c| DropOffRuntime(Some(Arc::new(c))))
                    .map_err(|e| describe(&e))
            };
            let earliest = start == Start::Earliest;
            let mut c = match make(offset_reset(earliest, false)) {
                Ok(c) => c,
                Err(e) => { yield Ok(event(Stop::Config(e).into_failure(&attempt, limit).await)); return; }
            };
            let state = match check_topic(Arc::clone(&c), &cfg, &topic, &attempt).await {
                Ok(s) => s,
                Err(f) => { yield Ok(Event::default().event("error").data(f.to_string())); return; }
            };
            let note = match &state {
                TopicState::NotYet(why) => {
                    if !earliest {
                        c = match make(offset_reset(earliest, true)) {
                            Ok(c) => c,
                            Err(e) => { yield Ok(event(Stop::Config(e).into_failure(&attempt, limit).await)); return; }
                        };
                    }
                    format!(" \u{b7} topic not available yet ({why}); its records show once it is created")
                }
                TopicState::Ready(parts) => format!(" \u{b7} {}", counted(parts.len(), "partition")),
                TopicState::Refused(_) => String::new(),
            };
            if let Err(e) = c.subscribe(&[&topic]) {
                yield Ok(event(Stop::Failed("subscribe", chain(&e)).into_failure(&attempt, limit).await));
                return;
            }
            let offsets = if p.commit { "" } else { " \u{b7} offsets not committed" };
            let resume = if earliest { "resumes where it committed, else from the earliest" } else { "resumes where it committed, else from now on" };
            ready = format!("{topic} \u{b7} group {group} ({resume}){offsets}{note}");
            consumer = c;
        } else {
            let c = match reader(&cfg) {
                Ok(c) => DropOffRuntime(Some(Arc::new(c))),
                Err(stop) => { yield Ok(event(stop.into_failure(&attempt, limit).await)); return; }
            };
            let state = match check_topic(Arc::clone(&c), &cfg, &topic, &attempt).await {
                Ok(s) => s,
                Err(f) => { yield Ok(Event::default().event("error").data(f.to_string())); return; }
            };
            let note = match state {
                TopicState::Ready(parts) => {
                    let (c2, t2) = (Arc::clone(&c), topic.clone());
                    let ps = parts.clone();
                    let planned = tokio::task::spawn_blocking(move || {
                        let (tpl, note) = plan_offsets(&*c2, &t2, &ps, start)?;
                        c2.assign(&tpl).map_err(|e| describe(&e))?;
                        Ok::<_, String>(note)
                    }).await.unwrap_or_else(|e| Err(e.to_string()));
                    match planned {
                        Ok(moved) => {
                            assigned = match start { Start::Offset(p, _) => vec![p], _ => parts.clone() };
                            let n = counted(parts.len(), "partition");
                            let moved = moved.map(|m| format!(" ({m})")).unwrap_or_default();
                            format!(" \u{b7} {n} \u{b7} {}{moved}", start.describe())
                        }
                        Err(e) => { yield Ok(event(Stop::Failed("assign", vec![e]).into_failure(&attempt, limit).await)); return; }
                    }
                }
                TopicState::NotYet(why) => {
                    waiting = true;
                    format!(" \u{b7} topic not available yet ({why}); its records show once it is created")
                }
                TopicState::Refused(_) => String::new(),
            };
            ready = format!("{topic} \u{b7} no group, nothing committed{note}");
            consumer = c;
        }
        yield Ok(Event::default().event("ready").data(ready));

        let named = typed_group.is_some();
        let follows_all = !matches!(start, Start::Offset(..));
        let mut backoff = Backoff::default();
        let mut recheck = tokio::time::interval(if waiting { RECHECK_WAITING } else { RECHECK_PARTITIONS });
        recheck.tick().await;
        /// What the read loop got next: a record (or the consumer's error), or time to look again.
        enum Next {
            Got(Result<Value, String>),
            Recheck,
        }
        loop {
            let next = tokio::select! {
                got = consumer.recv() => Next::Got(got.map(|m| record_json(&m, proto.as_deref())).map_err(|e| describe(&e))),
                _ = recheck.tick(), if !named && follows_all => Next::Recheck,
            };
            match next {
                Next::Got(Ok(rec)) => {
                    backoff.reset();
                    yield Ok(Event::default().event("message").data(rec.to_string()));
                }
                Next::Got(Err(why)) => {
                    // librdkafka reconnects by itself: say what happened and keep listening,
                    // waiting longer while the same error repeats
                    let (wait, repeat) = backoff.next(&why);
                    let warning = json!({ "at": chrono::Utc::now().to_rfc3339(), "warning": why, "repeat": repeat });
                    yield Ok(Event::default().event("warning").data(warning.to_string()));
                    tokio::time::sleep(wait).await;
                }
                Next::Recheck => {
                    // the topic created since, or partitions added: read them from their start
                    let (c2, t2) = (Arc::clone(&consumer), topic.clone());
                    let state = tokio::task::spawn_blocking(move || read_topic_state(&*c2, &t2)).await;
                    let Ok(Ok(TopicState::Ready(parts))) = state else { continue };
                    let new: Vec<i32> = parts.into_iter().filter(|p| !assigned.contains(p)).collect();
                    if new.is_empty() {
                        continue;
                    }
                    let mut tpl = rdkafka::TopicPartitionList::new();
                    for &p in &new {
                        let _ = tpl.add_partition_offset(&topic, p, rdkafka::Offset::Beginning);
                    }
                    match consumer.incremental_assign(&tpl) {
                        Ok(()) => {
                            let what = if waiting { "the topic was created".to_string() } else { format!("{} added", counted(new.len(), "partition")) };
                            let notice = json!({ "at": chrono::Utc::now().to_rfc3339(), "notice": format!("{what}: reading from its start") });
                            yield Ok(Event::default().event("notice").data(notice.to_string()));
                            assigned.extend(new);
                            if waiting {
                                waiting = false;
                                recheck = tokio::time::interval(RECHECK_PARTITIONS);
                                recheck.tick().await;
                            }
                        }
                        Err(e) => {
                            let warning = json!({ "at": chrono::Utc::now().to_rfc3339(), "warning": format!("could not read the new partitions: {}", describe(&e)) });
                            yield Ok(Event::default().event("warning").data(warning.to_string()));
                        }
                    }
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
    fn a_named_group_is_joined_only_when_confirmed() {
        assert!(join_refusal(Some("orders"), false)
            .unwrap()
            .contains("orders"));
        assert_eq!(join_refusal(Some("orders"), true), None);
        assert_eq!(
            join_refusal(None, false),
            None,
            "a throwaway group needs no confirmation"
        );
    }

    #[test]
    fn sasl_mechanisms_default_to_plain_and_refuse_the_unknown() {
        assert_eq!(sasl_mechanism(None), Ok("PLAIN"));
        assert_eq!(sasl_mechanism(Some("")), Ok("PLAIN"));
        assert_eq!(sasl_mechanism(Some("scram-sha-512")), Ok("SCRAM-SHA-512"));
        assert_eq!(sasl_mechanism(Some("SCRAM-SHA-256")), Ok("SCRAM-SHA-256"));
        assert!(sasl_mechanism(Some("GSSAPI")).is_err());
    }

    #[test]
    fn timestamps_keep_their_kind() {
        assert_eq!(
            timestamp_json(Timestamp::CreateTime(5)),
            (json!(5), json!("create"))
        );
        assert_eq!(
            timestamp_json(Timestamp::LogAppendTime(6)),
            (json!(6), json!("logAppend"))
        );
        assert_eq!(
            timestamp_json(Timestamp::NotAvailable),
            (Value::Null, Value::Null)
        );
    }

    #[test]
    fn the_logged_connection_never_has_the_password() {
        let cfg = Cfg {
            brokers: " b1:9092 , b2:9092".into(),
            ssl: None,
            sasl_user: Some("u".into()),
            sasl_pass: Some("s3cret".into()),
            sasl_mechanism: Some("SCRAM-SHA-256".into()),
            ssl_key_password: Some("keypw".into()),
            ..Default::default()
        };
        let logged = cfg.logged().to_string();
        assert!(
            !logged.contains("s3cret") && !logged.contains("keypw"),
            "{logged}"
        );
        assert!(logged.contains("SCRAM-SHA-256"), "{logged}");
        assert_eq!(cfg.first_broker(), "b1:9092");
    }

    /// Twenty slow coordinators cost the groups list one deadline, not ten seconds each: the
    /// look-ups run several at once, each bounded by what is left, and those the deadline beats
    /// are said to be late rather than failing the list.
    #[test]
    fn committed_look_ups_run_together_within_one_deadline() {
        let names: Vec<String> = (0..20).map(|i| format!("g{i}")).collect();
        let began = std::time::Instant::now();
        let deadline = began + Duration::from_millis(2500);
        let got = look_up_all(&names, deadline, |name, timeout| {
            assert!(timeout <= Duration::from_millis(2500));
            std::thread::sleep(Duration::from_millis(1000).min(timeout));
            Ok(name.to_string())
        });
        assert!(
            began.elapsed() < Duration::from_millis(3500),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(got.len(), 20);
        // the first round (several at once) answered, in the order of the names
        for (i, g) in got.iter().take(COMMITTED_PARALLEL).enumerate() {
            assert_eq!(g, &Lookup::Done(Ok(format!("g{i}"))));
        }
        assert!(got.iter().any(|g| g == &Lookup::Late));
        // a look-up that overruns its timeout (a consumer's create or drop) does not hold the
        // list past the deadline: it is late
        let began = std::time::Instant::now();
        let stuck = look_up_all(&names[..1], began + Duration::from_millis(1500), |_, _| {
            std::thread::sleep(Duration::from_secs(4));
            Ok(())
        });
        assert!(
            began.elapsed() < Duration::from_millis(2500),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(stuck, vec![Lookup::Late]);
        // an error is that group's own, not the list's
        let two = look_up_all(&names[..2], began + Duration::from_secs(5), |name, _| {
            if name == "g0" {
                Err("coordinator not available".into())
            } else {
                Ok(())
            }
        });
        assert_eq!(
            two,
            vec![
                Lookup::Done(Err("coordinator not available".into())),
                Lookup::Done(Ok(()))
            ]
        );
    }

    #[test]
    fn librdkafka_timeouts_are_recognised() {
        assert!(is_timeout(&[
            "Meta data fetch error: OperationTimedOut (Local: Timed out)".into()
        ]));
        assert!(!is_timeout(&["Broker: Unknown topic or partition".into()]));
    }

    #[test]
    fn a_missing_ca_bundle_is_named() {
        let h =
            config_hints("Client creation error: ssl.ca.location failed: No CA certificates found");
        assert!(h[0].contains("CA bundle"), "{h:?}");
        assert!(config_hints("Configuration property \"x\" not supported").is_empty());
    }

    #[test]
    fn scram_and_ssl_clients_can_be_created() {
        // Arrange: this build carries OpenSSL, so librdkafka accepts these settings
        let cfg: Cfg = serde_json::from_value(json!({
            "brokers": "127.0.0.1:1", "ssl": true,
            "saslUser": "u", "saslPass": "p", "saslMechanism": "SCRAM-SHA-512",
        }))
        .unwrap();
        // Act
        let made: Result<FutureProducer<Heard>, _> = base_config(&cfg)
            .unwrap()
            .create_with_context(Heard::default());
        // Assert
        assert!(made.is_ok(), "{:?}", made.err());
    }

    #[test]
    fn ssl_files_and_skip_verify_reach_librdkafka() {
        let dir = crate::server::scratch::Scratch::new("conduit-kafka", "");
        std::fs::create_dir_all(&dir).unwrap();
        let ca = dir.join("ca.pem");
        std::fs::write(&ca, "x").unwrap();
        let cfg: Cfg = serde_json::from_value(json!({
            "brokers": "b:9093", "ssl": true, "sslCaLocation": ca.to_string_lossy(), "sslSkipVerify": true,
        }))
        .unwrap();
        let c = base_config(&cfg).unwrap();
        assert_eq!(
            c.get("ssl.ca.location"),
            Some(ca.to_string_lossy().as_ref())
        );
        assert_eq!(c.get("enable.ssl.certificate.verification"), Some("false"));
        let off: Cfg = serde_json::from_value(json!({ "brokers": "b:9093", "ssl": true })).unwrap();
        assert_eq!(
            base_config(&off)
                .unwrap()
                .get("enable.ssl.certificate.verification"),
            None,
            "verification stays on by default"
        );
        let missing: Cfg = serde_json::from_value(
            json!({ "brokers": "b", "ssl": true, "sslCaLocation": "/nonexistent/ca.pem" }),
        )
        .unwrap();
        assert!(base_config(&missing)
            .unwrap_err()
            .contains("/nonexistent/ca.pem"));
        let half: Cfg = serde_json::from_value(
            json!({ "brokers": "b", "ssl": true, "sslCertLocation": ca.to_string_lossy() }),
        )
        .unwrap();
        assert!(base_config(&half).unwrap_err().contains("sslKeyLocation"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_slow_close_runs_off_the_async_workers() {
        struct Slow(std::sync::mpsc::Sender<String>);
        impl Drop for Slow {
            fn drop(&mut self) {
                std::thread::sleep(Duration::from_millis(300));
                let _ = self
                    .0
                    .send(std::thread::current().name().unwrap_or("").to_string());
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let held = DropOffRuntime(Some(Slow(tx)));
        let t0 = std::time::Instant::now();
        drop(held);
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "{:?}",
            t0.elapsed()
        );
        let thread =
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(2)).unwrap())
                .await
                .unwrap();
        assert_ne!(
            thread,
            std::thread::current().name().unwrap_or("").to_string()
        );
    }

    #[test]
    fn a_topic_created_after_connecting_is_read_from_its_first_record() {
        assert_eq!(offset_reset(false, false), "latest");
        assert_eq!(offset_reset(false, true), "earliest");
        assert_eq!(offset_reset(true, false), "earliest");
    }

    #[test]
    fn what_librdkafka_reported_explains_the_failure() {
        let heard = Heard::default();
        heard.error(
            rdkafka::error::KafkaError::Global(
                rdkafka::types::RDKafkaErrorCode::BrokerTransportFailure,
            ),
            "ssl://b:9093/bootstrap: SSL handshake failed: certificate verify failed",
        );
        heard.error(
            rdkafka::error::KafkaError::Global(
                rdkafka::types::RDKafkaErrorCode::BrokerTransportFailure,
            ),
            "ssl://b:9093/bootstrap: SSL handshake failed: certificate verify failed",
        );
        let chain = heard.explain(vec!["Meta data fetch error: BrokerTransportFailure".into()]);
        assert_eq!(chain.len(), 2, "{chain:?}");
        assert!(chain[1].contains("certificate verify failed"));
    }

    #[test]
    fn only_a_missing_topic_waits_and_a_refused_one_says_why() {
        use rdkafka::error::RDKafkaErrorCode as E;
        assert_eq!(topic_state(None, vec![0, 1]), TopicState::Ready(vec![0, 1]));
        assert!(matches!(
            topic_state(Some(E::UnknownTopicOrPartition), vec![]),
            TopicState::NotYet(_)
        ));
        assert!(matches!(
            topic_state(Some(E::LeaderNotAvailable), vec![]),
            TopicState::NotYet(_)
        ));
        match topic_state(Some(E::TopicAuthorizationFailed), vec![]) {
            TopicState::Refused(why) => assert!(why.contains("may not read"), "{why}"),
            other => panic!("an ACL refusal read as {other:?}"),
        }
        assert!(matches!(
            topic_state(Some(E::InvalidReplicationFactor), vec![]),
            TopicState::Refused(_)
        ));
    }

    #[test]
    fn a_start_at_a_time_or_offset_is_for_reads_without_a_group() {
        let p = |start: &str| ConsumeParams {
            start: start.into(),
            at: Some(5),
            partition: Some(1),
            offset: Some(9),
            ..Default::default()
        };
        assert_eq!(start_of(&p(""), false), Ok(Start::Latest));
        assert_eq!(start_of(&p("earliest"), true), Ok(Start::Earliest));
        assert_eq!(start_of(&p("time"), false), Ok(Start::Time(5)));
        assert_eq!(start_of(&p("offset"), false), Ok(Start::Offset(1, 9)));
        assert!(start_of(&p("time"), true)
            .unwrap_err()
            .contains("Clear the group"));
        assert!(start_of(
            &ConsumeParams {
                start: "offset".into(),
                ..Default::default()
            },
            false
        )
        .is_err());
    }

    #[test]
    fn an_offset_outside_the_partition_moves_in_and_says_so() {
        assert_eq!(clamp_offset(5, 0, 10), (5, None));
        let (o, why) = clamp_offset(2, 4, 10);
        assert_eq!(o, 4);
        assert!(why.unwrap().contains("no longer retained"));
        let (o, why) = clamp_offset(99, 4, 10);
        assert_eq!(o, 10);
        assert!(why.unwrap().contains("past the end"));
    }

    #[test]
    fn a_repeating_consumer_error_waits_longer_each_time() {
        let mut b = Backoff::default();
        assert_eq!(b.next("auth"), (Duration::from_secs(1), 1));
        assert_eq!(b.next("auth"), (Duration::from_secs(2), 2));
        for _ in 0..10 {
            b.next("auth");
        }
        assert_eq!(b.next("auth").0, Duration::from_secs(30), "capped");
        assert_eq!(
            b.next("other"),
            (Duration::from_secs(1), 1),
            "a new error starts again"
        );
        b.reset();
        assert_eq!(b.next("other").1, 1);
    }

    #[test]
    fn a_members_assignment_names_its_topics_and_partitions() {
        // version 0; 2 topics: "orders" [0, 2], "pay" [1]; no user data
        let mut b = vec![0, 0, 0, 0, 0, 2];
        b.extend([0, 6]);
        b.extend(b"orders");
        b.extend([0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 2]);
        b.extend([0, 3]);
        b.extend(b"pay");
        b.extend([0, 0, 0, 1, 0, 0, 0, 1]);
        b.extend([0xff, 0xff, 0xff, 0xff]);
        assert_eq!(
            decode_assignment(&b),
            vec![("orders".into(), vec![0, 2]), ("pay".into(), vec![1])]
        );
        // cut short: what was read stays
        assert_eq!(decode_assignment(&b[..20]), vec![]);
        assert_eq!(decode_assignment(&[]), vec![]);
    }

    #[test]
    fn lag_is_the_end_less_what_the_group_committed() {
        assert_eq!(lag_of(Some(7), 0, 10), 3);
        assert_eq!(lag_of(None, 4, 10), 6, "nothing committed: all retained");
        assert_eq!(lag_of(Some(1), 4, 10), 6, "a commit older than retention");
        assert_eq!(lag_of(Some(12), 0, 10), 0);
    }

    #[test]
    fn a_record_can_be_a_tombstone_binary_or_carry_a_header_twice() {
        assert_eq!(value_bytes(None, false), Ok(None));
        assert_eq!(
            value_bytes(Some("/wAQ"), true),
            Ok(Some(vec![0xff, 0x00, 0x10]))
        );
        assert!(value_bytes(Some("not base64!"), true).is_err());
        let h: HeadersIn =
            serde_json::from_value(json!([["trace", "a"], ["trace", "b"], ["gone", null]]))
                .unwrap();
        assert_eq!(
            h.pairs(),
            vec![
                ("trace".into(), Some("a".into())),
                ("trace".into(), Some("b".into())),
                ("gone".into(), None)
            ]
        );
        let m: HeadersIn = serde_json::from_value(json!({ "b": "2", "a": "1" })).unwrap();
        assert_eq!(
            m.pairs(),
            vec![
                ("a".into(), Some("1".into())),
                ("b".into(), Some("2".into()))
            ]
        );
    }

    #[test]
    fn internal_topics_are_told_apart() {
        assert!(is_internal_topic("__consumer_offsets"));
        assert!(is_internal_topic("_schemas"));
        assert!(!is_internal_topic("orders"));
    }

    /// Records a producer compressed with any codec, zstd included, are read. Against the sandbox
    /// broker: listed as ignored, not passed, until run with `-- --ignored` and CONDUIT_E2E_KAFKA
    /// naming it.
    #[tokio::test]
    #[ignore = "needs a Kafka broker: set CONDUIT_E2E_KAFKA and run with -- --ignored"]
    async fn compressed_records_are_read() {
        let brokers = std::env::var("CONDUIT_E2E_KAFKA")
            .expect("CONDUIT_E2E_KAFKA names the sandbox broker (127.0.0.1:9094)");
        let topic = format!("conduit-codecs-{}", uuid::Uuid::new_v4().simple());
        let cfg: Cfg = serde_json::from_value(json!({ "brokers": brokers })).unwrap();
        for codec in ["gzip", "snappy", "lz4", "zstd"] {
            let mut conf = base_config(&cfg).unwrap();
            conf.set("compression.type", codec);
            let producer: FutureProducer = conf.create().unwrap();
            let body = format!("sent via {codec} {}", "x".repeat(2000));
            producer
                .send(
                    FutureRecord::<str, str>::to(&topic).payload(&body),
                    PRODUCE_TIMEOUT,
                )
                .await
                .map_err(|(e, _)| e)
                .unwrap();
            let (found, _) = wait_record(
                json!({ "brokers": brokers }),
                topic.clone(),
                Some(format!("via {codec}")),
                Duration::from_secs(120),
                Duration::from_secs(20),
            )
            .await
            .unwrap();
            assert_eq!(found.expect(codec)["payload"], body, "{codec}");
        }
        // nothing left on the sandbox
        use rdkafka::admin::{AdminClient, AdminOptions};
        let admin: AdminClient<rdkafka::client::DefaultClientContext> =
            base_config(&cfg).unwrap().create().unwrap();
        let gone = admin
            .delete_topics(&[&topic], &AdminOptions::new())
            .await
            .unwrap();
        assert!(
            gone.iter().all(|r| r.is_ok()),
            "the topic was left behind: {gone:?}"
        );
    }
}
