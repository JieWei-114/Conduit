//! The Database panel: run one query or list the tables on Postgres, MySQL, MongoDB or ClickHouse.
//! Every call, success or failure, comes back with an attempt record (see `attempt.rs`): the
//! redacted connection URL, the query text, and either a summary of the rows or why it failed.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use axum::{routing::post, Json, Router};
use futures_util::stream::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_postgres::types::{FromSql, Kind, Type};
use url::Url;

use super::mongo_script;

#[path = "explain.rs"]
mod explain;
#[path = "try_out.rs"]
mod try_out;
use crate::server::attempt::{self, Attempt, Reply};

/// Rows a query hands back to the panel; the rest are counted, not sent.
pub(super) const ROWS_MAX: usize = 500;
/// Rows copied into the attempt record, enough to recognise the result.
const LOG_ROWS: usize = 20;
/// How long Postgres, MySQL and MongoDB get to open a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one call gets, connecting included, before it is stopped and reported as timed out,
/// unless the panel asks for another time within [`QUERY_TIMEOUT_RANGE_S`].
pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
/// The times a query may be given, in seconds: a second, up to half an hour.
const QUERY_TIMEOUT_RANGE_S: std::ops::RangeInclusive<u64> = 1..=1800;
/// The longest a MongoDB `$out` / `$merge` target is counted after the write, and the part of the
/// Run's Timeout kept free of it: the count only adds to the report, so it never fails the Run.
const MONGO_COUNT_LIMIT: Duration = Duration::from_secs(5);
const MONGO_COUNT_MARGIN: Duration = Duration::from_millis(500);
/// How long a Postgres connection task gets to report why it ended, after a query failed.
const PG_CONN_GRACE: Duration = Duration::from_millis(500);
/// How long MongoDB looks for a usable server before it gives up.
const MONGO_SELECT_TIMEOUT: Duration = Duration::from_secs(8);

pub fn routes() -> Router {
    Router::new()
        .route("/query", post(query))
        .route("/cancel", post(cancel))
        .route("/script", post(mongo_script::start))
        .route("/script/answer", post(mongo_script::answer))
        .route("/schema", post(schema))
        .route("/columns", post(columns))
}

/// Queries the window may still cancel, by the id it gave each: notified, the run is dropped,
/// which asks the database to stop it (see [`PgCancel`], [`Kill`]).
static RUNNING: once_cell::sync::Lazy<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Notify>>>> =
    once_cell::sync::Lazy::new(Default::default);

fn running() -> std::sync::MutexGuard<'static, HashMap<String, Arc<tokio::sync::Notify>>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Deserialize)]
struct CancelReq {
    id: Option<String>,
}

/// Stop the query the window started with `id`. `cancelled: false` when it had already ended.
async fn cancel(Json(req): Json<CancelReq>) -> Json<Value> {
    let found = req.id.as_deref().and_then(|id| running().remove(id));
    if let Some(n) = &found {
        n.notify_one();
    }
    let script = req.id.as_deref().is_some_and(mongo_script::cancel);
    Json(json!({ "ok": true, "cancelled": found.is_some() || script }))
}

#[derive(Deserialize)]
struct SchemaReq {
    driver: Option<String>,
    url: Option<String>,
}

#[derive(Deserialize)]
struct QueryReq {
    driver: Option<String>,
    url: Option<String>,
    query: Option<String>,
    /// The window's own id for this run, for `/cancel`.
    id: Option<String>,
    /// How long it may run, in seconds (see [`query_limit`]).
    #[serde(rename = "timeoutS")]
    timeout_s: Option<f64>,
    #[serde(default)]
    how: How,
}

/// What Run, Preview changes, Why slow and a flow's step ask for.
#[derive(Deserialize, Default, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum How {
    #[default]
    Run,
    /// Only if it reads, where the database itself refuses writes.
    Read,
    /// Run it, show what it changes, roll it back (see `try_out.rs`).
    Try,
    /// How the database gets at the rows (see `explain.rs`).
    Explain,
}

/// The time a query asked for, whole seconds kept within [`QUERY_TIMEOUT_RANGE_S`]; the default
/// when none (or not a number).
pub(super) fn query_limit(asked: Option<f64>) -> Duration {
    asked
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| {
            Duration::from_secs(
                (t.round() as u64)
                    .clamp(*QUERY_TIMEOUT_RANGE_S.start(), *QUERY_TIMEOUT_RANGE_S.end()),
            )
        })
        .unwrap_or(QUERY_TIMEOUT)
}

/// What a query produced: rows (with their columns in SELECT order), or a count of affected rows.
/// `row_count` is always the number of rows sent back (at most [`ROWS_MAX`]) on every driver;
/// `truncated` says more rows existed, and `total` is how many in all when the server said so.
struct Out {
    columns: Vec<String>,
    rows: Vec<Value>,
    row_count: u64,
    truncated: bool,
    total: Option<u64>,
    affected: Option<u64>,
    /// Something to know about how it ran ("no database in the URL: using test").
    note: Option<String>,
    /// What a statement that writes without returning rows did, when a count of affected rows
    /// does not say it (MongoDB's `$out` and `$merge`).
    wrote: Option<String>,
}

impl Out {
    fn affected(n: u64) -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
            row_count: 0,
            truncated: false,
            total: None,
            affected: Some(n),
            note: None,
            wrote: None,
        }
    }

    /// Rows read one at a time, at most [`ROWS_MAX`] + 1: the extra one only shows a cut.
    fn capped(columns: Vec<String>, mut rows: Vec<Value>) -> Self {
        let truncated = rows.len() > ROWS_MAX;
        rows.truncate(ROWS_MAX);
        Self {
            columns,
            row_count: rows.len() as u64,
            rows,
            truncated,
            total: None,
            affected: None,
            note: None,
            wrote: None,
        }
    }
}

/// `fut`, stopped and reported as a timeout once `limit` passes. Dropping a running query
/// closes its connection; Postgres also gets a cancel request (see [`PgCancel`]).
async fn within<T>(
    limit: Duration,
    driver: &str,
    fut: impl std::future::Future<Output = Result<T, DbErr>>,
) -> Result<T, DbErr> {
    match tokio::time::timeout(limit, fut).await {
        Ok(r) => r,
        Err(_) => {
            let mut e = DbErr::timeout("query", limit);
            e.hints.push(timeout_hint(driver, limit));
            Err(e)
        }
    }
}

fn timeout_hint(driver: &str, limit: Duration) -> String {
    format!(
        "Stopped after {} s{} Narrow it (a WHERE clause, a LIMIT), run it closer to the data, or raise the Timeout beside Run (up to {} s).",
        limit.as_secs(),
        stop_note(driver),
        QUERY_TIMEOUT_RANGE_S.end()
    )
}

/// What Cancel did, by driver: a statement that had already written keeps what it wrote.
fn cancel_text(driver: &str) -> &'static str {
    match driver {
        "mongodb" => "Cancelled: no longer waited for. MongoDB stops a find or aggregate on its own once the query's timeout passes; a command may still finish on the server.",
        _ => "Cancelled: the database was asked to stop the statement. One that had already finished still counts.",
    }
}

/// What a query stopped on the way (a timeout, Cancel) leaves on the server, by driver.
fn stop_note(driver: &str) -> &'static str {
    match driver {
        "postgres" | "mysql" | "clickhouse" => ", and the database was asked to cancel the statement.",
        "mongodb" => "; MongoDB stops a find or aggregate on its own at the same time, but a command may still finish on the server.",
        _ => "; the server may still finish it on its own.",
    }
}

/// Why a call failed, before it becomes an attempt record.
pub(super) struct DbErr {
    stage: &'static str,
    pub(super) chain: Vec<String>,
    /// false when the call was refused before anything went to the server
    sent: bool,
    timed_out: bool,
    timeout_ms: u64,
    /// the database itself answered with an error (bad SQL, wrong password), not the network
    server: bool,
    pub(super) hints: Vec<String>,
}

impl DbErr {
    pub(super) fn input(message: impl Into<String>) -> Self {
        Self {
            stage: "request",
            chain: vec![message.into()],
            sent: false,
            timed_out: false,
            timeout_ms: 0,
            server: false,
            hints: Vec::new(),
        }
    }

    fn of(stage: &'static str, err: &(dyn StdError + 'static)) -> Self {
        Self {
            stage,
            chain: attempt::chain(err),
            sent: true,
            ..Self::input("")
        }
    }

    fn msg(stage: &'static str, chain: Vec<String>) -> Self {
        Self {
            stage,
            chain,
            sent: true,
            ..Self::input("")
        }
    }

    pub(super) fn timeout(stage: &'static str, limit: Duration) -> Self {
        let ms = limit.as_millis() as u64;
        Self {
            stage,
            chain: vec![format!("no answer within {ms} ms")],
            sent: true,
            timed_out: true,
            timeout_ms: ms,
            ..Self::input("")
        }
    }
}

async fn schema(Json(req): Json<SchemaReq>) -> Json<Value> {
    let driver = req.driver.unwrap_or_default();
    let url = clean_url(&req.url.unwrap_or_default());
    let what = match driver.as_str() {
        "clickhouse" => "SHOW TABLES",
        "postgres" => PG_TABLES,
        "mysql" => "SHOW TABLES",
        "mongodb" => "listCollections",
        _ => "",
    };
    let attempt = Attempt::start(
        &format!("SCHEMA ({driver})"),
        &shown_url(&url),
        HashMap::new(),
        Value::from(what),
        what.len(),
    );
    let res: Result<Vec<String>, DbErr> = if url.is_empty() {
        Err(DbErr::input("missing connection url"))
    } else {
        let run = async {
            match driver.as_str() {
                "clickhouse" => ch_query(&url, what, 100_000, false, QUERY_TIMEOUT)
                    .await
                    .map(|r| {
                        r.data
                            .iter()
                            .filter_map(|x| {
                                x.get("name").and_then(|v| v.as_str()).map(String::from)
                            })
                            .collect()
                    }),
                "postgres" => pg_schema(&url).await,
                "mysql" => my_schema(&url).await,
                "mongodb" => mongo_schema(&url).await,
                other => Err(DbErr::input(format!("unknown driver {other}"))),
            }
        };
        within(QUERY_TIMEOUT, &driver, run).await
    };
    match res {
        Ok(tables) => {
            let bytes = serde_json::to_vec(&tables).map(|v| v.len()).unwrap_or(0);
            let log = attempt.succeeded(Reply {
                status: 0, // not HTTP: these protocols have no status line
                headers: &HashMap::new(),
                trailers: None,
                body: json!({
                    "count": tables.len(),
                    "first": tables.iter().take(LOG_ROWS).collect::<Vec<_>>(),
                }),
                bytes,
            });
            let refs: Vec<String> = tables.iter().map(|t| table_ref(&driver, t)).collect();
            Json(
                json!({ "ok": true, "tables": tables, "refs": refs, "durationMs": attempt.elapsed_ms(), "log": log }),
            )
        }
        Err(e) => fail(&attempt, &driver, &url, e).await,
    }
}

/// A connection URL as pasted: the quotes a `.env` or JSON line leaves around it (or at one end
/// only) come off, which no URL holds as they are. A `key=value` string keeps its own quotes.
pub(super) fn clean_url(raw: &str) -> String {
    let quote = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`');
    let bare = raw.trim_matches(quote);
    let scheme = bare.split_once("://").is_some_and(|(s, _)| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if scheme { bare } else { raw.trim() }.to_string()
}

/// A listed table as SQL names it, quoted for the driver so mixed case and odd characters
/// work: `"schema"."Table"` on Postgres (the list shows `schema.table`, or the bare name in
/// public), `` `t-1` `` on MySQL and ClickHouse; a MongoDB collection as it is.
fn table_ref(driver: &str, listed: &str) -> String {
    let dq = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let bq = |s: &str| format!("`{}`", s.replace('`', "``"));
    match driver {
        // the schema list splits at the first dot: a schema name with a dot is rare, a table's not
        "postgres" => match listed.split_once('.') {
            Some((schema, table)) => format!("{}.{}", dq(schema), dq(table)),
            None => dq(listed),
        },
        "mysql" | "clickhouse" => bq(listed),
        _ => listed.to_string(),
    }
}

#[derive(Deserialize)]
struct ColumnsReq {
    driver: Option<String>,
    url: Option<String>,
    /// The table (or collection) as the schema list named it.
    table: Option<String>,
}

/// One table's columns: name, type, whether it takes NULL, its default and key, in table order.
/// MongoDB has no columns: the fields of up to 100 documents, with the types seen in each.
async fn columns(Json(req): Json<ColumnsReq>) -> Json<Value> {
    let driver = req.driver.unwrap_or_default();
    let url = clean_url(&req.url.unwrap_or_default());
    let table = req.table.unwrap_or_default();
    let attempt = Attempt::start(
        &format!("COLUMNS ({driver})"),
        &shown_url(&url),
        HashMap::new(),
        Value::from(table.clone()),
        table.len(),
    );
    let res = if url.is_empty() || table.is_empty() {
        Err(DbErr::input("a connection url and a table are needed"))
    } else {
        within(QUERY_TIMEOUT, &driver, table_columns(&driver, &url, &table)).await
    };
    match res {
        Ok(cols) => {
            let log = attempt.succeeded(Reply {
                status: 0,
                headers: &HashMap::new(),
                trailers: None,
                body: json!({ "count": cols.len() }),
                bytes: 0,
            });
            Json(
                json!({ "ok": true, "table": table, "columns": cols, "durationMs": attempt.elapsed_ms(), "log": log }),
            )
        }
        Err(e) => fail(&attempt, &driver, &url, e).await,
    }
}

async fn table_columns(driver: &str, url: &str, table: &str) -> Result<Vec<Value>, DbErr> {
    let col = |name: &Value, ty: &Value, nullable: Value, default: &Value, key: &Value| json!({ "name": name, "type": ty, "nullable": nullable, "default": default, "key": key });
    let rows_of = |out: Out| out.rows;
    match driver {
        "postgres" => {
            let (schema, name) = table.split_once('.').unwrap_or(("public", table));
            let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
            let sql = format!(
                "select c.column_name, c.data_type, c.udt_name, c.is_nullable, c.column_default, \
                 (select string_agg(tc.constraint_type, ', ') from information_schema.key_column_usage k \
                  join information_schema.table_constraints tc on tc.constraint_name = k.constraint_name \
                  and tc.table_schema = k.table_schema where k.table_schema = c.table_schema \
                  and k.table_name = c.table_name and k.column_name = c.column_name) as key \
                 from information_schema.columns c where c.table_schema = {} and c.table_name = {} \
                 order by c.ordinal_position",
                lit(schema),
                lit(name)
            );
            let rows = rows_of(pg_run(url, &sql, true).await?);
            Ok(rows
                .iter()
                .map(|r| {
                    // a user-defined or array type reads better by its own name (citext, _int4)
                    let ty = if matches!(r["data_type"].as_str(), Some("USER-DEFINED" | "ARRAY")) {
                        &r["udt_name"]
                    } else {
                        &r["data_type"]
                    };
                    col(
                        &r["column_name"],
                        ty,
                        json!(r["is_nullable"] == "YES"),
                        &r["column_default"],
                        &r["key"],
                    )
                })
                .collect())
        }
        "mysql" => {
            let lit = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"));
            let sql = format!(
                "select column_name as name, column_type as type, is_nullable as nullable, column_default as dflt, column_key as k, extra \
                 from information_schema.columns where table_schema = database() and table_name = {} order by ordinal_position",
                lit(table)
            );
            let rows = rows_of(my_run(url, &sql, true).await?);
            Ok(rows
                .iter()
                .map(|r| {
                    let key = match (r["k"].as_str(), r["extra"].as_str()) {
                        (Some(k), Some(x)) if !k.is_empty() && !x.is_empty() => {
                            json!(format!("{k}, {x}"))
                        }
                        (Some(k), _) if !k.is_empty() => json!(k),
                        (_, Some(x)) if !x.is_empty() => json!(x),
                        _ => Value::Null,
                    };
                    col(
                        &r["name"],
                        &r["type"],
                        json!(r["nullable"] == "YES"),
                        &r["dflt"],
                        &key,
                    )
                })
                .collect())
        }
        "clickhouse" => {
            let rows = rows_of(
                ch_run(
                    url,
                    &format!("DESCRIBE TABLE {}", table_ref("clickhouse", table)),
                    true,
                    QUERY_TIMEOUT,
                )
                .await?,
            );
            Ok(rows
                .iter()
                .map(|r| {
                    let ty = r["type"].as_str().unwrap_or_default();
                    let dflt = match (r["default_type"].as_str(), r["default_expression"].as_str())
                    {
                        (Some(k), Some(e)) if !k.is_empty() => json!(format!("{k} {e}")),
                        _ => Value::Null,
                    };
                    col(
                        &r["name"],
                        &r["type"],
                        json!(ty.starts_with("Nullable(")),
                        &dflt,
                        &Value::Null,
                    )
                })
                .collect())
        }
        "mongodb" => {
            let (db, _) = mongo_db(url).await?;
            let coll = db.collection::<mongodb::bson::Document>(table);
            let mut cursor = coll
                .find(mongodb::bson::Document::new())
                .limit(100)
                .max_time(QUERY_TIMEOUT)
                .await
                .map_err(|e| mongo_err("query", &e, url))?;
            // field → (types seen, documents that have it), in the order first seen
            let mut order: Vec<String> = Vec::new();
            let mut seen: HashMap<String, (Vec<String>, usize)> = HashMap::new();
            let mut n = 0usize;
            while let Some(d) = cursor
                .try_next()
                .await
                .map_err(|e| mongo_err("query", &e, url))?
            {
                n += 1;
                for (k, v) in d.iter() {
                    let e = seen.entry(k.clone()).or_insert_with(|| {
                        order.push(k.clone());
                        (Vec::new(), 0)
                    });
                    let t = bson_type(v);
                    if !e.0.contains(&t) {
                        e.0.push(t);
                    }
                    e.1 += 1;
                }
            }
            Ok(order
                .iter()
                .map(|k| {
                    let (types, count) = &seen[k];
                    let key = if k == "_id" {
                        json!("_id")
                    } else {
                        Value::Null
                    };
                    col(
                        &json!(k),
                        &json!(types.join(" | ")),
                        json!(*count < n),
                        &Value::Null,
                        &key,
                    )
                })
                .collect())
        }
        other => Err(DbErr::input(format!("unknown driver {other}"))),
    }
}

/// A BSON value's type as MongoDB names it.
fn bson_type(v: &mongodb::bson::Bson) -> String {
    use mongodb::bson::Bson;
    match v {
        Bson::Double(_) => "double",
        Bson::String(_) => "string",
        Bson::Array(_) => "array",
        Bson::Document(_) => "object",
        Bson::Boolean(_) => "bool",
        Bson::Null => "null",
        Bson::RegularExpression(_) => "regex",
        Bson::Int32(_) => "int",
        Bson::Int64(_) => "long",
        Bson::Timestamp(_) => "timestamp",
        Bson::Binary(_) => "binData",
        Bson::ObjectId(_) => "objectId",
        Bson::DateTime(_) => "date",
        Bson::Decimal128(_) => "decimal",
        _ => "other",
    }
    .to_string()
}

async fn query(Json(req): Json<QueryReq>) -> Json<Value> {
    let driver = req.driver.unwrap_or_default();
    let (url, text, limit) = (clean_url(&req.url.unwrap_or_default()), req.query.unwrap_or_default(), query_limit(req.timeout_s));
    let how = req.how;
    let run = {
        let driver = driver.clone();
        async move {
            match how {
                How::Run | How::Read => run_query(driver, url, text, how == How::Read, limit).await,
                How::Try | How::Explain => look_into(driver, url, text, how, limit).await,
            }
        }
    };
    let Some(id) = req.id.filter(|i| !i.is_empty()) else {
        return run.await;
    };
    let stop = Arc::new(tokio::sync::Notify::new());
    running().insert(id.clone(), stop.clone());
    let out = tokio::select! {
        out = run => out,
        // dropping the run asks the database to stop the statement
        _ = stop.notified() => Json(json!({
            "ok": false,
            "cancelled": true,
            "stage": "query",
            "error": cancel_text(&driver),
        })),
    };
    running().remove(&id);
    out
}

/// Try or explain `query`: the answer has `tried` or `plan` in place of rows.
async fn look_into(driver: String, url: String, query: String, how: How, limit: Duration) -> Json<Value> {
    let trying = how == How::Try;
    let attempt = Attempt::start(&format!("{} ({driver})", if trying { "TRY" } else { "EXPLAIN" }), &shown_url(&url), HashMap::new(), Value::from(query.clone()), query.len());
    let run = async {
        if url.is_empty() {
            return Err(DbErr::input("missing connection url"));
        }
        if query.trim().is_empty() {
            return Err(DbErr::input("empty query"));
        }
        match (how, driver.as_str()) {
            (How::Try, "postgres") => try_out::postgres(&url, &query).await.map(|t| t.json()),
            (How::Try, "mysql") => try_out::mysql(&url, &query).await.map(|t| t.json()),
            (How::Try, _) => Err(DbErr::input("only Postgres and MySQL can take a change back")),
            _ => explain::explain(&driver, &url, &query, limit).await.map(explain::Plan::json),
        }
    };
    match within(limit, &driver, run).await {
        Ok(v) => {
            let bytes = serde_json::to_vec(&v).map_or(0, |b| b.len());
            let body = if trying { json!({ "affected": v["affected"], "keptNothing": true }) } else { v["findings"].clone() };
            let log = attempt.succeeded(Reply { status: 0, headers: &HashMap::new(), trailers: None, body, bytes });
            Json(json!({ "ok": true, (if trying { "tried" } else { "plan" }): v, "durationMs": attempt.elapsed_ms(), "log": log }))
        }
        Err(e) => fail(&attempt, &driver, &url, e).await,
    }
}

