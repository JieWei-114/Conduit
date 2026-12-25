//! The Metrics panel's sources: a service's Prometheus `/metrics` endpoint, a Prometheus server
//! (PromQL), or a registered command whose output holds numbers (`kubectl top pods`). A scrape
//! returns samples (name, labels, value) and each family's type and help; a query returns series
//! over time. The assistant reads a source the user marked, and can wait for a value to cross a
//! line (`watch`, source `metric`).

use std::collections::BTreeMap;
use std::time::Duration;

use axum::{routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

/// How long a scrape or a query may take.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The largest exposition read.
const BODY_MAX: usize = 20 * 1024 * 1024;

/// One sample: a metric's name, its labels and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

/// A family's type and help, from `# TYPE` and `# HELP`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Family {
    pub kind: String,
    pub help: String,
}

/// A source as saved.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// `endpoint` (a /metrics URL), `prometheus` (a server, for PromQL) or `command`
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub url: String,
    /// sent as `Authorization: Bearer …` when set
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
}

pub fn routes() -> Router {
    Router::new()
        .route("/scrape", post(scrape_route))
        .route("/query", post(query_route))
}

// ---------- reading the text ----------

/// Prometheus' text format (and OpenMetrics'): samples, and each family's type and help.
pub fn parse_exposition(text: &str) -> (Vec<Sample>, BTreeMap<String, Family>) {
    let mut samples = Vec::new();
    let mut families: BTreeMap<String, Family> = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let mut words = rest.trim_start().splitn(3, ' ');
            match (words.next(), words.next(), words.next()) {
                (Some("TYPE"), Some(name), Some(kind)) => {
                    families.entry(name.to_owned()).or_default().kind = kind.trim().to_owned();
                }
                (Some("HELP"), Some(name), help) => {
                    families.entry(name.to_owned()).or_default().help =
                        unescape_help(help.unwrap_or("").trim());
                }
                _ => {}
            }
            continue;
        }
        if let Some(s) = parse_sample(line) {
            samples.push(s);
        }
    }
    (samples, families)
}

/// HELP text's escapes, `\\` and `\n`, read left to right: `\\n` is a backslash and an `n`.
fn unescape_help(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// One sample line: `name{a="1",b="x\"y"} 12.5 [timestamp]`; spaces are allowed before `{`
/// and around the labels.
fn parse_sample(line: &str) -> Option<Sample> {
    let name_end = line
        .find(|c: char| c == '{' || c.is_whitespace())
        .unwrap_or(line.len());
    let name = &line[..name_end];
    if name.is_empty() {
        return None;
    }
    let mut rest = &line[name_end..];
    let mut labels = Vec::new();
    if let Some(body) = rest.trim_start().strip_prefix('{') {
        let mut chars = body.char_indices().peekable();
        let mut end = None;
        loop {
            // skip separators
            while let Some((_, c)) = chars.peek() {
                if *c == ',' || c.is_whitespace() {
                    chars.next();
                } else {
                    break;
                }
            }
            match chars.peek() {
                Some((i, '}')) => {
                    end = Some(*i);
                    break;
                }
                None => break,
                _ => {}
            }
            let mut key = String::new();
            while let Some((_, c)) = chars.peek() {
                if *c == '=' || *c == '}' || *c == '"' {
                    break;
                }
                key.push(*c);
                chars.next();
            }
            if chars.next().map(|(_, c)| c) != Some('=') {
                return None;
            }
            while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
                chars.next();
            }
            if chars.next().map(|(_, c)| c) != Some('"') {
                return None;
            }
            let mut value = String::new();
            loop {
                match chars.next()? {
                    (_, '\\') => match chars.next()?.1 {
                        'n' => value.push('\n'),
                        other => value.push(other),
                    },
                    (_, '"') => break,
                    (_, c) => value.push(c),
                }
            }
            labels.push((key.trim().to_owned(), value));
        }
        rest = &body[end? + 1..];
    }
    let value = number(rest.split_whitespace().next()?)?;
    Some(Sample {
        name: name.to_owned(),
        labels,
        value,
    })
}

/// A number as Prometheus writes it: `12.5`, `1e3`, `NaN`, `+Inf`, `-Inf`.
fn number(s: &str) -> Option<f64> {
    match s {
        "NaN" => Some(f64::NAN),
        "+Inf" | "Inf" => Some(f64::INFINITY),
        "-Inf" => Some(f64::NEG_INFINITY),
        _ => s.parse().ok(),
    }
}

/// A quantity as `kubectl top` and others write it: `12m` (milli), `64Mi`, `1.5Gi`, `2k`, `37%`.
fn quantity(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('%');
    let units: [(&str, f64); 12] = [
        ("Ki", 1024.0),
        ("Mi", 1024f64.powi(2)),
        ("Gi", 1024f64.powi(3)),
        ("Ti", 1024f64.powi(4)),
        ("m", 1e-3),
        ("u", 1e-6),
        ("n", 1e-9),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
    ];
    for (unit, by) in units {
        if let Some(n) = s.strip_suffix(unit) {
            if let Ok(v) = n.parse::<f64>() {
                return Some(v * by);
            }
        }
    }
    s.parse().ok()
}

/// Columns that change from one run to the next without being a measure: as a label they would
/// start a new series every few runs, and `AGE`'s `5m` would read as 0.005.
const NOT_MEASURES: [&str; 12] = [
    "age",
    // a Job's or CronJob's: `5m` is a time, not milli of anything, and `1/1` changes as it runs
    "duration",
    "last_schedule",
    "completions",
    "ready",
    "status",
    "state",
    "last_seen",
    "uptime",
    "created",
    "since",
    "updated",
];

