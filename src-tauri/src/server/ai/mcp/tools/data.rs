//! Databases and brokers: topics, messages to produce, queries and Redis commands prepared, and
//! reads through connections the user marked.

use axum::Json;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router,
    ErrorData as McpError,
};
use serde::Deserialize;
use serde_json::{json, Value};

use std::collections::BTreeMap;

use crate::server::ai::{assistant, mask::mask_text_for_ai};

use crate::server::ai::mcp::answer::{for_ai, refused, result};
use crate::server::ai::mcp::Conduit;
use crate::server::text::counted;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TopicsReadArgs {
    /// kafka or pulsar.
    system: String,
    /// A saved connection's name (connections lists them); it must allow you to read.
    connection: String,
    /// Pulsar: the tenant (default public).
    tenant: Option<String>,
    /// Pulsar: the namespace (default default).
    namespace: Option<String>,
    /// Only topics whose name contains this (any case).
    contains: Option<String>,
    /// Also the cluster's own topics (`__consumer_offsets`, `_schemas`), hidden by default.
    internal: Option<bool>,
}

/// A field that may be given as null, told apart from one left out: `Some(None)` is null.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ProducePrepareArgs {
    /// kafka or pulsar.
    system: String,
    /// A saved connection's name (connections lists them): the tab opens on it.
    connection: String,
    /// The topic (Pulsar: in full, e.g. persistent://public/default/orders).
    topic: String,
    /// The message: Kafka's value, Pulsar's payload (JSON or text). Kafka: null for a tombstone.
    #[serde(default, deserialize_with = "present")]
    #[schemars(with = "Option<String>")]
    value: Option<Option<String>>,
    /// Binary data as base64, instead of `value`.
    value_base64: Option<String>,
    /// Kafka: the record key (picks the partition); Pulsar: the routing key.
    key: Option<String>,
    /// Kafka headers, or Pulsar properties.
    headers: Option<BTreeMap<String, String>>,
    /// Pulsar only: deliver after this many milliseconds.
    deliver_after_ms: Option<u64>,
    /// One short line for the user: what this message is for.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DbPrepareArgs {
    /// A saved database connection's name (connections lists them).
    connection: String,
    /// The query to run: SQL, or for MongoDB its JSON ({collection, filter} and so on) or a mongosh script. One
    /// that changes data asks the user twice before it runs.
    query: String,
    /// One short line for the user: what this query is for.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RedisPrepareArgs {
    /// A saved Redis connection's name (connections lists them).
    connection: String,
    /// Commands, one per line (SET order:1 paid) quoted as in redis-cli (a quote left open is refused, as redis-cli does), or a list of them, each a line or its words. One that deletes, takes out, blocks, runs a script or reconfigures asks the user twice; SET and the like run on one click.
    #[serde(alias = "command")]
    #[schemars(extend("aliases" = ["command"]))]
    commands: RedisLines,
    /// One short line for the user: what these commands are for.
    note: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DbReadArgs {
    /// A saved database connection's name, from `connections`; it must allow you to read.
    connection: String,
    /// One reading statement (SELECT, WITH, SHOW, EXPLAIN, DESCRIBE, VALUES, TABLE); MongoDB: {"collection","filter","projection","sort","skip","limit"}, {"collection","pipeline"} or {"command"} that reads. Ask for few rows.
    query: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct RedisReadArgs {
    /// A saved Redis connection's name, from `connections`; it must allow you to read.
    connection: String,
    /// The command: its words, one per item (["GET","user:1"], ["SCAN","0","MATCH","u:*"]), or one line quoted as in redis-cli. Reading commands only.
    command: RedisWords,
}

/// One Redis command as the assistant may give it, in redis_read and redis_prepare alike.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RedisWords {
    /// The command as one line, quoted as in redis-cli: SET "a key" 1.
    Line(String),
    /// The command and its arguments, one per item.
    Words(Vec<String>),
}

/// The commands redis_prepare opens: lines of text, or a list of commands.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum RedisLines {
    /// One command per line.
    Text(String),
    /// One command per item, each a line or its words.
    List(Vec<RedisWords>),
}

impl RedisWords {
    /// Its words, a line split as redis-cli splits it.
    fn words(&self) -> Result<Vec<String>, String> {
        match self {
            RedisWords::Line(l) => redis_words(l),
            RedisWords::Words(w) => Ok(w.clone()),
        }
    }