/// Run `query` and answer as the panel's query endpoint does. With `read_only`, the query must
/// be one that only reads (see [`read_only_refusal`]) and runs where the database itself
/// refuses writes: a read-only transaction, or ClickHouse's `readonly` setting. It is stopped once
/// `limit` passes, on the server too where the database keeps a limit of its own.
pub(crate) async fn run_query(
    driver: String,
    url: String,
    query: String,
    read_only: bool,
    limit: Duration,
) -> Json<Value> {
    let attempt = Attempt::start(
        &format!("QUERY ({driver})"),
        &shown_url(&url),
        HashMap::new(),
        Value::from(query.clone()),
        query.len(),
    );
    let refused = if read_only {
        read_only_refusal(&driver, &query)
    } else {
        None
    };
    let res: Result<Out, DbErr> = if url.is_empty() {
        Err(DbErr::input("missing connection url"))
    } else if query.trim().is_empty() {
        Err(DbErr::input("empty query"))
    } else if let Some(why) = refused {
        Err(DbErr::input(why))
    } else {
        let run = async {
            match driver.as_str() {
                "clickhouse" => ch_run(&url, &query, read_only, limit).await,
                "postgres" => pg_run(&url, &query, read_only).await,
                "mysql" => my_run(&url, &query, read_only).await,
                "mongodb" => mongo_run(&url, &query, read_only, limit).await,
                other => Err(DbErr::input(format!("unknown driver {other}"))),
            }
        };
        within(limit, &driver, run).await
    };
    match res {
        Ok(out) => {
            let bytes = serde_json::to_vec(&out.rows).map(|v| v.len()).unwrap_or(0);
            let log = attempt.succeeded(Reply {
                status: 0, // not HTTP: these protocols have no status line
                headers: &HashMap::new(),
                trailers: None,
                body: json!({
                    "columns": out.columns,
                    "rowCount": out.row_count,
                    "totalRows": out.total,
                    "affected": out.affected,
                    "truncated": out.truncated,
                    "wrote": out.wrote,
                    "firstRows": out.rows.iter().take(LOG_ROWS).collect::<Vec<_>>(),
                }),
                bytes,
            });
            Json(json!({
                "ok": true,
                "columns": out.columns,
                "rows": out.rows,
                "rowCount": out.row_count,
                "totalRows": out.total,
                "affected": out.affected,
                "truncated": out.truncated,
                "note": out.note,
                "wrote": out.wrote,
                "durationMs": attempt.elapsed_ms(),
                "log": log,
            }))
        }
        Err(e) => fail(&attempt, &driver, &url, e).await,
    }
}

/// The failure shape every panel shares: `{ ok:false, stage, error, detail, durationMs, log }`,
/// with the database's own hints added to the attempt's.
pub(super) async fn fail(attempt: &Attempt, driver: &str, raw_url: &str, e: DbErr) -> Json<Value> {
    // the database answered: no network probe or hint under a SQL or credentials error
    let (mut error, mut log) = if e.server {
        attempt.server_refused(e.stage, e.chain.clone(), "database")
    } else if e.sent {
        attempt
            .failed_with(e.stage, e.chain.clone(), e.timed_out, e.timeout_ms)
            .await
    } else {
        attempt.not_sent(e.stage, &e.chain.join(": "))
    };
    let mut extra = e.hints;
    let own = db_hints(driver, raw_url, &e.chain);
    // the database's TLS hint replaces the generic one, which points at Diag: Diag cannot read a
    // certificate behind Postgres's own TLS negotiation
    if let (false, Some(list)) = (own.is_empty(), error["hints"].as_array_mut()) {
        list.retain(|h| h.as_str() != Some(attempt::CERT_HINT));
    }
    extra.extend(own);
    if let Some(list) = error["hints"].as_array_mut() {
        for h in extra {
            let h = Value::from(h);
            if !list.contains(&h) {
                list.push(h);
            }
        }
    }
    log["error"] = error.clone();
    let message = if e.timed_out {
        error["message"].clone()
    } else {
        Value::from(e.chain.join(": "))
    };
    Json(json!({
        "ok": false,
        "stage": e.stage,
        "error": message,
        "detail": error,
        "durationMs": attempt.elapsed_ms(),
        "log": log,
    }))
}

/// Hints only a database failure can give: a certificate or TLS setting, rejected credentials.
fn db_hints(driver: &str, raw_url: &str, chain: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let all = chain.join(" | ").to_lowercase();
    // the same advice in each database's own words
    let words = match driver {
        "postgres" => Some((
            "the Mozilla list",
            "sslmode=verify-ca",
            "sslrootcert",
            "sslmode=require",
            "sslmode=prefer (TLS when offered) or sslmode=disable",
        )),
        "mysql" => Some((
            "this machine's trust store",
            "ssl-mode=VERIFY_CA",
            "ssl-ca",
            "ssl-mode=REQUIRED",
            "ssl-mode=PREFERRED (TLS when offered) or ssl-mode=DISABLED",
        )),
        _ => None,
    };
    // rustls (Postgres) and the system TLS (MySQL: macOS, OpenSSL, Windows) word these differently
    let has = |words: &[&str]| words.iter().any(|w| all.contains(w));
    if let Some((trusted, verify_ca, ca_param, require, no_tls)) = words {
        if all.contains("validity period in the certificate exceeds") {
            out.push(format!("macOS refuses server certificates valid for more than 825 days, whoever signed them (MySQL's auto-generated ones last 10 years). Use {require} to encrypt without checking, or give the server a certificate valid for 825 days or fewer."));
        } else if has(&[
            "not valid for name",
            "notvalidforname",
            "host name mismatch",
            "hostname mismatch",
            "target principal name is incorrect",
        ]) {
            out.push(format!("The certificate is valid but names another host: connect by the name it was issued for, or use {verify_ca} to check only who signed it."));
        } else if has(&[
            "invalid peer certificate",
            "certificate was not trusted",
            "certificate verify failed",
            "issued by an authority that is not trusted",
        ]) {
            out.push(format!("The server's certificate is not signed by a CA Conduit trusts ({trusted}). Cloud databases (RDS, Cloud SQL, Azure) and MySQL's own auto-generated certificates sign with their own CA: download it and add {ca_param}=/path/to/ca.pem, or use {require} to encrypt without checking the certificate."));
        } else if all.contains("server does not support tls")
            || all.contains("does not support ssl")
            || all.contains("does not have this capability")
        {
            out.push(format!("The server does not accept TLS: use {no_tls}."));
        }
    }
    if driver == "postgres" {
        let tls = pg_target(raw_url).map(|t| t.tls).unwrap_or(PgTls::Prefer);
        if all.contains("no encryption") || (all.contains("pg_hba.conf") && tls == PgTls::Disable) {
            out.push("The server accepts this client only over TLS: remove sslmode=disable, or set sslmode=require.".into());
        }
    }
    if driver == "mysql" && all.contains("secure transport") {
        out.push("The server accepts this user only over TLS (require_secure_transport): remove ssl-mode=DISABLED.".into());
    }
    if [
        "password authentication failed",
        "access denied",
        "authentication failed",
    ]
    .iter()
    .any(|w| all.contains(w))
    {
        out.push("The server rejected the credentials: check the user and password. Characters like @ : / # % in a password must be percent-encoded in the URL.".into());
    }
    out
}

/// The connection string as it may appear in a record: passwords replaced.
pub(super) fn shown_url(raw: &str) -> String {
    attempt::redact_url(raw)
}

/// Names made unique in order, so `SELECT a.id, b.id` keeps both columns: `id`, `id (2)`.
fn unique_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        let mut cand = n.clone();
        let mut k = 2;
        while out.contains(&cand) {
            cand = format!("{n} ({k})");
            k += 1;
        }
        out.push(cand);
    }
    out
}

// ---------- ClickHouse ----------

struct ChResult {
    columns: Vec<String>,
    data: Vec<Value>,
    /// reading stopped at the row or byte cap: more rows exist
    more: bool,
    /// the body when it is not the row format asked for (`FORMAT CSV`, `TSV`, `JSON`…)
    text: Option<String>,
    /// a statement that returns no result at all (INSERT, CREATE, ALTER…): the rows it wrote, as
    /// the server's summary header counts them
    written: Option<u64>,
}

/// The format the rows are asked in: one JSON array per line, so they can be counted as they
/// arrive and the read stopped at the cap instead of holding the whole result.
const CH_FORMAT: &str = "JSONCompactEachRowWithNamesAndTypes";
/// Asks for decimals and 64-bit integers (and wider) as text: as JSON numbers they lose digits.
const CH_QUOTED: &str =
    "&output_format_json_quote_64bit_integers=1&output_format_json_quote_decimals=1";
/// The most bytes of a result read, whatever the row count.
const CH_BYTES_MAX: usize = 16 * 1024 * 1024;

/// The lines of a 2xx body as rows: in [`CH_FORMAT`], names, types, then one array per row; in
/// any other format the body is kept as text, so a `FORMAT CSV` answer is shown rather than lost.
fn ch_parse(format: &str, lines: &[String], more: bool) -> Result<ChResult, DbErr> {
    if format != CH_FORMAT {
        let t = lines.join("\n");
        let t = t.trim_end_matches(['\r', '\n']);
        return Ok(ChResult {
            columns: vec![],
            data: vec![],
            more,
            text: (!t.is_empty()).then(|| t.to_string()),
            written: None,
        });
    }
    let columns: Vec<String> = lines
        .first()
        .and_then(|l| serde_json::from_str::<Vec<String>>(l).ok())
        .unwrap_or_default();
    let mut data = Vec::new();
    for line in lines.iter().skip(2).filter(|l| !l.trim().is_empty()) {
        // an exception after the first rows arrives as a line of text
        let Ok(Value::Array(values)) = serde_json::from_str::<Value>(line) else {
            return Err(DbErr {
                server: true,
                ..DbErr::msg("query", vec![line.trim().to_string()])
            });
        };
        let values = values.into_iter().map(js_safe);
        let row: serde_json::Map<String, Value> = columns.iter().cloned().zip(values).collect();
        data.push(Value::Object(row));
    }
    Ok(ChResult {
        columns,
        data,
        more,
        text: None,
        written: None,
    })
}

/// A text answer as rows of one `text` column, a line each.
fn ch_text_out(text: &str, more: bool) -> Out {
    let lines: Vec<Value> = text
        .lines()
        .take(ROWS_MAX + 1)
        .map(|l| json!({ "text": l }))
        .collect();
    let mut out = Out::capped(vec!["text".into()], lines);
    out.truncated = out.truncated || more;
    if out.truncated && !more {
        out.total = Some(text.lines().count() as u64);
    }
    out
}

/// Up to `max_lines` lines of `resp`'s body and at most [`CH_BYTES_MAX`] bytes, and whether
/// there was more. The rest is never read: dropping the response closes the connection.
async fn ch_lines(
    resp: reqwest::Response,
    max_lines: usize,
) -> Result<(Vec<String>, bool), reqwest::Error> {
    let mut stream = resp.bytes_stream();
    let mut buf: Vec<u8> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut read = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        read += chunk.len();
        buf.extend_from_slice(&chunk);
        while let Some(i) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=i).collect();
            lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
            if lines.len() >= max_lines {
                return Ok((lines, true));
            }
        }
        if read > CH_BYTES_MAX {
            return Ok((lines, true));
        }
    }
    if !buf.is_empty() {
        lines.push(String::from_utf8_lossy(&buf).into_owned());
    }
    Ok((lines, false))
}

/// An error body as text: in a JSON row format ClickHouse wraps the exception as `["Code: …"]`
/// after empty name and type lines.
fn ch_error_text(lines: &[String]) -> String {
    lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && *l != "[]")
        .map(|l| {
            serde_json::from_str::<Vec<String>>(l)
                .map(|v| v.join(" "))
                .unwrap_or_else(|_| l.to_string())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn ch_query(
    raw_url: &str,
    sql: &str,
    max_rows: usize,
    read_only: bool,
    limit: Duration,
) -> Result<ChResult, DbErr> {
    let mut u = Url::parse(raw_url).map_err(|e| DbErr::input(attempt::describe(&e)))?;
    let db = {
        let p = u.path().trim_start_matches('/');
        if p.is_empty() {
            "default".to_string()
        } else {
            p.to_string()
        }
    };
    let user = {
        let s = urldec(u.username());
        if s.is_empty() {
            "default".to_string()
        } else {
            s
        }
    };
    let pass = u.password().map(urldec).unwrap_or_default();
    let _ = u.set_username("");
    let _ = u.set_password(None);
    let origin = u.origin().ascii_serialization();
    // its own id, so a query stopped on the way can be killed by it
    let query_id = uuid::Uuid::new_v4().to_string();
    // readonly=2: no writes and no DDL, while the settings this request sends still apply;
    let endpoint = format!(
        "{origin}/?query_id={query_id}&database={}&default_format={CH_FORMAT}{}",
        urlenc(&db),
        // and a time limit the server keeps: it does not stop a query when the client goes away
        if read_only {
            format!("&readonly=2&max_execution_time={}", limit.as_secs().max(1))
        } else {
            String::new()
        }
    );

    let client = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(limit)
        .build()
        .map_err(|e| DbErr::of("request", &e))?;

    let net = |stage: &'static str, e: reqwest::Error| DbErr {
        timed_out: e.is_timeout(),
        timeout_ms: if e.is_connect() {
            CONNECT_TIMEOUT
        } else {
            limit
        }
        .as_millis() as u64,
        ..DbErr::of(stage, &e.without_url())
    };
    // a query still running when this is dropped is killed by its id, as the same user
    let kill = {
        let (client, origin, user, pass, id) = (
            client.clone(),
            origin.clone(),
            user.clone(),
            pass.clone(),
            query_id.clone(),
        );
        Kill(Some(Box::pin(async move {
            let _ = client
                .post(format!("{origin}/"))
                .header("X-ClickHouse-User", user)
                .header("X-ClickHouse-Key", pass)
                .body(format!("KILL QUERY WHERE query_id = '{id}' ASYNC"))
                .send()
                .await;
        })))
    };
    let send = |quoted: &str| {
        let at = format!("{endpoint}{quoted}");
        let (client, user, pass, net) = (&client, &user, &pass, &net);
        async move { ch_send(client, &at, user, pass, sql, max_rows, net).await }
    };
    let mut res = send(CH_QUOTED).await;
    // a user whose profile fixes the settings (readonly=1, a constraint) or an old server: the
    // query did not run, and is sent again without them
    if res.as_ref().is_err_and(ch_refused_quoting) {
        res = send("").await;
    }
    kill.disarm();
    res
}

/// Whether ClickHouse turned the request down for the settings of [`CH_QUOTED`], before running
/// it: READONLY (164), a constraint (452), or a setting it does not know (115).
fn ch_refused_quoting(e: &DbErr) -> bool {
    let said = e.chain.join(" ");
    said.contains("output_format_json_quote_")
        && ["Code: 164.", "Code: 452.", "Code: 115."]
            .iter()
            .any(|c| said.contains(c))
}

/// Sends `sql` and reads its answer (see [`ch_query`]).
async fn ch_send(
    client: &reqwest::Client,
    endpoint: &str,
    user: &str,
    pass: &str,
    sql: &str,
    max_rows: usize,
    net: &(dyn Fn(&'static str, reqwest::Error) -> DbErr + Sync),
) -> Result<ChResult, DbErr> {
    let resp = client
        .post(endpoint)
        .header("X-ClickHouse-User", user)
        .header("X-ClickHouse-Key", pass)
        .body(sql.to_string())
        .send()
        .await
        .map_err(|e| net("connect", e))?;

    let status = resp.status();
    let format = resp
        .headers()
        .get("x-clickhouse-format")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !status.is_success() {
        let (lines, _) = ch_lines(resp, 200).await.map_err(|e| net("body", e))?;
        let t = ch_error_text(&lines);
        let t = t.trim();
        let mut chain = vec![format!("HTTP {}", status.as_u16())];
        if !t.is_empty() {
            chain.push(t.to_string());
        }
        return Err(DbErr {
            server: true,
            ..DbErr::msg("query", chain)
        });
    }
    let written = ch_written(resp.headers().get("x-clickhouse-summary"));
    // names, types, and one row past the cap so a cut shows
    let (lines, more) = ch_lines(resp, max_rows + 3)
        .await
        .map_err(|e| net("body", e))?;
    // A statement that returns no result (INSERT, CREATE…) has an empty body: it is reported by
    // what it wrote, as Postgres reports it. The servers probed send no `X-ClickHouse-Format` for
    // one; a server that names the format anyway is told by it being ours, whose names line a
    // SELECT always sends, even matching nothing. A SELECT's body is empty only when it asked for
    // a format with no header (`FORMAT CSV`) and matched nothing.
    if (format.is_empty() || format == CH_FORMAT) && lines.iter().all(|l| l.trim().is_empty()) {
        return Ok(ChResult {
            columns: vec![],
            data: vec![],
            more: false,
            text: None,
            written: Some(written),
        });
    }
    ch_parse(&format, &lines, more)
}

/// The rows a statement wrote, from ClickHouse's `X-ClickHouse-Summary` header
/// (`{"written_rows":"3",…}`, the numbers as strings); 0 when it has none.
fn ch_written(summary: Option<&reqwest::header::HeaderValue>) -> u64 {
    summary
        .and_then(|v| serde_json::from_slice::<Value>(v.as_bytes()).ok())
        .and_then(|j| match &j["written_rows"] {
            Value::String(n) => n.parse().ok(),
            n => n.as_u64(),
        })
        .unwrap_or(0)
}

async fn ch_run(url: &str, query: &str, read_only: bool, limit: Duration) -> Result<Out, DbErr> {
    let r = ch_query(url, query, ROWS_MAX, read_only, limit).await?;
    if let Some(n) = r.written {
        return Ok(Out::affected(n));
    }
    if let Some(text) = r.text {
        return Ok(ch_text_out(&text, r.more));
    }
    let mut out = Out::capped(r.columns, r.data);
    out.truncated = out.truncated || r.more;
    Ok(out)
}

// ---------- Postgres ----------

const PG_TABLES: &str = "select table_schema, table_name from information_schema.tables \
     where table_schema not in ('pg_catalog','information_schema') order by 1,2";

/// What a connection string asks of TLS, in libpq's terms. `prefer` (the default) and `require`
/// encrypt without checking the certificate, as psql does; `verify-ca` checks it is signed by a
/// trusted CA, `verify-full` also that it names the host.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PgTls {
    Disable,
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// A connection string split into what tokio-postgres parses and the TLS settings it does not:
/// it knows only `disable` / `prefer` / `require` and refuses `sslrootcert`, so those are taken out
/// here and applied by [`pg_tls`].
#[derive(Debug, PartialEq)]
struct PgTarget {
    conn: String,
    tls: PgTls,
    /// a PEM file of CAs to trust instead of the bundled Mozilla list
    root_cert: Option<String>,
}

fn pg_target(raw: &str) -> Result<PgTarget, String> {
    let mut mode = None;
    let mut root_cert = None;
    let mut take = |key: &str, value: String| -> Result<bool, String> {
        match key {
            "sslmode" => {
                mode = Some(match value.as_str() {
                    "disable" => PgTls::Disable,
                    // `allow` tries plaintext first; tokio-postgres cannot, and prefer reaches the same servers
                    "allow" | "prefer" => PgTls::Prefer,
                    "require" => PgTls::Require,
                    "verify-ca" => PgTls::VerifyCa,
                    "verify-full" => PgTls::VerifyFull,
                    other => return Err(format!("sslmode={other} is not one of disable, allow, prefer, require, verify-ca, verify-full")),
                });
                Ok(true)
            }
            "sslrootcert" => {
                root_cert = Some(value);
                Ok(true)
            }
            _ => Ok(false),
        }
    };

    let url_form = raw.starts_with("postgres://") || raw.starts_with("postgresql://");
    let conn = if url_form {
        match raw.split_once('?') {
            None => raw.to_string(),
            Some((base, query)) => {
                let mut kept = Vec::new();
                for pair in query.split('&').filter(|p| !p.is_empty()) {
                    let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                    let v = percent_encoding::percent_decode_str(v)
                        .decode_utf8_lossy()
                        .into_owned();
                    if !take(k, v)? {
                        kept.push(pair);
                    }
                }
                if kept.is_empty() {
                    base.to_string()
                } else {
                    format!("{base}?{}", kept.join("&"))
                }
            }
        }
    } else {
        let mut kept = Vec::new();
        for (k, v, raw_pair) in pg_kv_pairs(raw)? {
            if !take(k, v)? {
                kept.push(raw_pair);
            }
        }
        kept.join(" ")
    };
    let mut tls = mode.unwrap_or(PgTls::Prefer);
    // libpq: a root certificate with sslmode=require checks the chain, as verify-ca does
    if tls == PgTls::Require && root_cert.is_some() {
        tls = PgTls::VerifyCa;
    }
    // stated even when it is the default, since the connector offers TLS to every connection
    let mode = match tls {
        PgTls::Disable => "disable",
        PgTls::Prefer => "prefer",
        PgTls::Require | PgTls::VerifyCa | PgTls::VerifyFull => "require",
    };
    let conn = if !url_form {
        format!("{conn} sslmode={mode}").trim_start().to_string()
    } else if conn.contains('?') {
        format!("{conn}&sslmode={mode}")
    } else {
        format!("{conn}?sslmode={mode}")
    };
    Ok(PgTarget {
        conn,
        tls,
        root_cert,
    })
}

/// The `key=value` pairs of a libpq keyword string (`host=h dbname='my db'`): key, unquoted value,
/// and the pair as written.
fn pg_kv_pairs(raw: &str) -> Result<Vec<(&str, String, &str)>, String> {
    let mut out = Vec::new();
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == b.len() {
            break;
        }
        let start = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = &raw[start..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == b.len() || b[i] != b'=' {
            return Err(format!("`{key}` in the connection string has no `=value`"));
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'\'' {
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err(format!("the quoted value of `{key}` is not closed")),
                    Some(b'\'') => {
                        i += 1;
                        break;
                    }
                    Some(b'\\') if i + 1 < b.len() => {
                        // the character escaped, whole: it may take more than one byte
                        let c = raw[i + 1..].chars().next().unwrap_or_default();
                        value.push(c);
                        i += 1 + c.len_utf8();
                    }
                    Some(_) => {
                        let c = raw[i..].chars().next().unwrap_or_default();
                        value.push(c);
                        i += c.len_utf8();
                    }
                }
            }
        } else {
            let v0 = i;
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            value.push_str(&raw[v0..i]);
        }
        out.push((key, value, &raw[start..i]));
    }
    Ok(out)
}

/// The TLS connector for `target`: the CAs it trusts (its root certificate file, else the bundled
/// Mozilla list) and how much of the certificate it checks.
fn pg_tls(target: &PgTarget) -> Result<tokio_postgres_rustls::MakeRustlsConnect, DbErr> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::CertificateDer;

    let mut roots = rustls::RootCertStore::empty();
    match target.root_cert.as_deref() {
        // `system` (libpq 16) means the usual trusted CAs: here, the bundled list
        None | Some("system") => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
        Some(path) => {
            let read = |path: &str| -> Result<Vec<CertificateDer<'static>>, String> {
                CertificateDer::pem_file_iter(path)
                    .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
                    .map_err(|e| e.to_string())
            };
            let certs = read(path).map_err(|e| {
                DbErr::input(format!(
                    "sslrootcert={path} could not be read as PEM certificates: {e}"
                ))
            })?;
            if certs.is_empty() {
                return Err(DbErr::input(format!(
                    "sslrootcert={path} holds no PEM certificate"
                )));
            }
            for c in certs {
                roots.add(c).map_err(|e| {
                    DbErr::input(format!(
                        "a certificate in sslrootcert={path} is not usable: {e}"
                    ))
                })?;
            }
        }
    }
    // ring, as installed in `serve` (see the note there)
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_err = |e: rustls::Error| DbErr::input(format!("TLS could not be set up: {e}"));
    let inner = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .map_err(|e| DbErr::input(format!("TLS could not be set up: {e}")))?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls_err)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PgVerifier {
            tls: target.tls,
            inner,
        }))
        .with_no_client_auth();
    Ok(tokio_postgres_rustls::MakeRustlsConnect::new(config))
}

