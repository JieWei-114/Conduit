//! Alibaba Cloud Log Service (SLS) as a Logs source: a saved query on a project's logstore, run
//! through the user's own `aliyun` CLI and its profile (an IDaaS sign-in renews itself), so
//! Conduit keeps no key. The panel follows it (the query again every [`POLL`]); the assistant
//! runs it again (`logs_read`) or waits for a line (`watch`).

use serde_json::{json, Value};
use std::time::Duration;

/// How often a followed query, or a wait, asks again for what is new.
pub const POLL: Duration = Duration::from_secs(30);
/// A wait asks more often: it is waiting for one line.
pub const WAIT_POLL: Duration = Duration::from_secs(15);
/// The most lines one query gives (the API's own limit).
const LINES_MAX: u32 = 100;
/// The most lines one look gathers, page by page: what a source may ask to start with, and what
/// a followed query takes from one look before it says lines were skipped.
pub const PAGED_MAX: u32 = 1000;
/// How far back a followed query looks again: SLS indexes a line a few seconds after it is
/// written, so a line stamped before the last look can still turn up in the next.
pub const LATE: i64 = 60;
/// How long one query may take.
const TIMEOUT: Duration = Duration::from_secs(60);

/// A saved SLS source.
#[derive(Debug, Clone)]
pub struct Query {
    pub profile: String,
    pub region: String,
    pub project: String,
    pub logstore: String,
    pub query: String,
    /// how far back it looks, in minutes
    pub minutes: u32,
    /// a window of its own instead (as [`when`] reads them): from, and until (none: now)
    pub from: Option<String>,
    pub to: Option<String>,
    /// how many of the newest lines it starts with (at most [`PAGED_MAX`])
    pub lines: u32,
}

impl Query {
    /// The query a saved source (or the page) holds, or what is missing.
    pub fn of(v: &Value) -> Result<Self, String> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().trim().to_string();
        let opt = |k: &str| Some(s(k)).filter(|x| !x.is_empty());
        let n = |k: &str, d: u32| {
            v[k].as_u64()
                .map(|x| x as u32)
                .or_else(|| v[k].as_str().and_then(|x| x.trim().parse().ok()))
                .unwrap_or(d)
        };
        let q = Query {
            profile: s("slsProfile"),
            region: Some(s("slsRegion"))
                .filter(|r| !r.is_empty())
                .unwrap_or_else(|| "ap-southeast-1".into()),
            project: s("slsProject"),
            logstore: s("slsLogstore"),
            query: s("slsQuery"),
            minutes: n("slsMinutes", 60).clamp(1, 7 * 24 * 60),
            // a window of its own only when the source chose "Custom"
            from: opt("slsFrom").filter(|_| s("slsMinutes") == "custom"),
            to: opt("slsTo").filter(|_| s("slsMinutes") == "custom"),
            lines: n("slsLines", LINES_MAX).clamp(1, PAGED_MAX),
        };
        if s("slsMinutes") == "custom" && q.from.is_none() {
            return Err("the SLS window is Custom but has no From time".into());
        }
        // passed to `aliyun` one argument each, never through a shell; a name must still not read
        // as an option
        for (what, x) in [
            ("profile", &q.profile),
            ("region", &q.region),
            ("project", &q.project),
            ("logstore", &q.logstore),
        ] {
            if x.is_empty() {
                return Err(format!("the SLS {what} is missing"));
            }
            if x.starts_with('-')
                || !x
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                return Err(format!(
                    "the SLS {what} {x:?} is not a name (letters, digits, . _ -)"
                ));
            }
        }
        Ok(q)
    }
}

/// The longest window one query may look at.
const SPAN_MAX_SECS: i64 = 7 * 24 * 3600;

/// A time as the assistant gives it: seconds since the epoch, an RFC 3339 time
/// (`2026-12-09T03:00:00Z`, or with an offset), or how long ago (`15m`, `2h`, `1d`; `now`).
pub fn when(text: &str, now: i64) -> Result<i64, String> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("now") {
        return Ok(now);
    }
    if let Ok(n) = t.parse::<i64>() {
        return Ok(n);
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Ok(d.timestamp());
    }
    let ago = t.strip_prefix('-').unwrap_or(t);
    // the unit is the last character, not the last byte: `15分` or `2h…` must be turned down, not
    // split inside a character
    let unit_at = ago.char_indices().last().map_or(0, |(i, _)| i);
    let (num, unit) = ago.split_at(unit_at);
    let secs = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => 0,
    };
    match num.parse::<i64>() {
        Ok(n) if secs > 0 && n >= 0 => Ok(now - n * secs),
        _ => Err(format!(
            "{t:?} is not a time: seconds since the epoch, an RFC 3339 time (2026-12-09T03:00:00Z), or how long ago (15m, 2h, 1d)"
        )),
    }
}

