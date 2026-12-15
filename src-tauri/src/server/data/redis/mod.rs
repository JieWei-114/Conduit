pub mod connection;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::{
    extract::Query,
    response::sse::{Event, Sse},
    routing::{get, post},
    Json, Router,
};
use futures_util::stream::Stream;
use redis::{AsyncCommands, Value as RedisValue};

use self::connection::shown;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::StreamExt;

use self::connection::{normalize, Conn, Failure, ScanLimits, CONNECT_TIMEOUT};
use crate::server::ai::mask::MASK;
use crate::server::attempt::{redact_url, Attempt, Reply};

const ELEM_MAX: isize = 500;

pub fn routes() -> Router {
    Router::new()
        .route("/ping", post(ping))
        .route("/scan", post(scan))
        .route("/get", post(get_key))
        .route("/set", post(set))
        .route("/del", post(del))
        .route("/expire", post(expire))
        .route("/cmd", post(cmd))
        .route("/children", post(children))
        .route("/info", post(info))
        .route("/export", post(export))
        .route("/cmd-batch", post(cmd_batch))
        .route("/cmd-cancel", post(cmd_cancel))
        .route("/publish", post(publish))
        .route("/subscribe", get(subscribe).post(subscribe_start))
}

/// One server or a cluster, whichever `raw` points at.
async fn conn(raw: &str) -> Result<Conn, Failure> {
    connection::connect(raw).await
}

/// An operation on its way, for the record: `what` with `args`, against `url`'s server with
/// the password masked.
fn begin(url: &str, what: &str, args: Value) -> Attempt {
    let bytes = args.to_string().len();
    Attempt::start(
        what,
        &redact_url(&normalize(url)),
        HashMap::new(),
        args,
        bytes,
    )
}

/// A success: `body` with `ok`, the time taken and the record, whose response is `reply`.
/// Redis has no status code; the record's `status` is 0.
fn done(a: &Attempt, reply: Value, mut body: Value) -> Json<Value> {
    let bytes = reply.to_string().len();
    let log = a.succeeded(Reply {
        status: 0,
        headers: &HashMap::new(),
        trailers: None,
        body: reply,
        bytes,
    });
    body["ok"] = json!(true);
    body["durationMs"] = log["durationMs"].clone();
    body["log"] = log;
    Json(body)
}

/// A failure as `{ ok: false, stage, error, detail, durationMs, log }`.
async fn fail(a: &Attempt, f: Failure) -> Json<Value> {
    let (error, log) = record_failure(a, f).await;
    Json(json!({
        "ok": false,
        "stage": error["stage"],
        "error": error["message"],
        "detail": error,
        "durationMs": log["durationMs"],
        "log": log,
    }))
}

/// `(error, log)` for `f`: a network failure is probed, a refused input was never sent, and an
/// error reply came from a server that was reached, so it gets hints instead of a probe.
async fn record_failure(a: &Attempt, f: Failure) -> (Value, Value) {
    let connect_ms = CONNECT_TIMEOUT.as_millis() as u64;
    match f {
        Failure::Invalid(chain) => a.not_sent("request", &chain.join(": ")),
        Failure::Network(chain) => a.failed_with("network", chain, false, connect_ms).await,
        Failure::TimedOut(chain) => a.failed_with("network", chain, true, connect_ms).await,
        Failure::Reply(chain) => {
            let error = reply_error(&chain);
            let mut log = a.succeeded(Reply {
                status: 0,
                headers: &HashMap::new(),
                trailers: None,
                body: error["message"].clone(),
                bytes: 0,
            });
            log["error"] = error.clone();
            (error, log)
        }
    }
}

/// An error the server replied with, in the shape of an attempt error. The message says a refused
/// password in words; the chain keeps what the client and the server said exactly.
fn reply_error(chain: &[String]) -> Value {
    json!({
        "stage": "reply",
        "kind": "reply",
        "message": readable(chain),
        "chain": chain,
        "hints": reply_hints(chain),
        "probe": Value::Null,
    })
}

/// `chain` as one line, with a refused password said in words: the client's own wording
/// ("Password authentication failed- AuthenticationFailed") reads like a crash.
fn readable(chain: &[String]) -> String {
    let all = chain.join(" | ");
    let auth = |c: &str| {
        c.contains("AuthenticationFailed")
            || c.contains(connection::AUTH_REFUSED)
            || c.contains("WRONGPASS")
            || c.contains("invalid username-password")
            || c.contains("invalid password")
            || c.contains("without any password configured")
    };
    if !auth(&all) {
        return chain.join(": ");
    }
    let said = if all.contains("without any password configured") {
        "Authentication failed: this server has no password set, so none should be sent (clear Password)"
    } else {
        "Authentication failed: the server did not accept the password (or the username and password)"
    };
    // what was being done (outer layers) stays in front; the client's own wording goes
    let mut out: Vec<&str> = chain
        .iter()
        .take_while(|c| !auth(c))
        .map(String::as_str)
        .collect();
    out.push(said);
    out.join(": ")
}

/// Plain hints for the error replies people run into most.
fn reply_hints(chain: &[String]) -> Vec<String> {
    let all = chain.join(" | ");
    let has = |w: &str| all.contains(w);
    let mut out = Vec::new();
    if has("NOAUTH") {
        out.push("The server wants a password: fill in Password (and a user, as user:password in the host, if it uses ACLs).".into());
    }
    if has("WRONGPASS")
        || has("invalid password")
        || has("invalid username-password")
        || has("AuthenticationFailed")
        || has(connection::AUTH_REFUSED)
    {
        out.push("Check Password, and Username if the server has ACL users; a Host given as a URL carries its own.".into());
    }
    if has("WRONGTYPE") {
        out.push(
            "The key holds a different type of value than this command works on: TYPE shows which."
                .into(),
        );
    }
    if has("unknown command") {
        out.push("This server does not know the command: a newer command on an older server, or one disabled or renamed in its config.".into());
    }
    if has("MOVED") || has("ASK ") || has("CROSSSLOT") {
        out.push("The key lives on another cluster node, or the keys are on different nodes: the cluster's nodes may not be reachable from here.".into());
    }
    if has("NOPERM") {
        out.push("The user lacks the ACL permission for this command or key.".into());
    }
    if has("LOADING") {
        out.push("The server is still loading its data set: try again shortly.".into());
    }
    out
}

/// A reply as JSON, for the console: text as it is, bytes that are not text escaped the way
/// `redis-cli` writes them.
fn resp_to_json(v: &RedisValue) -> Value {
    resp_shown(v, &mut false)
}

/// [`resp_to_json`], setting `binary` when any part is not text.
fn resp_shown(v: &RedisValue, binary: &mut bool) -> Value {
    match v {
        RedisValue::Nil => Value::Null,
        RedisValue::Int(i) => json!(i),
        RedisValue::BulkString(b) => Value::String(shown(b.clone(), binary)),
        RedisValue::SimpleString(s) => Value::String(s.clone()),
        RedisValue::Okay => Value::String("OK".into()),
        RedisValue::Double(d) => json!(d),
        RedisValue::Boolean(b) => json!(b),
        RedisValue::BigNumber(n) => Value::String(n.to_string()),
        RedisValue::Array(a) | RedisValue::Set(a) => {
            Value::Array(a.iter().map(|x| resp_shown(x, binary)).collect())
        }
        RedisValue::Map(m) => {
            let mut out = Vec::new();
            for (k, val) in m {
                out.push(resp_shown(k, binary));
                out.push(resp_shown(val, binary));
            }
            Value::Array(out)
        }
        RedisValue::VerbatimString { text, .. } => Value::String(text.clone()),
        RedisValue::Attribute { data, .. } => resp_shown(data, binary),
        RedisValue::Push { kind, data } => {
            let mut out = vec![Value::String(format!("{:?}", kind))];
            out.extend(data.iter().map(|x| resp_shown(x, binary)));
            Value::Array(out)
        }
        RedisValue::ServerError(e) => Value::String(format!("{:?}", e)),
    }
}

/// `XRANGE` entries as `{ id, fields: [[field, value], …] }`, setting `binary` when a field or
/// value is not text.
fn stream_entries(raw: &RedisValue, binary: &mut bool) -> Vec<Value> {
    let RedisValue::Array(entries) = raw else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|e| {
            let RedisValue::Array(parts) = e else {
                return None;
            };
            let id = resp_shown(parts.first()?, binary);
            let flat = parts
                .get(1)
                .map(|x| resp_shown(x, binary))
                .unwrap_or(Value::Null);
            let fields: Vec<Value> = flat
                .as_array()
                .map(|a| {
                    a.chunks(2)
                        .map(|p| json!([p[0], p.get(1).cloned().unwrap_or(Value::Null)]))
                        .collect()
                })
                .unwrap_or_default();
            Some(json!({ "id": id, "fields": fields }))
        })
        .collect()
}

/// Command arguments as strings: JSON numbers and booleans as written, null as empty.
fn arg_strings(args: &[Value]) -> Vec<String> {
    args.iter()
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .collect()
}

#[derive(Deserialize)]
struct PingReq {
    url: Option<String>,
}

async fn ping(Json(b): Json<PingReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let a = begin(&url, "PING", json!(["PING"]));
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    match redis::cmd("PING").query_async::<String>(&mut c).await {
        Ok(pong) => done(
            &a,
            json!(pong),
            json!({
                "pong": pong,
                "cluster": !c.masters().is_empty(),
                "masters": c.masters().len(),
                "note": c.note(),
            }),
        ),
        Err(e) => fail(&a, e.into()).await,
    }
}

/// What `TYPE` says about `key`, or why it could not say: an ACL that denies the key, or a
/// cluster key on a node that cannot be reached, is not the same as a key that does not exist.
async fn key_type(c: &mut Conn, key: &[u8]) -> Result<String, String> {
    redis::cmd("TYPE")
        .arg(key)
        .query_async::<String>(c)
        .await
        .map_err(|e| Failure::from(e).context("TYPE").message())
}