/// A column's name as a metric's or label's name: lower case, `_` for anything else.
fn column_name(h: &str) -> String {
    let s: String = h
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('_').to_owned()
}

/// A line split at runs of two or more spaces, or at tabs: how `kubectl` and `docker` separate
/// columns, so a header such as `NOMINATED NODE` or a cell such as `3 (5m ago)` stays whole.
fn wide_split(line: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    let mut spaces = 0;
    for (i, c) in line.char_indices() {
        if c.is_whitespace() {
            spaces += if c == '\t' { 2 } else { 1 };
            continue;
        }
        match start {
            None => start = Some(i),
            Some(st) if spaces >= 2 => {
                out.push((st, line[st..i].trim_end()));
                start = Some(i);
            }
            _ => {}
        }
        spaces = 0;
    }
    if let Some(st) = start {
        out.push((st, line[st..].trim_end()));
    }
    out
}

/// A cell's number: a quantity (`12m`, `64Mi`, `37%`), or a count followed by a note in brackets
/// (`3 (5m ago)`, as `RESTARTS` prints it).
fn cell_number(cell: &str) -> Option<f64> {
    quantity(cell).or_else(|| {
        let (n, note) = cell.split_once(' ')?;
        let note = note.trim();
        (note.starts_with('(') && note.ends_with(')'))
            .then(|| quantity(n))
            .flatten()
    })
}

/// A table of numbers, as `kubectl top pods` prints it: a header row, then a row per thing. A
/// column whose every cell is a number is a measure: each of its cells is a sample named after
/// the column (`CPU(cores)` → `cpu_cores`). The other columns name the row: each is a label named
/// after its column (`NAMESPACE`, `NAME`), so rows that share a name in different namespaces stay
/// apart. Columns that change without measuring anything ([`NOT_MEASURES`]) are neither.
pub fn parse_table(text: &str) -> Vec<Sample> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(header) = lines.next() else {
        return Vec::new();
    };
    let wide = wide_split(header);
    // a header with single spaces between its columns is split at every space, and so are its rows
    let single = wide.len() < 2;
    let heads: Vec<(usize, String)> = if single {
        header
            .split_whitespace()
            .map(|h| (0, column_name(h)))
            .collect()
    } else {
        wide.iter().map(|(at, h)| (*at, column_name(h))).collect()
    };
    let width = heads.len();
    let rows: Vec<Vec<String>> = lines
        .filter_map(|line| {
            let cells: Vec<String> = if single {
                line.split_whitespace().map(str::to_owned).collect()
            } else {
                let w = wide_split(line);
                if w.len() == width {
                    w.into_iter().map(|(_, c)| c.to_owned()).collect()
                } else {
                    // empty cells: cut at the header's columns, when the line lines up with them
                    let starts: Vec<usize> = heads.iter().map(|(at, _)| *at).collect();
                    let lines_up = starts.iter().skip(1).all(|&at| {
                        at <= line.len()
                            && line.is_char_boundary(at)
                            && line[..at].ends_with(|c: char| c.is_whitespace())
                    });
                    if !lines_up {
                        return None;
                    }
                    starts
                        .iter()
                        .enumerate()
                        .map(|(i, &at)| {
                            let end = starts.get(i + 1).copied().unwrap_or(line.len());
                            line.get(at.min(line.len())..end.min(line.len()))
                                .unwrap_or("")
                                .trim()
                                .to_owned()
                        })
                        .collect()
                }
            };
            // what kubectl prints for a value it has not got is no value, not a label that would
            // start a series of its own until the value comes
            let cells: Vec<String> = cells
                .into_iter()
                .map(|c| {
                    if c == "<none>" || c == "<unknown>" {
                        String::new()
                    } else {
                        c
                    }
                })
                .collect();
            (cells.len() == width).then_some(cells)
        })
        .collect();
    let skipped = |i: usize| NOT_MEASURES.contains(&heads[i].1.as_str()) || heads[i].1.is_empty();
    let measure: Vec<bool> = (0..width)
        .map(|i| {
            !skipped(i)
                && rows.iter().any(|r| !r[i].is_empty())
                && rows
                    .iter()
                    .all(|r| r[i].is_empty() || cell_number(&r[i]).is_some())
        })
        .collect();
    // a table whose only text column is a number (a list of ids) still names its rows by it
    let any_label = (0..width).any(|i| !measure[i] && !skipped(i));
    let mut out = Vec::new();
    for r in &rows {
        let labels: Vec<(String, String)> = (0..width)
            .filter(|&i| (!measure[i] || (!any_label && i == 0)) && !skipped(i))
            .map(|i| (heads[i].1.clone(), r[i].clone()))
            .collect();
        for i in 0..width {
            if !measure[i] || (!any_label && i == 0) {
                continue;
            }
            if let Some(v) = cell_number(&r[i]) {
                out.push(Sample {
                    name: heads[i].1.clone(),
                    labels: labels.clone(),
                    value: v,
                });
            }
        }
    }
    out
}

// ---------- reading a source ----------

/// One client for every scrape and query, so a source scraped every second keeps its connection
/// (and its TLS session) instead of a new handshake each time; each request has its own timeout.
static CLIENT: once_cell::sync::Lazy<reqwest::Client> =
    once_cell::sync::Lazy::new(reqwest::Client::new);