/// Checks a Postgres server's certificate as far as its sslmode asks. The handshake signatures are
/// always verified, so even an unchecked certificate is one the server holds the key for.
#[derive(Debug)]
struct PgVerifier {
    tls: PgTls,
    inner: Arc<rustls::client::WebPkiServerVerifier>,
}

impl rustls::client::danger::ServerCertVerifier for PgVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        use rustls::client::danger::ServerCertVerified;
        use rustls::CertificateError::{NotValidForName, NotValidForNameContext};
        match self.tls {
            PgTls::VerifyFull => {
                self.inner
                    .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            }
            PgTls::VerifyCa => match self.inner.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp,
                now,
            ) {
                Err(rustls::Error::InvalidCertificate(
                    NotValidForName | NotValidForNameContext { .. },
                )) => Ok(ServerCertVerified::assertion()),
                other => other,
            },
            PgTls::Disable | PgTls::Prefer | PgTls::Require => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn pg_err(stage: &'static str, e: &tokio_postgres::Error) -> DbErr {
    let mut d = DbErr::of(stage, e);
    if let Some(db) = e.as_db_error() {
        d.server = true;
        let mut h = format!("Postgres error code {}", db.code().code());
        if let Some(tokio_postgres::error::ErrorPosition::Original(p)) = db.position() {
            h.push_str(&format!(", at character {p} of the query"));
        }
        d.hints.push(h);
    }
    d
}

/// A client and the task driving its connection. The task's own error (the socket reset, the
/// server shut down) is what explains a later "connection closed", so [`Pg::err`] adds it.
/// Dropping a `Pg` ends the connection, so rows not read yet stop coming.
struct Pg {
    client: tokio_postgres::Client,
    /// kept for the cancel request, which opens its own connection the same way
    tls: tokio_postgres_rustls::MakeRustlsConnect,
    conn: Option<tokio::task::JoinHandle<Result<(), tokio_postgres::Error>>>,
}

impl Pg {
    async fn err(&mut self, stage: &'static str, e: &tokio_postgres::Error) -> DbErr {
        let mut d = pg_err(stage, e);
        if d.server {
            return d;
        }
        if let Some(mut task) = self.conn.take() {
            if let Ok(Ok(Err(ce))) = tokio::time::timeout(PG_CONN_GRACE, &mut task).await {
                add_causes(&mut d.chain, attempt::chain(&ce));
            }
        }
        d
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        if let Some(t) = &self.conn {
            t.abort();
        }
    }
}

/// `more` appended to `chain`, skipping any message already in it.
fn add_causes(chain: &mut Vec<String>, more: Vec<String>) {
    for m in more {
        if !chain.contains(&m) {
            chain.push(m);
        }
    }
}

/// Asks Postgres to cancel the running statement if dropped while armed: a query stopped by
/// [`within`] would otherwise keep running on the server after its connection is gone.
struct PgCancel(
    Option<(
        tokio_postgres::CancelToken,
        tokio_postgres_rustls::MakeRustlsConnect,
    )>,
);

impl PgCancel {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for PgCancel {
    fn drop(&mut self) {
        if let Some((token, tls)) = self.0.take() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    let _ = token.cancel_query(tls).await;
                });
            }
        }
    }
}

/// Runs its stop request if dropped while armed: a MySQL or ClickHouse statement stopped by
/// [`within`] or Cancel would otherwise keep running on the server after its connection is gone.
struct Kill(Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>);

impl Kill {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for Kill {
    fn drop(&mut self) {
        if let Some(stop) = self.0.take() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(stop);
            }
        }
    }
}

async fn pg_connect(url: &str) -> Result<Pg, DbErr> {
    let target = pg_target(url).map_err(DbErr::input)?;
    let tls = pg_tls(&target)?;
    let connecting = tokio_postgres::connect(&target.conn, tls.clone());
    let (client, connection) = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Err(_) => return Err(DbErr::timeout("connect", CONNECT_TIMEOUT)),
        Ok(Err(e)) => return Err(pg_err("connect", &e)),
        Ok(Ok(pair)) => pair,
    };
    let conn = tokio::spawn(connection);
    Ok(Pg {
        client,
        tls,
        conn: Some(conn),
    })
}

async fn pg_schema(url: &str) -> Result<Vec<String>, DbErr> {
    let mut pg = pg_connect(url).await?;
    let rows = match pg.client.query(PG_TABLES, &[]).await {
        Ok(r) => r,
        Err(e) => return Err(pg.err("query", &e).await),
    };
    Ok(rows
        .iter()
        .map(|r| {
            let s: String = r.get(0);
            let t: String = r.get(1);
            if s == "public" {
                t
            } else {
                format!("{s}.{t}")
            }
        })
        .collect())
}

async fn pg_run(url: &str, query: &str, read_only: bool) -> Result<Out, DbErr> {
    let mut pg = pg_connect(url).await?;
    if read_only {
        // the transaction is never committed: closing the connection rolls it back
        if let Err(e) = pg.client.batch_execute("BEGIN TRANSACTION READ ONLY").await {
            return Err(pg.err("query", &e).await);
        }
    }
    let cancel = PgCancel(Some((pg.client.cancel_token(), pg.tls.clone())));
    let res = match pg_rows(&pg.client, query).await {
        // a script of several statements cannot be prepared: it runs as one simple query
        Err(e) if !read_only && pg_is_script(&e) => pg_script(&pg.client, query).await,
        r => r,
    };
    cancel.disarm();
    match res {
        Ok(out) => Ok(out),
        Err(e) => Err(pg.err("query", &e).await),
    }
}

/// Whether Postgres refused to prepare `query` because it holds more than one statement.
fn pg_is_script(e: &tokio_postgres::Error) -> bool {
    e.as_db_error().is_some_and(|d| {
        d.message()
            .contains("cannot insert multiple commands into a prepared statement")
    })
}

/// Several statements run in one go, in one implicit transaction unless the script says
/// otherwise: the last one's result is shown, its values as the text Postgres sends (the
/// simple protocol has no types).
async fn pg_script(
    client: &tokio_postgres::Client,
    query: &str,
) -> Result<Out, tokio_postgres::Error> {
    use tokio_postgres::SimpleQueryMessage as M;
    let mut statements = 0usize;
    let mut last = Out::affected(0);
    let mut names: Vec<String> = Vec::new();
    let mut rows: Vec<Value> = Vec::new();
    // read as it comes: only the rows shown are held, however many a statement returns
    let stream = client.simple_query_raw(query).await?;
    futures_util::pin_mut!(stream);
    while let Some(m) = stream.try_next().await? {
        match m {
            M::RowDescription(cols) => {
                names = unique_names(cols.iter().map(|c| c.name().to_string()));
                rows.clear();
            }
            M::Row(r) => {
                if rows.len() <= ROWS_MAX {
                    let obj: serde_json::Map<String, Value> = names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| (n.clone(), r.get(i).map_or(Value::Null, Value::from)))
                        .collect();
                    rows.push(Value::Object(obj));
                }
            }
            M::CommandComplete(n) => {
                statements += 1;
                last = if names.is_empty() {
                    Out::affected(n)
                } else {
                    Out::capped(std::mem::take(&mut names), std::mem::take(&mut rows))
                };
            }
            _ => {}
        }
    }
    last.note = Some(format!(
        "Ran {statements} statements in one go; this is the last one's result{}. Each Run opens its own connection, so SET, BEGIN and temporary tables last for that Run only.",
        if last.affected.is_none() { ", its values as text" } else { "" }
    ));
    Ok(last)
}

/// Runs `query` and reads at most [`ROWS_MAX`] + 1 rows; the rest are never read (the
/// connection is closed when the caller drops it).
async fn pg_rows(
    client: &tokio_postgres::Client,
    query: &str,
) -> Result<Out, tokio_postgres::Error> {
    let stmt = client.prepare(query).await?;
    if stmt.columns().is_empty() {
        // INSERT / UPDATE / DELETE / DDL without RETURNING: report what it touched
        return Ok(Out::affected(client.execute(&stmt, &[]).await?));
    }
    let names = unique_names(stmt.columns().iter().map(|c| c.name().to_string()));
    let stream = client
        .query_raw(
            &stmt,
            std::iter::empty::<&dyn tokio_postgres::types::ToSql>(),
        )
        .await?;
    futures_util::pin_mut!(stream);
    let mut rows = Vec::new();
    while rows.len() <= ROWS_MAX {
        match stream.try_next().await? {
            Some(r) => rows.push(pg_row_to_json(&r, &names)),
            None => break,
        }
    }
    Ok(Out::capped(names, rows))
}

/// A column's value as the server sent it (binary format), whatever its type.
struct PgRaw<'a>(&'a [u8]);

impl<'a> FromSql<'a> for PgRaw<'a> {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        Ok(PgRaw(raw))
    }
    fn accepts(_: &Type) -> bool {
        true
    }
}

fn pg_row_to_json(row: &tokio_postgres::Row, names: &[String]) -> Value {
    let mut obj = serde_json::Map::new();
    for (i, col) in row.columns().iter().enumerate() {
        let val = match row.try_get::<_, Option<PgRaw>>(i) {
            Ok(Some(raw)) => pg_value(col.type_(), raw.0),
            Ok(None) => Value::Null,
            Err(e) => Value::from(format!("<could not read {}: {e}>", col.type_().name())),
        };
        obj.insert(names[i].clone(), val);
    }
    Value::Object(obj)
}

/// The largest integer a JavaScript number holds exactly (2^53 - 1).
const JS_SAFE_INT: u64 = 9_007_199_254_740_991;

/// `v` with every integer a JavaScript number cannot hold exactly turned into its decimal text,
/// nested ones included (JSON columns, documents). The UI parses results as JSON, which would
/// silently round a 64-bit id such as `1234567890123456789` to `1234567890123456800`; as text
/// every digit survives. Integers within range stay numbers.
pub(super) fn js_safe(v: Value) -> Value {
    safe_with(v, &|text| Value::String(text))
}

/// `v` with every integer beyond a JavaScript number's range passed to `wrap` as its text.
fn safe_with(v: Value, wrap: &dyn Fn(String) -> Value) -> Value {
    match v {
        Value::Number(n) => {
            let too_big = n.as_u64().is_some_and(|u| u > JS_SAFE_INT)
                || n.as_i64().is_some_and(|i| i.unsigned_abs() > JS_SAFE_INT);
            if too_big {
                wrap(n.to_string())
            } else {
                Value::Number(n)
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(|v| safe_with(v, wrap)).collect()),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k, safe_with(v, wrap)))
                .collect(),
        ),
        other => other,
    }
}

/// SQL statements that only read; anything else is refused before it reaches the database.
const SQL_READ_VERBS: [&str; 8] = [
    "select", "with", "show", "explain", "describe", "desc", "values", "table",
];

/// MongoDB commands that only read: one list with the panel's (`src/lib/mongo-reads.json`).
pub(super) static MONGO_READ_COMMANDS: once_cell::sync::Lazy<Vec<String>> = once_cell::sync::Lazy::new(|| {
    let file: Value = serde_json::from_str(include_str!("../../../../src/lib/mongo-reads.json"))
        .expect("src/lib/mongo-reads.json is valid JSON");
    file["commands"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
});

/// Why `query` may not run as a read, or `None` when it may. The database's own read-only mode
/// is the guard that counts; this refuses early, with a reason, what it would refuse anyway, and
/// what it would not: DDL (which MySQL commits outside any transaction), `SELECT … INTO` (a new
/// table, or a file on the server), `EXPLAIN ANALYZE` (which runs the statement), MySQL's
/// executable comments, and Mongo's `$out` and `$merge`.
///
/// Known gap: a function defined in the database that writes through a back door (its own
/// dblink call, an extension) is not seen here. Left so because only the database knows what its
/// functions do; a read-only database user is the complete guard.
pub(crate) fn read_only_refusal(driver: &str, query: &str) -> Option<String> {
    if driver == "mongodb" {
        let q: Value = serde_json::from_str(query).ok()?; // invalid JSON fails later, with why
        if let Some(name) = q
            .get("command")
            .and_then(Value::as_object)
            .and_then(|c| c.keys().next())
        {
            if !MONGO_READ_COMMANDS.contains(&name.to_lowercase()) {
                return Some(format!("the MongoDB command {name} is not a read"));
            }
        }
        // what writes, and what runs JavaScript on the server (it can hold it for as long as
        // the script likes), at any depth
        fn refused(v: &Value) -> Option<&'static str> {
            match v {
                Value::Object(o) => o.iter().find_map(|(k, v)| match k.as_str() {
                    "$out" | "$merge" => Some("$out and $merge write; a read cannot use them"),
                    "$where" | "$function" | "$accumulator" => {
                        Some("$where, $function and $accumulator run JavaScript on the server; a read cannot use them")
                    }
                    _ => refused(v),
                }),
                Value::Array(a) => a.iter().find_map(refused),
                _ => None,
            }
        }
        return refused(&q).map(str::to_string);
    }
    let lower = query.to_lowercase();
    // MySQL runs `/*! … */` and MariaDB `/*M! … */` as code, outside what the first word shows
    let squeezed: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if squeezed.contains("/*!") || squeezed.contains("/*m!") {
        return Some("executable comments (/*! … */, /*M! … */) are not allowed in a read".into());
    }
    // the first word after comments, spaces and opening brackets
    let mut rest = lower.as_str();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
        if let Some(r) = rest.strip_prefix("--").or_else(|| rest.strip_prefix('#')) {
            rest = r.split_once('\n').map(|(_, r)| r).unwrap_or("");
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map(|(_, r)| r).unwrap_or("");
        } else {
            break;
        }
    }
    let verb: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if !SQL_READ_VERBS.contains(&verb.as_str()) {
        return Some(format!(
            "only {} can run as a read; this starts with \"{verb}\"",
            SQL_READ_VERBS.join(", ").to_uppercase()
        ));
    }
    if lower
        .split_whitespace()
        .collect::<String>()
        .contains("u&\"")
    {
        return Some("U&\"…\" names are not allowed in a read; write the name plainly".into());
    }
    // every way the dialect's settings could read the quotes and comments; what any one of them
    // finds refuses the query
    for d in dialects(driver) {
        let scan = match calls_in(&lower, d) {
            Ok(scan) => scan,
            Err(why) => return Some(why),
        };
        // one statement: what follows a `;` would not be the read the first word shows (the
        // servers refuse it too, but this says why)
        if let Some(k) = scan.words.iter().position(|w| w == ";") {
            if scan.words[k..].iter().any(|w| w != ";") {
                return Some("one statement at a time in a read: this has more after a `;`".into());
            }
        }
        if let Some(why) = refused_words(driver, &verb, &scan.words) {
            return Some(why);
        }
        if let Some(f) = scan
            .calls
            .iter()
            .find_map(|n| SQL_REFUSED_CALLS.iter().find(|f| matches_call(f, n)))
        {
            return Some(format!(
                "{f}() is not allowed in a read: it acts on the server, reads its files, reaches other hosts, runs text as SQL or stalls"
            ));
        }
    }
    None
}

/// Why the words of a query (outside strings and comments) make it more than a read.
fn refused_words(driver: &str, verb: &str, words: &[String]) -> Option<String> {
    let has = |w: &str| words.iter().any(|x| x == w);
    if verb == "explain" && (has("analyze") || has("analyse")) {
        return Some("EXPLAIN ANALYZE runs the statement it explains".into());
    }
    if has("into") {
        return Some("SELECT … INTO writes (a new table, a file or a variable)".into());
    }
    // a ClickHouse query may change its own settings: the time limit and read-only mode included
    if driver == "clickhouse" && has("settings") {
        return Some(
            "a SETTINGS clause is not allowed in a read: it could lift the read's time limit"
                .into(),
        );
    }
    // locking reads hold rows until the transaction ends, blocking the application
    let phrase = format!(" {} ", words.join(" "));
    for lock in [
        "for update",
        "for share",
        "for no key update",
        "for key share",
        "lock in share mode",
    ] {
        if phrase.contains(&format!(" {lock} ")) {
            return Some(format!(
                "a locking read ({}) blocks other writers; read without it",
                lock.to_uppercase()
            ));
        }
    }
    None
}

/// How a dialect reads quotes and comments, for finding the functions a query calls.
#[derive(Clone, Copy, Debug)]
struct Dialect {
    /// `\` escapes the next character inside `'…'`
    backslash: bool,
    /// `"…"` is a string (MySQL without ANSI_QUOTES), not a name
    dquote_string: bool,
    /// `#` starts a comment to the end of the line
    hash_comment: bool,
    /// `/* /* */ */` nests (Postgres)
    nested_comments: bool,
    /// `$tag$…$tag$` is a string (Postgres; ClickHouse heredocs)
    dollar_quotes: bool,
    /// `--` starts a comment only before a space or the end (MySQL: `1--1` is `1 - -1`)
    dash_needs_space: bool,
    /// `E'…'` reads backslash escapes whatever the setting (Postgres)
    e_strings: bool,
    /// `\` escapes inside `` `…` `` (ClickHouse; MySQL reads it as a plain character)
    backtick_escapes: bool,
}

/// What a query holds outside strings and comments, as one dialect reads it.
struct Scan {
    /// names followed by `(`
    calls: Vec<String>,
    /// every unquoted word, in order, with `;` where a statement ends
    words: Vec<String>,
}

/// The readings of `driver`'s SQL to check: one for each way a server setting could change how
/// quotes and comments are read (`standard_conforming_strings`, `NO_BACKSLASH_ESCAPES`,
/// `ANSI_QUOTES`), so text the check takes for a string or a comment is never code to the server.
fn dialects(driver: &str) -> Vec<Dialect> {
    if !matches!(driver, "postgres" | "mysql" | "clickhouse") {
        return ["postgres", "mysql", "clickhouse"]
            .iter()
            .flat_map(|d| dialects(d))
            .collect();
    }
    let mut out = Vec::new();
    for backslash in [false, true] {
        for dquote_string in [false, true] {
            for hash_comment in [false, true] {
                for nested_comments in [false, true] {
                    for dollar_quotes in [false, true] {
                        let fits = match driver {
                            "postgres" => {
                                !dquote_string && !hash_comment && nested_comments && dollar_quotes
                            }
                            "mysql" => hash_comment && !nested_comments && !dollar_quotes,
                            "clickhouse" => backslash && !dquote_string && hash_comment,
                            _ => true,
                        };
                        if fits {
                            out.push(Dialect {
                                backslash,
                                dquote_string,
                                hash_comment,
                                nested_comments,
                                dollar_quotes,
                                dash_needs_space: driver == "mysql",
                                e_strings: driver == "postgres",
                                backtick_escapes: driver == "clickhouse",
                            });
                        }
                    }
                }
            }
        }
    }
    out
}