/// Requests in flight at once on one connection when every listed key is asked about: they go
/// out together, so a level of 5,000 keys takes a few round trips, not 5,000.
const IN_FLIGHT: usize = 256;

/// [`key_type`] for each of `keys`, in order, asked all at once on clones of `c`.
async fn key_types(c: &Conn, keys: &[Vec<u8>]) -> Vec<Result<String, String>> {
    // owned keys and connections: each request is a future of its own, borrowing nothing
    let asked = futures_util::stream::iter(keys.iter().cloned().map(|k| {
        let mut c = c.clone();
        async move { key_type(&mut c, &k).await }
    }));
    futures_util::StreamExt::collect(futures_util::StreamExt::buffered(asked, IN_FLIGHT)).await
}

/// `entry` with `type` set, or with `type: null` and the `error` that kept it unknown.
fn put_type(entry: &mut Value, t: Result<String, String>) {
    match t {
        Ok(t) => entry["type"] = json!(t),
        Err(why) => {
            entry["type"] = Value::Null;
            entry["error"] = json!(why);
        }
    }
}

/// A key name for the panel: `key` as it is shown, plus `keyHex`, its exact bytes, when it is
/// not text. The shown form is escaped (`\xff`) and could equal a real text key's name, so the
/// panel sends `keyHex` back to address such a key.
fn key_entry(name: &[u8]) -> Value {
    let mut binary = false;
    let key = connection::shown(name.to_vec(), &mut binary);
    if binary {
        json!({ "key": key, "keyHex": hex::encode(name) })
    } else {
        json!({ "key": key })
    }
}

/// The bytes a request names: `key_hex` when given (a name that is not text), else `key`.
fn key_bytes(key: &str, key_hex: Option<&str>) -> Result<Vec<u8>, Failure> {
    match key_hex {
        Some(h) => hex::decode(h).map_err(|_| Failure::Invalid(vec!["keyHex is not hex".into()])),
        None => Ok(key.as_bytes().to_vec()),
    }
}

/// `p` with the characters `SCAN MATCH` treats as a pattern escaped, so it matches only itself.
fn glob_escape(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    for ch in p.chars() {
        if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn has_glob(p: &str) -> bool {
    p.contains('*') || p.contains('?') || p.contains('[') || p.contains(']')
}

#[derive(Deserialize)]
struct ScanReq {
    url: Option<String>,
    #[serde(default)]
    r#match: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
}

async fn scan(Json(b): Json<ScanReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let pat = b
        .r#match
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "*".into());
    let cursor = b.cursor.unwrap_or_else(|| "0".into());
    let a = begin(&url, "SCAN", json!({ "match": pat, "cursor": cursor }));
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };

    if !has_glob(&pat) {
        let t: String = match redis::cmd("TYPE").arg(&pat).query_async(&mut c).await {
            Ok(t) => t,
            Err(e) => return fail(&a, e.into()).await,
        };
        let keys = if t == "none" {
            vec![]
        } else {
            vec![json!({ "key": pat, "type": t })]
        };
        return done(
            &a,
            json!({ "keys": keys.len() }),
            json!({ "cursor": "0", "keys": keys }),
        );
    }

    let limits = ScanLimits {
        count: 300,
        want: 200,
        max_calls: 60,
    };
    let (cur, found) = match connection::scan(&mut c, &pat, &cursor, &limits).await {
        Ok(page) => (page.cursor, page.keys),
        Err(f) => return fail(&a, f).await,
    };

    let mut keys = Vec::with_capacity(found.len());
    for (k, t) in found.iter().zip(key_types(&c, &found).await) {
        let mut entry = key_entry(k);
        put_type(&mut entry, t);
        keys.push(entry);
    }

    done(
        &a,
        json!({ "keys": keys.len(), "cursor": cur }),
        json!({ "cursor": cur, "keys": keys }),
    )
}

/// A page of `key`'s value, its element count, the cursor for the next page, and whether any
/// of it is not text (shown escaped, see `connection::shown`). Values are read as bytes, so a
/// binary value opens rather than failing.
async fn read_value(
    c: &mut Conn,
    key: &[u8],
    ty: &str,
    cursor: Option<&str>,
) -> Result<(Value, i64, Value, bool), Failure> {
    let mut binary = false;
    let (value, total, next) = read_value_shown(c, key, ty, cursor, &mut binary).await?;
    Ok((value, total, next, binary))
}

async fn read_value_shown(
    c: &mut Conn,
    key: &[u8],
    ty: &str,
    cursor: Option<&str>,
    binary: &mut bool,
) -> Result<(Value, i64, Value), Failure> {
    let mut text = |b: Vec<u8>| shown(b, binary);
    match ty {
        "string" => {
            let v: Option<Vec<u8>> = c.get(key).await?;
            Ok((json!(v.map(&mut text)), 1, Value::Null))
        }
        "hash" => {
            let total: i64 = c.hlen(key).await?;
            let mut pairs: Vec<Value> = Vec::new();
            let mut cur = cursor.unwrap_or("0").to_string();
            loop {
                let (next, flat): (String, Vec<Vec<u8>>) = redis::cmd("HSCAN")
                    .arg(key)
                    .arg(&cur)
                    .arg("COUNT")
                    .arg(200)
                    .query_async(c)
                    .await?;
                let flat: Vec<String> = flat.into_iter().map(&mut text).collect();
                let mut i = 0;
                while i + 1 < flat.len() {
                    pairs.push(json!([flat[i], flat[i + 1]]));
                    i += 2;
                }
                cur = next;
                if cur == "0" || pairs.len() >= ELEM_MAX as usize {
                    break;
                }
            }
            let nc = if cur != "0" { json!(cur) } else { Value::Null };
            Ok((Value::Array(pairs), total, nc))
        }
        "zset" => {
            let total: i64 = c.zcard(key).await?;
            let off: isize = cursor.and_then(|s| s.parse().ok()).unwrap_or(0);
            // WITHSCORES answers member, score, member, score…: rows are [member, score]
            let flat: Vec<Vec<u8>> = redis::cmd("ZRANGE")
                .arg(key)
                .arg(off)
                .arg(off + ELEM_MAX - 1)
                .arg("WITHSCORES")
                .query_async(c)
                .await?;
            let flat: Vec<String> = flat.into_iter().map(&mut text).collect();
            let mut page: Vec<Value> = Vec::new();
            let mut i = 0;
            while i + 1 < flat.len() {
                page.push(json!([flat[i], flat[i + 1]]));
                i += 2;
            }
            let consumed = off + page.len() as isize;
            let nc = if (consumed as i64) < total {
                json!(consumed.to_string())
            } else {
                Value::Null
            };
            Ok((Value::Array(page), total, nc))
        }
        "list" => {
            let total: i64 = c.llen(key).await?;
            let off: isize = cursor.and_then(|s| s.parse().ok()).unwrap_or(0);
            let page: Vec<Vec<u8>> = c.lrange(key, off, off + ELEM_MAX - 1).await?;
            let page: Vec<String> = page.into_iter().map(&mut text).collect();
            let consumed = off + page.len() as isize;
            let nc = if (consumed as i64) < total {
                json!(consumed.to_string())
            } else {
                Value::Null
            };
            Ok((json!(page), total, nc))
        }
        "set" => {
            let total: i64 = c.scard(key).await?;
            let mut members: Vec<String> = Vec::new();
            let mut cur = cursor.unwrap_or("0").to_string();
            loop {
                let (next, batch): (String, Vec<Vec<u8>>) = redis::cmd("SSCAN")
                    .arg(key)
                    .arg(&cur)
                    .arg("COUNT")
                    .arg(200)
                    .query_async(c)
                    .await?;
                members.extend(batch.into_iter().map(&mut text));
                cur = next;
                if cur == "0" || members.len() >= ELEM_MAX as usize {
                    break;
                }
            }
            let nc = if cur != "0" { json!(cur) } else { Value::Null };
            Ok((json!(members), total, nc))
        }
        "stream" => {
            let total: i64 = c.xlen(key).await?;
            let start = match cursor {
                Some(id) if !id.is_empty() => format!("({}", id),
                _ => "-".to_string(),
            };
            let raw: RedisValue = redis::cmd("XRANGE")
                .arg(key)
                .arg(&start)
                .arg("+")
                .arg("COUNT")
                .arg(ELEM_MAX)
                .query_async(c)
                .await?;
            let page = stream_entries(&raw, binary);
            let nc = if page.len() == ELEM_MAX as usize {
                page.last().map(|e| e["id"].clone()).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            Ok((Value::Array(page), total, nc))
        }
        _ => Ok((Value::Null, 0, Value::Null)),
    }
}

#[derive(Deserialize)]
struct GetReq {
    url: Option<String>,
    key: Option<String>,
    #[serde(default, rename = "keyHex")]
    key_hex: Option<String>,
    #[serde(default)]
    cursor: Option<String>,
}

async fn get_key(Json(b): Json<GetReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let key = b.key.unwrap_or_default();
    let a = begin(&url, "READ KEY", json!({ "key": key, "cursor": b.cursor }));
    let kb = match key_bytes(&key, b.key_hex.as_deref()) {
        Ok(k) => k,
        Err(f) => return fail(&a, f).await,
    };
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    let ty: String = match redis::cmd("TYPE").arg(&kb).query_async(&mut c).await {
        Ok(t) => t,
        Err(e) => return fail(&a, Failure::from(e).context("TYPE")).await,
    };
    if ty == "none" {
        // not an error: the caller may browse it as a prefix instead
        let mut out = done(
            &a,
            json!("none"),
            json!({
                "missing": true,
                "error": if key.contains("\\x") && b.key_hex.is_none() {
                    "key does not exist; if this name came from the key list, it is not text (shown escaped, as redis-cli writes it): open it from the list instead of by name"
                } else {
                    "key does not exist"
                }
            }),
        );
        out.0["ok"] = json!(false);
        return out;
    }
    let ttl: i64 = match redis::cmd("TTL").arg(&kb).query_async(&mut c).await {
        Ok(t) => t,
        Err(e) => return fail(&a, Failure::from(e).context("TTL")).await,
    };
    match read_value(&mut c, &kb, &ty, b.cursor.as_deref()).await {
        Ok((value, total, next_cursor, binary)) => {
            let view = json!({
                "key": key,
                "keyHex": b.key_hex,
                "type": ty,
                "ttl": ttl,
                "value": value,
                "total": total,
                "nextCursor": next_cursor,
                "binary": binary
            });
            done(&a, view.clone(), json!({ "view": view }))
        }
        Err(f) => fail(&a, f).await,
    }
}

#[derive(Deserialize)]
struct SetReq {
    url: Option<String>,
    key: Option<String>,
    #[serde(default, rename = "keyHex")]
    key_hex: Option<String>,
    r#type: Option<String>,
    value: Option<Value>,
    field: Option<String>,
    member: Option<String>,
    score: Option<Value>,
    #[serde(default)]
    left: bool,
    ttl: Option<Value>,
    /// a stream entry's id (`*` or none: the server picks one) and its field/value pairs
    id: Option<String>,
    #[serde(default)]
    fields: Vec<(String, String)>,
}

fn as_str(v: &Option<Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

async fn set(Json(b): Json<SetReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let key = b.key.unwrap_or_default();
    let ty = b.r#type.clone().unwrap_or_default();
    let a = begin(&url, "SET VALUE", json!({ "key": key, "type": ty }));
    let kb = match key_bytes(&key, b.key_hex.as_deref()) {
        Ok(k) => k,
        Err(f) => return fail(&a, f).await,
    };
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };

    // a string written over keeps its expiry: a plain SET would make a session key permanent
    let mut ttl_kept = false;
    // the id the server gave a stream entry
    let mut added_id: Option<String> = None;
    let res: Result<(), Failure> = async {
        match ty.as_str() {
            "string" => {
                ttl_kept = set_keep_ttl(&mut c, &kb, &as_str(&b.value)).await?;
            }
            "hash" => {
                let _: () = c
                    .hset(&kb, b.field.clone().unwrap_or_default(), as_str(&b.value))
                    .await?;
            }
            "zset" => {
                let _: () = redis::cmd("ZADD")
                    .arg(&kb)
                    .arg(as_str(&b.score))
                    .arg(b.member.clone().unwrap_or_default())
                    .query_async(&mut c)
                    .await?;
            }
            "list" => {
                let cmd = if b.left { "LPUSH" } else { "RPUSH" };
                let _: () = redis::cmd(cmd)
                    .arg(&kb)
                    .arg(as_str(&b.value))
                    .query_async(&mut c)
                    .await?;
            }
            "set" => {
                let _: () = c.sadd(&kb, b.member.clone().unwrap_or_default()).await?;
            }
            "stream" => {
                if b.fields.is_empty() {
                    return Err(Failure::invalid(
                        "a stream entry needs at least one field and value",
                    ));
                }
                if b.fields.iter().any(|(f, _)| f.is_empty()) {
                    return Err(Failure::invalid(
                        "every field of a stream entry needs a name",
                    ));
                }
                let id =
                    b.id.as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("*");
                let mut cmd = redis::cmd("XADD");
                cmd.arg(&kb).arg(id);
                for (f, v) in &b.fields {
                    cmd.arg(f).arg(v);
                }
                added_id = Some(cmd.query_async(&mut c).await?);
            }
            _ => return Err(Failure::Invalid(vec![format!("unsupported type {}", ty)])),
        }
        Ok(())
    }
    .await;

    if let Err(f) = res {
        return fail(&a, f).await;
    }

    let ttl = b.ttl.as_ref().and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    });
    if let Some(t) = ttl {
        if t > 0 {
            if let Err(e) = c.expire::<_, i64>(&kb, t).await {
                return fail(&a, Failure::from(e).context("EXPIRE")).await;
            }
        }
    }

    match added_id {
        Some(id) => done(&a, json!(id), json!({ "ttlKept": ttl_kept, "id": id })),
        None => done(&a, json!("OK"), json!({ "ttlKept": ttl_kept })),
    }
}