/// A GET's body as text, within `limit`, refused past [`BODY_MAX`] before more is read.
async fn get_text(url: &str, token: &str, limit: Duration) -> Result<String, String> {
    let too_big = || format!("{url} sent more than {} MB", BODY_MAX / 1024 / 1024);
    let mut req = CLIENT.get(url).timeout(limit);
    if !token.trim().is_empty() {
        req = req.bearer_auth(token.trim());
    }
    let res = req
        .header(
            "accept",
            "text/plain;version=0.0.4, application/openmetrics-text;q=0.9, */*;q=0.1",
        )
        .send()
        .await
        .map_err(|e| format!("{url} did not answer ({})", e.without_url()))?;
    let status = res.status();
    if res.content_length().is_some_and(|n| n > BODY_MAX as u64) {
        return Err(too_big());
    }
    let mut res = res;
    let mut body = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| format!("{url} stopped sending ({})", e.without_url()))?
    {
        if body.len() + chunk.len() > BODY_MAX {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    if !status.is_success() {
        return Err(format!(
            "{url} answered {status}: {}",
            text.chars().take(300).collect::<String>()
        ));
    }
    Ok(text)
}

/// What a scrape found.
struct Scraped {
    pub samples: Vec<Sample>,
    pub families: BTreeMap<String, Family>,
}

/// Scrape an endpoint, or run a command and read its output (Prometheus text, else a table).
async fn scrape(source: &Source) -> Result<Scraped, String> {
    scrape_within(source, TIMEOUT).await
}

/// [`scrape`], given up after `limit` (a command is ended with everything it started).
async fn scrape_within(source: &Source, limit: Duration) -> Result<Scraped, String> {
    match source.kind.as_str() {
        "endpoint" => {
            let text = get_text(source.url.trim(), &source.token, limit).await?;
            let (samples, families) = parse_exposition(&text);
            if samples.is_empty() {
                return Err(format!(
                    "{} gave no samples in Prometheus' format",
                    source.url.trim()
                ));
            }
            Ok(Scraped { samples, families })
        }
        "command" => {
            let cfg = super::config::Source {
                kind: "command".into(),
                command: source.command.clone(),
                params: source.params.clone(),
                ..Default::default()
            };
            let (text, _) = tokio::time::timeout(limit, super::config::text_of(&cfg))
                .await
                .map_err(|_| {
                    format!(
                        "\"{}\" did not finish within {} s",
                        source.command,
                        limit.as_secs_f64().ceil()
                    )
                })??;
            let (samples, families) = parse_exposition(&text);
            if !samples.is_empty() {
                return Ok(Scraped { samples, families });
            }
            let samples = parse_table(&text);
            if samples.is_empty() {
                return Err(format!("\"{}\" printed no numbers this can read (Prometheus' format, or a table with a header)", source.command));
            }
            Ok(Scraped {
                samples,
                families: BTreeMap::new(),
            })
        }
        "prometheus" => Err("a Prometheus server is queried with PromQL, not scraped".into()),
        other => Err(format!(
            "unknown kind of source {other:?}: endpoint, prometheus or command"
        )),
    }
}

/// One series from a query: its labels, and its values over time (unix seconds, value).
#[derive(Clone, Debug)]
pub struct Series {
    pub labels: Vec<(String, String)>,
    pub points: Vec<(f64, f64)>,
}

/// Run PromQL on a Prometheus server: over a range (`start`..`end` unix seconds, every `step`
/// seconds), or at one instant when `range` is `None`.
pub async fn query(
    source: &Source,
    promql: &str,
    range: Option<(f64, f64, f64)>,
) -> Result<Vec<Series>, String> {
    query_within(source, promql, range, TIMEOUT).await
}

/// [`query`], given up after `limit`.
async fn query_within(
    source: &Source,
    promql: &str,
    range: Option<(f64, f64, f64)>,
    limit: Duration,
) -> Result<Vec<Series>, String> {
    if source.kind != "prometheus" {
        return Err("PromQL runs on a Prometheus server source".into());
    }
    let base = source.url.trim().trim_end_matches('/');
    let url = match range {
        Some((start, end, step)) => format!(
            "{base}/api/v1/query_range?query={}&start={start}&end={end}&step={step}",
            urlenc(promql)
        ),
        None => format!("{base}/api/v1/query?query={}", urlenc(promql)),
    };
    let text = get_text(&url, &source.token, limit).await?;
    let v: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{base} did not answer as Prometheus' API"))?;
    if v["status"] != "success" {
        return Err(format!(
            "Prometheus: {}",
            v["error"].as_str().unwrap_or("the query failed")
        ));
    }
    Ok(series_of(&v["data"]))
}

/// The series in a Prometheus API answer's `data`, by its `resultType`: a matrix or a vector is
/// a series per labels; a scalar or a string is one series without labels (a string that is not
/// a number reads as NaN).
fn series_of(data: &Value) -> Vec<Series> {
    let point = |p: &Value| -> Option<(f64, f64)> {
        let v = p.get(1)?.as_str()?;
        Some((p.get(0)?.as_f64()?, number(v).unwrap_or(f64::NAN)))
    };
    let labels_of = |r: &Value| -> Vec<(String, String)> {
        r["metric"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                    .collect()
            })
            .unwrap_or_default()
    };
    let result = &data["result"];
    match data["resultType"].as_str() {
        Some("scalar") | Some("string") => point(result)
            .map(|p| {
                vec![Series {
                    labels: Vec::new(),
                    points: vec![p],
                }]
            })
            .unwrap_or_default(),
        Some("matrix") => result
            .as_array()
            .map(|rs| {
                rs.iter()
                    .map(|r| Series {
                        labels: labels_of(r),
                        points: r["values"]
                            .as_array()
                            .map(|vs| vs.iter().filter_map(point).collect())
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        // a vector, and an answer without a type
        _ => result
            .as_array()
            .map(|rs| {
                rs.iter()
                    .map(|r| Series {
                        labels: labels_of(r),
                        points: match r["values"].as_array() {
                            Some(vs) => vs.iter().filter_map(point).collect(),
                            None => point(&r["value"]).into_iter().collect(),
                        },
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn urlenc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// A value as JSON: a number, or Prometheus' own spelling for one JSON has no number for.
fn finite(v: f64) -> Value {
    if v.is_finite() {
        json!(v)
    } else if v.is_nan() {
        json!("NaN")
    } else if v > 0.0 {
        json!("+Inf")
    } else {
        json!("-Inf")
    }
}

/// The family a sample belongs to: its own name, or the name without the suffix a histogram's,
/// summary's or counter's samples carry (`_bucket`, `_sum`, `_count`, `_total`, `_created`).
fn family_of<'a>(name: &str, families: &'a BTreeMap<String, Family>) -> Option<&'a Family> {
    families.get(family_name(name, families)?)
}

/// The name of the family a sample belongs to (see [`family_of`]).
fn family_name<'a>(name: &'a str, families: &BTreeMap<String, Family>) -> Option<&'a str> {
    if families.contains_key(name) {
        return Some(name);
    }
    ["_bucket", "_sum", "_count", "_total", "_created"]
        .iter()
        .find_map(|suffix| {
            name.strip_suffix(suffix)
                .filter(|b| families.contains_key(*b))
        })
}

fn sample_json(s: &Sample) -> Value {
    json!({ "name": s.name, "labels": s.labels.iter().cloned().collect::<BTreeMap<_, _>>(), "value": finite(s.value) })
}

#[derive(Deserialize)]
struct ScrapeReq {
    source: Source,
}

async fn scrape_route(Json(r): Json<ScrapeReq>) -> Json<Value> {
    match scrape(&r.source).await {
        Ok(s) => Json(json!({
            "ok": true,
            "at": chrono::Utc::now().timestamp_millis(),
            "samples": s.samples.iter().map(sample_json).collect::<Vec<_>>(),
            "families": s.families.iter().map(|(k, f)| (k.clone(), json!({ "type": f.kind, "help": f.help }))).collect::<serde_json::Map<_, _>>(),
        })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

#[derive(Deserialize)]
struct QueryReq {
    source: Source,
    query: String,
    start: Option<f64>,
    end: Option<f64>,
    step: Option<f64>,
}

async fn query_route(Json(r): Json<QueryReq>) -> Json<Value> {
    let range = match (r.start, r.end, r.step) {
        (Some(s), Some(e), Some(st)) => Some((s, e, st.max(1.0))),
        _ => None,
    };
    match query(&r.source, &r.query, range).await {
        Ok(series) => Json(json!({
            "ok": true,
            "series": series.iter().map(|s| json!({
                "labels": s.labels.iter().cloned().collect::<BTreeMap<_, _>>(),
                "points": s.points.iter().map(|(t, v)| json!([t, finite(*v)])).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

// ---------- the assistant ----------

/// Whether a sample is one asked for: its name contains `name`, and each `labels` pair
/// (`key=value`, the value a part) is in its labels, as the assistant reads them (secrets masked),
/// so a guess cannot find out a masked value one character at a time.
fn wanted(s: &Sample, name: Option<&str>, labels: &[(String, String)]) -> bool {
    name.is_none_or(|n| s.name.contains(n))
        && labels.iter().all(|(k, v)| {
            s.labels.iter().any(|(sk, sv)| {
                sk == k
                    && sv.contains(v.as_str())
                    && crate::server::ai::mask::named_for_ai(sk, sv).contains(v.as_str())
            })
        })
}

/// `a=b,c=d` as pairs.
pub fn label_filter(s: Option<&str>) -> Vec<(String, String)> {
    s.unwrap_or_default()
        .split(',')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().trim_matches('"').to_owned()))
        .collect()
}

/// Samples the assistant is sent at once.
const AI_SAMPLES_MAX: usize = 200;

/// What the assistant reads of a saved source: the samples wanted (at most 200; asked for none in
/// particular on a source with more, its metrics' names instead), or for a Prometheus server,
/// `promql` now, or over the last `minutes` summarised per series.
pub async fn for_assistant(
    saved: &Value,
    name: Option<&str>,
    labels: &[(String, String)],
    promql: Option<&str>,
    minutes: Option<u64>,
) -> Result<Value, String> {
    let source: Source = serde_json::from_value(saved.clone()).map_err(|e| e.to_string())?;
    if source.kind == "prometheus" {
        let promql = promql.ok_or("this source is a Prometheus server: give a PromQL query")?;
        let now = chrono::Utc::now().timestamp() as f64;
        let range = minutes.map(|m| {
            let span = (m.clamp(1, 24 * 60) * 60) as f64;
            (now - span, now, (span / 120.0).max(15.0))
        });
        let series = query(&source, promql, range).await?;
        let summary: Vec<Value> = series
            .iter()
            .take(50)
            .map(|s| {
                let labels = s.labels.iter().cloned().collect::<BTreeMap<_, _>>();
                match summarise(&s.points) {
                    Some(sum) if range.is_some() => {
                        let mut v = sum;
                        v["labels"] = json!(labels);
                        v
                    }
                    _ => json!({ "labels": labels, "value": s.points.last().map(|p| finite(p.1)) }),
                }
            })
            .collect();
        let mut out = json!({ "series": summary, "more": series.len().saturating_sub(50) });
        if let Some((_, _, step)) = range {
            out["step"] = json!(step);
        }
        return Ok(out);
    }
    let scraped = scrape(&source).await?;
    if name.is_none() && labels.is_empty() && scraped.samples.len() > AI_SAMPLES_MAX {
        return Ok(overview(&scraped));
    }
    let found: Vec<&Sample> = scraped
        .samples
        .iter()
        .filter(|s| wanted(s, name, labels))
        .collect();
    Ok(json!({
        "samples": found.iter().take(AI_SAMPLES_MAX).map(|s| sample_json(s)).collect::<Vec<_>>(),
        "more": found.len().saturating_sub(AI_SAMPLES_MAX),
        "types": found
            .iter()
            .filter_map(|s| family_of(&s.name, &scraped.families).map(|f| (s.name.clone(), json!(f.kind))))
            .collect::<serde_json::Map<_, _>>(),
    }))
}

/// A series over a range for the assistant: where it started and ended, its lowest and highest
/// (and when, unix seconds, so a spike tells from a trend) and its average; `None` with no finite
/// value in it.
fn summarise(points: &[(f64, f64)]) -> Option<Value> {
    let finite: Vec<(f64, f64)> = points.iter().copied().filter(|p| p.1.is_finite()).collect();
    let (first, last) = (finite.first()?, finite.last()?);
    let min = finite
        .iter()
        .copied()
        .fold(*first, |a, p| if p.1 < a.1 { p } else { a });
    let max = finite
        .iter()
        .copied()
        .fold(*first, |a, p| if p.1 > a.1 { p } else { a });
    Some(json!({
        "first": first.1,
        "last": last.1,
        "min": min.1, "minAt": min.0,
        "max": max.1, "maxAt": max.0,
        "avg": finite.iter().map(|p| p.1).sum::<f64>() / finite.len() as f64,
        "points": finite.len(),
    }))
}

/// A large source read with no name or labels asked for: each metric's name, type, help and how
/// many series it has, rather than its first 200 samples (mostly `go_` and `process_`).
fn overview(scraped: &Scraped) -> Value {
    let mut by: BTreeMap<String, (usize, String, String)> = BTreeMap::new();
    for s in &scraped.samples {
        let fam = family_name(&s.name, &scraped.families).unwrap_or(&s.name);
        let f = scraped.families.get(fam);
        let e = by.entry(fam.to_owned()).or_insert_with(|| {
            (
                0,
                f.map(|f| f.kind.clone()).unwrap_or_default(),
                f.map(|f| f.help.chars().take(100).collect())
                    .unwrap_or_default(),
            )
        });
        e.0 += 1;
    }
    json!({
        "metrics": by
            .into_iter()
            .map(|(name, (series, kind, help))| json!({ "name": name, "type": kind, "help": help, "series": series }))
            .collect::<Vec<_>>(),
        "samples": scraped.samples.len(),
        "note": "too many samples to send them all: ask again with a name (or labels) for their values",
    })
}

/// One value looked at while waiting: its labels, its metric (or query) and the value.
type Seen = (Vec<(String, String)>, String, f64);

/// Wait until a sample wanted (or a PromQL result) is above `above` or below `below`, looking
/// every 5 s for up to `timeout`: the sample that crossed, or the last values seen.
///
/// A look that fails (the service restarting, a slow command) is tried again until the time is
/// up; each look is given only the time left. Nothing matching is not crossing yet: a PromQL
/// filter such as `rate(x[1m]) > 5` returns nothing until it is true. Only an endpoint or
/// command source on which no look ever found the metric asked for ends in an error, at the end.
pub async fn wait_crossing(
    saved: Value,
    name: Option<String>,
    labels: Vec<(String, String)>,
    promql: Option<String>,
    above: Option<f64>,
    below: Option<f64>,
    timeout: Duration,
) -> Result<(Option<Value>, Value), String> {
    wait_crossing_every(
        saved,
        name,
        labels,
        promql,
        above,
        below,
        timeout,
        Duration::from_secs(5),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn wait_crossing_every(
    saved: Value,
    name: Option<String>,
    labels: Vec<(String, String)>,
    promql: Option<String>,
    above: Option<f64>,
    below: Option<f64>,
    timeout: Duration,
    every: Duration,
) -> Result<(Option<Value>, Value), String> {
    if above.is_none() && below.is_none() {
        return Err("say when: above, below, or both".into());
    }
    let source: Source = serde_json::from_value(saved).map_err(|e| e.to_string())?;
    let prometheus = match source.kind.as_str() {
        "prometheus" => true,
        "endpoint" | "command" => false,
        other => {
            return Err(format!(
                "unknown kind of source {other:?}: endpoint, prometheus or command"
            ))
        }
    };
    let q = match (prometheus, promql.as_deref()) {
        (true, None) => {
            return Err("this source is a Prometheus server: give a PromQL query".into())
        }
        (_, q) => q.unwrap_or_default().to_owned(),
    };
    let crosses = |v: f64| above.is_some_and(|a| v > a) || below.is_some_and(|b| v < b);
    let as_json = |(l, n, v): &Seen| json!({ "name": n, "labels": l.iter().cloned().collect::<BTreeMap<_, _>>(), "value": finite(*v) });
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last = json!([]);
    let mut matched = false;
    let mut failed: Option<String>;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let limit = left.min(TIMEOUT).max(Duration::from_millis(100));
        let look: Result<Vec<Seen>, String> = if prometheus {
            query_within(&source, &q, None, limit).await.map(|series| {
                series
                    .into_iter()
                    .filter_map(|s| s.points.last().map(|p| (s.labels.clone(), q.clone(), p.1)))
                    .collect()
            })
        } else {
            scrape_within(&source, limit).await.map(|scraped| {
                scraped
                    .samples
                    .into_iter()
                    .filter(|s| wanted(s, name.as_deref(), &labels))
                    .map(|s| (s.labels, s.name, s.value))
                    .collect()
            })
        };
        match look {
            Ok(seen) => {
                failed = None;
                if !seen.is_empty() {
                    matched = true;
                }
                last = json!(seen.iter().take(20).map(as_json).collect::<Vec<_>>());
                if let Some(hit) = seen.iter().find(|(_, _, v)| crosses(*v)) {
                    return Ok((Some(as_json(hit)), last));
                }
            }
            Err(e) => failed = Some(e),
        }
        // the next look would come after the time is up
        if tokio::time::Instant::now() + every >= deadline {
            break;
        }
        tokio::time::sleep(every).await;
    }
    let waited = timeout.as_secs_f64().round();
    match failed {
        // the last look failed, and none before it found anything to compare
        Some(e) if !matched => Err(format!(
            "no look in {waited} s could be read; the last said: {e}"
        )),
        _ if !matched && !prometheus => Err(format!(
            "nothing matched in {waited} s of looking: no metric{} with the labels asked for; check the name and labels",
            name.as_deref().map(|n| format!(" with \"{n}\" in its name")).unwrap_or_default()
        )),
        _ => Ok((None, last)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_format_with_escapes_and_special_values() {
        let text = "# HELP http_requests_total Requests.\n# TYPE http_requests_total counter\nhttp_requests_total{method=\"GET\",path=\"/a\\\"b\"} 1027 1395066363000\nhttp_requests_total{method=\"POST\"} 3\nup 1\nlatency{le=\"+Inf\"} +Inf\nweird NaN\n# EOF\n";
        let (s, f) = parse_exposition(text);
        assert_eq!(s.len(), 5);
        assert_eq!(
            s[0].labels,
            vec![
                ("method".into(), "GET".into()),
                ("path".into(), "/a\"b".into())
            ]
        );
        assert_eq!(s[0].value, 1027.0);
        assert_eq!(s[2].name, "up");
        assert!(s[3].value.is_infinite() && s[4].value.is_nan());
        assert_eq!(
            f["http_requests_total"],
            Family {
                kind: "counter".into(),
                help: "Requests.".into()
            }
        );
        // a broken line is skipped, not the whole text
        assert_eq!(parse_exposition("ok 1\nbad{a=\"x} 2\n").0.len(), 1);
    }

    #[test]
    fn a_table_of_quantities_as_kubectl_top_prints_it() {
        let s = parse_table("NAME        CPU(cores)   MEMORY(bytes)\napi-7d9f    12m          64Mi\nweb-1       1            1.5Gi\n");
        assert_eq!(s.len(), 4);
        assert_eq!(
            s[0],
            Sample {
                name: "cpu_cores".into(),
                labels: vec![("name".into(), "api-7d9f".into())],
                value: 0.012
            }
        );
        assert_eq!(s[1].value, 64.0 * 1024.0 * 1024.0);
        assert_eq!(s[3].value, 1.5 * 1024f64.powi(3));
    }

    #[test]
    fn a_filter_by_name_and_labels() {
        let s = Sample {
            name: "http_requests_total".into(),
            labels: vec![
                ("code".into(), "500".into()),
                ("path".into(), "/pay".into()),
            ],
            value: 1.0,
        };
        assert!(wanted(
            &s,
            Some("requests"),
            &label_filter(Some("code=500, path=pay"))
        ));
        assert!(!wanted(
            &s,
            Some("requests"),
            &label_filter(Some("code=200"))
        ));
        // a masked value is not found out by asking for a part of it
        let s = Sample {
            labels: vec![("token".into(), "Zeb91x".into())],
            ..s
        };
        assert!(!wanted(&s, None, &label_filter(Some("token=Zeb"))));
    }

    #[test]
    fn help_escapes_are_read_in_one_pass() {
        let (_, f) = parse_exposition(
            "# HELP a One\\nTwo, a path C:\\\\new, a lone \\x\n# TYPE a gauge\na 1\n",
        );
        assert_eq!(f["a"].help, "One\nTwo, a path C:\\new, a lone \\x");
    }

    #[test]
    fn spaces_before_and_inside_the_labels() {
        let (s, _) = parse_exposition("name { a = \"1\" , b=\"2\" } 6\nother{} 7\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "name");
        assert_eq!(
            s[0].labels,
            vec![("a".into(), "1".into()), ("b".into(), "2".into())]
        );
        assert_eq!(s[0].value, 6.0);
        assert!(s[1].labels.is_empty());
        // still refused: a key without a value
        assert!(parse_exposition("x{a} 1\n").0.is_empty());
    }

    #[test]
    fn a_table_from_every_namespace_keeps_rows_apart_and_skips_age() {
        let text = "NAMESPACE   NAME        READY   STATUS    RESTARTS      AGE   CPU(cores)\n\
                    default     api-1       1/1     Running   3 (5m ago)    5m    12m\n\
                    payments    api-1       1/1     Running   0             2d    250m\n";
        let s = parse_table(text);
        let names: Vec<&str> = s.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["restarts", "cpu_cores", "restarts", "cpu_cores"]);
        let labels = vec![
            ("namespace".to_owned(), "default".to_owned()),
            ("name".to_owned(), "api-1".to_owned()),
        ];
        assert_eq!(s[0].labels, labels);
        assert_eq!(s[0].value, 3.0);
        assert_eq!(s[1].value, 0.012);
        assert_eq!(s[3].labels[0].1, "payments");
        assert_eq!(s[3].value, 0.25);
    }

    #[test]
    fn a_table_with_an_empty_cell_and_one_split_by_single_spaces() {
        let text = "NAME     NOMINATED NODE   MEMORY(bytes)\n\
                    web-1                     64Mi\n\
                    web-2    node-a           1Gi\n";
        let s = parse_table(text);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "memory_bytes");
        assert_eq!(
            s[0].labels,
            vec![
                ("name".to_owned(), "web-1".to_owned()),
                ("nominated_node".to_owned(), String::new())
            ]
        );
        assert_eq!(s[1].value, 1024f64.powi(3));
        let s = parse_table("host cpu mem\na 1 2\nb 3 4\n");
        assert_eq!(s.len(), 4);
        assert_eq!(s[3].labels, vec![("host".to_owned(), "b".to_owned())]);
        assert_eq!(s[3].value, 4.0);
    }

    #[test]
    fn query_answers_of_every_result_type() {
        let scalar = series_of(&json!({ "resultType": "scalar", "result": [1700000000.5, "42"] }));
        assert_eq!(scalar.len(), 1);
        assert!(scalar[0].labels.is_empty());
        assert_eq!(scalar[0].points, vec![(1700000000.5, 42.0)]);
        let string = series_of(&json!({ "resultType": "string", "result": [1.0, "hello"] }));
        assert_eq!(string.len(), 1);
        assert!(string[0].points[0].1.is_nan());
        let vector = series_of(&json!({ "resultType": "vector", "result": [
            { "metric": { "job": "api" }, "value": [2.0, "-Inf"] }
        ] }));
        assert_eq!(vector[0].labels, vec![("job".to_owned(), "api".to_owned())]);
        assert_eq!(vector[0].points, vec![(2.0, f64::NEG_INFINITY)]);
        let matrix = series_of(&json!({ "resultType": "matrix", "result": [
            { "metric": {}, "values": [[1.0, "1"], [2.0, "2"]] }
        ] }));
        assert_eq!(matrix[0].points, vec![(1.0, 1.0), (2.0, 2.0)]);
    }

    #[test]
    fn values_json_has_no_number_for_are_spelled_as_prometheus_does() {
        assert_eq!(finite(f64::INFINITY), json!("+Inf"));
        assert_eq!(finite(f64::NEG_INFINITY), json!("-Inf"));
        assert_eq!(finite(f64::NAN), json!("NaN"));
        assert_eq!(finite(1.5), json!(1.5));
    }

    #[test]
    fn a_samples_family_is_found_without_its_suffix() {
        let (_, f) =
            parse_exposition("# TYPE rq histogram\n# TYPE jobs counter\n# TYPE up gauge\n");
        for name in ["rq_bucket", "rq_sum", "rq_count", "rq_created"] {
            assert_eq!(family_of(name, &f).unwrap().kind, "histogram", "{name}");
        }
        assert_eq!(family_of("jobs_total", &f).unwrap().kind, "counter");
        assert_eq!(family_of("up", &f).unwrap().kind, "gauge");
        assert!(family_of("down_total", &f).is_none());
    }

    #[test]
    fn a_summary_tells_a_spike_from_a_trend() {
        let s = summarise(&[(10.0, 1.0), (20.0, 9.0), (30.0, f64::NAN), (40.0, 2.0)]).unwrap();
        assert_eq!(s["first"], 1.0);
        assert_eq!(s["last"], 2.0);
        assert_eq!(
            (s["max"].as_f64(), s["maxAt"].as_f64()),
            (Some(9.0), Some(20.0))
        );
        assert_eq!(
            (s["min"].as_f64(), s["minAt"].as_f64()),
            (Some(1.0), Some(10.0))
        );
        assert_eq!(s["points"], 3);
        assert!(summarise(&[(1.0, f64::NAN)]).is_none());
    }

    #[test]
    fn a_large_source_asked_for_nothing_in_particular_lists_its_metrics() {
        let mut text = String::from("# TYPE rq histogram\n# HELP rq Requests.\n");
        for i in 0..150 {
            text.push_str(&format!(
                "rq_bucket{{le=\"{i}\"}} 1\ngo_threads{{i=\"{i}\"}} 2\n"
            ));
        }
        let (samples, families) = parse_exposition(&text);
        let o = overview(&Scraped { samples, families });
        let m = o["metrics"].as_array().unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m[1]["name"], "rq");
        assert_eq!(m[1]["type"], "histogram");
        assert_eq!(m[1]["help"], "Requests.");
        assert_eq!(m[1]["series"], 150);
        assert_eq!(o["samples"], 300);
    }

    #[test]
    fn a_cell_kubectl_has_no_value_for_is_empty_and_a_duration_is_no_measure() {
        let s = parse_table("NAME   COMPLETIONS   DURATION   NODE        CPU\nj-1    1/1           5m         <none>      3\nj-2    0/1           12s        <unknown>   4\n");
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s.iter().all(|x| x.name == "cpu"));
        assert_eq!(
            s[0].labels,
            vec![
                ("name".to_owned(), "j-1".to_owned()),
                ("node".to_owned(), String::new())
            ]
        );
    }

    // ---------- against a local server ----------

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// A server on a free local port answering each request with what `answer` gives for its
    /// number (0, 1, …): a status and a body.
    async fn serve(
        answer: impl Fn(usize) -> (u16, String) + Clone + Send + Sync + 'static,
    ) -> String {
        let n = Arc::new(AtomicUsize::new(0));
        let app = Router::new().fallback(move || {
            let (n, answer) = (n.clone(), answer.clone());
            async move {
                let (status, body) = answer(n.fetch_add(1, Ordering::SeqCst));
                (axum::http::StatusCode::from_u16(status).unwrap(), body)
            }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{at}")
    }

    fn vector(v: Option<f64>) -> String {
        let result = v.map_or(
            json!([]),
            |v| json!([{ "metric": {}, "value": [1.0, v.to_string()] }]),
        );
        json!({ "status": "success", "data": { "resultType": "vector", "result": result } })
            .to_string()
    }

    async fn wait(
        saved: Value,
        name: Option<&str>,
        query: Option<&str>,
        timeout: Duration,
    ) -> Result<(Option<Value>, Value), String> {
        wait_crossing_every(
            saved,
            name.map(str::to_owned),
            Vec::new(),
            query.map(str::to_owned),
            Some(5.0),
            None,
            timeout,
            Duration::from_millis(50),
        )
        .await
    }

    #[tokio::test]
    async fn an_empty_promql_result_is_not_crossing_yet() {
        let url = serve(|i| (200, vector((i >= 2).then_some(7.0)))).await;
        let (hit, _) = wait(
            json!({ "kind": "prometheus", "url": url }),
            None,
            Some("rate(x[1m]) > 5"),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(hit.unwrap()["value"], json!(7.0));
        // empty all along: it did not cross, which is no error
        let url = serve(|_| (200, vector(None))).await;
        let (hit, last) = wait(
            json!({ "kind": "prometheus", "url": url }),
            None,
            Some("x > 5"),
            Duration::from_millis(300),
        )
        .await
        .unwrap();
        assert!(hit.is_none());
        assert_eq!(last, json!([]));
    }

    #[tokio::test]
    async fn a_failed_look_is_tried_again() {
        let url = serve(|i| match i {
            0 => (503, "restarting".into()),
            _ => (200, "queue_depth 9\n".into()),
        })
        .await;
        let (hit, _) = wait(
            json!({ "kind": "endpoint", "url": url }),
            Some("queue"),
            None,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(hit.unwrap()["value"], json!(9.0));
        // failing all along: the last error is said
        let url = serve(|_| (503, "down".into())).await;
        let e = wait(
            json!({ "kind": "endpoint", "url": url }),
            Some("queue"),
            None,
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert!(e.contains("503") && e.contains("no look"), "{e}");
    }

    #[tokio::test]
    async fn a_metric_never_found_is_an_error_only_at_the_end() {
        let url = serve(|_| (200, "other 1\n".into())).await;
        let started = std::time::Instant::now();
        let e = wait(
            json!({ "kind": "endpoint", "url": url }),
            Some("queue"),
            None,
            Duration::from_millis(400),
        )
        .await
        .unwrap_err();
        assert!(
            e.contains("nothing matched") && e.contains("\"queue\""),
            "{e}"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "it gave up at once"
        );
    }

    #[tokio::test]
    async fn a_look_is_given_only_the_time_left() {
        let app = Router::new().fallback(|| async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            "late 1\n"
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let started = std::time::Instant::now();
        let e = wait(
            json!({ "kind": "endpoint", "url": url }),
            Some("late"),
            None,
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        assert!(e.contains("no look"), "{e}");
    }

    #[tokio::test]
    async fn a_body_past_the_cap_is_refused_whether_its_length_is_said_or_not() {
        // its length said up front
        let url = serve(|_| (200, "x".repeat(BODY_MAX + 1))).await;
        let e = get_text(&url, "", TIMEOUT).await.unwrap_err();
        assert!(e.contains("more than 20 MB"), "{e}");
        // sent in chunks with no length
        let app = Router::new().fallback(|| async {
            let chunk = bytes::Bytes::from(vec![b'x'; 1024 * 1024]);
            let chunks = futures_util::stream::iter(
                (0..30).map(move |_| Ok::<_, std::io::Error>(chunk.clone())),
            );
            axum::body::Body::from_stream(chunks)
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let e = get_text(&url, "", TIMEOUT).await.unwrap_err();
        assert!(e.contains("more than 20 MB"), "{e}");
        // within it
        let url = serve(|_| (200, "ok 1\n".into())).await;
        assert_eq!(get_text(&url, "", TIMEOUT).await.unwrap(), "ok 1\n");
    }
}