/// The window `from`..`to` asked for (both left out: the source's own window, a custom one or
/// the minutes up to now), checked: in order, not in the future, at most [`SPAN_MAX_SECS`] long.
pub fn window(
    q: &Query,
    from: Option<&str>,
    to: Option<&str>,
    now: i64,
) -> Result<(i64, i64), String> {
    let (from, to) = if from.is_none() && to.is_none() {
        (q.from.as_deref(), q.to.as_deref())
    } else {
        (from, to)
    };
    let to = match to {
        Some(t) => when(t, now)?.min(now),
        None => now,
    };
    let from = match from {
        Some(f) => when(f, now)?,
        None => to - i64::from(q.minutes) * 60,
    };
    if from >= to {
        return Err("`from` is not before `to`".into());
    }
    if to - from > SPAN_MAX_SECS {
        return Err("a query looks at most 7 days at once: narrow `from` and `to`".into());
    }
    Ok((from, to))
}

/// One log line of a query: when it was written (seconds since the epoch), and the line as the
/// Logs panel shows it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Line {
    pub time: i64,
    /// the nanoseconds within that second, when SLS has them: lines of one second keep their order
    pub ns: i64,
    pub text: String,
}

/// The lines `q` finds between `from` and `to` (seconds since the epoch), at most `want` (up to
/// [`PAGED_MAX`]), the newest kept when there are more, oldest first; and whether there were more.
/// Asked a page of [`LINES_MAX`] at a time, newest first. `also` narrows the query to lines
/// holding that text too (SLS's own full-text match: whole words, any case).
pub async fn run(
    q: &Query,
    from: i64,
    to: i64,
    want: u32,
    also: Option<&str>,
) -> Result<(Vec<Line>, bool), String> {
    paged(want, |lines, offset| {
        page_of(q, from, to, lines, offset, also)
    })
    .await
}

/// [`run`]'s paging, over whatever reads one page (`lines` from `offset` on, newest first).
async fn paged<F, Fut>(want: u32, mut page_of: F) -> Result<(Vec<Line>, bool), String>
where
    F: FnMut(u32, u32) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Line>, String>>,
{
    let want = want.clamp(1, PAGED_MAX);
    let mut newest_first: Vec<Line> = Vec::new();
    loop {
        let page = (want - newest_first.len() as u32).min(LINES_MAX);
        let got = page_of(page, newest_first.len() as u32).await?;
        let n = got.len() as u32;
        newest_first.extend(got);
        if n < page {
            return Ok((in_order(newest_first), false));
        }
        if newest_first.len() as u32 >= want {
            return Ok((in_order(newest_first), true));
        }
    }
}

/// Lines a query gave newest first, oldest first: turned around before sorting, so lines of one
/// second without nanoseconds keep the order they were written in.
fn in_order(mut newest_first: Vec<Line>) -> Vec<Line> {
    newest_first.reverse();
    newest_first.sort_by_key(|l| (l.time, l.ns));
    newest_first
}

/// One page of a query: `lines` from `offset` on, newest first.
async fn page_of(
    q: &Query,
    from: i64,
    to: i64,
    lines: u32,
    offset: u32,
    also: Option<&str>,
) -> Result<Vec<Line>, String> {
    let query = match (
        q.query.trim(),
        also.map(str::trim).filter(|a| !a.is_empty()),
    ) {
        ("", None) => "*".to_string(),
        (base, None) => base.to_string(),
        ("", Some(a)) => quoted(a),
        (base, Some(a)) => format!("({base}) and {}", quoted(a)),
    };
    let args: Vec<String> = [
        "--profile",
        &q.profile,
        "sls",
        "GetLogs",
        "--region",
        &q.region,
        "--project",
        &q.project,
        "--logstore",
        &q.logstore,
        "--from",
        &from.to_string(),
        "--to",
        &to.to_string(),
        "--line",
        &lines.clamp(1, LINES_MAX).to_string(),
        "--offset",
        &offset.to_string(),
        "--reverse",
        "true",
        "--query",
        &query,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut cmd = tokio::process::Command::new("aliyun");
    cmd.args(&args)
        .env_clear()
        .envs(crate::server::operate::commands::login_env().await)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = match tokio::time::timeout(TIMEOUT, cmd.output()).await {
        Err(_) => return Err(format!("SLS did not answer within {} s: try a shorter time window", TIMEOUT.as_secs())),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("the aliyun CLI is not installed, or not on your shell's PATH (brew install aliyun-cli)".into())
        }
        Ok(Err(e)) => return Err(format!("aliyun could not be started ({e})")),
        Ok(Ok(o)) => o,
    };
    if !out.status.success() {
        return Err(failure(
            q,
            &String::from_utf8_lossy(&out.stderr),
            &String::from_utf8_lossy(&out.stdout),
        ));
    }
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("SLS answered something that is not a list of logs ({e})"))?;
    Ok(rows.iter().map(line_of).collect())
}