/// `SET key value` keeping the key's expiry, if it has one: `KEEPTTL` on Redis 6 and later; on an
/// older server, which does not know it, the expiry read first and put back. Whether one was kept.
async fn set_keep_ttl(c: &mut Conn, key: &[u8], value: &str) -> Result<bool, Failure> {
    let pttl: i64 = redis::cmd("PTTL").arg(key).query_async(&mut *c).await?;
    let keep = redis::cmd("SET")
        .arg(key)
        .arg(value)
        .arg("KEEPTTL")
        .query_async::<()>(&mut *c)
        .await;
    match keep {
        Ok(()) => Ok(pttl > 0),
        Err(e) if e.to_string().to_ascii_lowercase().contains("syntax error") => {
            let _: () = redis::cmd("SET")
                .arg(key)
                .arg(value)
                .query_async(&mut *c)
                .await?;
            if pttl > 0 {
                let _: i64 = redis::cmd("PEXPIRE")
                    .arg(key)
                    .arg(pttl)
                    .query_async(&mut *c)
                    .await?;
            }
            Ok(pttl > 0)
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct DelReq {
    url: Option<String>,
    key: Option<String>,
    #[serde(default, rename = "keyHex")]
    key_hex: Option<String>,
    r#type: Option<String>,
    member: Option<String>,
}

async fn del(Json(b): Json<DelReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let key = b.key.unwrap_or_default();
    let a = begin(
        &url,
        "DELETE",
        json!({ "key": key, "type": b.r#type, "member": b.member }),
    );
    let kb = match key_bytes(&key, b.key_hex.as_deref()) {
        Ok(k) => k,
        Err(f) => return fail(&a, f).await,
    };
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };

    // how many were removed: 0 means the member (or key) was not there
    let res: Result<i64, Failure> = async {
        Ok(match (b.member.as_deref(), b.r#type.as_deref()) {
            (Some(m), Some("hash")) => c.hdel(&kb, m).await?,
            (Some(m), Some("zset")) => c.zrem(&kb, m).await?,
            (Some(m), Some("set")) => c.srem(&kb, m).await?,
            (Some(m), Some("list")) => {
                redis::cmd("LREM")
                    .arg(&kb)
                    .arg(1)
                    .arg(m)
                    .query_async(&mut c)
                    .await?
            }
            // a stream entry goes by its id
            (Some(id), Some("stream")) => {
                redis::cmd("XDEL")
                    .arg(&kb)
                    .arg(id)
                    .query_async(&mut c)
                    .await?
            }
            _ => c.del(&kb).await?,
        })
    }
    .await;

    match res {
        Ok(n) => done(&a, json!(n), json!({ "removed": n })),
        Err(f) => fail(&a, f).await,
    }
}

#[derive(Deserialize)]
struct ExpireReq {
    url: Option<String>,
    key: Option<String>,
    #[serde(default, rename = "keyHex")]
    key_hex: Option<String>,
    ttl: Option<Value>,
}

async fn expire(Json(b): Json<ExpireReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let key = b.key.unwrap_or_default();
    let a = begin(&url, "EXPIRE", json!({ "key": key, "ttl": b.ttl }));
    let kb = match key_bytes(&key, b.key_hex.as_deref()) {
        Ok(k) => k,
        Err(f) => return fail(&a, f).await,
    };
    // a TTL that is not a whole number must never reach EXPIRE as 0, which deletes the key
    let ttl = match parse_ttl(b.ttl.as_ref()) {
        Ok(t) => t,
        Err(why) => {
            let (error, log) = a.not_sent("request", why);
            return Json(
                json!({ "ok": false, "stage": "request", "error": why, "detail": error, "durationMs": 0, "log": log }),
            );
        }
    };
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    let res = if ttl < 0 {
        redis::cmd("PERSIST")
            .arg(&kb)
            .query_async::<i64>(&mut c)
            .await
    } else {
        redis::cmd("EXPIRE")
            .arg(&kb)
            .arg(ttl)
            .query_async::<i64>(&mut c)
            .await
    };
    match res {
        // 0: no such key, or (PERSIST) a key that had no expiry
        Ok(n) => done(&a, json!(n), json!({ "applied": n })),
        Err(e) => fail(&a, e.into()).await,
    }
}

/// A TTL in whole seconds from the panel: a positive number sets the expiry, `-1` removes it.
/// Anything else (missing, `1h`, `1.5`, `0`) is refused: `EXPIRE key 0` deletes the key, and a
/// typo must not do that.
fn parse_ttl(v: Option<&Value>) -> Result<i64, &'static str> {
    let n = v
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .ok_or("TTL must be a whole number of seconds (or -1 to remove the expiry)")?;
    match n {
        0 => Err("A TTL of 0 would delete the key; use Delete to remove it"),
        n if n < -1 => Err("TTL must be a positive number of seconds, or -1 to remove the expiry"),
        n => Ok(n),
    }
}

#[derive(Deserialize)]
struct CmdReq {
    url: Option<String>,
    args: Option<Vec<Value>>,
}

/// Commands that only read, for the AI assistant: a key's value, type and expiry, a bounded
/// scan, and the server's own description. Anything that writes, blocks, runs a script,
/// subscribes or reconfigures is not here; nor is PFCOUNT, which writes the count it caches
/// back into the key.
const READ_COMMANDS: [&str; 52] = [
    "get",
    "mget",
    "strlen",
    "getrange",
    "exists",
    "type",
    "ttl",
    "pttl",
    "expiretime",
    "hget",
    "hmget",
    "hgetall",
    "hkeys",
    "hvals",
    "hlen",
    "hexists",
    "hstrlen",
    "hscan",
    "lrange",
    "llen",
    "lindex",
    "smembers",
    "scard",
    "sismember",
    "smismember",
    "sscan",
    "zrange",
    "zrangebyscore",
    "zrevrange",
    "zrevrangebyscore",
    "zrangebylex",
    "zrevrangebylex",
    "zscore",
    "zmscore",
    "zcard",
    "zcount",
    "zrank",
    "zrevrank",
    "zscan",
    "xrange",
    "xrevrange",
    "xlen",
    "xinfo",
    "xpending",
    "scan",
    "dbsize",
    "info",
    "bitcount",
    "object",
    "lpos",
    "srandmember",
    "hrandfield",
];

/// The most elements one read for the assistant may bring back.
const READ_ELEMENTS_MAX: i64 = 1000;
/// The largest single value a read for the assistant fetches whole: Redis holds strings of up
/// to 512 MB, and only the first 64 KB would reach the assistant anyway.
const READ_VALUE_MAX: i64 = 1024 * 1024;

/// `args` as they may run for the assistant: a scan's COUNT capped, and a read of a whole
/// collection, or a range of one, refused when it would bring back more than
/// [`READ_ELEMENTS_MAX`] elements (which would hold up Redis and fill memory before the answer
/// is cut). Why not, otherwise.
async fn bounded(c: &mut Conn, mut args: Vec<String>) -> Result<Vec<String>, String> {
    // for the sizes asked all at once (MGET, HMGET); `c` itself goes to the one-at-a-time ones
    let shared = c.clone();
    let name = args[0].to_lowercase();
    let key = args.get(1).cloned().unwrap_or_default();
    // HSTRLEN takes the field as well
    let field = args.get(2).cloned().unwrap_or_default();
    let size = |cmd: &'static str| {
        let key = key.clone();
        let field = field.clone();
        async move {
            let mut q = redis::cmd(cmd);
            q.arg(&key);
            if cmd == "HSTRLEN" {
                q.arg(&field);
            }
            q.query_async::<i64>(&mut *c)
                .await
                .map_err(|e| Failure::from(e).context(cmd).message())
        }
    };
    let too_many = |n: i64, hint: &str| {
        format!(
            "{} would bring back {n} elements, more than {READ_ELEMENTS_MAX}; {hint}",
            name.to_uppercase()
        )
    };
    // the elements an index range covers in a collection of `len`
    let span = |len: i64, start: &str, stop: &str| -> i64 {
        let at = |i: i64| if i < 0 { (len + i).max(0) } else { i.min(len) };
        match (start.parse::<i64>(), stop.parse::<i64>()) {
            (Ok(a), Ok(b)) => (at(b).min(len - 1) - at(a) + 1).max(0),
            _ => len,
        }
    };
    let options = |from: usize, with_values: &[(&str, usize)]| options(&args, from, with_values);
    // a count Redis reads as "no limit" (negative) or cannot read counts as everything
    let count_at = |i: usize, len: i64| -> i64 {
        match args.get(i).and_then(|v| v.parse::<i64>().ok()) {
            Some(n) if n >= 0 => n.min(len),
            _ => len,
        }
    };
    let sub = args
        .get(1)
        .map(|a| a.to_ascii_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "scan" | "hscan" | "sscan" | "zscan" => clamp_scan_counts(&mut args),
        // what is known about a key, not its value
        "object"
            if !matches!(
                sub.as_str(),
                "encoding" | "idletime" | "freq" | "refcount" | "help"
            ) =>
        {
            return Err("OBJECT reads only with ENCODING, IDLETIME, FREQ or REFCOUNT".into());
        }
        "xinfo" => {
            if !matches!(sub.as_str(), "stream" | "groups" | "consumers" | "help") {
                return Err("XINFO reads with STREAM, GROUPS or CONSUMERS".into());
            }
            // FULL lists entries and pending ones: COUNT (default 10) bounds them, 0 means all
            let full = args.iter().skip(3).any(|a| a.eq_ignore_ascii_case("full"));
            let count = options(3, &[("count", 1)])
                .iter()
                .rev()
                .find(|(o, _)| o == "count")
                .and_then(|(_, at)| args.get(*at).and_then(|v| v.parse::<i64>().ok()));
            if full && matches!(count, Some(n) if n <= 0 || n > READ_ELEMENTS_MAX) {
                return Err(format!("XINFO STREAM … FULL with COUNT 0 or more than {READ_ELEMENTS_MAX} lists every entry; give COUNT 100"));
            }
        }
        // the extended form: key group [IDLE ms] start end count [consumer]
        "xpending" if args.len() > 3 => {
            let at = if args.get(3).is_some_and(|a| a.eq_ignore_ascii_case("idle")) {
                7
            } else {
                5
            };
            match args.get(at).and_then(|v| v.parse::<i64>().ok()) {
                Some(n) if (0..=READ_ELEMENTS_MAX).contains(&n) => {}
                _ => {
                    return Err(format!(
                    "XPENDING lists at most {READ_ELEMENTS_MAX} entries: give a count up to that"
                ))
                }
            }
        }
        "lpos" => {
            // COUNT 0 is every match; MAXLEN bounds how far it looks, not what comes back
            let count = options(3, &[("rank", 1), ("count", 1), ("maxlen", 1)])
                .iter()
                .rev()
                .find(|(o, _)| o == "count")
                .map(|(_, at)| args.get(*at).and_then(|v| v.parse::<i64>().ok()));
            if let Some(c) = count {
                let n = match c {
                    Some(n) if n > 0 => n,
                    _ => size("LLEN").await?,
                };
                if n > READ_ELEMENTS_MAX {
                    return Err(too_many(n, "give COUNT 100"));
                }
            }
        }
        "srandmember" | "hrandfield" => {
            // a negative count may repeat elements: its size is what comes back either way
            if let Some(n) = args.get(2).and_then(|v| v.parse::<i64>().ok()) {
                if n.unsigned_abs() > READ_ELEMENTS_MAX as u64 {
                    return Err(too_many(n.abs(), "ask for fewer"));
                }
            }
        }
        "getrange" => {
            let len = size("STRLEN").await?;
            let n = span(
                len,
                args.get(2).map_or("0", |s| s),
                args.get(3).map_or("-1", |s| s),
            );
            if n > READ_VALUE_MAX {
                return Err(format!(
                    "GETRANGE would bring back {n} bytes, more than {READ_VALUE_MAX}; read a part of it, e.g. GETRANGE key 0 65535"
                ));
            }
        }
        "mget" | "hmget" => {
            if args.len() as i64 - 1 > READ_ELEMENTS_MAX {
                return Err(format!(
                    "{} of more than {READ_ELEMENTS_MAX} values; ask for fewer",
                    name.to_uppercase()
                ));
            }
            // each value's size, asked all at once; a key of another type reads as nothing
            let (cmd, first) = if name == "mget" {
                ("STRLEN", 1)
            } else {
                ("HSTRLEN", 2)
            };
            let sizes = futures_util::stream::iter(args[first..].iter().cloned().map(|item| {
                let mut c = shared.clone();
                let key = key.clone();
                async move {
                    let mut q = redis::cmd(cmd);
                    if cmd == "HSTRLEN" {
                        q.arg(&key);
                    }
                    q.arg(&item);
                    q.query_async::<i64>(&mut c).await.unwrap_or(0)
                }
            }));
            let total: i64 = futures_util::StreamExt::collect::<Vec<i64>>(
                futures_util::StreamExt::buffered(sizes, IN_FLIGHT),
            )
            .await
            .into_iter()
            .sum();
            if total > READ_VALUE_MAX {
                return Err(format!(
                    "{} would bring back {total} bytes, more than {READ_VALUE_MAX}; ask for fewer, or read part of a value with GETRANGE",
                    name.to_uppercase()
                ));
            }
        }
        "get" | "hget" => {
            let n = size(if name == "get" { "STRLEN" } else { "HSTRLEN" }).await?;
            if n > READ_VALUE_MAX {
                return Err(format!(
                    "{} would bring back a value of {n} bytes, more than {READ_VALUE_MAX}; read part of it with GETRANGE key 0 65535",
                    name.to_uppercase()
                ));
            }
        }
        "hgetall" | "hkeys" | "hvals" => {
            let n = size("HLEN").await?;
            if n > READ_ELEMENTS_MAX {
                return Err(too_many(
                    n,
                    "use HSCAN with a COUNT, or HGET the fields you need",
                ));
            }
        }
        "smembers" => {
            let n = size("SCARD").await?;
            if n > READ_ELEMENTS_MAX {
                return Err(too_many(n, "use SSCAN with a COUNT, or SISMEMBER"));
            }
        }
        "lrange" => {
            let len = size("LLEN").await?;
            let n = span(
                len,
                args.get(2).map_or("0", |s| s),
                args.get(3).map_or("-1", |s| s),
            );
            if n > READ_ELEMENTS_MAX {
                return Err(too_many(n, "ask for a smaller range"));
            }
        }
        "zrange" | "zrevrange" | "zrangebyscore" | "zrevrangebyscore" | "zrangebylex"
        | "zrevrangebylex" => {
            let len = size("ZCARD").await?;
            let opts = options(4, &[("limit", 2)]);
            let by_value = name.contains("byscore")
                || name.contains("bylex")
                || opts.iter().any(|(o, _)| o == "byscore" || o == "bylex");
            let limit = opts
                .iter()
                .rev()
                .find(|(o, _)| o == "limit")
                .map(|(_, at)| at + 1);
            let n = if by_value {
                limit.map_or(len, |at| count_at(at, len))
            } else {
                span(
                    len,
                    args.get(2).map_or("0", |s| s),
                    args.get(3).map_or("-1", |s| s),
                )
            };
            if n > READ_ELEMENTS_MAX {
                return Err(too_many(
                    n,
                    "ask for a smaller range, or add LIMIT offset count",
                ));
            }
        }
        "xrange" | "xrevrange" => {
            let len = size("XLEN").await?;
            let n = options(4, &[("count", 1)])
                .iter()
                .rev()
                .find(|(o, _)| o == "count")
                .map_or(len, |(_, at)| count_at(*at, len));
            if n > READ_ELEMENTS_MAX {
                return Err(too_many(n, "add COUNT 100"));
            }
        }
        _ => {}
    }
    Ok(args)
}

/// The options of `args` from index `from`, read word by word with their values as Redis reads
/// them: a key or a pattern named `count` or `limit` is not an option, and when an option comes
/// twice the last one counts. `(option, index of its first value)` for each.
fn options(args: &[String], from: usize, with_values: &[(&str, usize)]) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut i = from;
    while i < args.len() {
        let w = args[i].to_ascii_lowercase();
        let n = with_values
            .iter()
            .find(|(o, _)| *o == w)
            .map_or(0, |(_, n)| *n);
        out.push((w, i + 1));
        i += 1 + n;
    }
    out
}

/// A SCAN-family command with every COUNT cut to 1 ..= [`READ_ELEMENTS_MAX`].
fn clamp_scan_counts(args: &mut [String]) {
    let from = if args[0].eq_ignore_ascii_case("scan") {
        2
    } else {
        3
    };
    let counts: Vec<usize> = options(args, from, &[("match", 1), ("count", 1), ("type", 1)])
        .into_iter()
        .filter(|(o, _)| o == "count")
        .map(|(_, at)| at)
        .collect();
    for at in counts {
        if let Some(v) = args.get_mut(at) {
            let n = v.parse::<i64>().unwrap_or(READ_ELEMENTS_MAX);
            *v = n.clamp(1, READ_ELEMENTS_MAX).to_string();
        }
    }
}

/// How long one read for the assistant may take.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Run `args` when it is a command that only reads, within bounds (see [`bounded`]); why not
/// otherwise.
pub(crate) async fn read_command(url: String, args: Vec<String>) -> Json<Value> {
    let name = args.first().map(|a| a.to_lowercase()).unwrap_or_default();
    if READ_COMMANDS.contains(&name.as_str()) {
        let checked = match conn(&url).await {
            Ok(mut c) => bounded(&mut c, args.clone()).await,
            Err(f) => Err(f.message()),
        };
        let args = match checked {
            Ok(a) => a,
            Err(why) => {
                let a = begin(&url, "COMMAND (read)", json!(logged_args(&args)));
                return fail(&a, Failure::Invalid(vec![why])).await;
            }
        };
        let run = cmd(Json(CmdReq {
            url: Some(url.clone()),
            args: Some(args.iter().cloned().map(Value::String).collect()),
        }));
        return match tokio::time::timeout(READ_TIMEOUT, run).await {
            Ok(out) => out,
            Err(_) => {
                let a = begin(&url, "COMMAND (read)", json!(logged_args(&args)));
                fail(
                    &a,
                    Failure::Invalid(vec![format!(
                        "no answer within {}s",
                        READ_TIMEOUT.as_secs()
                    )]),
                )
                .await
            }
        };
    }
    let a = begin(&url, "COMMAND (read)", json!(logged_args(&args)));
    fail(
        &a,
        Failure::Invalid(vec![format!(
            "{} is not one of the commands that only read: {}",
            name.to_uppercase(),
            READ_COMMANDS.join(", ").to_uppercase()
        )]),
    )
    .await
}

async fn cmd(Json(b): Json<CmdReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let strs = arg_strings(&b.args.unwrap_or_default());
    let a = begin(&url, "COMMAND", json!(logged_args(&strs)));
    if strs.is_empty() {
        return fail(&a, Failure::Invalid(vec!["empty command".into()])).await;
    }
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    let mut command = redis::cmd(&strs[0]);
    for arg in &strs[1..] {
        command.arg(arg);
    }
    match command.query_async::<RedisValue>(&mut c).await {
        Ok(v) => {
            let (reply, cut) = capped_reply(resp_to_json(&v));
            let mut body = json!({ "reply": reply });
            if let Some(bytes) = cut {
                body["cut"] = json!(bytes);
            }
            done(&a, reply, body)
        }
        Err(e) => fail(&a, e.into()).await,
    }
}

/// The most of one reply sent to the window: a `KEYS *` or the GET of a 100 MB string is cut,
/// not sent whole and drawn.
const REPLY_MAX: usize = 1024 * 1024;

/// `reply` within [`REPLY_MAX`] bytes as JSON: a string cut, a list cut to the elements that
/// fit. The size it had in all when it was cut.
fn capped_reply(reply: Value) -> (Value, Option<usize>) {
    let size = reply.to_string().len();
    if size <= REPLY_MAX {
        return (reply, None);
    }
    let cut = match reply {
        Value::String(t) => {
            let mut end = REPLY_MAX.min(t.len());
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            Value::String(t[..end].to_string())
        }
        Value::Array(items) => {
            let mut used = 2;
            let mut kept = Vec::new();
            for it in items {
                used += it.to_string().len() + 1;
                if used > REPLY_MAX {
                    break;
                }
                kept.push(it);
            }
            Value::Array(kept)
        }
        other => Value::String(other.to_string().chars().take(REPLY_MAX / 4).collect()),
    };
    (cut, Some(size))
}

/// How long one command in the Commands tab may wait for its reply.
const CMD_TIMEOUT: Duration = Duration::from_secs(30);

/// Commands the Commands tab does not run: they turn the connection into a feed of pushed
/// messages that never ends, which a list of replies cannot show.
fn feed_only(name: &str) -> Option<&'static str> {
    match name {
        "subscribe" | "psubscribe" | "ssubscribe" | "unsubscribe" | "punsubscribe"
        | "sunsubscribe" => Some(
            "not run here: it turns the connection into a feed of messages; use the Pub / Sub tab",
        ),
        "monitor" => {
            Some("not run here: MONITOR streams every command the server runs, without end")
        }
        "sync" | "psync" => Some("not run here: it starts a replication stream"),
        _ => None,
    }
}