/// The names `sql` (lower case) calls, as dialect `d` reads it: a name followed by `(`, with only
/// spaces and comments between. Strings are passed over; a quoted name counts without its quotes
/// (`"pg_sleep"(1)`), and so does a qualified one (`pg_catalog.pg_sleep(1)`). A name after `AS`
/// or `WITH` names an alias or a CTE, not a call. A quoted name with a backslash or a non-ASCII
/// letter called as a function is refused: the server may read it as another name.
fn calls_in(sql: &str, d: Dialect) -> Result<Scan, String> {
    let c: Vec<char> = sql.chars().collect();
    let n = c.len();
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$';
    // the end of a comment starting at `i`, or `None` when none starts there
    let comment_end = |i: usize| -> Option<usize> {
        let line = |from: usize| (from..n).find(|&j| c[j] == '\n').unwrap_or(n);
        if c[i] == '-'
            && c.get(i + 1) == Some(&'-')
            && (!d.dash_needs_space
                || c.get(i + 2)
                    .is_none_or(|x| x.is_whitespace() || x.is_control()))
        {
            return Some(line(i));
        }
        if c[i] == '#' && d.hash_comment {
            return Some(line(i));
        }
        if c[i] == '/' && c.get(i + 1) == Some(&'*') {
            let (mut depth, mut j) = (1, i + 2);
            while j < n && depth > 0 {
                if c[j] == '*' && c.get(j + 1) == Some(&'/') {
                    depth -= 1;
                    j += 2;
                } else if d.nested_comments && c[j] == '/' && c.get(j + 1) == Some(&'*') {
                    depth += 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            return Some(j);
        }
        None
    };
    // the end of a quoted run opened by `q` at `i`, and its content
    let quoted = |i: usize, q: char, escapes: bool| -> (usize, String) {
        let (mut j, mut text) = (i + 1, String::new());
        while j < n {
            if escapes && c[j] == '\\' {
                text.push(c[j]);
                if let Some(&x) = c.get(j + 1) {
                    text.push(x);
                }
                j += 2;
            } else if c[j] == q {
                if c.get(j + 1) == Some(&q) {
                    text.push(q);
                    j += 2;
                } else {
                    return (j + 1, text);
                }
            } else {
                text.push(c[j]);
                j += 1;
            }
        }
        (n, text)
    };
    let mut names = Vec::new();
    let mut words = Vec::new();
    let mut prev_word = String::new();
    let mut i = 0;
    while i < n {
        if let Some(end) = comment_end(i) {
            i = end;
            continue;
        }
        let ch = c[i];
        let (name, is_quoted, end) = match ch {
            '\'' => {
                let e_string =
                    d.e_strings && i >= 1 && c[i - 1] == 'e' && (i < 2 || !ident(c[i - 2]));
                i = quoted(i, '\'', d.backslash || e_string).0;
                continue;
            }
            '"' if d.dquote_string => {
                i = quoted(i, '"', d.backslash).0;
                continue;
            }
            '$' if d.dollar_quotes => {
                // `$tag$` opens a string closed by the same `$tag$`; `$1` is a parameter
                let tag_end = (i + 1..n).find(|&j| !(c[j].is_alphanumeric() || c[j] == '_'));
                match tag_end {
                    Some(t) if c[t] == '$' && !c.get(i + 1).is_some_and(char::is_ascii_digit) => {
                        let tag: String = c[i..=t].iter().collect();
                        let body: String = c[t + 1..].iter().collect();
                        i = match body.find(&tag) {
                            Some(k) => t + 1 + body[..k].chars().count() + tag.chars().count(),
                            None => n,
                        };
                        continue;
                    }
                    _ => {
                        i += 1;
                        continue;
                    }
                }
            }
            '"' | '`' => {
                let (end, text) = quoted(i, ch, ch == '`' && d.backtick_escapes);
                (text, true, end)
            }
            ch if ident(ch) => {
                let end = (i..n).find(|&j| !ident(c[j])).unwrap_or(n);
                (c[i..end].iter().collect::<String>(), false, end)
            }
            ';' => {
                // the end of a statement, kept as a word so what comes after one can be seen
                words.push(";".into());
                prev_word = String::new();
                i += 1;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        };
        // what follows the name, past spaces and comments
        let mut j = end;
        loop {
            while j < n && c[j].is_whitespace() {
                j += 1;
            }
            match (j < n).then(|| comment_end(j)).flatten() {
                Some(e) => j = e,
                None => break,
            }
        }
        if j < n && c[j] == '(' && prev_word != "as" && prev_word != "with" {
            if is_quoted && (name.contains('\\') || !name.is_ascii()) {
                return Err(
                    "a quoted name with a backslash or a non-ASCII letter cannot be called in a read; write the name plainly"
                        .into(),
                );
            }
            names.push(name.clone());
        }
        if !is_quoted {
            words.push(name.clone());
        }
        prev_word = if is_quoted { String::new() } else { name };
        i = end;
    }
    Ok(Scan {
        calls: names,
        words,
    })
}

/// Whether `name` is the refused call `pattern`: the same name, or any name starting with it
/// when the pattern ends in `*`.
fn matches_call(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

/// Functions refused in a read even though a read-only transaction allows them: ones that act on
/// the server or other sessions, read the server's own files, run SQL over another connection
/// (outside the read-only transaction), reach other hosts (ClickHouse table functions), or stall
/// the database. A name ending in `*` refuses every function that starts with it.
const SQL_REFUSED_CALLS: &[&str] = &[
    // Postgres
    "pg_terminate_backend",
    "pg_cancel_backend",
    "pg_signal_backend",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_*",
    "pg_stat_file",
    "pg_file_*",
    "lo_*",
    "dblink*",
    "pg_advisory_*",
    "pg_try_advisory_*",
    "pg_sleep*",
    "pg_drop_replication_slot",
    "pg_create_physical_replication_slot",
    "pg_create_logical_replication_slot",
    "pg_replication_origin_*",
    "pg_logical_emit_message",
    "pg_switch_wal",
    "pg_promote",
    "pg_log_backend_memory_contexts",
    // run text given to them as SQL
    "query_to_xml*",
    "cursor_to_xml*",
    "database_to_xml*",
    "schema_to_xml*",
    "table_to_xml*",
    "ts_stat",
    "ts_rewrite",
    "pg_backup_start",
    "pg_start_backup",
    "pg_backup_stop",
    "pg_stop_backup",
    "pg_create_restore_point",
    "pg_stat_reset*",
    "pg_wal_replay_*",
    // MySQL
    "load_file",
    "sleep",
    "benchmark",
    "get_lock",
    "source_pos_wait",
    "master_pos_wait",
    "wait_for_executed_gtid_set",
    "wait_until_sql_thread_after_gtids",
    // ClickHouse table functions that read files or reach other systems
    "url",
    "urlcluster",
    "remote",
    "remotesecure",
    "cluster",
    "clusterallreplicas",
    "s3",
    "s3cluster",
    "gcs",
    "oss",
    "cosn",
    "azureblobstorage*",
    "file",
    "filecluster",
    "hdfs*",
    "mysql",
    "postgresql",
    "mongodb",
    "redis",
    "sqlite",
    "jdbc",
    "odbc",
    "executable*",
    "iceberg*",
    "deltalake*",
    "hudi*",
    "arrowflight*",
    "ytsaurus*",
    "sleepeachrow",
];
/// One Postgres value from its binary form. Numbers stay numbers; NUMERIC, dates and times,
/// UUID, BYTEA (`\x` hex), INTERVAL and INET become text; arrays become JSON arrays. A type with
/// no decoder here shows as `<unsupported type NAME>`, never as null.
fn pg_value(ty: &Type, raw: &[u8]) -> Value {
    fn get<'a, T: FromSql<'a>>(ty: &Type, raw: &'a [u8]) -> Result<T, String> {
        T::from_sql(ty, raw).map_err(|e| e.to_string())
    }
    fn float(f: f64) -> Value {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or_else(|| Value::from(f.to_string()))
    }
    let res: Result<Value, String> = match *ty {
        Type::VOID => Ok(Value::Null),
        Type::BOOL => get::<bool>(ty, raw).map(Value::from),
        Type::CHAR => get::<i8>(ty, raw).map(Value::from),
        Type::INT2 => get::<i16>(ty, raw).map(Value::from),
        Type::INT4 => get::<i32>(ty, raw).map(Value::from),
        Type::INT8 => get::<i64>(ty, raw).map(Value::from),
        Type::OID => get::<u32>(ty, raw).map(Value::from),
        Type::FLOAT4 => get::<f32>(ty, raw).map(|f| float(f as f64)),
        Type::FLOAT8 => get::<f64>(ty, raw).map(float),
        Type::NUMERIC => pg_numeric(raw).map(Value::from),
        Type::JSON | Type::JSONB => get::<Value>(ty, raw),
        Type::UUID => get::<uuid::Uuid>(ty, raw).map(|u| Value::from(u.to_string())),
        Type::DATE | Type::TIMESTAMP | Type::TIMESTAMPTZ if pg_infinity(raw).is_some() => {
            Ok(Value::from(pg_infinity(raw).unwrap_or_default()))
        }
        Type::DATE => get::<chrono::NaiveDate>(ty, raw).map(|d| Value::from(d.to_string())),
        Type::TIME => get::<chrono::NaiveTime>(ty, raw).map(|t| Value::from(t.to_string())),
        Type::TIMESTAMP => {
            get::<chrono::NaiveDateTime>(ty, raw).map(|d| Value::from(d.to_string()))
        }
        Type::TIMESTAMPTZ => {
            get::<chrono::DateTime<chrono::Utc>>(ty, raw).map(|d| Value::from(d.to_rfc3339()))
        }
        Type::INTERVAL => pg_interval(raw).map(Value::from),
        Type::BYTEA => Ok(Value::from(pg_hex(raw))),
        Type::INET | Type::CIDR => pg_inet(raw).map(Value::from),
        Type::XML => Ok(Value::from(String::from_utf8_lossy(raw).into_owned())),
        _ => match ty.kind() {
            Kind::Array(inner) => pg_array(raw, |b| pg_value(inner, b)),
            Kind::Domain(inner) => Ok(pg_value(inner, raw)),
            Kind::Enum(_) => Ok(Value::from(String::from_utf8_lossy(raw).into_owned())),
            _ if <String as FromSql>::accepts(ty) => get::<String>(ty, raw).map(Value::from),
            _ => Ok(Value::from(format!("<unsupported type {}>", ty.name()))),
        },
    };
    js_safe(res.unwrap_or_else(|e| Value::from(format!("<could not decode {}: {e}>", ty.name()))))
}

/// `infinity` / `-infinity` for a DATE (i32) or TIMESTAMP(TZ) (i64) at its limits.
fn pg_infinity(raw: &[u8]) -> Option<&'static str> {
    match raw.len() {
        4 => match i32::from_be_bytes(raw.try_into().ok()?) {
            i32::MAX => Some("infinity"),
            i32::MIN => Some("-infinity"),
            _ => None,
        },
        8 => match i64::from_be_bytes(raw.try_into().ok()?) {
            i64::MAX => Some("infinity"),
            i64::MIN => Some("-infinity"),
            _ => None,
        },
        _ => None,
    }
}

fn be_i16(raw: &[u8], at: usize) -> Result<i16, String> {
    raw.get(at..at + 2)
        .map(|b| i16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| "value cut short".to_string())
}

fn be_i32(raw: &[u8], at: usize) -> Result<i32, String> {
    raw.get(at..at + 4)
        .map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| "value cut short".to_string())
}

/// NUMERIC's binary form (base-10000 digits, a weight, a sign, a display scale) as exact text.
fn pg_numeric(raw: &[u8]) -> Result<String, String> {
    let ndigits = be_i16(raw, 0)?.max(0) as usize;
    let weight = be_i16(raw, 2)? as i32;
    let sign = be_i16(raw, 4)? as u16;
    let dscale = be_i16(raw, 6)?.max(0) as usize;
    match sign {
        0xC000 => return Ok("NaN".into()),
        0xD000 => return Ok("Infinity".into()),
        0xF000 => return Ok("-Infinity".into()),
        0x0000 | 0x4000 => {}
        other => return Err(format!("unknown sign {other:#x}")),
    }
    let mut digits = Vec::with_capacity(ndigits);
    for i in 0..ndigits {
        digits.push(be_i16(raw, 8 + 2 * i)?);
    }
    let digit = |i: i32| -> i16 {
        if i >= 0 && (i as usize) < digits.len() {
            digits[i as usize]
        } else {
            0
        }
    };
    let mut int = String::new();
    if weight >= 0 {
        for i in 0..=weight {
            if i == 0 {
                int.push_str(&digit(i).to_string());
            } else {
                int.push_str(&format!("{:04}", digit(i)));
            }
        }
    } else {
        int.push('0');
    }
    let mut frac = String::new();
    let mut i = weight + 1;
    while frac.len() < dscale {
        frac.push_str(&format!("{:04}", digit(i)));
        i += 1;
    }
    frac.truncate(dscale);
    let neg = if sign == 0x4000 { "-" } else { "" };
    Ok(if frac.is_empty() {
        format!("{neg}{int}")
    } else {
        format!("{neg}{int}.{frac}")
    })
}

/// INTERVAL (microseconds, days, months) the way Postgres prints it: `1 year 2 mons 3 days 04:05:06`.
fn pg_interval(raw: &[u8]) -> Result<String, String> {
    let micros = raw
        .get(0..8)
        .map(|b| i64::from_be_bytes(b.try_into().unwrap_or_default()))
        .ok_or("value cut short")?;
    let days = be_i32(raw, 8)? as i64;
    let months = be_i32(raw, 12)? as i64;
    let unit = |n: i64, s: &str| format!("{n} {s}{}", if n.abs() == 1 { "" } else { "s" });
    let mut parts = Vec::new();
    if months / 12 != 0 {
        parts.push(unit(months / 12, "year"));
    }
    if months % 12 != 0 {
        parts.push(unit(months % 12, "mon"));
    }
    if days != 0 {
        parts.push(unit(days, "day"));
    }
    if micros != 0 || parts.is_empty() {
        let us = micros.unsigned_abs();
        let (h, rem) = (us / 3_600_000_000, us % 3_600_000_000);
        let (m, rem) = (rem / 60_000_000, rem % 60_000_000);
        let (s, frac) = (rem / 1_000_000, rem % 1_000_000);
        let mut t = format!("{}{h:02}:{m:02}:{s:02}", if micros < 0 { "-" } else { "" });
        if frac != 0 {
            t.push_str(format!(".{frac:06}").trim_end_matches('0'));
        }
        parts.push(t);
    }
    Ok(parts.join(" "))
}

/// INET / CIDR: `10.0.0.1`, `10.0.0.0/8`, `::1`.
fn pg_inet(raw: &[u8]) -> Result<String, String> {
    if raw.len() < 4 {
        return Err("value cut short".into());
    }
    let (family, bits, is_cidr, nb) = (raw[0], raw[1], raw[2], raw[3] as usize);
    let addr = raw.get(4..4 + nb).ok_or("value cut short")?;
    let (ip, max): (IpAddr, u8) = match (family, nb) {
        (2, 4) => (Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3]).into(), 32),
        (3, 16) => {
            let mut a = [0u8; 16];
            a.copy_from_slice(addr);
            (Ipv6Addr::from(a).into(), 128)
        }
        _ => return Err(format!("unknown address family {family}")),
    };
    Ok(if is_cidr != 0 || bits != max {
        format!("{ip}/{bits}")
    } else {
        ip.to_string()
    })
}