/// Where a followed query is: where its next look starts, and the lines given so far that the
/// next look can find again, counted (two equal lines in one second are two lines).
pub struct Cursor {
    start: i64,
    from: i64,
    seen: std::collections::HashMap<Line, u32>,
}

impl Cursor {
    /// A query followed from `start` on (seconds since the epoch).
    pub fn new(start: i64) -> Self {
        Cursor {
            start,
            from: start,
            seen: Default::default(),
        }
    }

    /// Where the next look starts.
    pub fn from(&self) -> i64 {
        self.from
    }

    /// The lines of a look up to `to` not given before, oldest first. The next look goes back
    /// [`LATE`] seconds before `to`, never before the start, for lines indexed late.
    pub fn take(&mut self, lines: Vec<Line>, to: i64) -> Vec<Line> {
        let mut in_look: std::collections::HashMap<&Line, u32> = Default::default();
        let mut new = Vec::new();
        for l in &lines {
            let n = in_look.entry(l).or_insert(0);
            *n += 1;
            if *n > self.seen.get(l).copied().unwrap_or(0) {
                new.push(l.clone());
            }
        }
        for (l, n) in in_look {
            let kept = self.seen.entry(l.clone()).or_insert(0);
            *kept = (*kept).max(n);
        }
        self.from = (to - LATE).max(self.start);
        let from = self.from;
        self.seen.retain(|l, _| l.time >= from);
        new
    }
}