/// Batches the window may still cancel, by the id it gave each.
static BATCHES: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<String, std::sync::Arc<tokio::sync::Notify>>>,
> = once_cell::sync::Lazy::new(Default::default);

fn batches() -> std::sync::MutexGuard<'static, HashMap<String, std::sync::Arc<tokio::sync::Notify>>>
{
    BATCHES.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Deserialize)]
struct CancelReq {
    id: Option<String>,
}

/// Stop the batch the window started with `id`: the command waiting now is dropped with its
/// connection (which unblocks a BLPOP on the server), and the rest are not run.
async fn cmd_cancel(Json(b): Json<CancelReq>) -> Json<Value> {
    let found = b.id.as_deref().and_then(|id| batches().remove(id));
    if let Some(n) = &found {
        n.notify_one();
    }
    Json(json!({ "ok": true, "cancelled": found.is_some() }))
}

#[derive(Deserialize)]
struct ChildrenReq {
    url: Option<String>,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    sep: Option<String>,
}

async fn children(Json(b): Json<ChildrenReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let prefix = b.prefix.unwrap_or_default();
    let sep = b
        .sep
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ":".into());
    let a = begin(
        &url,
        "SCAN (by prefix)",
        json!({ "prefix": prefix, "sep": sep }),
    );
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };

    // the prefix matched literally: `?`, `[` or `*` in it are part of the name, not a pattern
    let pat = format!("{}*", glob_escape(&prefix));
    let limits = ScanLimits {
        count: 1000,
        want: 5000,
        max_calls: 60,
    };
    let (keys, complete) = match connection::scan(&mut c, &pat, "0", &limits).await {
        Ok(page) => (page.keys, page.cursor == "0"),
        Err(f) => return fail(&a, f).await,
    };

    // Known gap: a segment that is not text is shown escaped and cannot be browsed into (the
    // prefix sent back is text); its keys open from the level above, by their exact bytes.
    // Left so because such names are rare and a byte prefix would need its own address.
    struct Seg {
        seg: Vec<u8>,
        has_children: bool,
        is_key: bool,
        count: i64,
    }
    let (pre, sep_b) = (prefix.as_bytes(), sep.as_bytes());
    let mut order: Vec<Vec<u8>> = Vec::new();
    let mut map: HashMap<Vec<u8>, Seg> = HashMap::new();
    for k in &keys {
        let Some(rest) = k.strip_prefix(pre) else {
            continue;
        };
        let (name, is_leaf) = match rest.windows(sep_b.len()).position(|w| w == sep_b) {
            Some(i) => (rest[..i].to_vec(), false),
            None => (rest.to_vec(), true),
        };
        let e = map.entry(name.clone()).or_insert_with(|| {
            order.push(name.clone());
            Seg {
                seg: name,
                has_children: false,
                is_key: false,
                count: 0,
            }
        });
        if is_leaf {
            e.is_key = true;
        } else {
            e.has_children = true;
        }
        e.count += 1;
    }
    // 1, 2, 10, 100 rather than 1, 10, 100, 2: ids in key names are numbers
    order.sort_by(|a, b| natural_cmp(a, b));

    // the type of every segment that is a key, asked all at once
    let typed: Vec<Vec<u8>> = order
        .iter()
        .filter(|n| map[*n].is_key)
        .map(|n| [pre, &map[n].seg[..]].concat())
        .collect();
    let mut types: HashMap<Vec<u8>, Result<String, String>> = typed
        .iter()
        .cloned()
        .zip(key_types(&c, &typed).await)
        .collect();
    let mut children: Vec<Value> = Vec::with_capacity(order.len());
    for name in &order {
        let e = &map[name];
        let full = [pre, &e.seg[..]].concat();
        let shown = key_entry(&full);
        let mut obj = json!({
            "seg": key_entry(&e.seg)["key"],
            "hasChildren": e.has_children,
            "isKey": e.is_key,
            "count": e.count,
            "full": shown["key"],
        });
        if let Some(h) = shown.get("keyHex") {
            obj["fullHex"] = h.clone();
        }
        if let Some(t) = types.remove(&full) {
            put_type(&mut obj, t);
        }
        children.push(obj);
    }

    done(
        &a,
        json!({ "keys": keys.len(), "children": children.len(), "truncated": !complete }),
        json!({
            "prefix": prefix,
            "truncated": !complete,
            "children": children,
        }),
    )
}