/// BYTEA the way Postgres prints it: `\x` and lowercase hex.
fn pg_hex(raw: &[u8]) -> String {
    let mut s = String::with_capacity(2 + raw.len() * 2);
    s.push_str("\\x");
    for b in raw {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// An array's binary form as (nested) JSON arrays, each element decoded by `elem`.
fn pg_array(raw: &[u8], elem: impl Fn(&[u8]) -> Value) -> Result<Value, String> {
    // Postgres' MAXDIM; a server saying more is not to be believed (nor allocated for)
    const MAX_DIMS: i32 = 6;
    let ndim = be_i32(raw, 0)?;
    if !(0..=MAX_DIMS).contains(&ndim) {
        return Err(format!(
            "{ndim} dimensions (Postgres has at most {MAX_DIMS})"
        ));
    }
    if ndim == 0 {
        return Ok(json!([]));
    }
    // ndim, has-null flag, element type oid; then (length, lower bound) per dimension
    let mut at = 12;
    let mut dims = Vec::with_capacity(ndim as usize);
    for _ in 0..ndim {
        dims.push(be_i32(raw, at)?.max(0) as usize);
        at += 8;
    }
    // each element takes at least its 4-byte length, so more than the bytes left can hold is a
    // lie, and so is a count too large to multiply out
    let total = dims
        .iter()
        .try_fold(1usize, |n, &d| n.checked_mul(d))
        .filter(|&n| n <= raw.len().saturating_sub(at) / 4)
        .ok_or("more elements than the value holds")?;
    // empty; and past this, every product of some dimensions is at most `total`
    if total == 0 {
        return Ok(json!([]));
    }
    let mut flat = Vec::with_capacity(total);
    for _ in 0..total {
        let len = be_i32(raw, at)?;
        at += 4;
        if len < 0 {
            flat.push(Value::Null);
        } else {
            let end = at + len as usize;
            flat.push(elem(raw.get(at..end).ok_or("value cut short")?));
            at = end;
        }
    }
    Ok(nest(&flat, &dims))
}

fn nest(flat: &[Value], dims: &[usize]) -> Value {
    if dims.len() <= 1 {
        return Value::Array(flat.to_vec());
    }
    let step: usize = dims[1..].iter().product();
    if step == 0 {
        return json!([]);
    }
    Value::Array(flat.chunks(step).map(|c| nest(c, &dims[1..])).collect())
}

// ---------- MySQL ----------

fn my_err(stage: &'static str, e: &mysql_async::Error) -> DbErr {
    let mut d = DbErr::of(stage, e);
    if let mysql_async::Error::Server(s) = e {
        d.server = true;
        d.hints
            .push(format!("MySQL error {} (SQLSTATE {})", s.code, s.state));
    }
    d
}

/// MySQL's `ssl-mode`, as the mysql client takes it. `PREFERRED` (the default) and `REQUIRED`
/// encrypt without checking the certificate; `VERIFY_CA` checks who signed it, `VERIFY_IDENTITY`
/// also that it names the host.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MyTls {
    Disabled,
    Preferred,
    Required,
    VerifyCa,
    VerifyIdentity,
}

/// A MySQL URL split into what mysql_async parses and the client's TLS settings, which it does
/// not know (`ssl-mode`, `ssl-ca`). `tls` is `None` when the URL uses mysql_async's own
/// `require_ssl` / `verify_ca` / `verify_identity` instead: those are left to it.
#[derive(Debug, PartialEq)]
struct MyTarget {
    url: String,
    tls: Option<MyTls>,
    ca: Option<String>,
}

fn my_target(raw: &str) -> Result<MyTarget, String> {
    let Ok(mut url) = Url::parse(raw) else {
        // mysql_async names what is wrong with it
        return Ok(MyTarget {
            url: raw.to_string(),
            tls: Some(MyTls::Preferred),
            ca: None,
        });
    };
    let mut mode = None;
    let mut ca = None;
    let mut own = false;
    let mut kept = Vec::new();
    for (k, v) in url.query_pairs() {
        match k.to_ascii_lowercase().replace('_', "-").as_str() {
            "ssl-mode" | "sslmode" => {
                mode = Some(match v.to_ascii_uppercase().replace('-', "_").as_str() {
                    "DISABLED" => MyTls::Disabled,
                    "PREFERRED" => MyTls::Preferred,
                    "REQUIRED" => MyTls::Required,
                    "VERIFY_CA" => MyTls::VerifyCa,
                    "VERIFY_IDENTITY" => MyTls::VerifyIdentity,
                    other => return Err(format!("ssl-mode={other} is not one of DISABLED, PREFERRED, REQUIRED, VERIFY_CA, VERIFY_IDENTITY")),
                })
            }
            "ssl-ca" | "sslca" => ca = Some(v.into_owned()),
            "require-ssl" | "verify-ca" | "verify-identity" => {
                own = true;
                kept.push((k.into_owned(), v.into_owned()));
            }
            _ => kept.push((k.into_owned(), v.into_owned())),
        }
    }
    if own && (mode.is_some() || ca.is_some()) {
        return Err("use ssl-mode / ssl-ca, or mysql_async's require_ssl / verify_ca / verify_identity, not both".into());
    }
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
    let mut tls = if own {
        None
    } else {
        Some(mode.unwrap_or(MyTls::Preferred))
    };
    // the mysql client: a CA file with the default or REQUIRED mode checks the chain
    if ca.is_some() && matches!(tls, Some(MyTls::Preferred | MyTls::Required)) {
        tls = Some(MyTls::VerifyCa);
    }
    Ok(MyTarget {
        url: url.to_string(),
        tls,
        ca,
    })
}

/// How a connection asks for TLS: `None` for none at all.
fn my_ssl(tls: MyTls, ca: Option<&str>) -> Option<mysql_async::SslOpts> {
    let opts = mysql_async::SslOpts::default();
    let opts = match ca {
        Some(path) => opts.with_root_certs(vec![std::path::PathBuf::from(path).into()]),
        None => opts,
    };
    match tls {
        MyTls::Disabled => None,
        MyTls::Preferred | MyTls::Required => Some(opts.with_danger_accept_invalid_certs(true)),
        MyTls::VerifyCa => Some(opts.with_danger_skip_domain_validation(true)),
        MyTls::VerifyIdentity => Some(opts),
    }
}

async fn my_conn(url: &str) -> Result<mysql_async::Conn, DbErr> {
    let target = my_target(url).map_err(DbErr::input)?;
    let base = mysql_async::Opts::from_url(&target.url)
        .map_err(|e| DbErr::input(attempt::describe(&e)))?;
    let Some(tls) = target.tls else {
        return my_connect(base).await;
    };
    if let Some(path) = target.ca.as_deref() {
        if let Err(e) = std::fs::metadata(path) {
            return Err(DbErr::input(format!(
                "ssl-ca={path} could not be read: {e}"
            )));
        }
    }
    let with = |ssl| {
        mysql_async::Opts::from(mysql_async::OptsBuilder::from_opts(base.clone()).ssl_opts(ssl))
    };
    match my_connect(with(my_ssl(tls, target.ca.as_deref()))).await {
        // PREFERRED: a server without TLS is reached in plaintext, as the mysql client does
        Err(e)
            if tls == MyTls::Preferred
                && e.chain
                    .iter()
                    .any(|c| c.contains("does not have this capability")) =>
        {
            my_connect(with(None)).await
        }
        r => r,
    }
}

async fn my_connect(opts: mysql_async::Opts) -> Result<mysql_async::Conn, DbErr> {
    match tokio::time::timeout(CONNECT_TIMEOUT, mysql_async::Conn::new(opts)).await {
        Err(_) => Err(DbErr::timeout("connect", CONNECT_TIMEOUT)),
        Ok(Err(e)) => Err(my_err("connect", &e)),
        Ok(Ok(c)) => Ok(c),
    }
}

async fn my_schema(url: &str) -> Result<Vec<String>, DbErr> {
    use mysql_async::prelude::Queryable;
    let mut conn = my_conn(url).await?;
    let rows: Vec<mysql_async::Row> = conn
        .query("show tables")
        .await
        .map_err(|e| my_err("query", &e))?;
    let _ = conn.disconnect().await;
    let mut out = Vec::new();
    for r in rows {
        if let Some(raw) = r.as_ref(0) {
            let cols = r.columns_ref();
            let v = my_bson_value(raw, cols[0].column_type(), is_binary(&cols[0]));
            if let Value::String(s) = v {
                out.push(s);
            } else {
                out.push(v.to_string());
            }
        }
    }
    Ok(out)
}

async fn my_run(url: &str, query: &str, read_only: bool) -> Result<Out, DbErr> {
    let mut conn = my_conn(url).await?;
    // a statement still running when this is dropped is killed from a second connection
    let kill = {
        let (url, id) = (url.to_string(), conn.id());
        Kill(Some(Box::pin(async move {
            use mysql_async::prelude::Queryable;
            if let Ok(mut c) = my_conn(&url).await {
                let _ = c.query_drop(format!("KILL QUERY {id}")).await;
                let _ = c.disconnect().await;
            }
        })))
    };
    let mut stop = false;
    let res = my_exec(&mut conn, query, read_only, &mut stop).await;
    if stop {
        // a cut SELECT: the server stops making rows nobody reads
        drop(kill);
    } else {
        kill.disarm();
    }
    let out = res?;
    if !out.truncated {
        let _ = conn.disconnect().await;
    }
    // what is left unread of a cut result (all of it, for a CALL, whose procedure runs to its
    // end) is drained in the background as the connection drops
    Ok(out)
}

/// Runs `query` and reads its answer; `stop` is set when what it left running is a plain SELECT
/// cut at the cap, to be killed.
async fn my_exec(
    conn: &mut mysql_async::Conn,
    query: &str,
    read_only: bool,
    stop: &mut bool,
) -> Result<Out, DbErr> {
    use mysql_async::prelude::Queryable;
    if read_only {
        // Preparing it first proves it is one statement (MySQL prepares no more than one), so
        // nothing after a `;` runs outside the read-only transaction. The transaction is never
        // committed: closing the connection rolls it back.
        conn.query_drop("START TRANSACTION READ ONLY")
            .await
            .map_err(|e| my_err("query", &e))?;
        let stmt = conn.prep(query).await.map_err(|e| my_err("query", &e))?;
        conn.close(stmt).await.map_err(|e| my_err("query", &e))?;
    }
    let mut qr = conn
        .query_iter(query)
        .await
        .map_err(|e| my_err("query", &e))?;
    // Several statements come back as result sets in order: one each, except a CALL, which sends
    // one per SELECT inside the procedure and then a closing status of its own. Every set is read
    // (later statements only run once the earlier sets are read) and the last statement's result
    // is shown, as on Postgres; a CALL shows its procedure's last rows.
    let script = mysql_script(query);
    // without a sure layout, a CALL is told by an empty status right after rows
    let maybe_call = script.is_none() && may_call(query);
    // A failure after a result set was read is a later statement's (MySQL sends it in place of its
    // set): only then did anything before it run. A cut connection rolls back an open transaction.
    let failed = |finished: usize, e: mysql_async::Error| {
        let mut err = my_err("query", &e);
        if finished > 0 {
            err.hints
                .push(ran_before_failing(script.as_ref().map(|s| s.transaction)).into());
        }
        err
    };
    // statements finished, and result sets read in all
    let (mut done, mut sets) = (0usize, 0usize);
    let mut last: Option<Out> = None;
    // the running CALL's last rows, and how many row sets it has sent
    let (mut held, mut call_sets, mut last_call_sets) = (None::<Out>, 0usize, 0usize);
    // the last set was rows (for `maybe_call`)
    let mut after_rows = false;
    loop {
        sets += 1;
        let in_call = script
            .as_ref()
            .is_some_and(|s| s.calls.get(done).copied().unwrap_or(false));
        let last_statement = script.as_ref().is_some_and(|s| done + 1 == s.calls.len());
        // the last statement's only set: its unread rows are never fetched
        let final_set = last_statement && !in_call;
        // a set of the last statement's CALL: past the cap the answer comes at once; the rest of
        // the procedure's output is read and dropped in the background as the connection closes
        // (see `my_run`), so the procedure is not stopped: it runs to its end
        let final_call = last_statement && in_call;
        if qr.columns_ref().is_empty() {
            // INSERT / UPDATE / DELETE / DDL, or a CALL's closing status
            let affected = qr.affected_rows();
            if in_call {
                last = Some(held.take().unwrap_or_else(|| Out::affected(affected)));
                last_call_sets = call_sets;
                call_sets = 0;
                done += 1;
            } else if maybe_call && after_rows && affected == 0 {
                // a CALL's closing status: the rows before it are its result
            } else {
                last = Some(Out::affected(affected));
                last_call_sets = 0;
                done += 1;
            }
            after_rows = false;
            qr.next().await.map_err(|e| failed(sets, e))?;
        } else {
            let names = unique_names(qr.columns_ref().iter().map(|c| c.name_str().into_owned()));
            // at most ROWS_MAX + 1 rows are kept; the rest are counted when read at all
            let mut rows = Vec::new();
            let mut seen = 0u64;
            let mut ended = false;
            while rows.len() <= ROWS_MAX {
                match qr.next().await.map_err(|e| failed(sets - 1, e))? {
                    Some(r) => {
                        seen += 1;
                        rows.push(my_row_to_json(&r, &names));
                    }
                    None => {
                        ended = true;
                        break;
                    }
                }
            }
            if !ended && !final_set && !final_call {
                // statements after this one only run once it is read to its end
                while qr.next().await.map_err(|e| failed(sets - 1, e))?.is_some() {
                    seen += 1;
                }
                ended = true;
            }
            let mut out = Out::capped(names, rows);
            if out.truncated && ended {
                out.total = Some(seen);
            }
            if !ended {
                // the connection is dropped with the rest unread (see `my_run`)
                *stop = final_set && script.as_ref().is_some_and(|s| s.ends_in_select);
                out.note = script_note(script.as_ref(), done + 1, 0);
                if final_call {
                    let cut = format!(
                        "The procedure's result set {} has more than {ROWS_MAX} rows: these are its first {ROWS_MAX}, and any result sets it sends after this one are not shown. The procedure was not stopped: Conduit reads the rest of its output in the background without showing it, so the procedure runs to its end, and what it does after this point (its writes too) may finish a moment after this result appears. An error it meets after this point is not shown here.",
                        call_sets + 1
                    );
                    out.note = Some(match out.note.take() {
                        Some(n) => format!("{n} {cut}"),
                        None => cut,
                    });
                }
                return Ok(out);
            }
            if in_call {
                held = Some(out);
                call_sets += 1;
            } else {
                last = Some(out);
                last_call_sets = 0;
                after_rows = true;
                done += 1;
            }
        }
        // a pending result set is the next statement's; an error the server sent for it is
        // raised by `next`
        if qr.columns().is_none() {
            qr.next().await.map_err(|e| failed(sets, e))?;
            break;
        }
    }
    let mut last = last.or(held).unwrap_or_else(|| Out::affected(0));
    last.note = script_note(script.as_ref(), done, last_call_sets);
    Ok(last)
}

/// The note under a MySQL script's result: how many statements ran (when the layout is sure and
/// the server sent what it said), and which of a procedure's result sets is shown.
fn script_note(script: Option<&Script>, done: usize, call_sets: usize) -> Option<String> {
    const RUNS: &str = "Each one commits as it runs unless the script starts a transaction, and each Run opens its own connection, so SET, BEGIN and temporary tables last for that Run only.";
    let mut parts = Vec::new();
    match script {
        Some(s) if s.calls.len() == done => {
            if done > 1 {
                parts.push(format!(
                    "Ran {done} statements; this is the last one's result. {RUNS}"
                ));
            }
        }
        // no sure layout, or the server sent another one than the scan read: no count is claimed
        _ if done > 1 => parts.push(format!(
            "Ran several statements; this is the last one's result. {RUNS}"
        )),
        _ => {}
    }
    if call_sets > 1 {
        parts.push(format!(
            "The procedure returned {call_sets} result sets; this is the last one."
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The hints under a script that failed part way: MySQL commits each statement as it runs,
/// unless a transaction is open, and a failed Run closes its connection, which rolls that back.
const RAN_BEFORE_FAILING: &str =
    "The statements before the one that failed ran, each committed as it ran: what they wrote stays written.";
const RAN_BEFORE_FAILING_IN_TRANSACTION: &str =
    "The statements before the one that failed ran, but the Run closed its connection, which rolled back the script's open transaction: only what was committed before the failure stays written.";
/// When the script's layout is not sure (a routine's body, EXECUTE), whether it opened a
/// transaction is not known either: neither outcome is claimed.
const RAN_BEFORE_FAILING_UNSURE: &str =
    "The statements before the one that failed ran. What they wrote stays written unless the script had a transaction open (the Run closed its connection, which rolls one back): check the data before running it again.";

/// The hint under a script that failed after earlier statements ran, by whether it opened a
/// transaction (`None`: not known).
fn ran_before_failing(transaction: Option<bool>) -> &'static str {
    match transaction {
        Some(true) => RAN_BEFORE_FAILING_IN_TRANSACTION,
        Some(false) => RAN_BEFORE_FAILING,
        None => RAN_BEFORE_FAILING_UNSURE,
    }
}

/// Whether a script whose layout is not sure may hold a CALL or an EXECUTE, by its words: a
/// `callback` column or an `executed_at` table is neither.
fn may_call(query: &str) -> bool {
    query
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .any(|w| w.eq_ignore_ascii_case("call") || w.eq_ignore_ascii_case("execute"))
}

/// How a MySQL script is laid out, as every reading of its quotes and comments agrees.
#[derive(Debug, PartialEq)]
struct Script {
    /// per statement in order, whether it is a CALL (rows per SELECT in the procedure, then a
    /// closing status)
    calls: Vec<bool>,
    /// it opens a transaction or turns autocommit off
    transaction: bool,
    /// the last statement is a plain SELECT (not `INSERT … RETURNING`, say): stopping it undoes
    /// nothing
    ends_in_select: bool,
}

/// `query`'s layout, or `None` when it cannot be sure: the readings disagree or cannot be made,
/// a routine's body holds `;` of its own, or a prepared EXECUTE may send any number of sets.
fn mysql_script(query: &str) -> Option<Script> {
    let lower = query.to_lowercase();
    let mut found: Option<Script> = None;
    for d in dialects("mysql") {
        let scan = calls_in(&lower, d).ok()?;
        let statements: Vec<&[String]> = scan
            .words
            .split(|w| w == ";")
            .filter(|s| !s.is_empty())
            .collect();
        let mut calls = Vec::new();
        let mut transaction = false;
        for s in &statements {
            let first = s[0].as_str();
            let body = matches!(first, "create" | "alter")
                && s.iter()
                    .any(|w| matches!(w.as_str(), "procedure" | "function" | "trigger" | "event"));
            // `BEGIN` opens a transaction; `BEGIN NOT ATOMIC …` (MariaDB) is a block of its own
            let block = first == "begin" && s.get(1).is_some_and(|w| w != "work");
            if body || block || first == "execute" {
                return None;
            }
            transaction |= first == "begin"
                || first == "xa"
                || (first == "start" && s.get(1).is_some_and(|w| w == "transaction"))
                || s.iter().any(|w| w == "autocommit");
            calls.push(first == "call");
        }
        let ends_in_select = statements.last().is_some_and(|s| s[0] == "select");
        let this = Script { calls, transaction, ends_in_select };
        match &found {
            Some(f) if *f != this => return None,
            _ => found = Some(this),
        }
    }
    found.filter(|s| !s.calls.is_empty())
}

fn my_row_to_json(row: &mysql_async::Row, names: &[String]) -> Value {
    let cols = row.columns_ref();
    let mut obj = serde_json::Map::new();
    for (i, col) in cols.iter().enumerate() {
        let val = row
            .as_ref(i)
            .map(|v| my_bson_value(v, col.column_type(), is_binary(col)))
            .unwrap_or(Value::Null);
        let name = names
            .get(i)
            .cloned()
            .unwrap_or_else(|| col.name_str().to_string());
        obj.insert(name, val);
    }
    Value::Object(obj)
}

fn is_numeric_col(t: mysql_async::consts::ColumnType) -> bool {
    use mysql_async::consts::ColumnType::*;
    matches!(
        t,
        MYSQL_TYPE_TINY
            | MYSQL_TYPE_SHORT
            | MYSQL_TYPE_LONG
            | MYSQL_TYPE_LONGLONG
            | MYSQL_TYPE_INT24
            | MYSQL_TYPE_YEAR
            | MYSQL_TYPE_FLOAT
            | MYSQL_TYPE_DOUBLE
            | MYSQL_TYPE_DECIMAL
            | MYSQL_TYPE_NEWDECIMAL
    )
}

/// MySQL's character set number for binary data (`BINARY`, `VARBINARY`, `BLOB`, `BIT`).
const MY_BINARY_CHARSET: u16 = 63;

/// Whether a column holds bytes rather than text. Numbers and dates report the binary charset
/// too, so only string-like types count.
fn is_binary(col: &mysql_async::Column) -> bool {
    use mysql_async::consts::ColumnType::*;
    col.character_set() == MY_BINARY_CHARSET
        && matches!(
            col.column_type(),
            MYSQL_TYPE_STRING
                | MYSQL_TYPE_VAR_STRING
                | MYSQL_TYPE_VARCHAR
                | MYSQL_TYPE_BLOB
                | MYSQL_TYPE_TINY_BLOB
                | MYSQL_TYPE_MEDIUM_BLOB
                | MYSQL_TYPE_LONG_BLOB
                | MYSQL_TYPE_BIT
        )
}

fn my_bson_value(
    v: &mysql_async::Value,
    col_type: mysql_async::consts::ColumnType,
    binary: bool,
) -> Value {
    js_safe(my_value(v, col_type, binary))
}

fn my_value(
    v: &mysql_async::Value,
    col_type: mysql_async::consts::ColumnType,
    binary: bool,
) -> Value {
    use mysql_async::consts::ColumnType::{MYSQL_TYPE_DECIMAL, MYSQL_TYPE_NEWDECIMAL};
    use mysql_async::Value as MV;
    match v {
        MV::NULL => Value::Null,
        MV::Int(n) => Value::from(*n),
        MV::UInt(n) => Value::from(*n),
        MV::Float(f) => Value::from(*f as f64),
        MV::Double(f) => Value::from(*f),
        // A binary column always as `\x` hex, even when its bytes happen to be valid UTF-8
        // (a UUID in BINARY(16)), the way Postgres shows BYTEA.
        MV::Bytes(b) if binary => Value::from(format!("\\x{}", hex::encode(b))),
        MV::Bytes(b) => match std::str::from_utf8(b) {
            // DECIMAL stays exact text: as a JSON number it would become a float and lose digits
            // (money in particular).
            Ok(s) if matches!(col_type, MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL) => {
                Value::from(s.to_string())
            }
            // MySQL's text protocol returns numeric columns as ASCII bytes;
            // parse them back to JSON numbers so `select 1` yields 1, not "1".
            Ok(s) if is_numeric_col(col_type) => serde_json::from_str::<Value>(s)
                .ok()
                .filter(Value::is_number)
                .unwrap_or_else(|| Value::from(s.to_string())),
            Ok(s) => Value::from(s.to_string()),
            // Bytes that are not text, as Postgres shows BYTEA: `\x` and hex.
            Err(_) => Value::from(format!("\\x{}", hex::encode(b))),
        },
        MV::Date(y, mo, d, ..) if col_type == mysql_async::consts::ColumnType::MYSQL_TYPE_DATE => {
            Value::from(format!("{y:04}-{mo:02}-{d:02}"))
        }
        // as MySQL writes one: no fraction when it has none
        MV::Date(y, mo, d, h, mi, s, us) => {
            let part = if *us > 0 { format!(".{us:06}") } else { String::new() };
            Value::from(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}{part}"))
        }
        MV::Time(neg, d, h, mi, s, us) => {
            let sign = if *neg { "-" } else { "" };
            Value::from(format!("{sign}{d} {h:02}:{mi:02}:{s:02}.{us:06}"))
        }
    }
}

// ---------- MongoDB ----------

/// One layer of a MongoDB error in a line: `BadValue (2): unknown operator: $bad` for a command,
/// the kind's own words otherwise (the driver's `Display` is a debug dump of every field).
fn mongo_text(e: &mongodb::error::Error) -> String {
    use mongodb::error::{ErrorKind, WriteFailure};
    match e.kind.as_ref() {
        ErrorKind::Command(c) => format!("{} ({}): {}", c.code_name, c.code, c.message),
        ErrorKind::Write(WriteFailure::WriteError(w)) => {
            format!(
                "{} ({}): {}",
                w.code_name.as_deref().unwrap_or("WriteError"),
                w.code,
                w.message
            )
        }
        ErrorKind::Write(WriteFailure::WriteConcernError(w)) => {
            format!("{} ({}): {}", w.code_name, w.code, w.message)
        }
        ErrorKind::ServerSelection { message, .. } => message
            .split(" Topology:")
            .next()
            .unwrap_or(message)
            .trim_end_matches('.')
            .to_string(),
        other => mongo_clean(&other.to_string()),
    }
}

/// Error text nested inside a topology description: `Kind: I/O error: refused, labels: {}, …`
/// reduced to `I/O error: refused`.
fn mongo_clean(text: &str) -> String {
    let t = text.trim().strip_prefix("Kind: ").unwrap_or(text.trim());
    t.split(", labels:").next().unwrap_or(t).trim().to_string()
}

/// The servers a server-selection message describes: each address with its error, or its type.
fn mongo_servers(message: &str) -> Vec<(String, String)> {
    let Some(topology) = message.split_once(" Topology:").map(|(_, t)| t) else {
        return vec![];
    };
    topology
        .split("{ Address: ")
        .skip(1)
        .map(|seg| {
            let addr = seg.split(", ").next().unwrap_or("").trim().to_string();
            let said = match seg.split_once(", Error: ") {
                Some((_, err)) => mongo_clean(err.trim_end_matches([' ', '}', ']', ','])),
                None => seg
                    .split_once("Type: ")
                    .map(|(_, t)| t.split([',', ' ']).next().unwrap_or("").to_string())
                    .unwrap_or_default(),
            };
            (addr, said)
        })
        .collect()
}

/// The `host:port` list of a mongodb:// URL (a `+srv` URL names no ports: its hosts come from DNS).
fn mongo_hosts(url: &str) -> Vec<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let rest = rest.split(['/', '?']).next().unwrap_or("");
    let rest = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    rest.split(',')
        .filter(|h| !h.is_empty())
        .map(|h| {
            if h.contains(':') && !h.ends_with(']') {
                h.to_lowercase()
            } else {
                format!("{}:27017", h.to_lowercase())
            }
        })
        .collect()
}

/// A URL option, by its case-insensitive name.
fn mongo_option(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.to_string())
}

fn mongo_select_timeout(url: &str) -> Duration {
    mongo_option(url, "serverSelectionTimeoutMS")
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(MONGO_SELECT_TIMEOUT)
}

pub(super) fn mongo_err(stage: &'static str, e: &mongodb::error::Error, url: &str) -> DbErr {
    use mongodb::error::ErrorKind;
    let mut chain: Vec<String> = Vec::new();
    let mut cur: Option<&(dyn StdError + 'static)> = Some(e);
    while let Some(layer) = cur {
        chain.push(match layer.downcast_ref::<mongodb::error::Error>() {
            Some(m) => mongo_text(m),
            None => layer.to_string(),
        });
        cur = layer.source();
    }
    let mut d = DbErr::msg(stage, attempt::tidy(chain));
    match e.kind.as_ref() {
        ErrorKind::Command(_) | ErrorKind::Write(_) | ErrorKind::Authentication { .. } => {
            d.server = true
        }
        // the URL itself cannot be read: nothing went out, so it is no network failure
        ErrorKind::InvalidArgument { message, .. } if stage == "connect" => {
            d.sent = false;
            d.chain = vec![format!("the connection URL is not right: {message}")];
        }
        ErrorKind::ServerSelection { message, .. } => {
            let servers = mongo_servers(message);
            d.chain
                .extend(servers.iter().map(|(addr, said)| format!("{addr}: {said}")));
            d.timeout_ms = mongo_select_timeout(url).as_millis() as u64;
            d.hints.push(format!(
                "MongoDB found no usable server within {} ms; the cause above says why.",
                d.timeout_ms
            ));
            let given = mongo_hosts(url);
            let advertised: Vec<&str> = servers
                .iter()
                .map(|(a, _)| a.as_str())
                .filter(|a| !given.contains(&a.to_lowercase()))
                .collect();
            if !advertised.is_empty()
                && !url.starts_with("mongodb+srv")
                && mongo_option(url, "directConnection").is_none()
            {
                d.hints.push(format!(
                    "The server answered, but as a replica set whose members it names {}, which this machine cannot reach: add directConnection=true to the URL to talk only to the host you gave.",
                    advertised.join(", ")
                ));
            }
        }
        _ => {}
    }
    d
}

/// The database a MongoDB URL names, or `test` (as the shell does) with a note saying so.
pub(super) async fn mongo_db(url: &str) -> Result<(mongodb::Database, Option<String>), DbErr> {
    let mut opts = mongodb::options::ClientOptions::parse(url)
        .await
        .map_err(|e| mongo_err("connect", &e, url))?;
    let db_name = opts.default_database.clone();
    opts.server_selection_timeout
        .get_or_insert(MONGO_SELECT_TIMEOUT);
    opts.connect_timeout.get_or_insert(CONNECT_TIMEOUT);
    let client = mongodb::Client::with_options(opts).map_err(|e| mongo_err("connect", &e, url))?;
    let note = db_name.is_none().then(|| {
        "No database in the URL, so this used test: add it after the host (mongodb://host:27017/mydb).".to_string()
    });
    let name = db_name.unwrap_or_else(|| "test".to_string());
    Ok((client.database(&name), note))
}

async fn mongo_schema(url: &str) -> Result<Vec<String>, DbErr> {
    let (db, _) = mongo_db(url).await?;
    let mut names = db
        .list_collection_names()
        .await
        .map_err(|e| mongo_err("query", &e, url))?;
    names.sort();
    Ok(names)
}

/// A document as relaxed extended JSON, except where relaxed JSON would lose a number's type:
/// every Int64 as `{"$numberLong": "…"}` and every whole Double as `{"$numberDouble": "5.0"}`.
/// Read here, edited and run back (an `update`, `insert` or filter), each field keeps the type it
/// had: a plain whole number is read back as an Int32 ([`json_to_doc`]), so a long `5` or a
/// double `5.0` shown as `5` would come back an Int32. Int32, fractional doubles, decimals,
/// ObjectIds and dates stay in their relaxed form; no number left plain is beyond what a
/// JavaScript number holds, so the window shows every digit.
fn bson_to_json(doc: mongodb::bson::Document) -> Value {
    typed_json(mongodb::bson::Bson::Document(doc))
}

pub(super) fn typed_json(v: mongodb::bson::Bson) -> Value {
    use mongodb::bson::Bson;
    match v {
        Bson::Int64(i) => serde_json::json!({ "$numberLong": i.to_string() }),
        Bson::Double(d) if d.is_finite() && d.fract() == 0.0 => {
            serde_json::json!({ "$numberDouble": format!("{d:?}") })
        }
        Bson::Document(d) => {
            Value::Object(d.into_iter().map(|(k, v)| (k, typed_json(v))).collect())
        }
        Bson::Array(a) => Value::Array(a.into_iter().map(typed_json).collect()),
        other => other.into_relaxed_extjson(),
    }
}

/// A query's JSON as a BSON document, read as MongoDB Extended JSON: `{"$oid": …}`, `{"$date": …}`,
/// `{"$numberLong": "…"}`, `{"$numberInt": "…"}`, `{"$numberDouble": "…"}`,
/// `{"$numberDecimal": "…"}` and the rest become the types they name. A plain whole number is an
/// Int32 when it fits, else an Int64; a number with a fraction or an exponent is a Double. This
/// differs from mongosh on purpose: mongosh is JavaScript, where every number is a double, so
/// `{n: 5}` there stores a Double 5. Here 5 stays the integer it was typed as (what the drivers
/// for typed languages do), `{"$numberDouble": "5"}` says a double, and an integer is never
/// rounded through a double.
pub(super) fn json_to_doc(v: &Value) -> Result<mongodb::bson::Document, DbErr> {
    use mongodb::bson::Bson;
    match Bson::try_from(v.clone()) {
        Ok(Bson::Document(d)) => Ok(d),
        Ok(other) => Err(DbErr::input(format!(
            "expected a JSON object (a document), not {}",
            bson_type(&other)
        ))),
        Err(e) => Err(DbErr::input(attempt::describe(&e))),
    }
}

/// `(cap, fetch)` for a requested limit: show at most `cap` documents, and fetch one more when
/// the cap is this panel's (no limit asked, or more than [`ROWS_MAX`]) so a cut can be seen.
fn mongo_window(requested: Option<u64>, default: u64) -> (u64, u64) {
    let max = ROWS_MAX as u64;
    match requested.filter(|&n| n > 0) {
        Some(n) if n <= max => (n, n),
        Some(_) => (max, max + 1),
        None => (default.min(max), default.min(max) + 1),
    }
}

/// Every key in `docs`, in the order first seen.
pub(super) fn doc_columns(docs: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in docs {
        if let Some(m) = d.as_object() {
            for k in m.keys() {
                if !out.contains(k) {
                    out.push(k.clone());
                }
            }
        }
    }
    out
}

async fn mongo_run(url: &str, query: &str, read_only: bool, limit: Duration) -> Result<Out, DbErr> {
    // the Run's Timeout started about now (see `within` in the caller)
    let started = std::time::Instant::now();
    use mongodb::bson::Document;

    let q: Value = serde_json::from_str(query).map_err(|e| {
        // the panel runs a script on its own route; this is a caller that takes JSON alone
        let script = !query.trim_start().starts_with(['{', '[']);
        DbErr::input(format!(
            "the MongoDB query is not valid JSON ({}); {}",
            attempt::describe(&e),
            if script {
                "a mongosh script runs only from the DB panel, where the user allows each write"
            } else {
                "see the placeholder for the shape"
            }
        ))
    })?;
    let to_doc = json_to_doc;
    let coll_name = q.get("collection").and_then(|c| c.as_str()).unwrap_or("");
    if q.get("command").is_none() && coll_name.is_empty() {
        return Err(DbErr::input("missing \"collection\""));
    }
    let requested = q.get("limit").and_then(|l| l.as_u64());

    let (db, note) = mongo_db(url).await?;
    let mut docs: Vec<Value> = Vec::new();
    let mut cap = u64::MAX;
    // the server's own limit, so a read stopped on the way (a timeout, Cancel) does not run on
    let max_time = limit;

    if let Some(cmd) = q.get("command") {
        let mut cmd = to_doc(cmd)?;
        // a read for the assistant stops on the server too, where the command takes a limit
        let name = cmd
            .keys()
            .next()
            .map(|k| k.to_ascii_lowercase())
            .unwrap_or_default();
        if read_only
            && ["find", "aggregate", "count", "distinct"].contains(&name.as_str())
            && !cmd.contains_key("maxTimeMS")
        {
            cmd.insert("maxTimeMS", max_time.as_millis() as i64);
        }
        let res = db
            .run_command(cmd)
            .await
            .map_err(|e| mongo_err("query", &e, url))?;
        docs.push(bson_to_json(res));
    } else if let Some(pipeline) = q.get("pipeline").and_then(|p| p.as_array()) {
        let (c, fetch) = mongo_window(requested, ROWS_MAX as u64);
        cap = c;
        let mut stages: Vec<Document> = Vec::new();
        for stage in pipeline {
            stages.push(to_doc(stage)?);
        }
        // $out and $merge must be last: a pipeline ending in one writes and returns nothing,
        // so no $limit goes after it
        let writes = stages
            .last()
            .is_some_and(|s| s.contains_key("$out") || s.contains_key("$merge"));
        let target = stages.last().and_then(mongo_write_target);
        if !writes {
            stages.push(mongodb::bson::doc! { "$limit": fetch as i64 });
        }
        let coll = db.collection::<Document>(coll_name);
        let mut cursor = coll
            .aggregate(stages)
            .max_time(max_time)
            .await
            .map_err(|e| mongo_err("query", &e, url))?;
        while let Some(d) = cursor
            .try_next()
            .await
            .map_err(|e| mongo_err("query", &e, url))?
        {
            docs.push(bson_to_json(d));
        }
        // A pipeline that writes returns nothing: what it wrote is told instead, counted where it
        // went. The write has finished by now, so the count is best effort: from the collection's
        // metadata (no scan of a big target), bounded in time, and a failure (no read right on
        // another database, a timeout) still reports the write, so it is not run twice.
        if let Some(t) = target {
            let into = match &t.db {
                Some(other) => db.client().database(other),
                None => db.clone(),
            };
            // what is left of the Run's Timeout, less a margin so the count never times the
            // whole Run out
            let left = limit.saturating_sub(started.elapsed() + MONGO_COUNT_MARGIN);
            let count_limit = left.min(MONGO_COUNT_LIMIT);
            let n = if count_limit.is_zero() {
                Err("no time was left within the Timeout".to_string())
            } else {
                let counted = tokio::time::timeout(
                    count_limit,
                    into.collection::<Document>(&t.coll)
                        .estimated_document_count()
                        .max_time(count_limit),
                )
                .await;
                match counted {
                    Ok(Ok(n)) => Ok(n),
                    Ok(Err(e)) => Err(mongo_err("count", &e, url).chain.join(": ")),
                    Err(_) => Err(format!("no answer within {} ms", count_limit.as_millis())),
                }
            };
            let mut out = Out::affected(0);
            out.wrote = Some(t.outcome(n.as_ref().ok().copied()));
            out.affected = n.as_ref().ok().copied().filter(|_| t.replaces);
            out.note = match n {
                Ok(_) => note,
                Err(why) => Some(
                    [
                        note,
                        Some(format!(
                            "The write finished, but counting {} failed ({why}). Run a find on it to see what it holds rather than running the pipeline again.",
                            t.name()
                        )),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" "),
                ),
            };
            return Ok(out);
        }
    } else {
        let (c, fetch) = mongo_window(requested, 50);
        cap = c;
        let filter: Document = match q.get("filter") {
            Some(f) => to_doc(f)?,
            None => Document::new(),
        };
        let coll = db.collection::<Document>(coll_name);
        let mut find = coll.find(filter).limit(fetch as i64).max_time(max_time);
        if let Some(sort) = q.get("sort") {
            find = find.sort(to_doc(sort)?);
        }
        if let Some(p) = q.get("projection") {
            find = find.projection(to_doc(p)?);
        }
        if let Some(skip) = q.get("skip") {
            let n = skip
                .as_u64()
                .ok_or_else(|| DbErr::input("\"skip\" must be a whole number of documents"))?;
            find = find.skip(n);
        }
        let mut cursor = find.await.map_err(|e| mongo_err("query", &e, url))?;
        while let Some(d) = cursor
            .try_next()
            .await
            .map_err(|e| mongo_err("query", &e, url))?
        {
            docs.push(bson_to_json(d));
        }
    }

    let truncated = docs.len() as u64 > cap;
    if truncated {
        docs.truncate(cap as usize);
    }
    Ok(Out {
        columns: doc_columns(&docs),
        row_count: docs.len() as u64,
        rows: docs,
        truncated,
        total: None,
        affected: None,
        note,
        wrote: None,
    })
}

/// Where a pipeline's last stage writes: `$out` (which replaces the collection) or `$merge`.
struct MongoTarget {
    db: Option<String>,
    coll: String,
    replaces: bool,
}

impl MongoTarget {
    fn name(&self) -> String {
        match &self.db {
            Some(d) => format!("{d}.{}", self.coll),
            None => self.coll.clone(),
        }
    }

    /// The outcome line: `$out` leaves exactly what it wrote; `$merge` adds to what was there.
    /// `n` is what the collection holds now by its metadata (`estimatedDocumentCount`, no scan:
    /// it can be off after an unclean shutdown or with orphans on a sharded cluster, so it is said
    /// to be about that many), `None` when it could not be counted.
    fn outcome(&self, n: Option<u64>) -> String {
        let name = self.name();
        let docs = |n: u64| if n == 1 { "document" } else { "documents" };
        const ESTIMATE: &str = "by the collection's metadata, which MongoDB keeps without counting";
        match (self.replaces, n) {
            (true, Some(n)) => format!("$out wrote about {n} {} to {name} ({ESTIMATE}), replacing what it held", docs(n)),
            (true, None) => format!("$out wrote to {name}, replacing what it held"),
            (false, Some(n)) => format!("$merge wrote into {name}, which now holds about {n} {} ({ESTIMATE}); MongoDB does not say how many this run inserted or updated", docs(n)),
            (false, None) => format!("$merge wrote into {name}; MongoDB does not say how many this run inserted or updated"),
        }
    }
}

/// The collection a `$out` or `$merge` stage writes to, in any of their forms: `"c"`,
/// `{db, coll}`, `{into: "c"}` or `{into: {db, coll}}`; `None` for any other stage.
fn mongo_write_target(stage: &mongodb::bson::Document) -> Option<MongoTarget> {
    use mongodb::bson::Bson;
    let named = |v: &Bson| -> Option<(Option<String>, String)> {
        match v {
            Bson::String(c) => Some((None, c.clone())),
            Bson::Document(d) => Some((
                d.get_str("db").ok().map(str::to_string),
                d.get_str("coll").ok()?.to_string(),
            )),
            _ => None,
        }
    };
    if let Some(v) = stage.get("$out") {
        let (db, coll) = named(v)?;
        return Some(MongoTarget {
            db,
            coll,
            replaces: true,
        });
    }
    let m = stage.get("$merge")?;
    let into = match m {
        Bson::Document(d) => d.get("into")?,
        other => other,
    };
    let (db, coll) = named(into)?;
    Some(MongoTarget {
        db,
        coll,
        replaces: false,
    })
}

// ---------- helpers ----------

fn urldec(s: &str) -> String {
    percent_decode(s)
}

fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // both hex digits must exist: the second one is at i + 2
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn read_only_refusal(driver: &str, query: &str) -> Option<String> {
        super::read_only_refusal(driver, query)
    }
    pub fn pg_value(oid: u32, raw: &[u8]) {
        if let Some(t) = super::Type::from_oid(oid) {
            let _ = super::pg_value(&t, raw);
        }
    }
    pub fn pg_target(raw: &str) {
        let _ = super::pg_target(raw);
    }
    pub fn ch_parse(format: &str, lines: &[String]) {
        let _ = super::ch_parse(format, lines, false);
    }
}

#[cfg(test)]
mod tests {

    use proptest::prelude::*;

    /// A refused call as written in the query: random case, a schema in front, quotes, and
    /// spaces or comments before its bracket.
    fn disguised_call() -> impl Strategy<Value = (String, String)> {
        let names: Vec<String> = SQL_REFUSED_CALLS
            .iter()
            .map(|n| n.replace('*', "x"))
            .collect();
        (
            prop::sample::select(names),
            prop::sample::select(vec!["postgres", "mysql", "clickhouse"]),
            prop::collection::vec(any::<bool>(), 40),
            prop::sample::select(vec!["", "pg_catalog.", "PG_CATALOG . ", "public.", "db.\n"]),
            prop::sample::select(vec!["", "\"", "`"]),
            prop::sample::select(vec![
                "",
                " ",
                "\n",
                "\t",
                "/**/",
                "/* x */",
                "-- c\n",
                "/* /* */ */",
                "# c\n",
            ]),
            prop::sample::select(vec![
                "select ",
                "SELECT 1, ",
                "with t as (select 1) select ",
                "select * from t where x = ",
                "(select ",
                "select\n",
            ]),
        )
            .prop_filter_map(
                "a comment the driver does not read",
                |(name, driver, upper, schema, quote, gap, prefix)| {
                    // `#` is a comment only for MySQL and ClickHouse; Postgres alone nests comments
                    if (gap.starts_with('#') && driver == "postgres")
                        || (gap == "/* /* */ */" && driver != "postgres")
                    {
                        return None;
                    }
                    let cased: String = name
                        .chars()
                        .zip(upper.iter().cycle())
                        .map(|(c, u)| if *u { c.to_ascii_uppercase() } else { c })
                        .collect();
                    Some((
                        driver.to_string(),
                        format!("{prefix}{schema}{quote}{cased}{quote}{gap}(1)"),
                    ))
                },
            )
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

        #[test]
        fn a_refused_call_is_refused_however_it_is_written((driver, query) in disguised_call()) {
            prop_assert!(read_only_refusal(&driver, &query).is_some(), "{driver}: {query}");
        }

        #[test]
        fn the_read_check_never_panics(q in "\\PC{0,300}", d in 0usize..4) {
            let _ = read_only_refusal(["postgres", "mysql", "clickhouse", "mongodb"][d], &q);
        }
    }

    use super::*;

    #[test]
    fn integers_a_javascript_number_cannot_hold_become_text_and_the_rest_stay_numbers() {
        let v = json!({
            "id": 1234567890123456789_i64,
            "neg": -9007199254740993_i64,
            "big": 18446744073709551615_u64,
            "edge": 9007199254740991_u64,
            "small": 42,
            "float": 1.5,
            "nested": [{ "x": 9007199254740992_u64 }],
        });
        assert_eq!(
            js_safe(v),
            json!({
                "id": "1234567890123456789",
                "neg": "-9007199254740993",
                "big": "18446744073709551615",
                "edge": 9007199254740991_u64,
                "small": 42,
                "float": 1.5,
                "nested": [{ "x": "9007199254740992" }],
            })
        );
    }

    #[test]
    fn only_reads_pass_the_read_only_check() {
        let ok = |d: &str, q: &str| assert_eq!(read_only_refusal(d, q), None, "{q}");
        let no = |d: &str, q: &str| assert!(read_only_refusal(d, q).is_some(), "{q}");
        ok("postgres", "SELECT * FROM users LIMIT 5");
        ok("postgres", "  -- why\n /* note */ (select 1)");
        ok("mysql", "# note\nshow tables");
        ok("postgres", "with t as (select 1) select * from t");
        ok("postgres", "EXPLAIN SELECT 1");
        no("postgres", "DELETE FROM users");
        no("mysql", "DROP TABLE users");
        no("postgres", "/* select */ update t set a=1");
        no("postgres", "EXPLAIN ANALYZE DELETE FROM t");
        no("postgres", "SELECT * INTO copy FROM users");
        no("mysql", "SELECT 1 INTO OUTFILE '/tmp/x'");
        no("mysql", "SELECT 1 /*!; DROP TABLE t */");
        no("mysql", "/*M! DROP */ table t");
        no("mysql", "/* M ! x */ /*m!SET GLOBAL x=*/(select 1)");
        no("mysql", "select * from t for update");
        no("postgres", "select * from t FOR   NO KEY UPDATE");
        no(
            "postgres",
            "select pg_terminate_backend(pid) from pg_stat_activity",
        );
        no("postgres", "select pg_sleep (10)");
        no("clickhouse", "select * from url('http://x', CSV)");
        ok("postgres", "select url, file_name from links");
        ok("postgres", "select t.sleep from t");
        // the same calls, disguised: schema-qualified, quoted, a comment before the bracket,
        // inside a string another function runs, or a family of names
        no("postgres", "select pg_catalog.pg_terminate_backend(1)");
        no("postgres", "select PG_CATALOG . PG_SLEEP(1)");
        no("postgres", r#"select "pg_sleep"(600)"#);
        no("postgres", "select pg_sleep/**/(600)");
        no("postgres", "select pg_sleep -- x\n (600)");
        no("mysql", "select sleep/**/(9)");
        no("mysql", "select `sleep`(9)");
        no("clickhouse", "select * from url/**/('http://x', CSV)");
        no(
            "clickhouse",
            "select * from `urlCluster`('c', 'http://x', CSV)",
        );
        no(
            "postgres",
            "select query_to_xml('select pg_sleep(600)', true, true, '')",
        );
        no("postgres", "select dblink_send_query('c', 'delete from t')");
        no("postgres", "select dblink_connect('x')");
        no("postgres", "select pg_ls_logdir()");
        no("postgres", "select pg_drop_replication_slot('s')");
        no("postgres", "select pg_try_advisory_lock(1)");
        no("postgres", "select lo_from_bytea(0, 'x')");
        no("clickhouse", "select * from azureBlobStorage('x')");
        no("clickhouse", "select * from sqlite('/etc/x.db', 't')");
        // a name the check cannot read as the database does
        no("postgres", r#"select U&"pg\0073leep"(9)"#);
        no("postgres", r#"select u & "x"(9)"#);
        no("clickhouse", r#"select `pg\x5fsleep`(9)"#);
        no("postgres", "select \"pg_slееp\"(9)");
        ok("postgres", "select 'a\\b' as path, \"Name\" from t");
        ok("clickhouse", "select count() from numbers(10)");
        // SQL built at runtime from strings, and comments Postgres nests
        no("postgres", "select query_to_xml('select pg_termin'||'ate_backend(pid) from pg_stat_activity',true,true,'')");
        no("postgres", "select ts_stat('select pg_sl'||'eep(5)')");
        no("postgres", "select pg_sleep/*/**/*/(5)");
        no(
            "postgres",
            "select pg_terminate_backend/* /* */ */(pid) from pg_stat_activity",
        );
        // a quote inside a comment or a dollar-quoted string does not hide what follows
        no(
            "clickhouse",
            "select 1 -- '\n, `ur\\x6c`('http://169.254.169.254/', CSV) -- '",
        );
        no("postgres", "select $$'$$, pg_sleep(3) -- '");
        no("postgres", "select $q$ ' $q$, pg_sleep(3)");
        no("postgres", "select e'\\'', pg_sleep(3) --'");
        no("mysql", "select 'a\\', sleep(3) -- '");
        no("mysql", "select \"a\\\", sleep(3) -- \"");
        // ordinary reads that look a little like the above
        ok("mysql", "select * from users where name = \"张三\"");
        ok("postgres", "select \"用户名\" from users");
        ok("mysql", "select * from `订单` where note = \"C:\\\\tmp\"");
        ok(
            "postgres",
            "select * from t where note like '%file(%' or note = 'please sleep (now)'",
        );
        ok("postgres", "select * from (select 1) as s3(n)");
        ok(
            "clickhouse",
            "with file(name) as (select 1) select * from file",
        );
        ok("postgres", "select url, file, sleep from t");
        ok("postgres", "select $1::int, \"Name\"");
        // MySQL's `--` needs a space; Postgres E-strings always escape; MySQL backticks never do
        no("mysql", "select 1--1, sleep(600)");
        no("mysql", "select 1--1, load_file('/etc/passwd')");
        ok("mysql", "select 1 -- sleep(600)");
        no(
            "postgres",
            "select e'\\'', '\\', pg_read_file('/etc/passwd') --'",
        );
        no("mysql", "select `\\`, '\\'', sleep(600) -- `");
        // ClickHouse settings could lift the time limit
        no("clickhouse", "select sleepEachRow(1) from numbers(100)");
        no("clickhouse", "select 1 settings max_execution_time=0");
        no("mysql", "select master_pos_wait('f', 1)");
        no("postgres", "select pg_stat_reset()");
        // words inside strings are not clauses
        ok(
            "postgres",
            "select * from t where descr = 'copy into it' or status = 'for update'",
        );
        ok("mongodb", r#"{"collection":"c","filter":{}}"#);
        ok("mongodb", r#"{"command":{"listCollections":1}}"#);
        no("mongodb", r#"{"command":{"drop":"c"}}"#);
        no(
            "mongodb",
            r#"{"collection":"c","pipeline":[{"$match":{}},{"$out":"x"}]}"#,
        );
        no(
            "mongodb",
            r#"{"command":{"aggregate":"c","pipeline":[{"$merge":"x"}]}}"#,
        );
        no(
            "mongodb",
            r#"{"collection":"u","filter":{"$where":"sleep(100000)||true"}}"#,
        );
        no(
            "mongodb",
            r#"{"collection":"u","pipeline":[{"$match":{"$expr":{"$function":{"body":"function(){}","args":[],"lang":"js"}}}}]}"#,
        );
    }

    #[test]
    fn mongo_big_int64_comes_back_as_number_long_that_a_filter_accepts() {
        use mongodb::bson::doc;
        let shown = bson_to_json(doc! { "_id": 1234567890123456789_i64, "n": 5_i64, "s": "x" });
        assert_eq!(
            shown,
            json!({ "_id": { "$numberLong": "1234567890123456789" }, "n": { "$numberLong": "5" }, "s": "x" })
        );
        // pasted back into a filter it matches the same Int64, not a string
        let filter = json_to_doc(&json!({ "_id": shown["_id"] })).ok().unwrap();
        assert_eq!(filter, doc! { "_id": 1234567890123456789_i64 });
    }

    #[test]
    fn mongo_whole_numbers_are_int32_when_they_fit_else_int64_and_extended_json_names_its_type() {
        use mongodb::bson::{doc, oid::ObjectId, Bson, DateTime};
        // Arrange
        let typed = json!({
            "small": 5, "max": 2147483647, "over": 2147483648_i64, "under": -2147483649_i64,
            "frac": 1.5, "whole": 5.0, "exp": 1e3,
            "long": { "$numberLong": "5" }, "int": { "$numberInt": "7" },
            "dbl": { "$numberDouble": "5" }, "dec": { "$numberDecimal": "1.10" },
            "id": { "$oid": "65a1b2c3d4e5f60718293a4b" },
            "at": { "$date": "2024-01-02T03:04:05Z" },
            "nested": [{ "k": 1 }, { "$numberLong": "9" }],
            "op": { "$gt": 3 }
        });
        // Act
        let d = json_to_doc(&typed).ok().unwrap();
        // Assert
        assert_eq!(d.get("small"), Some(&Bson::Int32(5)));
        assert_eq!(d.get("max"), Some(&Bson::Int32(i32::MAX)));
        assert_eq!(d.get("over"), Some(&Bson::Int64(2_147_483_648)));
        assert_eq!(d.get("under"), Some(&Bson::Int64(-2_147_483_649)));
        assert_eq!(d.get("frac"), Some(&Bson::Double(1.5)));
        assert_eq!(d.get("whole"), Some(&Bson::Double(5.0)));
        assert_eq!(d.get("exp"), Some(&Bson::Double(1000.0)));
        assert_eq!(d.get("long"), Some(&Bson::Int64(5)));
        assert_eq!(d.get("int"), Some(&Bson::Int32(7)));
        assert_eq!(d.get("dbl"), Some(&Bson::Double(5.0)));
        assert_eq!(bson_type(d.get("dec").unwrap()), "decimal");
        assert_eq!(
            d.get("id"),
            Some(&Bson::ObjectId(
                ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap()
            ))
        );
        assert_eq!(
            d.get("at"),
            Some(&Bson::DateTime(
                DateTime::parse_rfc3339_str("2024-01-02T03:04:05Z").unwrap()
            ))
        );
        assert_eq!(
            d.get("nested"),
            Some(&Bson::Array(vec![
                Bson::Document(doc! { "k": 1_i32 }),
                Bson::Int64(9)
            ]))
        );
        assert_eq!(d.get("op"), Some(&Bson::Document(doc! { "$gt": 3_i32 })));
        // not a document, or a type it cannot be: said, not stored as something else
        assert!(json_to_doc(&json!([1])).is_err());
        assert!(json_to_doc(&json!({ "n": { "$numberLong": "x" } })).is_err());
    }

    #[test]
    fn a_mongo_document_read_and_run_back_keeps_each_numbers_type() {
        use mongodb::bson::{doc, Bson, Decimal128};
        // Arrange: each numeric type, a whole double among them (mongosh writes those)
        let stored = doc! {
            "i": 5_i32, "l": 5_i64, "big": 1234567890123456789_i64, "d": 5.0_f64, "f": 2.5_f64,
            "dec": Bson::Decimal128("1.10".parse::<Decimal128>().unwrap()),
            "deep": { "l": 7_i64, "a": [1_i32, 2_i64, 3.0_f64] }
        };
        // Act: as the window shows it, through its JSON text, and back
        let shown = bson_to_json(stored.clone());
        let through_js: Value = serde_json::from_str(&shown.to_string()).unwrap();
        let back = json_to_doc(&through_js).ok().unwrap();
        // Assert
        assert_eq!(shown["i"], json!(5));
        assert_eq!(shown["l"], json!({ "$numberLong": "5" }));
        assert_eq!(shown["d"], json!({ "$numberDouble": "5.0" }));
        assert_eq!(shown["f"], json!(2.5));
        assert_eq!(back, stored);
    }

    #[test]
    fn mysql_decimals_stay_exact_and_bytes_that_are_not_text_show_as_hex() {
        use mysql_async::consts::ColumnType::*;
        use mysql_async::Value as MV;
        let dec = my_bson_value(
            &MV::Bytes(b"12345678901234567.89".to_vec()),
            MYSQL_TYPE_NEWDECIMAL,
            false,
        );
        assert_eq!(dec, json!("12345678901234567.89"));
        let id = my_bson_value(
            &MV::Bytes(b"1234567890123456789".to_vec()),
            MYSQL_TYPE_LONGLONG,
            false,
        );
        assert_eq!(id, json!("1234567890123456789"));
        assert_eq!(
            my_bson_value(&MV::Bytes(b"7".to_vec()), MYSQL_TYPE_LONG, false),
            json!(7)
        );
        assert_eq!(
            my_bson_value(&MV::Bytes(vec![0x12, 0xff]), MYSQL_TYPE_BLOB, false),
            json!("\\x12ff")
        );
        // a binary column is hex even when its bytes are valid text
        assert_eq!(
            my_bson_value(&MV::Bytes(b"ab".to_vec()), MYSQL_TYPE_STRING, true),
            json!("\\x6162")
        );
        assert_eq!(
            my_bson_value(&MV::Int(1234567890123456789), MYSQL_TYPE_LONGLONG, false),
            json!("1234567890123456789")
        );
    }

    /// NUMERIC's binary form: ndigits, weight, sign, dscale, then base-10000 digits.
    fn numeric(weight: i16, sign: u16, dscale: u16, digits: &[i16]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(&(digits.len() as i16).to_be_bytes());
        v.extend_from_slice(&weight.to_be_bytes());
        v.extend_from_slice(&sign.to_be_bytes());
        v.extend_from_slice(&dscale.to_be_bytes());
        for d in digits {
            v.extend_from_slice(&d.to_be_bytes());
        }
        v
    }

    #[test]
    fn percent_decoding_reaches_the_last_escape() {
        assert_eq!(percent_decode("%41"), "A");
        assert_eq!(percent_decode("p%40ss%21"), "p@ss!");
        assert_eq!(percent_decode("a%4"), "a%4");
        assert_eq!(percent_decode("a%"), "a%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn numeric_is_exact_text() {
        assert_eq!(
            pg_numeric(&numeric(1, 0, 3, &[1, 2345, 6780])).unwrap(),
            "12345.678"
        );
        assert_eq!(pg_numeric(&numeric(-1, 0, 4, &[1])).unwrap(), "0.0001");
        assert_eq!(pg_numeric(&numeric(-2, 0, 5, &[1000])).unwrap(), "0.00001");
        assert_eq!(pg_numeric(&numeric(0, 0x4000, 0, &[42])).unwrap(), "-42");
        assert_eq!(pg_numeric(&numeric(1, 0, 2, &[1])).unwrap(), "10000.00");
        assert_eq!(pg_numeric(&numeric(0, 0, 0, &[])).unwrap(), "0");
        assert_eq!(pg_numeric(&numeric(0, 0xC000, 0, &[])).unwrap(), "NaN");
        assert!(pg_numeric(&[0, 1]).is_err());
    }

    #[test]
    fn intervals_read_like_postgres() {
        let iv = |micros: i64, days: i32, months: i32| {
            let mut v = micros.to_be_bytes().to_vec();
            v.extend_from_slice(&days.to_be_bytes());
            v.extend_from_slice(&months.to_be_bytes());
            pg_interval(&v).unwrap()
        };
        assert_eq!(iv(0, 0, 0), "00:00:00");
        assert_eq!(iv(14_706_500_000, 3, 14), "1 year 2 mons 3 days 04:05:06.5");
        assert_eq!(iv(-60_000_000, 1, 0), "1 day -00:01:00");
    }

    #[test]
    fn inet_and_bytea() {
        assert_eq!(pg_inet(&[2, 32, 0, 4, 10, 0, 0, 1]).unwrap(), "10.0.0.1");
        assert_eq!(pg_inet(&[2, 8, 1, 4, 10, 0, 0, 0]).unwrap(), "10.0.0.0/8");
        let mut v6 = vec![3, 128, 0, 16];
        v6.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        assert_eq!(pg_inet(&v6).unwrap(), "::1");
        assert_eq!(pg_hex(&[0xde, 0xad, 0x01]), "\\xdead01");
    }

    #[test]
    fn arrays_nest_and_keep_nulls() {
        // int4[][] {{1,NULL},{3,4}}
        let mut v = Vec::new();
        for n in [2i32, 1, 23, 2, 1, 2, 1] {
            v.extend_from_slice(&n.to_be_bytes());
        }
        for e in [Some(1i32), None, Some(3), Some(4)] {
            match e {
                Some(n) => {
                    v.extend_from_slice(&4i32.to_be_bytes());
                    v.extend_from_slice(&n.to_be_bytes());
                }
                None => v.extend_from_slice(&(-1i32).to_be_bytes()),
            }
        }
        let got = pg_array(&v, |b| pg_value(&Type::INT4, b)).unwrap();
        assert_eq!(got, json!([[1, null], [3, 4]]));
        assert_eq!(
            pg_array(&0i32.to_be_bytes(), |_| Value::Null).unwrap(),
            json!([])
        );
        assert!(pg_array(&v[..v.len() - 2], |_| Value::Null).is_err());
    }

    #[test]
    fn values_without_a_decoder_say_so() {
        assert_eq!(
            pg_value(&Type::POINT, &[0; 16]),
            json!("<unsupported type point>")
        );
        assert_eq!(
            pg_value(&Type::FLOAT8, &f64::NAN.to_be_bytes()),
            json!("NaN")
        );
        assert_eq!(
            pg_value(&Type::DATE, &i32::MAX.to_be_bytes()),
            json!("infinity")
        );
        assert_eq!(pg_value(&Type::TEXT, b"hi"), json!("hi"));
    }

    #[test]
    fn a_topology_failure_is_summarised_per_server_with_a_direct_connection_hint() {
        let message = "Server selection timeout: No available servers. Topology: { Type: ReplicaSetNoPrimary, Set Name: rs0, Servers: [ { Address: mongo1:27017, Type: Unknown, Error: Kind: An error occurred during DNS resolution: no record found, labels: {}, source: None, server response: None }, { Address: localhost:27017, Type: RSSecondary, Average RTT: 1ms } ] }";
        assert_eq!(
            mongo_servers(message),
            vec![
                (
                    "mongo1:27017".to_string(),
                    "An error occurred during DNS resolution: no record found".to_string()
                ),
                ("localhost:27017".to_string(), "RSSecondary".to_string()),
            ]
        );
        assert_eq!(
            mongo_hosts("mongodb://u:p@LocalHost,h2:27018/db?x=1"),
            vec!["localhost:27017", "h2:27018"]
        );
        assert_eq!(
            mongo_select_timeout("mongodb://h/?serverSelectionTimeoutMS=3000"),
            Duration::from_millis(3000)
        );
        assert_eq!(mongo_select_timeout("mongodb://h/"), MONGO_SELECT_TIMEOUT);
        assert_eq!(
            mongo_option("mongodb://h/?directconnection=true", "directConnection").as_deref(),
            Some("true")
        );
        assert_eq!(
            mongo_clean("Kind: I/O error: Connection refused (os error 61), labels: {}"),
            "I/O error: Connection refused (os error 61)"
        );
    }

    #[tokio::test]
    async fn mongo_honours_the_urls_own_selection_timeout() {
        let t0 = std::time::Instant::now();
        let e = mongo_schema(
            "mongodb://127.0.0.1:9/?serverSelectionTimeoutMS=300&connectTimeoutMS=200",
        )
        .await
        .expect_err("nothing listens");
        assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
        assert_eq!(e.timeout_ms, 300);
        assert!(
            e.chain
                .iter()
                .all(|c| !c.contains("labels:") && !c.contains("Kind:")),
            "{:?}",
            e.chain
        );
        assert!(
            e.chain.iter().any(|c| c.starts_with("127.0.0.1:9: ")),
            "{:?}",
            e.chain
        );
    }

    #[test]
    fn duplicate_column_names_are_kept_apart() {
        let n = unique_names(["id", "name", "id", "id"].map(String::from));
        assert_eq!(n, vec!["id", "name", "id (2)", "id (3)"]);
    }

    #[test]
    fn mongo_cut_is_visible_only_when_the_cap_is_ours() {
        assert_eq!(mongo_window(Some(20), 50), (20, 20));
        assert_eq!(mongo_window(None, 50), (50, 51));
        assert_eq!(mongo_window(Some(0), 50), (50, 51));
        assert_eq!(mongo_window(Some(10_000), 50), (500, 501));
        assert_eq!(
            doc_columns(&[json!({"b": 1, "a": 2}), json!({"c": 3, "a": 4})]),
            vec!["b", "a", "c"]
        );
    }

    #[test]
    fn sslmode_and_rootcert_are_taken_out_for_tokio_postgres() {
        // Arrange
        let url = "postgres://u:p@h:5432/db?sslmode=verify-full&sslrootcert=%2Ftmp%2Fca.pem&application_name=x";
        // Act
        let t = pg_target(url).unwrap();
        // Assert
        assert_eq!(
            t.conn,
            "postgres://u:p@h:5432/db?application_name=x&sslmode=require"
        );
        assert_eq!(t.tls, PgTls::VerifyFull);
        assert_eq!(t.root_cert.as_deref(), Some("/tmp/ca.pem"));

        let t = pg_target("postgres://h/db?sslmode=disable").unwrap();
        // disable must reach tokio-postgres, or it would offer TLS anyway
        assert_eq!(
            (t.conn.as_str(), t.tls),
            ("postgres://h/db?sslmode=disable", PgTls::Disable)
        );
        assert_eq!(pg_target("postgres://h/db").unwrap().tls, PgTls::Prefer);
        assert!(pg_target("postgres://h/db?sslmode=bogus").is_err());
    }

    #[test]
    fn keyword_strings_keep_quoted_values() {
        let t = pg_target(r"host=h dbname='my \'db' sslmode = require sslrootcert='/a b/ca.pem'")
            .unwrap();
        assert_eq!(t.conn, r"host=h dbname='my \'db' sslmode=require");
        // a root certificate turns require into verify-ca, as libpq does
        assert_eq!(t.tls, PgTls::VerifyCa);
        assert_eq!(t.root_cert.as_deref(), Some("/a b/ca.pem"));
        assert!(pg_target("host=h dbname='open").is_err());
        assert!(pg_target("host").is_err());
    }

    #[test]
    fn a_missing_root_cert_is_refused_before_connecting() {
        let t = pg_target("postgres://h/db?sslrootcert=/nonexistent/ca.pem").unwrap();
        let e = pg_tls(&t).err().expect("refused");
        assert!(!e.sent);
        assert!(
            e.chain[0].contains("sslrootcert=/nonexistent/ca.pem"),
            "{:?}",
            e.chain
        );
    }

    #[test]
    fn mysql_ssl_mode_and_ca_are_taken_out_for_mysql_async() {
        // Arrange
        let url = "mysql://u:p@h:3306/db?ssl-mode=verify_identity&ssl-ca=%2Ftmp%2Fca.pem&prefer_socket=false";
        // Act
        let t = my_target(url).unwrap();
        // Assert
        assert_eq!(t.url, "mysql://u:p@h:3306/db?prefer_socket=false");
        assert_eq!(t.tls, Some(MyTls::VerifyIdentity));
        assert_eq!(t.ca.as_deref(), Some("/tmp/ca.pem"));

        assert_eq!(
            my_target("mysql://h/db").unwrap().tls,
            Some(MyTls::Preferred)
        );
        assert_eq!(
            my_target("mysql://h/db?sslMode=DISABLED").unwrap().tls,
            Some(MyTls::Disabled)
        );
        // a CA file with the default mode checks the chain, as the mysql client does
        assert_eq!(
            my_target("mysql://h/db?ssl-ca=/c.pem").unwrap().tls,
            Some(MyTls::VerifyCa)
        );
        // mysql_async's own parameters are left to it
        let own = my_target("mysql://h/db?require_ssl=true").unwrap();
        assert_eq!(
            (own.url.as_str(), own.tls),
            ("mysql://h/db?require_ssl=true", None)
        );
        assert!(my_target("mysql://h/db?require_ssl=true&ssl-mode=REQUIRED").is_err());
        assert!(my_target("mysql://h/db?ssl-mode=SOMETIMES").is_err());
    }

    #[test]
    fn mysql_modes_ask_for_the_right_checks() {
        assert!(my_ssl(MyTls::Disabled, None).is_none());
        let req = my_ssl(MyTls::Required, None).unwrap();
        assert!(req.accept_invalid_certs());
        let ca = my_ssl(MyTls::VerifyCa, Some("/c.pem")).unwrap();
        assert!(
            !ca.accept_invalid_certs() && ca.skip_domain_validation() && ca.root_certs().len() == 1
        );
        let full = my_ssl(MyTls::VerifyIdentity, None).unwrap();
        assert!(!full.accept_invalid_certs() && !full.skip_domain_validation());
    }

    #[test]
    fn tls_failures_are_hinted() {
        let h = db_hints(
            "mysql",
            "mysql://h/db",
            &["TLS error: `The certificate was not trusted.'".into()],
        );
        assert!(h[0].contains("ssl-ca="), "{h:?}");
        let h = db_hints(
            "mysql",
            "mysql://h/db",
            &["TLS error: `A host name mismatch has occurred.'".into()],
        );
        assert!(h[0].contains("ssl-mode=VERIFY_CA"), "{h:?}");
        let h = db_hints(
            "mysql",
            "mysql://h/db",
            &[
                "TLS error: `The validity period in the certificate exceeds the maximum allowed.'"
                    .into(),
            ],
        );
        assert!(h[0].contains("825 days"), "{h:?}");
        let h = db_hints(
            "postgres",
            "postgres://h/db?sslmode=verify-full",
            &["invalid peer certificate: UnknownIssuer".into()],
        );
        assert!(h[0].contains("sslrootcert"), "{h:?}");
        let h = db_hints(
            "postgres",
            "postgres://h/db?sslmode=verify-full",
            &["invalid peer certificate: certificate not valid for name \"127.0.0.1\"".into()],
        );
        assert!(h[0].contains("names another host"), "{h:?}");
        // a root certificate file that cannot be read is said by the error itself
        assert!(db_hints(
            "postgres",
            "postgres://h/db",
            &["sslrootcert=/x could not be read as PEM certificates".into()]
        )
        .is_empty());
        let h = db_hints(
            "postgres",
            "postgres://h/db?sslmode=require",
            &["error performing TLS handshake: server does not support TLS".into()],
        );
        assert!(h[0].contains("does not accept TLS"), "{h:?}");
        let h = db_hints("mysql", "mysql://h", &["Access denied for user".into()]);
        assert!(h[0].contains("credentials"), "{h:?}");
    }

    #[test]
    fn clickhouse_rows_and_text_formats_are_kept() {
        let lines = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let j = ch_parse(
            CH_FORMAT,
            &lines(&[r#"["a","b"]"#, r#"["UInt8","String"]"#, r#"[1,"x"]"#]),
            false,
        )
        .ok()
        .unwrap();
        assert_eq!(
            (j.columns.clone(), j.data.clone(), j.text),
            (
                vec!["a".to_string(), "b".to_string()],
                vec![json!({"a": 1, "b": "x"})],
                None
            )
        );
        let csv = ch_parse("CSV", &lines(&["1,\"x\"", "2,\"y\""]), false)
            .ok()
            .unwrap();
        assert_eq!(csv.text.as_deref(), Some("1,\"x\"\n2,\"y\""));
        assert_eq!(ch_parse("CSV", &[], false).ok().unwrap().text, None);
        let broken = ch_parse(
            CH_FORMAT,
            &lines(&[
                r#"["a"]"#,
                r#"["UInt8"]"#,
                "[1]",
                "Code: 241. DB::Exception: Memory limit exceeded",
            ]),
            false,
        );
        let e = broken.err().expect("an exception mid-stream is an error");
        assert!(
            e.server && e.chain[0].contains("Code: 241"),
            "{:?}",
            e.chain
        );
        assert_eq!(
            ch_error_text(&lines(&[
                "[]",
                "[]",
                r#"["Code: 62. DB::Exception: Syntax error"]"#
            ])),
            "Code: 62. DB::Exception: Syntax error"
        );
        assert_eq!(
            ch_error_text(&lines(&["Code: 516. Authentication failed"])),
            "Code: 516. Authentication failed"
        );
        let out = ch_text_out("1,x\n2,y", false);
        assert_eq!(out.columns, vec!["text"]);
        assert_eq!(
            out.rows,
            vec![json!({"text": "1,x"}), json!({"text": "2,y"})]
        );
        let many = (0..ROWS_MAX + 7)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let out = ch_text_out(&many, false);
        assert_eq!(
            (out.row_count, out.truncated, out.total),
            (ROWS_MAX as u64, true, Some(ROWS_MAX as u64 + 7))
        );
        assert!(ch_text_out("1", true).truncated);
    }

    #[tokio::test]
    async fn a_clickhouse_result_is_read_only_up_to_the_cap() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|| async {
                let head = futures_util::stream::iter([Ok::<_, std::io::Error>(
                    b"[\"n\"]\n[\"UInt64\"]\n".to_vec(),
                )]);
                let rows = futures_util::stream::iter(
                    (0..1_000_000u64).map(|i| Ok(format!("[{i}]\n").into_bytes())),
                );
                (
                    [("x-clickhouse-format", CH_FORMAT)],
                    axum::body::Body::from_stream(head.chain(rows)),
                )
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let out = ch_run(
            &format!("http://{addr}/"),
            "select number from numbers(1000000)",
            false,
            QUERY_TIMEOUT,
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(
            (out.row_count, out.truncated, out.total),
            (ROWS_MAX as u64, true, None)
        );
        assert_eq!(out.rows[0], json!({ "n": 0 }));
    }

    // Decimals came as JSON numbers and lost digits, and so did 64-bit ids on a server that does
    // not quote them by itself; a user who may not change settings still gets an answer
    #[tokio::test]
    async fn clickhouse_numbers_keep_their_digits_and_a_user_with_fixed_settings_still_reads() {
        for fixed in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let answer = move |axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
                use axum::response::IntoResponse;
                let q = q.unwrap_or_default();
                let asks = |s: &str| q.contains(&format!("output_format_json_quote_{s}=1"));
                if fixed && (asks("decimals") || asks("64bit_integers")) {
                    let why = "Code: 164. DB::Exception: Cannot modify 'output_format_json_quote_decimals' setting in readonly mode. (READONLY)";
                    return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, why).into_response();
                }
                let quote = if asks("decimals") { "\"" } else { "" };
                let body = format!("[\"id\",\"d\"]\n[\"UInt64\",\"Decimal(38, 4)\"]\n[9007199254740993,{quote}12345678901234567890.1234{quote}]\n");
                ([("x-clickhouse-format", CH_FORMAT)], body).into_response()
            };
            let app = axum::Router::new().route("/", axum::routing::post(answer));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let out = ch_run(&format!("http://{addr}/"), "select id, d from t", true, QUERY_TIMEOUT).await.ok().unwrap();
            assert_eq!(out.rows[0]["id"], "9007199254740993");
            if !fixed {
                assert_eq!(out.rows[0]["d"], "12345678901234567890.1234");
            }
        }
    }

    #[tokio::test]
    async fn a_clickhouse_write_is_a_write_whether_or_not_the_server_names_a_format() {
        // one server version sends no format for an INSERT, another names the default one
        for named in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = axum::Router::new().route(
                "/",
                axum::routing::post(move || async move {
                    let mut headers = axum::http::HeaderMap::new();
                    headers.insert(
                        "x-clickhouse-summary",
                        r#"{"written_rows":"3"}"#.parse().unwrap(),
                    );
                    if named {
                        headers.insert("x-clickhouse-format", CH_FORMAT.parse().unwrap());
                    }
                    (headers, "")
                }),
            );
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let out = ch_run(
                &format!("http://{addr}/"),
                "insert into t values (1),(2),(3)",
                false,
                QUERY_TIMEOUT,
            )
            .await
            .ok()
            .unwrap();
            assert_eq!((out.affected, out.columns.len()), (Some(3), 0), "format named: {named}");
        }
    }

    #[test]
    fn row_count_is_the_rows_sent() {
        let rows = |n: usize| (0..n).map(|i| json!({ "i": i })).collect::<Vec<_>>();
        let out = Out::capped(vec!["i".into()], rows(3));
        assert_eq!((out.row_count, out.truncated), (3, false));
        let out = Out::capped(vec!["i".into()], rows(ROWS_MAX + 1));
        assert_eq!(
            (out.row_count, out.truncated, out.rows.len()),
            (ROWS_MAX as u64, true, ROWS_MAX)
        );
    }

    #[test]
    fn connection_causes_are_added_once() {
        let mut c = vec!["connection closed".to_string()];
        add_causes(
            &mut c,
            vec![
                "connection closed".into(),
                "Connection reset by peer".into(),
            ],
        );
        assert_eq!(c, vec!["connection closed", "Connection reset by peer"]);
        assert!(timeout_hint("postgres", QUERY_TIMEOUT).contains("cancel"));
        assert!(timeout_hint("mysql", QUERY_TIMEOUT).contains("60 s"));
    }

    #[test]
    fn shown_urls_hide_passwords() {
        assert!(!shown_url("postgres://u:s3cret@h/db").contains("s3cret"));
        assert_eq!(
            shown_url("host=h user=u password=s3cret"),
            "host=h user=u password=•••"
        );
        assert_eq!(
            shown_url("host=h password = s3cret dbname=d"),
            "host=h password = ••• dbname=d"
        );
        assert_eq!(
            shown_url("host=h password='a b c' dbname=d"),
            "host=h password=••• dbname=d"
        );
    }
    #[test]
    fn a_pasted_url_loses_the_quotes_around_it() {
        for raw in [
            "\"mongodb://h/db?a=b\"",
            "mongodb://h/db?a=b\"",
            " 'mongodb://h/db?a=b' ",
            "mongodb://h/db?a=b",
        ] {
            assert_eq!(clean_url(raw), "mongodb://h/db?a=b", "{raw}");
        }
        // a key=value string's last quote closes a value
        assert_eq!(
            clean_url(" host=h password='a b' "),
            "host=h password='a b'"
        );
    }

    #[tokio::test]
    async fn a_url_mongodb_cannot_read_is_not_a_network_error() {
        let r = run_query(
            "mongodb".into(),
            "mongodb://127.0.0.1:1/db?readPreference=nope".into(),
            r#"{"collection":"c"}"#.into(),
            false,
            QUERY_TIMEOUT,
        )
        .await
        .0;
        assert_eq!(r["detail"]["kind"], "request", "{r}");
        assert!(
            r["error"].as_str().unwrap().contains("the connection URL"),
            "{r}"
        );
    }

    #[test]
    fn a_query_timeout_is_kept_within_its_range() {
        assert_eq!(query_limit(None), QUERY_TIMEOUT);
        assert_eq!(query_limit(Some(0.0)), QUERY_TIMEOUT);
        assert_eq!(query_limit(Some(f64::NAN)), QUERY_TIMEOUT);
        assert_eq!(query_limit(Some(5.4)), Duration::from_secs(5));
        assert_eq!(query_limit(Some(0.2)), Duration::from_secs(1));
        assert_eq!(query_limit(Some(1e9)), Duration::from_secs(1800));
        assert!(timeout_hint("postgres", Duration::from_secs(5)).contains("raise the Timeout"));
    }

    /// A MySQL `CALL` showed "affected: 0" and lost its procedure's rows: the layout tells a CALL,
    /// whose closing status is not a statement of its own, from the statements around it.
    #[test]
    fn a_mysql_script_is_laid_out_by_statement() {
        let calls = |q: &str| mysql_script(q).map(|s| s.calls);
        assert_eq!(calls("CALL p()"), Some(vec![true]));
        // only a plain SELECT may be stopped part way
        let stops = |q: &str| mysql_script(q).unwrap().ends_in_select;
        assert!(stops("select 1") && !stops("INSERT INTO t VALUES (1) RETURNING id") && !stops("CALL p()"));
        assert_eq!(calls("call p(); select 1;"), Some(vec![true, false]));
        assert_eq!(
            calls("INSERT INTO t VALUES (1); SELECT COUNT(*) FROM t"),
            Some(vec![false, false])
        );
        for q in [
            "SELECT 1;",
            "SELECT ';SELECT 2' AS x",
            "SELECT 1; -- done",
            "SELECT 1 # ; x\n",
        ] {
            assert_eq!(calls(q), Some(vec![false]), "{q}");
        }
        // a routine's body holds `;` of its own, and EXECUTE may send any number of sets
        for q in [
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
            "PREPARE s FROM 'CALL p()'; EXECUTE s",
            "BEGIN NOT ATOMIC SELECT 1; END",
        ] {
            assert_eq!(calls(q), None, "{q}");
        }
        // a `\` one server setting (NO_BACKSLASH_ESCAPES) reads as an escape and another as text
        assert_eq!(calls(r"SELECT 'a\';SELECT 2'"), None);
        let tx = |q: &str| mysql_script(q).unwrap().transaction;
        assert!(tx("BEGIN; INSERT INTO t VALUES (1); SELECT 1"));
        assert!(tx("start transaction; delete from t"));
        assert!(tx("SET autocommit = 0; delete from t"));
        assert!(!tx("INSERT INTO t VALUES (1); SELECT 1"));
    }

    #[test]
    fn a_script_without_a_sure_layout_claims_neither_commit_nor_rollback() {
        // a routine's body makes the layout unsure; a `transactions` table or a `begin_date`
        // column says nothing about a transaction
        let q = "CREATE PROCEDURE p() BEGIN SELECT 1; END; INSERT INTO transactions (begin_date) VALUES (NOW())";
        assert!(mysql_script(q).is_none());
        assert_eq!(
            ran_before_failing(mysql_script(q).map(|s| s.transaction)),
            RAN_BEFORE_FAILING_UNSURE
        );
        assert_eq!(
            ran_before_failing(Some(true)),
            RAN_BEFORE_FAILING_IN_TRANSACTION
        );
        assert_eq!(ran_before_failing(Some(false)), RAN_BEFORE_FAILING);
        // a CALL is looked for by word
        assert!(may_call("PREPARE s FROM 'x'; EXECUTE s"));
        assert!(may_call("call p()"));
        for q in [
            "SELECT callback, recall FROM t; UPDATE executed_at SET n = 1",
            "UPDATE t SET call_count = 1",
        ] {
            assert!(!may_call(q), "{q}");
        }
    }

    #[test]
    fn a_script_note_counts_statements_only_when_sure() {
        let two = mysql_script("call p(); select 1").unwrap();
        assert!(script_note(Some(&two), 2, 0)
            .unwrap()
            .starts_with("Ran 2 statements; this is the last one's result."));
        // the server sent another layout than the scan read
        assert!(script_note(Some(&two), 3, 0)
            .unwrap()
            .starts_with("Ran several statements"));
        assert!(script_note(None, 2, 0)
            .unwrap()
            .starts_with("Ran several statements"));
        let one = mysql_script("CALL p()").unwrap();
        assert_eq!(script_note(Some(&one), 1, 0), None);
        assert_eq!(
            script_note(Some(&one), 1, 2).as_deref(),
            Some("The procedure returned 2 result sets; this is the last one.")
        );
    }

    /// The panel showed "0 rows · Nothing matched" for a `$out`: what it wrote must be told.
    #[test]
    fn a_pipeline_that_writes_names_where_and_what() {
        use mongodb::bson::doc;
        let out = mongo_write_target(&doc! { "$out": "summary" }).unwrap();
        assert_eq!(
            out.outcome(Some(12)),
            "$out wrote about 12 documents to summary (by the collection's metadata, which MongoDB keeps without counting), replacing what it held"
        );
        let other = mongo_write_target(&doc! { "$out": { "db": "rep", "coll": "s" } }).unwrap();
        assert_eq!(
            (other.db.as_deref(), other.coll.as_str()),
            (Some("rep"), "s")
        );
        let merge = mongo_write_target(&doc! { "$merge": { "into": "agg", "on": "_id" } }).unwrap();
        assert!(!merge.replaces);
        assert!(merge
            .outcome(Some(1))
            .starts_with("$merge wrote into agg, which now holds about 1 document ("));
        // a count that failed still reports the write
        assert_eq!(
            other.outcome(None),
            "$out wrote to rep.s, replacing what it held"
        );
        assert!(merge.outcome(None).starts_with("$merge wrote into agg; "));
        let short = mongo_write_target(&doc! { "$merge": "agg" }).unwrap();
        assert_eq!(short.coll, "agg");
        assert!(mongo_write_target(&doc! { "$match": {} }).is_none());
    }

    /// A `SELECT … FORMAT CSV` that matched nothing has an empty body too, and was shown as
    /// "0 rows affected": the format header ClickHouse sends only for a result tells them apart.
    #[tokio::test]
    async fn a_clickhouse_select_with_no_rows_is_not_a_write() {
        use axum::routing::post;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/",
            post(|| async {
                (
                    [
                        ("x-clickhouse-format", "CSV"),
                        (
                            "x-clickhouse-summary",
                            r#"{"read_rows":"2","written_rows":"0","result_rows":"0"}"#,
                        ),
                    ],
                    "",
                )
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let out = ch_run(
            &format!("http://{addr}/"),
            "SELECT n FROM t WHERE n > 9 FORMAT CSV",
            false,
            QUERY_TIMEOUT,
        )
        .await
        .ok()
        .unwrap();
        assert_eq!((out.affected, out.row_count), (None, 0));
    }

    /// The server went on making the rows of a SELECT cut at the cap, for minutes: it is stopped.
    #[tokio::test]
    #[ignore = "needs MySQL: set CONDUIT_E2E_MYSQL and run with -- --ignored"]
    async fn a_cut_mysql_select_stops_on_the_server() {
        let url = std::env::var("CONDUIT_E2E_MYSQL").expect("CONDUIT_E2E_MYSQL names the server");
        let mark = uuid::Uuid::new_v4().simple().to_string();
        let many = "information_schema.collations";
        let q = format!("SELECT '{mark}', a.id FROM {many} a, {many} b, {many} c, {many} d");
        assert!(my_run(&url, &q, true).await.ok().unwrap().truncated);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let left = format!("SELECT COUNT(*) AS n FROM information_schema.processlist WHERE info LIKE '%{mark}%' AND id <> CONNECTION_ID()");
        assert_eq!(my_run(&url, &left, true).await.ok().unwrap().rows, vec![json!({ "n": 0 })]);
    }

    /// A script's SELECT was held whole before it was cut: only the rows shown are.
    #[tokio::test]
    #[ignore = "needs Postgres: set CONDUIT_E2E_POSTGRES and run with -- --ignored"]
    async fn a_postgres_script_holds_only_the_rows_it_shows() {
        let url = std::env::var("CONDUIT_E2E_POSTGRES").expect("CONDUIT_E2E_POSTGRES names the server");
        let q = "SELECT 1; SELECT i, repeat('x', 1000) AS x FROM generate_series(1, 1000000) i";
        let out = pg_run(&url, q, false).await.ok().unwrap();
        assert!(out.truncated && out.rows.len() == ROWS_MAX);
        assert!(out.note.unwrap().starts_with("Ran 2 statements"));
        let mut used: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut used) };
        // bytes on macOS, KB on Linux: the gigabyte sent is over either
        let mb = used.ru_maxrss >> if cfg!(target_os = "macos") { 20 } else { 10 };
        assert!(mb < 500, "{mb} MB");
    }

    /// MySQL showed the first statement's result of a script and lost the rest: every statement
    /// runs and the last one's result is shown, as on Postgres.
    #[tokio::test]
    #[ignore = "needs MySQL: set CONDUIT_E2E_MYSQL and run with -- --ignored"]
    async fn a_mysql_script_shows_its_last_statement() {
        let url = std::env::var("CONDUIT_E2E_MYSQL")
            .expect("CONDUIT_E2E_MYSQL names the sandbox server (mysql://root:conduit@127.0.0.1:3307/conduit)");
        let t = format!("conduit_script_{}", uuid::Uuid::new_v4().simple());
        let run = |q: String| {
            let url = url.clone();
            async move { my_run(&url, &q, false).await.ok().unwrap() }
        };
        run(format!("CREATE TABLE {t} (n INT)")).await;
        let two = run(format!(
            "INSERT INTO {t} VALUES (1); INSERT INTO {t} VALUES (2),(3)"
        ))
        .await;
        assert_eq!(two.affected, Some(2));
        assert!(two.note.as_deref().unwrap().starts_with("Ran 2 statements"));
        let counted = run(format!(
            "INSERT INTO {t} VALUES (4); SELECT COUNT(*) AS c FROM {t}"
        ))
        .await;
        assert_eq!(counted.rows, vec![json!({ "c": 4 })]);
        // a cut result in the middle is read past, so the last statement is still the one shown
        let past = run(format!(
            "SELECT * FROM {t} a, {t} b, {t} c, {t} d, {t} e; SELECT 'last' AS s"
        ))
        .await;
        assert_eq!(past.rows, vec![json!({ "s": "last" })]);
        // a statement that fails after another ran says the first one's write stays
        let e = my_run(&url, &format!("INSERT INTO {t} VALUES (5); SELEC 1"), false)
            .await
            .err()
            .unwrap();
        assert!(
            e.hints.iter().any(|h| h == RAN_BEFORE_FAILING),
            "{:?}",
            e.hints
        );
        let one = run(format!("SELECT COUNT(*) AS c FROM {t}")).await;
        assert_eq!(one.rows, vec![json!({ "c": 5 })]);
        assert!(one.note.is_none());

        // inside a transaction the failed Run's closed connection rolls the write back, and the
        // hint says so; a failure in the first statement claims nothing ran before it
        let e = my_run(
            &url,
            &format!("BEGIN; INSERT INTO {t} VALUES (6); SELEC 1"),
            false,
        )
        .await
        .err()
        .unwrap();
        assert!(
            e.hints
                .iter()
                .any(|h| h == RAN_BEFORE_FAILING_IN_TRANSACTION),
            "{:?}",
            e.hints
        );
        let e = my_run(&url, "SELEC 1; SELECT 2", false)
            .await
            .err()
            .unwrap();
        assert!(!e
            .hints
            .iter()
            .any(|h| h.starts_with("The statements before")));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let kept = run(format!("SELECT COUNT(*) AS c FROM {t}")).await;
        assert_eq!(kept.rows, vec![json!({ "c": 5 })]);

        // a CALL shows its procedure's rows, not its closing status, and counts as one statement
        let p = format!("{t}_p");
        let q = format!("{t}_q");
        run(format!(
            "CREATE PROCEDURE {p}() BEGIN SELECT COUNT(*) AS c FROM {t}; END"
        ))
        .await;
        run(format!(
            "CREATE PROCEDURE {q}() BEGIN SELECT 1 AS a; SELECT 2 AS b; END"
        ))
        .await;
        let called = run(format!("CALL {p}()")).await;
        assert_eq!(called.rows, vec![json!({ "c": 5 })]);
        assert!(called.note.is_none(), "{:?}", called.note);
        let both = run(format!("CALL {q}()")).await;
        assert_eq!(both.rows, vec![json!({ "b": 2 })]);
        assert_eq!(
            both.note.as_deref(),
            Some("The procedure returned 2 result sets; this is the last one.")
        );
        let then = run(format!("CALL {p}(); SELECT 'after' AS s")).await;
        assert_eq!(then.rows, vec![json!({ "s": "after" })]);
        assert!(then.note.unwrap().starts_with("Ran 2 statements"));
        let last = run(format!("INSERT INTO {t} VALUES (7); CALL {p}()")).await;
        assert_eq!(last.rows, vec![json!({ "c": 6 })]);
        assert!(last.note.unwrap().starts_with("Ran 2 statements"));

        // the last statement's cut result keeps its cap: the rest is never read (no total)
        let big = run(format!(
            "SET @x = 1; SELECT * FROM {t} a, {t} b, {t} c, {t} d, {t} e"
        ))
        .await;
        assert_eq!(
            (big.rows.len(), big.truncated, big.total),
            (ROWS_MAX, true, None)
        );
        assert!(big.note.unwrap().starts_with("Ran 2 statements"));
        // a CALL as the last statement keeps the cap too: its big set is not read to its end
        // before the answer, and the procedure still runs to its end (the write after the big set
        // lands), as the note says
        let r = format!("{t}_r");
        run(format!(
            "CREATE PROCEDURE {r}() BEGIN SELECT * FROM {t} a, {t} b, {t} c, {t} d, {t} e; SELECT 'never shown' AS s; INSERT INTO {t} VALUES (100); END"
        ))
        .await;
        let called_big = run(format!("CALL {r}()")).await;
        assert_eq!(
            (
                called_big.rows.len(),
                called_big.truncated,
                called_big.total
            ),
            (ROWS_MAX, true, None)
        );
        assert!(
            called_big
                .note
                .as_deref()
                .unwrap()
                .contains("result set 1 has more than 500 rows"),
            "{:?}",
            called_big.note
        );
        assert!(
            called_big
                .note
                .as_deref()
                .unwrap()
                .contains("The procedure was not stopped"),
            "{:?}",
            called_big.note
        );
        let mut landed = false;
        for _ in 0..100 {
            let n = run(format!("SELECT COUNT(*) AS c FROM {t} WHERE n = 100")).await;
            if n.rows == vec![json!({ "c": 1 })] {
                landed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            landed,
            "the procedure stopped at the cap: its last write never landed"
        );
        run(format!(
            "DROP PROCEDURE {p}; DROP PROCEDURE {q}; DROP PROCEDURE {r}"
        ))
        .await;
        run(format!("DROP TABLE {t}")).await;
    }
}
#[cfg(test)]
mod fuzz_found {
    use super::{pg_array, pg_kv_pairs, read_only_refusal};
    use serde_json::{json, Value};

    /// Found by `fuzz/db_replies`: an escaped character of more than one byte in a quoted
    /// connection-string value was cut in half.
    #[test]
    fn an_escaped_character_of_several_bytes_is_kept_whole() {
        let pairs = pg_kv_pairs(r"host=h password='p\ҕ密\'x' user=u").unwrap();
        assert_eq!(pairs[1].1, "pҕ密'x");
        assert_eq!(pairs[2].1, "u");
    }

    /// Found by `fuzz/db_replies`: an array's dimensions as a hostile server sends them, which
    /// overflowed when multiplied, or asked for gigabytes before a byte was read.
    #[test]
    fn an_array_header_that_lies_is_an_error_not_a_crash() {
        let header = |ndim: i32, dims: &[i32]| {
            let mut v = ndim.to_be_bytes().to_vec();
            v.extend([0; 8]);
            for d in dims {
                v.extend(d.to_be_bytes());
                v.extend(1i32.to_be_bytes());
            }
            v
        };
        let elem = |_: &[u8]| Value::Null;
        assert!(pg_array(&header(i32::MAX, &[]), elem).is_err());
        assert!(pg_array(&header(-1, &[]), elem).is_err());
        assert!(pg_array(&header(4, &[i32::MAX; 4]), elem).is_err());
        assert!(pg_array(&header(1, &[1_000_000]), elem).is_err());
        // one dimension empty, the others too large to multiply
        assert_eq!(
            pg_array(&header(3, &[0, i32::MAX, i32::MAX]), elem).unwrap(),
            json!([])
        );
        // a real one still reads: {NULL, NULL}
        let mut ok = header(1, &[2]);
        ok.extend((-1i32).to_be_bytes());
        ok.extend((-1i32).to_be_bytes());
        assert_eq!(pg_array(&ok, elem).unwrap(), json!([null, null]));
    }

    /// Found by `fuzz/sql_read_only`: a statement after `;` was not looked at.
    #[test]
    fn a_second_statement_is_refused_and_a_closing_semicolon_is_not() {
        for d in ["postgres", "mysql", "clickhouse"] {
            for q in [
                "SELECT 1; DELETE FROM t",
                "SELECT 1 FORMAT JSON; DELETE FROM t",
                "select 1 ;select 2",
                "SELECT 1; -- c\n DROP TABLE t",
            ] {
                assert!(read_only_refusal(d, q).is_some(), "{d}: {q}");
            }
            for q in [
                "SELECT 1;",
                "SELECT 1 ; ;",
                "SELECT ';DELETE' AS x",
                "SELECT 1 -- ; DELETE\n",
                "SELECT 1; -- done",
            ] {
                assert_eq!(read_only_refusal(d, q), None, "{d}: {q}");
            }
        }
    }
}