    /// It as one line of the Commands box, words quoted where redis-cli needs them.
    fn line(&self) -> String {
        match self {
            RedisWords::Line(l) => l.trim().to_string(),
            RedisWords::Words(w) => w
                .iter()
                .map(|x| {
                    if !x.is_empty()
                        && !x.contains(|c: char| c.is_whitespace() || "\"'\\".contains(c))
                    {
                        x.clone()
                    } else {
                        let escaped: String = x
                            .chars()
                            .map(|c| match c {
                                '"' => "\\\"".into(),
                                '\\' => "\\\\".into(),
                                '\n' => "\\n".into(),
                                '\r' => "\\r".into(),
                                '\t' => "\\t".into(),
                                c => c.to_string(),
                            })
                            .collect();
                        format!("\"{escaped}\"")
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

impl RedisLines {
    /// The Commands box's text: one command per line.
    fn text(&self) -> String {
        match self {
            RedisLines::Text(t) => t.clone(),
            RedisLines::List(l) => l
                .iter()
                .map(RedisWords::line)
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// A line's words as redis-cli reads them, exactly as the Commands box splits them (`splitArgs`
/// in `redisArgs.ts`), so a line means the same command to the assistant as to the user: spaces
/// separate words and quotes group them, anywhere in a word. In "…" a backslash escapes (\" \\
/// \n \r \t \b \a, \xHH a byte; any other character, a bad \x included, stands for itself);
/// in '…' only \' does. A quote never closed, or a closing quote with more right after it, is
/// refused as redis-cli refuses it, so nothing is sent cut short.
fn redis_words(line: &str) -> Result<Vec<String>, String> {
    let c: Vec<char> = line.chars().collect();
    let n = c.len();
    let mut out = vec![];
    let mut i = 0;
    while i < n {
        while i < n && c[i].is_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut word = String::new();
        while i < n && !c[i].is_whitespace() {
            let q = c[i];
            if q != '"' && q != '\'' {
                word.push(q);
                i += 1;
                continue;
            }
            let opened = i;
            i += 1;
            while i < n && c[i] != q {
                let next = c.get(i + 1).copied();
                match (c[i], next) {
                    ('\\', Some('\'')) if q == '\'' => {
                        word.push('\'');
                        i += 2;
                    }
                    ('\\', Some(e)) if q == '"' => {
                        let hex: String = c[(i + 2).min(n)..(i + 4).min(n)].iter().collect();
                        match u8::from_str_radix(&hex, 16) {
                            Ok(b)
                                if e == 'x'
                                    && hex.len() == 2
                                    && hex.chars().all(|h| h.is_ascii_hexdigit()) =>
                            {
                                word.push(char::from(b));
                                i += 4;
                            }
                            _ => {
                                word.push(match e {
                                    'n' => '\n',
                                    'r' => '\r',
                                    't' => '\t',
                                    'b' => '\u{8}',
                                    'a' => '\u{7}',
                                    o => o,
                                });
                                i += 2;
                            }
                        }
                    }
                    (o, _) => {
                        word.push(o);
                        i += 1;
                    }
                }
            }
            if i >= n {
                let kind = if q == '"' { "double" } else { "single" };
                return Err(format!(
                    "the {kind} quote at column {} is never closed in {line:?}",
                    opened + 1
                ));
            }
            i += 1; // the closing quote
            if i < n && !c[i].is_whitespace() {
                return Err(format!(
                    "the closing quote at column {i} must be followed by a space in {line:?}"
                ));
            }
        }
        out.push(word);
    }
    Ok(out)
}

/// The value a prepared message carries, and whether it is base64: text, bytes as base64, or
/// (Kafka) null for a tombstone. What only one system has is refused on the other.
fn prepared_value(
    system: &str,
    value: Option<Option<String>>,
    value_base64: Option<String>,
    deliver_after_ms: Option<u64>,
) -> Result<(Option<String>, bool), String> {
    if system == "kafka" && deliver_after_ms.is_some() {
        return Err("deliver_after_ms is for Pulsar: Kafka has no delayed delivery".into());
    }
    match (value, value_base64) {
        (Some(_), Some(_)) => Err("give value or value_base64, not both".into()),
        (None, Some(b)) => {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(b.trim())
                .map_err(|e| format!("value_base64 is not base64 ({e})"))?;
            Ok((Some(b.trim().to_string()), true))
        }
        (Some(Some(v)), None) => Ok((Some(v), false)),
        (Some(None), None) if system == "kafka" => Ok((None, false)),
        (Some(None), None) => Err("Pulsar has no tombstone: give a value".into()),
        (None, None) => {
            Err("value is needed (Kafka: null for a tombstone), or value_base64".into())
        }
    }
}

/// The most topic names `broker_topics` gives at once.
const BROKER_TOPICS_MAX: usize = 500;

/// The topic names the assistant asked for: those containing `contains` (any case), the
/// cluster's own (`_`…) only when asked, at most [`BROKER_TOPICS_MAX`].
fn pick_topics(all: Vec<String>, contains: Option<&str>, internal: bool) -> Vec<String> {
    let want = contains.map(str::to_lowercase).filter(|c| !c.is_empty());
    all.into_iter()
        .filter(|t| {
            internal
                || !crate::server::data::kafka::is_internal_topic(t.rsplit('/').next().unwrap_or(t))
        })
        .filter(|t| {
            // as the assistant reads it: a guess finds nothing out about a masked part
            let has = |t: &str, c| t.to_lowercase().contains(c);
            want.as_deref()
                .is_none_or(|c| has(t, c) && has(&mask_text_for_ai(t), c))
        })
        .take(BROKER_TOPICS_MAX)
        .collect()
}

/// A query's answer as the assistant gets it: rows as arrays under `columns`, so each column's
/// name is sent once, not once a row (the masking knows this form, and names each cell by its
/// column); on a failure, the database's hints (TLS, credentials,
/// directConnection) kept from the detail that is otherwise left out.
fn db_for_ai(mut out: Value) -> Value {
    if out["ok"] != true {
        let hints = out["detail"]["hints"].clone();
        if hints.as_array().is_some_and(|h| !h.is_empty()) {
            out["hints"] = hints;
        }
        return out;
    }
    let cols: Vec<String> = out["columns"]
        .as_array()
        .map(|c| {
            c.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let Some(rows) = out.get_mut("rows").and_then(Value::as_array_mut) {
        for r in rows.iter_mut() {
            if let Value::Object(o) = r {
                *r = Value::Array(
                    cols.iter()
                        .map(|c| o.remove(c).unwrap_or(Value::Null))
                        .collect(),
                );
            }
        }
    }
    out
}

#[tool_router(router = data_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(
        description = "The topics of a saved Kafka connection, or of a Pulsar namespace (through the connection's admin URL), that you may read."
    )]
    async fn broker_topics(
        &self,
        Parameters(a): Parameters<TopicsReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let (key, what) = match a.system.as_str() {
            "kafka" => (assistant::KAFKA_CONNS, "Kafka"),
            "pulsar" => (assistant::PULSAR_CONNS, "Pulsar"),
            other => {
                return refused(
                    "broker_topics",
                    format!("system {other:?}: kafka or pulsar"),
                )
            }
        };
        let conn = match assistant::readable(key, what, &a.connection) {
            Ok(c) => c,
            Err(e) => return refused("broker_topics", e),
        };
        let topics = if a.system == "kafka" {
            crate::server::data::kafka::topics_of(conn).await
        } else if conn["adminUrl"]
            .as_str()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
        {
            Err(format!("{} has no Admin URL saved with it: ask the user to fill in Admin URL in the Pulsar panel and save the connection again", a.connection))
        } else {
            // the connection's own admin API and sign-in only: its credentials go nowhere it was
            // not saved for
            crate::server::data::pulsar::topics_of(
                conn,
                a.tenant.as_deref().unwrap_or("public"),
                a.namespace.as_deref().unwrap_or("default"),
            )
            .await
        };
        match topics {
            Ok(t) => {
                let total = t.len();
                let shown = pick_topics(t, a.contains.as_deref(), a.internal == Some(true));
                assistant::record(&format!(
                    "Listed {} of {}",
                    counted(shown.len(), "topic"),
                    a.connection
                ));
                let mut out = json!({ "topics": shown, "total": total });
                if shown.len() == BROKER_TOPICS_MAX {
                    out["note"] = json!(format!(
                        "only the first {BROKER_TOPICS_MAX}: narrow with contains"
                    ));
                }
                result(Ok(for_ai(out)))
            }
            Err(e) => refused("broker_topics", e),
        }
    }

    #[tool(
        description = "Open a Kafka record or Pulsar message in a new tab on a saved connection, for the user to publish: topic, key, headers (Pulsar: properties), value. read_result gives the partition and offset, or the message id."
    )]
    async fn produce_prepare(
        &self,
        Parameters(a): Parameters<ProducePrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let key = match a.system.as_str() {
            "kafka" => assistant::KAFKA_CONNS,
            "pulsar" => assistant::PULSAR_CONNS,
            other => {
                return refused(
                    "produce_prepare",
                    format!("system {other:?}: kafka or pulsar"),
                )
            }
        };
        let Some((connection, _)) = assistant::saved_entry(key, &a.connection) else {
            return refused(
                "produce_prepare",
                format!(
                    "there is no saved {} connection named {} (connections lists them)",
                    a.system, a.connection
                ),
            );
        };
        let (value, base64) =
            match prepared_value(&a.system, a.value, a.value_base64, a.deliver_after_ms) {
                Ok(v) => v,
                Err(e) => return refused("produce_prepare", e),
            };
        let data = json!({
            "connection": connection,
            "topic": a.topic,
            "value": value,
            "valueBase64": base64,
            "key": a.key,
            "headers": a.headers.unwrap_or_default(),
            "deliverAfterMs": a.deliver_after_ms,
            "note": a.note,
        });
        match assistant::prepare(&a.system, data.clone()) {
            Ok(id) => {
                assistant::record(&format!("Prepared a message to {}", a.topic));
                result(Ok(
                    json!({ "id": id, "status": format!("opened in the {} panel; the user checks it and presses Publish", if a.system == "kafka" { "Kafka" } else { "Pulsar" }) }),
                ))
            }
            Err(e) => refused("produce_prepare", e),
        }
    }

    #[tool(
        description = "Open a query in a new DB tab on a saved connection, for the user to run: one that writes, or any on a connection you may not read. read_result gives the rows (at most 100) only when it runs on that connection marked AI can read; else whether it worked."
    )]
    async fn db_prepare(
        &self,
        Parameters(a): Parameters<DbPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some((name, read)) = assistant::saved_entry(assistant::DB_CONNS, &a.connection) else {
            return refused(
                "db_prepare",
                format!(
                    "there is no saved database connection named {} (connections lists them)",
                    a.connection
                ),
            );
        };
        if a.query.trim().is_empty() {
            return refused("db_prepare", "give the query".into());
        }
        let data = json!({ "connection": name, "query": a.query, "aiRead": read, "note": a.note });
        match assistant::prepare("db", data.clone()) {
            Ok(id) => {
                assistant::record(&format!("Prepared a query on {name}"));
                result(Ok(
                    json!({ "id": id, "status": "opened in the DB panel; the user checks it and presses Run" }),
                ))
            }
            Err(e) => refused("db_prepare", e),
        }
    }

    #[tool(
        description = "Open Redis commands in Redis → Commands on a saved connection, for the user to run: ones that write, or any on a connection you may not read. read_result gives the replies only when they run on that connection marked AI can read."
    )]
    async fn redis_prepare(
        &self,
        Parameters(a): Parameters<RedisPrepareArgs>,
    ) -> Result<CallToolResult, McpError> {
        let Some((name, read)) = assistant::saved_entry(assistant::REDIS_CONNS, &a.connection)
        else {
            return refused(
                "redis_prepare",
                format!(
                    "there is no saved Redis connection named {} (connections lists them)",
                    a.connection
                ),
            );
        };
        let commands = a.commands.text();
        if commands.trim().is_empty() {
            return refused("redis_prepare", "give at least one command".into());
        }
        let data =
            json!({ "connection": name, "commands": commands, "aiRead": read, "note": a.note });
        match assistant::prepare("redis", data.clone()) {
            Ok(id) => {
                assistant::record(&format!(
                    "Prepared {} on {name}",
                    counted(
                        commands.lines().filter(|l| !l.trim().is_empty()).count(),
                        "Redis command"
                    )
                ));
                result(Ok(
                    json!({ "id": id, "status": "opened in the Redis panel, Commands; the user checks them and presses Run" }),
                ))
            }
            Err(e) => refused("redis_prepare", e),
        }
    }

    #[tool(
        description = "One read-only query on a saved connection you may read, in a read-only transaction (ClickHouse readonly; MongoDB: reads only, stopped at 60 s); anything else is refused; at most 100 rows, as `columns` and row arrays. To change data, db_prepare."
    )]
    async fn db_read(
        &self,
        Parameters(a): Parameters<DbReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let conn = match assistant::readable(assistant::DB_CONNS, "database", &a.connection) {
            Ok(c) => c,
            Err(e) => return refused("db_read", e),
        };
        let driver = conn["driver"].as_str().unwrap_or_default().to_string();
        let url = conn["url"].as_str().unwrap_or_default().trim().to_string();
        let Json(out) = crate::server::data::db::run_query(
            driver.clone(),
            url,
            a.query.clone(),
            true,
            crate::server::data::db::QUERY_TIMEOUT,
        )
        .await;
        let ok = out["ok"] == true;
        let summary = if ok {
            format!(
                "Read {} from {} ({driver})",
                counted(out["rowCount"].as_u64().unwrap_or(0) as usize, "row"),
                a.connection
            )
        } else {
            format!(
                "Read from {} refused or failed: {}",
                a.connection,
                out["error"].as_str().unwrap_or("error")
            )
        };
        assistant::record(&summary);
        let out = for_ai(db_for_ai(out));
        if ok {
            result(Ok(out))
        } else {
            result(Err(out.to_string()))
        }
    }