/// `a` against `b` the way a person sorts names: a run of digits is compared as the number it is
/// (`user:2` before `user:10`), everything else byte by byte. Equal numbers with more leading zeros
/// come after, so no two different names compare equal.
fn natural_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut i, mut j) = (0, 0);
    let mut zeros = Ordering::Equal;
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let ((ei, da), (ej, db)) = (digit_run(a, i), digit_run(b, j));
            let (ta, tb) = (trim_zeros(da), trim_zeros(db));
            let by_number = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
            if by_number != Ordering::Equal {
                return by_number;
            }
            if zeros == Ordering::Equal {
                zeros = da.len().cmp(&db.len());
            }
            (i, j) = (ei, ej);
        } else if a[i] != b[j] {
            return a[i].cmp(&b[j]);
        } else {
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j)).then(zeros)
}

/// Where the run of digits starting at `from` ends, and the run.
fn digit_run(s: &[u8], from: usize) -> (usize, &[u8]) {
    let end = s[from..]
        .iter()
        .position(|c| !c.is_ascii_digit())
        .map_or(s.len(), |n| from + n);
    (end, &s[from..end])
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|&&c| c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

#[derive(Deserialize)]
struct InfoReq {
    url: Option<String>,
}

async fn info(Json(b): Json<InfoReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let a = begin(&url, "INFO", json!(["INFO"]));
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    let raw: String = match redis::cmd("INFO").query_async(&mut c).await {
        Ok(v) => v,
        Err(e) => return fail(&a, e.into()).await,
    };
    let mut sections = serde_json::Map::new();
    let mut cur = "general".to_string();
    for line in raw.split('\n') {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some(rest) = l.strip_prefix('#') {
            cur = rest.trim().to_lowercase();
            sections
                .entry(cur.clone())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            continue;
        }
        if let Some(i) = l.find(':') {
            if i > 0 {
                let obj = sections
                    .entry(cur.clone())
                    .or_insert_with(|| Value::Object(serde_json::Map::new()));
                if let Value::Object(m) = obj {
                    m.insert(l[..i].to_string(), json!(l[i + 1..].to_string()));
                }
            }
        }
    }
    done(
        &a,
        json!(raw),
        json!({ "sections": Value::Object(sections) }),
    )
}

#[derive(Deserialize)]
struct ExportReq {
    url: Option<String>,
    #[serde(default)]
    r#match: Option<String>,
    #[serde(default)]
    limit: Option<Value>,
}

/// One key for an export: its entry, and what went wrong reading it, if anything. A key that
/// fails keeps whatever was read, and says why in `error`.
async fn export_key(c: &mut Conn, key: &[u8]) -> (Value, Option<String>) {
    let ty: String = match redis::cmd("TYPE").arg(key).query_async(c).await {
        Ok(t) => t,
        Err(e) => {
            let why = Failure::from(e).context("TYPE").message();
            return (json!({ "error": why }), Some(why));
        }
    };
    let mut entry = json!({ "type": ty });
    let mut errors: Vec<String> = Vec::new();
    match redis::cmd("TTL").arg(key).query_async::<i64>(c).await {
        Ok(t) => entry["ttl"] = json!(t),
        Err(e) => errors.push(Failure::from(e).context("TTL").message()),
    }
    match read_value(c, key, &ty, None).await {
        Ok((value, total, _, binary)) => {
            entry["value"] = value;
            entry["total"] = json!(total);
            if binary {
                entry["binary"] = json!(true);
            }
        }
        Err(f) => errors.push(f.context("read value").message()),
    }
    if errors.is_empty() {
        return (entry, None);
    }
    let why = errors.join("; ");
    entry["error"] = json!(why);
    (entry, Some(why))
}

/// Keys an export reads at once: each makes three or more requests of its own.
const EXPORT_IN_FLIGHT: usize = 32;

async fn export(Json(b): Json<ExportReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let pat = b
        .r#match
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "*".into());
    let limit = b
        .limit
        .as_ref()
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .filter(|n| *n > 0)
        .unwrap_or(1000);
    let cap = limit.min(5000) as usize;
    let a = begin(&url, "EXPORT", json!({ "match": pat, "limit": cap }));
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };

    let limits = ScanLimits {
        count: 500,
        want: cap,
        max_calls: 100,
    };
    let (cur, keys) = match connection::scan(&mut c, &pat, "0", &limits).await {
        Ok(page) => (page.cursor, page.keys),
        Err(f) => return fail(&a, f).await,
    };

    let slice = &keys[..keys.len().min(cap)];
    let mut data = serde_json::Map::new();
    let mut failed: Vec<Value> = Vec::new();
    // each key's reads (TYPE, TTL, the value) one after another, many keys at once
    let reads = futures_util::stream::iter(slice.iter().cloned().map(|k| {
        let mut c = c.clone();
        async move { export_key(&mut c, &k).await }
    }));
    let read: Vec<(Value, Option<String>)> = futures_util::StreamExt::collect(
        futures_util::StreamExt::buffered(reads, EXPORT_IN_FLIGHT),
    )
    .await;
    for (k, (mut entry, why)) in slice.iter().zip(read) {
        let named = key_entry(k);
        let name = named["key"].as_str().unwrap_or_default().to_string();
        if let Some(h) = named.get("keyHex") {
            entry["keyHex"] = h.clone();
        }
        if let Some(why) = why {
            failed.push(json!({ "key": name, "error": why }));
        }
        // a name that is not text is shown escaped, and could be spelled like a text key
        if data.contains_key(&name) {
            failed.push(json!({ "key": name, "error": "another exported key is shown with the same name; open it from the key list" }));
            continue;
        }
        data.insert(name, entry);
    }

    let truncated = keys.len() > cap || cur != "0";
    done(
        &a,
        json!({ "count": slice.len(), "truncated": truncated, "failed": failed.len() }),
        json!({
            "count": slice.len(),
            "truncated": truncated,
            "failed": failed,
            "data": Value::Object(data),
        }),
    )
}