/// Why a query failed, in words the user can act on: an IDaaS sign-in that ran out says how to
/// sign in again.
fn failure(q: &Query, stderr: &str, stdout: &str) -> String {
    let said = [stderr, stdout]
        .iter()
        .flat_map(|t| t.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it failed without saying why");
    let said: String = said.chars().take(300).collect();
    let said = crate::server::ai::mask::mask_text_for_ai(&said);
    let signin = [
        "expired",
        "login",
        "token",
        "credential",
        "unauthorized",
        "sign",
    ]
    .iter()
    .any(|w| said.to_ascii_lowercase().contains(w));
    if signin {
        format!("{said}. If the sign-in ran out: run `alibaba-cloud-idaas login --profile {}` in a terminal, then try again", q.profile)
    } else {
        said
    }
}

/// A text searched for as it is (SLS full-text search), its quotes escaped.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// One SLS log as a line: its time (UTC, so lines from other sources sort with it), its level,
/// the container and pod it came from, and its message; a log with no message field shows its
/// fields.
fn line_of(row: &Value) -> Line {
    let num = |k: &str| match &row[k] {
        Value::String(s) => s.parse().unwrap_or(0),
        Value::Number(n) => n.as_i64().unwrap_or(0),
        _ => 0,
    };
    let time = num("__time__");
    let ns = num("__time_ns_part__");
    let fields = || {
        let rest: serde_json::Map<String, Value> = row
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(k, _)| !k.starts_with("__"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        json!(rest).to_string()
    };
    // a row of an analytic query (`* | select …`) has no time of its own: its fields
    if time == 0 {
        return Line {
            time,
            ns,
            text: fields(),
        };
    }
    let at = chrono::DateTime::from_timestamp(time, 0)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default();
    let field = |k: &str| row[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    let level = ["severity_text", "level", "severity"]
        .iter()
        .find_map(|k| field(k));
    let from: Vec<&str> = ["__tag__:_container_name_", "__tag__:_pod_name_"]
        .iter()
        .filter_map(|k| field(k))
        .collect();
    let message = ["body", "content", "message", "msg", "log"]
        .iter()
        .find_map(|k| field(k))
        .map(str::to_string)
        .unwrap_or_else(fields);
    let mut text = at;
    if let Some(l) = level {
        text.push(' ');
        text.push_str(l);
    }
    if !from.is_empty() {
        text.push_str(&format!(" [{}]", from.join(" ")));
    }
    text.push(' ');
    text.push_str(&message);
    Line { time, ns, text }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_reads_as_one_line_with_its_time_level_and_where_it_came_from() {
        let l = line_of(&json!({
            "__time__": "1765245601", "severity_text": "ERROR", "body": "exiting with an error",
            "__tag__:_container_name_": "promotion-v2-public", "__tag__:_pod_name_": "promotion-v2-public-7c9d",
        }));
        assert_eq!(l.time, 1765245601);
        assert_eq!(l.text, "2025-12-09T02:00:01Z ERROR [promotion-v2-public promotion-v2-public-7c9d] exiting with an error");
        // no message field: its own fields, not the tags
        let l = line_of(&json!({ "__time__": 1765245601, "status": "502", "__tag__:x": "y" }));
        assert_eq!(l.text, r#"2025-12-09T02:00:01Z {"status":"502"}"#);
    }

    #[test]
    fn a_source_is_checked_before_anything_runs() {
        let ok = json!({ "slsProfile": "aliyun-idaas-role-example", "slsProject": "my-project-logs", "slsLogstore": "app-logstore", "slsQuery": "payment-service", "slsMinutes": "15" });
        let q = Query::of(&ok).unwrap();
        assert_eq!(
            (q.region.as_str(), q.minutes, q.lines),
            ("ap-southeast-1", 15, LINES_MAX)
        );
        let mut many = ok.clone();
        many["slsLines"] = json!("5000");
        assert_eq!(Query::of(&many).unwrap().lines, PAGED_MAX);
        let mut bad = ok.clone();
        bad["slsProject"] = json!("--endpoint=evil.example");
        assert!(Query::of(&bad).unwrap_err().contains("not a name"));
        bad["slsProject"] = json!("");
        assert!(Query::of(&bad).unwrap_err().contains("project is missing"));
        assert_eq!(quoted(r#"say "hi""#), r#""say \"hi\"""#);
    }

    #[test]
    fn a_window_is_asked_for_as_times_or_how_long_ago_and_kept_to_a_week() {
        let q = Query::of(&json!({ "slsProfile": "p", "slsProject": "x", "slsLogstore": "y", "slsMinutes": "15" })).unwrap();
        let now = 1_765_245_600;
        assert_eq!(window(&q, None, None, now).unwrap(), (now - 900, now));
        assert_eq!(
            window(&q, Some("2h"), Some("now"), now).unwrap(),
            (now - 7200, now)
        );
        assert_eq!(
            window(&q, Some("-1d"), Some("30m"), now).unwrap(),
            (now - 86_400, now - 1800)
        );
        assert_eq!(
            window(
                &q,
                Some("2025-12-09T00:00:00Z"),
                Some("2025-12-09T01:00:00+00:00"),
                now
            )
            .unwrap(),
            (1_765_238_400, 1_765_242_000)
        );
        assert!(window(&q, Some("8d"), None, now)
            .unwrap_err()
            .contains("7 days"));
        assert!(window(&q, Some("now"), Some("1h"), now)
            .unwrap_err()
            .contains("before"));
        assert!(window(&q, Some("yesterday"), None, now)
            .unwrap_err()
            .contains("not a time"));
        // a unit outside ASCII is turned down, not split inside the character
        for t in ["15分", "-2時", "1h…", "“2h”"] {
            assert!(
                window(&q, Some(t), None, now)
                    .unwrap_err()
                    .contains("not a time"),
                "{t}"
            );
        }
        // an analytic row: its fields, no time
        assert_eq!(
            line_of(&json!({ "status": "502", "n": "7" })).text,
            r#"{"status":"502","n":"7"}"#
        );
    }

    #[test]
    fn a_sign_in_that_ran_out_says_how_to_sign_in_again() {
        let q = Query::of(&json!({ "slsProfile": "p1", "slsProject": "x", "slsLogstore": "y" }))
            .unwrap();
        let e = failure(&q, "ERROR: the security token is expired\n", "");
        assert!(e.contains("alibaba-cloud-idaas login --profile p1"), "{e}");
        assert_eq!(
            failure(&q, "", "ERROR: logstore y does not exist"),
            "ERROR: logstore y does not exist"
        );
    }

    fn line(time: i64, ns: i64, text: &str) -> Line {
        Line {
            time,
            ns,
            text: text.into(),
        }
    }

    #[test]
    fn a_followed_query_gives_each_line_once_and_finds_one_indexed_late() {
        let mut c = Cursor::new(1000);
        let first = c.take(vec![line(1000, 0, "a"), line(1010, 0, "b")], 1030);
        assert_eq!(first.len(), 2);
        assert_eq!(c.from(), 1000, "never before the start");
        // the next look goes back over the same lines: only the new ones come out, one of them
        // stamped before the last look's end (indexed late)
        let next = c.take(
            vec![
                line(1010, 0, "b"),
                line(1025, 0, "late"),
                line(1040, 0, "c"),
            ],
            1100,
        );
        assert_eq!(
            next.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["late", "c"]
        );
        assert_eq!(c.from(), 1100 - LATE);
        // two equal lines in one second are two lines
        let twice = c.take(vec![line(1050, 0, "x"), line(1050, 0, "x")], 1101);
        assert_eq!(twice.len(), 2);
        let again = c.take(
            vec![line(1050, 0, "x"), line(1050, 0, "x"), line(1050, 0, "x")],
            1102,
        );
        assert_eq!(again.len(), 1);
    }

    #[tokio::test]
    async fn a_query_is_read_page_by_page_newest_kept_and_more_said() {
        // a logstore of `total` lines, one a second, given newest first as `--reverse` does
        let store = |total: i64| -> Vec<Line> {
            (0..total)
                .rev()
                .map(|i| line(1000 + i, 0, &format!("l{i}")))
                .collect()
        };
        let read = |all: Vec<Line>, asked: &mut Vec<(u32, u32)>, lines: u32, offset: u32| {
            asked.push((lines, offset));
            let at = (offset as usize).min(all.len());
            let end = (at + lines as usize).min(all.len());
            std::future::ready(Ok::<_, String>(all[at..end].to_vec()))
        };

        // fewer than asked for: every page read until a short one, all of them oldest first
        let all = store(250);
        let mut asked = Vec::new();
        let (got, more) = paged(1000, |n, o| read(all.clone(), &mut asked, n, o))
            .await
            .unwrap();
        assert_eq!(asked, vec![(100, 0), (100, 100), (100, 200)]);
        assert!(!more);
        assert_eq!(
            (got.len(), got[0].text.as_str(), got[249].text.as_str()),
            (250, "l0", "l249")
        );

        // more than asked for: the newest kept, the last page only as long as needed, and said
        let mut asked = Vec::new();
        let (got, more) = paged(150, |n, o| read(all.clone(), &mut asked, n, o))
            .await
            .unwrap();
        assert_eq!(asked, vec![(100, 0), (50, 100)]);
        assert!(more);
        assert_eq!(
            (got.len(), got[0].text.as_str(), got[149].text.as_str()),
            (150, "l100", "l249")
        );

        // a follow asks for at most PAGED_MAX, whatever it is given
        let big = store(1500);
        let mut asked = Vec::new();
        let (got, more) = paged(u32::MAX, |n, o| read(big.clone(), &mut asked, n, o))
            .await
            .unwrap();
        assert_eq!((got.len() as u32, more, asked.len()), (PAGED_MAX, true, 10));
        assert_eq!(asked.last(), Some(&(100, 900)));

        // a page that fails fails the whole read
        let mut calls = 0;
        let failed = paged(300, |_, o| {
            calls += 1;
            std::future::ready(if o == 0 {
                Ok(store(100))
            } else {
                Err("SLS said no".to_string())
            })
        })
        .await;
        assert_eq!((failed.unwrap_err().as_str(), calls), ("SLS said no", 2));
    }

    #[test]
    fn lines_of_one_second_keep_the_order_they_were_written_in() {
        // SLS answers newest first
        let got = in_order(vec![
            line(2, 0, "third"),
            line(1, 0, "second"),
            line(1, 0, "first"),
        ]);
        assert_eq!(
            got.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["first", "second", "third"]
        );
        // nanoseconds, when there, decide
        let got = in_order(vec![line(1, 5, "b"), line(1, 9, "c"), line(1, 1, "a")]);
        assert_eq!(
            got.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn a_custom_window_is_the_sources_own() {
        let q = Query::of(&json!({ "slsProfile": "p", "slsProject": "x", "slsLogstore": "y", "slsMinutes": "custom", "slsFrom": "2025-12-09T03:10:00Z", "slsTo": "2025-12-09T03:25:00Z" })).unwrap();
        let now = 1_765_260_000;
        assert_eq!(
            window(&q, None, None, now).unwrap(),
            (1_765_249_800, 1_765_250_700)
        );
        // the assistant's own window wins
        assert_eq!(
            window(&q, Some("1h"), None, now).unwrap(),
            (now - 3600, now)
        );
        assert!(Query::of(&json!({ "slsProfile": "p", "slsProject": "x", "slsLogstore": "y", "slsMinutes": "custom" })).unwrap_err().contains("From"));
        // a custom time left over from before does not count once a preset window is chosen
        let preset = Query::of(&json!({ "slsProfile": "p", "slsProject": "x", "slsLogstore": "y", "slsMinutes": "15", "slsFrom": "2025-12-09T03:10:00Z" })).unwrap();
        assert_eq!(preset.from, None);
    }
}