    #[tool(
        description = "One Redis command that only reads (GET, HGETALL, SCAN, TTL, TYPE, LRANGE…) on a connection you may read; writes, blocking, subscribing and scripts are refused."
    )]
    async fn redis_read(
        &self,
        Parameters(a): Parameters<RedisReadArgs>,
    ) -> Result<CallToolResult, McpError> {
        let command = match a.command.words() {
            Ok(w) if !w.is_empty() => w,
            Ok(_) => return refused("redis_read", "give a command".into()),
            Err(e) => return refused("redis_read", e),
        };
        let conn = match assistant::readable(assistant::REDIS_CONNS, "Redis", &a.connection) {
            Ok(c) => c,
            Err(e) => return refused("redis_read", e),
        };
        let Some(url) = conn["url"].as_str().map(str::to_string) else {
            return refused("redis_read", format!(
                    "the Redis connection \"{}\" was saved by an older Conduit; ask the user to open it and save it again",
                    a.connection
                ));
        };
        let Json(out) = crate::server::data::redis::read_command(url, command.clone()).await;
        let ok = out["ok"] == true;
        let shown = command.first().cloned().unwrap_or_default().to_uppercase();
        let summary = if ok {
            format!("Ran {shown} on {}", a.connection)
        } else {
            format!(
                "{shown} on {} refused or failed: {}",
                a.connection,
                out["error"].as_str().unwrap_or("error")
            )
        };
        assistant::record(&summary);
        let out = for_ai(out);
        if ok {
            result(Ok(out))
        } else {
            result(Err(out.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {

    // rows became arrays before they were masked, and an array's cells have no names: a query
    // that asks for a password gave it
    #[test]
    fn a_querys_rows_are_masked_by_their_columns() {
        use serde_json::json;
        let given = json!({ "ok": true, "columns": ["id", "password_hash", "api_key", "kind", "data"], "rows": [
            { "id": 7, "password_hash": "Zeb1", "api_key": 991, "kind": "Secret", "data": { "db-url": "Zeb2" } },
            { "id": 8, "password_hash": null, "api_key": "Zeb3", "kind": "ConfigMap", "data": { "mode": "fast" } },
        ] });
        // as the tool gives it, and as the window reports a prepared query (its rows arrays too)
        let read = super::db_for_ai(given);
        for v in [
            super::for_ai(read.clone()),
            crate::server::ai::mask::mask_for_ai(read),
        ] {
            assert_eq!(v["rows"][0], json!([7, "•••", "•••", "Secret", "•••"]));
            assert_eq!(
                v["rows"][1],
                json!([8, null, "•••", "ConfigMap", { "mode": "fast" }])
            );
        }
    }

    // redis_read took only a list and redis_prepare only a text: a line given to one or words to
    // the other must mean the same command
    #[test]
    fn a_redis_command_reads_the_same_as_a_line_or_as_words() {
        use super::{redis_words, RedisLines, RedisWords};
        assert_eq!(
            redis_words(r#"SET "a key" 'it\'s' "x\"y\n""#).unwrap(),
            ["SET", "a key", "it's", "x\"y\n"]
        );
        assert!(redis_words(r#"GET "open"#).is_err());
        // the same words as the Commands box (and redis-cli): a bad \x stands for itself, a short
        // one keeps the closing quote, a quote may start mid-word, a quote closed mid-word is refused
        assert_eq!(redis_words(r#"GET "\xZZ""#).unwrap(), ["GET", "xZZ"]);
        assert_eq!(redis_words(r#"GET "\x4""#).unwrap(), ["GET", "x4"]);
        assert_eq!(redis_words(r#"GET "\x41\b""#).unwrap(), ["GET", "A\u{8}"]);
        assert_eq!(redis_words(r#"GET a"b c""#).unwrap(), ["GET", "ab c"]);
        assert_eq!(redis_words(r"GET 'a\b'").unwrap(), ["GET", r"a\b"]);
        assert!(redis_words(r#"GET "a"b"#).is_err());
        let words = RedisWords::Words(vec!["SET".into(), "a key".into(), "x\"y".into()]);
        assert_eq!(redis_words(&words.line()).unwrap(), words.words().unwrap());
        let list = RedisLines::List(vec![RedisWords::Line("GET a".into()), words]);
        assert_eq!(list.text(), "GET a\nSET \"a key\" \"x\\\"y\"");
    }

    #[test]
    fn a_prepared_message_is_text_bytes_or_a_kafka_tombstone() {
        use super::prepared_value;
        assert_eq!(
            prepared_value("kafka", Some(Some("v".into())), None, None),
            Ok((Some("v".into()), false))
        );
        assert_eq!(
            prepared_value("kafka", Some(None), None, None),
            Ok((None, false)),
            "null: a tombstone"
        );
        assert!(
            prepared_value("pulsar", Some(None), None, None).is_err(),
            "Pulsar has no tombstone"
        );
        assert_eq!(
            prepared_value("pulsar", None, Some("/wAQ".into()), None),
            Ok((Some("/wAQ".into()), true))
        );
        assert!(prepared_value("kafka", None, Some("no!".into()), None).is_err());
        assert!(
            prepared_value("kafka", None, None, None).is_err(),
            "a value left out is not a tombstone"
        );
        assert!(
            prepared_value("kafka", Some(Some("v".into())), None, Some(5))
                .unwrap_err()
                .contains("Pulsar")
        );
        assert!(prepared_value("pulsar", Some(Some("v".into())), None, Some(5)).is_ok());
        // `value: null` and `value` left out read apart
        let a: super::ProducePrepareArgs = serde_json::from_value(serde_json::json!({ "system": "kafka", "connection": "k", "topic": "t", "value": null })).unwrap();
        assert_eq!(a.value, Some(None));
        let a: super::ProducePrepareArgs = serde_json::from_value(
            serde_json::json!({ "system": "kafka", "connection": "k", "topic": "t" }),
        )
        .unwrap();
        assert_eq!(a.value, None);
    }

    #[test]
    fn broker_topics_hide_the_clusters_own_and_filter_by_name() {
        use super::pick_topics;
        let all = vec![
            "__consumer_offsets".to_string(),
            "_schemas".into(),
            "Orders".into(),
            "payments".into(),
            "persistent://public/default/__change_events".into(),
        ];
        assert_eq!(
            pick_topics(all.clone(), None, false),
            vec!["Orders", "payments"]
        );
        assert_eq!(pick_topics(all.clone(), Some("ORD"), false), vec!["Orders"]);
        assert_eq!(pick_topics(all.clone(), None, true).len(), 5);
        let many: Vec<String> = (0..2000).map(|i| format!("t{i}")).collect();
        assert_eq!(
            pick_topics(many, None, false).len(),
            super::BROKER_TOPICS_MAX
        );
    }
}