#[derive(Deserialize)]
struct CmdBatchReq {
    url: Option<String>,
    argvs: Option<Vec<Vec<Value>>>,
    /// The window's own id for this batch, for `/cmd-cancel`.
    id: Option<String>,
}

async fn cmd_batch(Json(b): Json<CmdBatchReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let argvs = b.argvs.unwrap_or_default();
    let logged: Vec<Vec<String>> = argvs
        .iter()
        .map(|argv| logged_args(&arg_strings(argv)))
        .collect();
    let a = begin(&url, "BATCH", json!(logged));
    // a failure of the whole batch still names its commands, passwords masked, for the history
    let failed_with = |mut out: Json<Value>| {
        out.0["argvs"] = json!(logged);
        out
    };
    if argvs.is_empty() {
        return failed_with(fail(&a, Failure::Invalid(vec!["no commands".into()])).await);
    }
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return failed_with(fail(&a, f).await),
    };
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let id = b.id.filter(|i| !i.is_empty());
    if let Some(id) = &id {
        batches().insert(id.clone(), stop.clone());
    }
    let mut results: Vec<Value> = Vec::with_capacity(argvs.len());
    let mut cancelled = false;
    // why the commands left are not run, once one is
    let mut skip: Option<String> = None;
    for (argv, shown) in argvs.iter().zip(&logged) {
        if let Some(why) = &skip {
            results.push(json!({ "argv": shown, "ok": false, "error": why, "ms": 0 }));
            continue;
        }
        if argv.is_empty() {
            results.push(json!({ "argv": shown, "ok": false, "error": "empty command", "ms": 0 }));
            continue;
        }
        let strs = arg_strings(argv);
        if let Some(why) = feed_only(&strs[0].to_ascii_lowercase()) {
            results.push(json!({ "argv": shown, "ok": false, "error": why, "ms": 0 }));
            continue;
        }
        let mut command = redis::cmd(&strs[0]);
        for arg in &strs[1..] {
            command.arg(arg);
        }
        let t0 = Instant::now();
        let r = tokio::select! {
            r = tokio::time::timeout(CMD_TIMEOUT, command.query_async::<RedisValue>(&mut c)) => Some(r),
            _ = stop.notified() => None,
        };
        let ms = t0.elapsed().as_millis();
        match r {
            Some(Ok(Ok(v))) => {
                let (reply, cut) = capped_reply(resp_to_json(&v));
                let mut row = json!({ "argv": shown, "ok": true, "reply": reply, "ms": ms });
                if let Some(bytes) = cut {
                    row["cut"] = json!(bytes);
                }
                results.push(row);
            }
            Some(Ok(Err(e))) => results.push(json!({ "argv": shown, "ok": false, "error": Failure::from(e).message(), "ms": ms })),
            stopped => {
                let why = if stopped.is_none() {
                    cancelled = true;
                    skip = Some("not run: the batch was cancelled".into());
                    "cancelled: the connection was closed, so the server stops waiting on it".to_string()
                } else {
                    format!(
                        "no reply within {} s: stopped (a blocking command such as BLPOP … 0 waits on the server until something arrives)",
                        CMD_TIMEOUT.as_secs()
                    )
                };
                results.push(json!({ "argv": shown, "ok": false, "error": why, "ms": ms }));
                // the command still waits on the server: the rest go on a connection of their own
                if !cancelled {
                    match conn(&url).await {
                        Ok(fresh) => c = fresh,
                        Err(f) => skip = Some(format!("not run: could not connect again after that: {}", f.message())),
                    }
                }
            }
        }
    }
    if let Some(id) = &id {
        batches().remove(id);
    }
    let ok = results.iter().filter(|r| r["ok"] == true).count();
    done(
        &a,
        json!({ "ok": ok, "failed": results.len() - ok, "cancelled": cancelled }),
        json!({ "results": results, "cancelled": cancelled }),
    )
}

#[derive(Deserialize)]
struct PublishReq {
    url: Option<String>,
    channel: Option<String>,
    message: Option<String>,
}

async fn publish(Json(b): Json<PublishReq>) -> Json<Value> {
    let url = b.url.unwrap_or_default();
    let channel = b.channel.unwrap_or_default();
    let message = b.message.unwrap_or_default();
    let a = begin(
        &url,
        "PUBLISH",
        json!({ "channel": channel, "message": message }),
    );
    let mut c = match conn(&url).await {
        Ok(c) => c,
        Err(f) => return fail(&a, f).await,
    };
    match c.publish::<_, _, i64>(&channel, &message).await {
        Ok(receivers) => done(&a, json!(receivers), json!({ "receivers": receivers })),
        Err(e) => fail(&a, e.into()).await,
    }
}

#[derive(Deserialize)]
struct SubQuery {
    /// From `POST /subscribe`: the connection and channels it stands for.
    token: Option<String>,
}

#[derive(Deserialize, Clone)]
struct SubReq {
    url: Option<String>,
    channels: Option<String>,
    pattern: Option<String>,
}

/// Subscriptions asked for and not yet opened, by token: the URL (password and all) goes in a
/// POST body, and the stream's own GET (an EventSource can send nothing else) carries only the
/// token, so the password is never in a URL that a log or a history could keep.
static SUB_TOKENS: once_cell::sync::Lazy<std::sync::Mutex<HashMap<String, (Instant, SubReq)>>> =
    once_cell::sync::Lazy::new(Default::default);

/// How long a subscription token may wait to be opened.
const SUB_TOKEN_TTL: Duration = Duration::from_secs(60);

/// The subscription a token stands for: once, and only while fresh.
fn take_sub_token(token: Option<&str>) -> Option<SubReq> {
    let (at, req) = SUB_TOKENS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(token?)?;
    (at.elapsed() < SUB_TOKEN_TTL).then_some(req)
}

async fn subscribe_start(Json(b): Json<SubReq>) -> Json<Value> {
    let token = uuid::Uuid::new_v4().to_string();
    let mut all = SUB_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|_, (at, _)| at.elapsed() < SUB_TOKEN_TTL);
    all.insert(token.clone(), (Instant::now(), b));
    Json(json!({ "ok": true, "token": token }))
}

/// A pub/sub payload as `{ message, encoding }`: the text when it is UTF-8, otherwise base64
/// with a `note` saying so and a hex preview, so a binary payload never shows as empty.
fn payload_view(bytes: &[u8]) -> Value {
    use base64::Engine;
    const HEX_PREVIEW: usize = 64;
    match std::str::from_utf8(bytes) {
        Ok(s) => json!({ "message": s, "encoding": "utf8" }),
        Err(_) => {
            let hex: Vec<String> = bytes
                .iter()
                .take(HEX_PREVIEW)
                .map(|x| format!("{x:02x}"))
                .collect();
            let more = if bytes.len() > HEX_PREVIEW {
                " …"
            } else {
                ""
            };
            json!({
                "message": base64::engine::general_purpose::STANDARD.encode(bytes),
                "encoding": "base64",
                "note": format!(
                    "binary, {} bytes, not UTF-8: shown as base64. Hex: {}{more}",
                    bytes.len(),
                    hex.join(" ")
                ),
            })
        }
    }
}

/// Pass `events` on to `tx` until either side ends. The page leaving is noticed even while no
/// message arrives, so the subscription's connection does not outlive it. True when the
/// server side ended.
async fn forward(events: impl Stream<Item = Event>, tx: &tokio::sync::mpsc::Sender<Event>) -> bool {
    tokio::pin!(events);
    loop {
        tokio::select! {
            _ = tx.closed() => return false,
            next = events.next() => match next {
                Some(ev) => {
                    if tx.send(ev).await.is_err() {
                        return false;
                    }
                }
                None => return true,
            },
        }
    }
}

/// Arguments as a record shows them: a password in AUTH, HELLO … AUTH, CONFIG SET requirepass /
/// masterauth, MIGRATE … AUTH / AUTH2 and ACL SETUSER rules is masked.
fn logged_args(args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    let upper: Vec<String> = args.iter().map(|a| a.to_ascii_uppercase()).collect();
    let Some(cmd) = upper.first() else { return out };
    match cmd.as_str() {
        "AUTH" if out.len() > 1 => {
            let last = out.len() - 1;
            out[last] = MASK.into();
        }
        "HELLO" | "MIGRATE" => {
            for (i, word) in upper.iter().enumerate().skip(1) {
                // HELLO … AUTH user pass, MIGRATE … AUTH pass, MIGRATE … AUTH2 user pass
                let at = match (cmd.as_str(), word.as_str()) {
                    ("HELLO", "AUTH") | ("MIGRATE", "AUTH2") => i + 2,
                    ("MIGRATE", "AUTH") => i + 1,
                    _ => continue,
                };
                if let Some(p) = out.get_mut(at) {
                    *p = MASK.into();
                }
            }
        }
        "CONFIG" if upper.get(1).map(String::as_str) == Some("SET") => {
            let mut i = 2;
            while i + 1 < out.len() {
                if is_secret_config(&upper[i]) {
                    out[i + 1] = MASK.into();
                }
                i += 2;
            }
        }
        "ACL" if upper.get(1).map(String::as_str) == Some("SETUSER") => {
            for a in out.iter_mut().skip(3) {
                if a.starts_with('>')
                    || a.starts_with('<')
                    || a.starts_with('#')
                    || a.starts_with('!')
                {
                    *a = format!("{}{MASK}", &a[..1]);
                }
            }
        }
        _ => {}
    }
    out
}

fn is_secret_config(name: &str) -> bool {
    matches!(name, "REQUIREPASS" | "MASTERAUTH" | "MASTERUSER") || name.contains("PASS")
}

/// An SSE `error` event carrying `{ error, detail, log }` for `f`.
async fn error_event(a: &Attempt, f: Failure) -> Event {
    let (error, log) = record_failure(a, f).await;
    let data = json!({ "error": error["message"], "detail": error, "log": log });
    Event::default().event("error").data(data.to_string())
}

async fn subscribe(
    Query(q): Query<SubQuery>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let q = take_sub_token(q.token.as_deref()).unwrap_or(SubReq {
        url: None,
        channels: None,
        pattern: None,
    });
    let raw = q.url.unwrap_or_default();
    let url = normalize(&raw);
    let channels: Vec<String> = q
        .channels
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let pattern = q.pattern.as_deref() == Some("1");

    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(256);
    let ready_data = channels.join(",");
    let what = if pattern { "PSUBSCRIBE" } else { "SUBSCRIBE" };
    let a = begin(&raw, what, json!(channels));

    tokio::spawn(async move {
        if raw.trim().is_empty() {
            let gone = Failure::Invalid(vec![
                "the subscription was not found or has expired: press Connect again".into(),
            ]);
            let _ = tx.send(error_event(&a, gone).await).await;
            return;
        }
        let client = match redis::Client::open(url) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(error_event(&a, e.into()).await).await;
                return;
            }
        };
        let mut pubsub = match connection::within_connect_timeout(client.get_async_pubsub()).await {
            Ok(p) => p,
            Err(f) => {
                let _ = tx.send(error_event(&a, f).await).await;
                return;
            }
        };
        let sub_res = if pattern {
            pubsub.psubscribe(&channels).await
        } else {
            pubsub.subscribe(&channels).await
        };
        if let Err(e) = sub_res {
            let _ = tx.send(error_event(&a, e.into()).await).await;
            return;
        }
        let _ = tx
            .send(Event::default().event("ready").data(ready_data))
            .await;

        let messages = pubsub.on_message().map(|msg| {
            let mut data = payload_view(msg.get_payload_bytes());
            data["channel"] = json!(msg.get_channel_name());
            data["at"] = json!(chrono::Utc::now().to_rfc3339());
            Event::default().event("message").data(data.to_string())
        });
        if forward(messages, &tx).await {
            // the server side ended: say so instead of leaving a silent feed
            let ended =
                Failure::Network(vec!["the server closed the subscription connection".into()]);
            let _ = tx.send(error_event(&a, ended).await).await;
        }
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(rx).map(Ok);
    Sse::new(stream)
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn options_and_counts(args: &[String]) {
        let _ = super::options(args, 1, &[("count", 1), ("match", 1), ("type", 1)]);
        let mut a = args.to_vec();
        super::clamp_scan_counts(&mut a);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn every_scan_count_is_cut_wherever_it_comes() {
        let cut = |a: &[&str]| {
            let mut v: Vec<String> = a.iter().map(|s| s.to_string()).collect();
            clamp_scan_counts(&mut v);
            v
        };
        assert_eq!(
            cut(&["SCAN", "0", "MATCH", "count", "COUNT", "100000000"])[5],
            "1000"
        );
        assert_eq!(
            cut(&["SCAN", "0", "MATCH", "count", "COUNT", "100000000"])[3],
            "count"
        );
        let twice = cut(&["SCAN", "0", "COUNT", "5", "COUNT", "100000000"]);
        assert_eq!((twice[3].as_str(), twice[5].as_str()), ("5", "1000"));
        // a key named count is the key, not the option
        let h = cut(&["HSCAN", "count", "0", "COUNT", "100000000"]);
        assert_eq!(
            (h[1].as_str(), h[2].as_str(), h[4].as_str()),
            ("count", "0", "1000")
        );
        assert_eq!(cut(&["SCAN", "0", "COUNT", "-5"])[3], "1");
        assert_eq!(cut(&["SCAN", "0", "COUNT", "x"])[3], "1000");
    }

    #[test]
    fn a_ttl_typo_never_becomes_expire_0() {
        assert_eq!(parse_ttl(Some(&json!(60))), Ok(60));
        assert_eq!(parse_ttl(Some(&json!("120"))), Ok(120));
        assert_eq!(parse_ttl(Some(&json!(-1))), Ok(-1));
        for bad in [
            json!("1h"),
            json!(null),
            json!(1.5),
            json!(0),
            json!("0"),
            json!(-5),
        ] {
            assert!(parse_ttl(Some(&bad)).is_err(), "{bad}");
        }
        assert!(parse_ttl(None).is_err());
    }

    use super::*;

    fn bulk(s: &str) -> RedisValue {
        RedisValue::BulkString(s.as_bytes().to_vec())
    }

    #[test]
    fn stream_entries_carry_their_id_and_field_pairs() {
        let raw = RedisValue::Array(vec![
            RedisValue::Array(vec![
                bulk("1-0"),
                RedisValue::Array(vec![bulk("a"), bulk("1"), bulk("b"), bulk("2")]),
            ]),
            RedisValue::Array(vec![bulk("2-0"), RedisValue::Array(vec![])]),
        ]);
        assert_eq!(
            Value::Array(stream_entries(&raw, &mut false)),
            json!([
                { "id": "1-0", "fields": [["a", "1"], ["b", "2"]] },
                { "id": "2-0", "fields": [] }
            ])
        );
        assert!(stream_entries(&RedisValue::Nil, &mut false).is_empty());
    }

    #[test]
    fn a_name_that_is_not_text_carries_its_bytes_and_is_addressed_by_them() {
        // a text key spelled like an escaped name stays apart from the bytes it looks like
        assert_eq!(key_entry(b"a\\xff"), json!({ "key": "a\\xff" }));
        let binary = key_entry(&[b'a', 0xff]);
        assert_eq!(binary, json!({ "key": "a\\xff", "keyHex": "61ff" }));
        assert_eq!(key_bytes("a\\xff", Some("61ff")).unwrap(), vec![b'a', 0xff]);
        assert_eq!(key_bytes("a\\xff", None).unwrap(), b"a\\xff".to_vec());
        assert!(key_bytes("x", Some("zz")).is_err());
    }

    #[test]
    fn a_prefix_is_matched_literally() {
        assert_eq!(glob_escape("a?b[1]*\\:"), "a\\?b\\[1\\]\\*\\\\:");
        assert_eq!(glob_escape("user:é"), "user:é");
    }

    #[test]
    fn a_binary_stream_field_is_escaped_and_flagged() {
        let raw = RedisValue::Array(vec![RedisValue::Array(vec![
            bulk("1-0"),
            RedisValue::Array(vec![RedisValue::BulkString(vec![0xff]), bulk("v")]),
        ])]);
        let mut binary = false;
        let page = stream_entries(&raw, &mut binary);
        assert_eq!(page[0]["fields"], json!([["\\xff", "v"]]));
        assert!(binary);
    }

    #[test]
    fn an_odd_field_list_keeps_the_last_field() {
        let raw = RedisValue::Array(vec![RedisValue::Array(vec![
            bulk("1-0"),
            RedisValue::Array(vec![bulk("a")]),
        ])]);
        assert_eq!(
            stream_entries(&raw, &mut false)[0]["fields"],
            json!([["a", null]])
        );
    }

    #[test]
    fn reply_errors_name_the_usual_causes() {
        let h = reply_hints(&["NOAUTH Authentication required.".into()]);
        assert!(h.iter().any(|s| s.contains("password")), "{h:?}");
        let h = reply_hints(&[
            "WRONGTYPE Operation against a key holding the wrong kind of value".into(),
        ]);
        assert!(h.iter().any(|s| s.contains("TYPE")), "{h:?}");
        assert!(reply_hints(&["ERR syntax error".into()]).is_empty());
        let e = reply_error(&["TTL".into(), "ERR boom".into()]);
        assert_eq!(e["message"], "TTL: ERR boom");
        assert_eq!(e["kind"], "reply");
        assert!(e["probe"].is_null());
    }

    #[test]
    fn a_refused_password_is_said_in_words_and_the_raw_reply_kept() {
        let raw = "Password authentication failed- AuthenticationFailed";
        let e = reply_error(&["PING".into(), raw.into()]);
        assert_eq!(
            e["message"],
            "PING: Authentication failed: the server did not accept the password (or the username and password)"
        );
        assert_eq!(
            e["chain"][1], raw,
            "the client's own words stay in the detail"
        );
        assert!(e["hints"][0].as_str().unwrap().contains("Password"));
        let refused = reply_error(&["PING".into(), connection::AUTH_REFUSED.into()]);
        assert!(refused["message"]
            .as_str()
            .unwrap()
            .ends_with("did not accept the password (or the username and password)"));
        let f = Failure::from(redis::RedisError::from((
            redis::ErrorKind::AuthenticationFailed,
            "Password authentication failed",
        )));
        assert_eq!(f, Failure::Reply(vec![connection::AUTH_REFUSED.into()]));
        let none = reply_error(&[
            "ERR AUTH <password> called without any password configured for the default user."
                .into(),
        ]);
        assert!(none["message"]
            .as_str()
            .unwrap()
            .contains("no password set"));
    }

    #[test]
    fn key_names_sort_with_their_numbers_as_numbers() {
        let mut v: Vec<&[u8]> = vec![
            b"100", b"user", b"10", b"2", b"1", b"a10b", b"a9b", b"010", b"user:3",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        let shown: Vec<&str> = v.iter().map(|b| std::str::from_utf8(b).unwrap()).collect();
        assert_eq!(
            shown,
            ["1", "2", "10", "010", "100", "a9b", "a10b", "user", "user:3"]
        );
        assert_ne!(natural_cmp(b"07", b"7"), std::cmp::Ordering::Equal);
        assert_eq!(natural_cmp(b"x", b"x"), std::cmp::Ordering::Equal);
    }

    #[test]
    fn binary_payloads_are_base64_with_a_note() {
        let v = payload_view(b"hi");
        assert_eq!(v, json!({ "message": "hi", "encoding": "utf8" }));
        let v = payload_view(&[0xff, 0x00, 0x10]);
        assert_eq!(v["encoding"], "base64");
        assert_eq!(v["message"], "/wAQ");
        let note = v["note"].as_str().unwrap();
        assert!(
            note.contains("3 bytes") && note.contains("ff 00 10"),
            "{note}"
        );
    }

    #[test]
    fn a_type_that_could_not_be_read_says_why() {
        let mut e = json!({ "key": "k" });
        put_type(&mut e, Ok("hash".into()));
        assert_eq!(e, json!({ "key": "k", "type": "hash" }));
        let mut e = json!({ "key": "k" });
        put_type(&mut e, Err("TYPE: NOPERM no permissions".into()));
        assert!(e["type"].is_null());
        assert_eq!(e["error"], "TYPE: NOPERM no permissions");
    }

    #[test]
    fn args_become_strings() {
        assert_eq!(
            arg_strings(&[json!("SET"), json!(1), json!(null), json!(true)]),
            ["SET", "1", "", "true"]
        );
    }

    #[test]
    fn passwords_in_commands_are_never_logged() {
        let a = |s: &[&str]| logged_args(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&["auth", "pw"]), vec!["auth", "•••"]);
        assert_eq!(a(&["AUTH", "user", "pw"]), vec!["AUTH", "user", "•••"]);
        assert_eq!(
            a(&["HELLO", "3", "AUTH", "user", "pw", "SETNAME", "x"]),
            vec!["HELLO", "3", "AUTH", "user", "•••", "SETNAME", "x"]
        );
        assert_eq!(
            a(&[
                "CONFIG",
                "SET",
                "maxmemory",
                "1mb",
                "requirepass",
                "pw",
                "masterauth",
                "pw2"
            ]),
            vec![
                "CONFIG",
                "SET",
                "maxmemory",
                "1mb",
                "requirepass",
                "•••",
                "masterauth",
                "•••"
            ]
        );
        assert_eq!(
            a(&["MIGRATE", "h", "6379", "k", "0", "1000", "AUTH", "pw"])[7],
            "•••"
        );
        assert_eq!(
            a(&["MIGRATE", "h", "6379", "k", "0", "1000", "AUTH2", "u", "pw"])[8],
            "•••"
        );
        assert_eq!(
            a(&["ACL", "SETUSER", "bob", "on", ">pw", "~*"]),
            vec!["ACL", "SETUSER", "bob", "on", ">•••", "~*"]
        );
        assert_eq!(a(&["GET", "auth"]), vec!["GET", "auth"]);
    }

    #[test]
    fn a_huge_reply_is_cut_not_sent_whole() {
        let (small, cut) = capped_reply(json!("ok"));
        assert_eq!((small, cut), (json!("ok"), None));
        let big = "x".repeat(REPLY_MAX * 3);
        let (v, cut) = capped_reply(json!(big));
        assert_eq!(v.as_str().unwrap().len(), REPLY_MAX);
        assert_eq!(cut, Some(REPLY_MAX * 3 + 2));
        let keys: Vec<Value> = (0..200_000)
            .map(|i| json!(format!("key:{i:010}")))
            .collect();
        let (v, cut) = capped_reply(Value::Array(keys));
        assert!(v.to_string().len() <= REPLY_MAX && cut.is_some());
        assert_eq!(
            v[0], "key:0000000000",
            "the first elements are kept, in order"
        );
    }

    #[test]
    fn a_feed_command_is_pointed_elsewhere() {
        assert!(feed_only("subscribe").unwrap().contains("Pub / Sub"));
        assert!(feed_only("monitor").is_some());
        assert!(feed_only("get").is_none());
    }

    #[tokio::test]
    async fn a_subscription_token_opens_once_and_carries_the_url() {
        let Json(r) = subscribe_start(Json(SubReq {
            url: Some("redis://:pw@127.0.0.1:1".into()),
            channels: Some("a".into()),
            pattern: None,
        }))
        .await;
        let token = r["token"].as_str().unwrap().to_string();
        assert_eq!(
            take_sub_token(Some(&token)).unwrap().url.as_deref(),
            Some("redis://:pw@127.0.0.1:1")
        );
        assert!(take_sub_token(Some(&token)).is_none(), "used once");
        assert!(take_sub_token(Some("made-up")).is_none());
    }

    #[tokio::test]
    async fn a_subscription_ends_when_the_page_leaves_even_with_no_messages() {
        let (tx, rx) = tokio::sync::mpsc::channel::<Event>(4);
        let quiet = futures_util::stream::pending::<Event>();
        let task = tokio::spawn(async move { forward(quiet, &tx).await });
        drop(rx);
        let ended = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        assert!(!ended.expect("the task noticed").unwrap());
    }
}
