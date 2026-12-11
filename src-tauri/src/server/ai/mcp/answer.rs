//! How a tool's answer leaves: masked for the assistant, cut to what it can take, a refusal
//! saying why.

use rmcp::{
    model::{CallToolResult, ContentBlock},
    ErrorData as McpError,
};
use serde_json::{json, Value};

use crate::server::ai::{assistant, mask};

use super::tools::tasks::TASKS_AT_ONCE;

/// Many at once: each on its own, its answer or why it failed, in order.
pub(super) fn each<T>(
    items: Vec<T>,
    one: impl Fn(T) -> Result<Value, String>,
) -> Result<Value, String> {
    if items.is_empty() || items.len() > TASKS_AT_ONCE {
        return Err(format!("give 1 to {TASKS_AT_ONCE} at once"));
    }
    let all: Vec<Value> = items
        .into_iter()
        .map(|x| one(x).unwrap_or_else(|e| json!({ "error": e })))
        .collect();
    let failed = all.iter().filter(|x| x.get("error").is_some()).count();
    Ok(json!({ "done": all.len() - failed, "failed": failed, "items": all }))
}

/// How much of a long body one read gives: most answers fit whole, and a long one is read on
/// only as far as it is needed.
const BODY_PAGE: usize = 16 * 1024;

/// `v` with its `body` (when there is one, longer than a page) cut to the page from `from`,
/// saying where the body goes on and how long it is.
pub(super) fn body_page(mut v: Value, from: usize) -> Value {
    let Some(body) = v.get("body").and_then(Value::as_str).map(str::to_string) else {
        return v;
    };
    let chars: Vec<char> = body.chars().collect();
    if chars.len() <= BODY_PAGE && from == 0 {
        return v;
    }
    let start = from.min(chars.len());
    let end = (start + BODY_PAGE).min(chars.len());
    let o = v.as_object_mut().expect("has a body");
    o.insert(
        "body".into(),
        json!(chars[start..end].iter().collect::<String>()),
    );
    o.insert("bodyFrom".into(), json!(start));
    o.insert("bodyLength".into(), json!(chars.len()));
    if end < chars.len() {
        o.insert("bodyNext".into(), json!(end));
    }
    v
}

/// Rows the assistant is sent from one query; the database panel shows up to 500.
const AI_ROWS_MAX: usize = 100;

/// `v` as the assistant reads it: rows cut to [`AI_ROWS_MAX`], the record and the timing that
/// only the panel needs left out, and the whole capped in size.
/// A tool's answer as the assistant may see it: JSON masked field by field, other text as text.
pub(super) fn mask_answer(text: &str, notes: bool) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) if notes => {
            mask::mask_notes_for_ai(v).to_string()
        }
        Ok(v @ (Value::Object(_) | Value::Array(_))) => mask::mask_for_ai(v).to_string(),
        _ if notes => mask::mask_notes_text_for_ai(text),
        _ => mask::mask_text_for_ai(text),
    }
}

/// `n` and the word, one or many: "1 step", "3 steps".
pub(super) fn counted(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// An error about a saved Metrics or Config source as the assistant reads it: the source's URL
/// (with the path and query after it) and its file path named by the source's name instead, as
/// `connections` keeps them from it; the user's window shows them as they are.
pub(super) fn source_error(e: &str, saved: &Value, name: &str) -> String {
    let named = format!("the source \"{name}\"");
    let mut out = e.to_string();
    if let Some(path) = saved["path"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        if let (Some(rest), Some(home)) = (path.strip_prefix("~/"), std::env::var_os("HOME")) {
            let full = std::path::Path::new(&home).join(rest);
            out = out.replace(&full.display().to_string(), &named);
        }
        out = out.replace(path, &named);
    }
    if let Some(url) = saved["url"]
        .as_str()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
    {
        out = out
            .split(' ')
            .map(|w| {
                if w.starts_with(url) {
                    named.as_str()
                } else {
                    w
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    out
}

pub(super) fn for_ai(v: Value) -> Value {
    // saved secrets masked wherever they appear, credential fields blanked: rows, replies and
    // messages are the user's data, and the assistant's provider reads all of it
    let mut v = mask::mask_for_ai(v);
    if let Some(o) = v.as_object_mut() {
        // the record and the probe detail name hosts and addresses; the message says what failed
        o.remove("log");
        o.remove("detail");
        if let Some(Value::Array(rows)) = o.get_mut("rows") {
            if rows.len() > AI_ROWS_MAX {
                rows.truncate(AI_ROWS_MAX);
                o.insert("truncated".into(), json!(true));
                o.insert(
                    "note".into(),
                    json!(format!("only the first {AI_ROWS_MAX} rows are sent to you")),
                );
            }
        }
    }
    // too large: shortened by parts, still JSON, saying what was left out
    assistant::fit_json(v, assistant::RESULT_BODY_MAX)
}

/// The longest `read_result` waits.
pub(super) const WAIT_MAX: u64 = 300;

/// A tool call refused before it did anything: shown in the window's list like any other, so an
/// attempt is never invisible, then answered with why.
pub(super) fn refused(tool: &str, why: String, detail: Value) -> Result<CallToolResult, McpError> {
    assistant::record(tool, &format!("Refused {tool}: {why}"), false, detail);
    result(Err(why))
}

pub(super) fn result(value: Result<Value, String>) -> Result<CallToolResult, McpError> {
    match value {
        Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
            v.to_string(),
        )])),
        // an error may quote what a server sent back (a header, a token it echoed): masked on
        // its way out with every answer (`call_tool`), as data or as notes by the tool, so a
        // note's own words in an error ("session: ask") stay readable
        Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(e)])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_body_is_read_a_page_at_a_time_and_a_short_one_whole() {
        let short = json!({ "status": 200, "body": "ok" });
        assert_eq!(super::body_page(short.clone(), 0), short);
        let long: String = "x".repeat(super::BODY_PAGE) + "yz";
        let first = super::body_page(json!({ "status": 200, "body": long }), 0);
        assert_eq!(
            (first["bodyLength"].as_u64(), first["bodyNext"].as_u64()),
            (
                Some(super::BODY_PAGE as u64 + 2),
                Some(super::BODY_PAGE as u64)
            )
        );
        let rest = super::body_page(
            json!({ "body": "x".repeat(super::BODY_PAGE) + "yz" }),
            super::BODY_PAGE,
        );
        assert_eq!(rest["body"], "yz");
        assert!(rest.get("bodyNext").is_none());
    }

    fn text(r: Result<CallToolResult, McpError>) -> String {
        serde_json::to_value(r.unwrap()).unwrap().to_string()
    }

    /// An error quoting what a provider sent back (a token it echoed) reaches the assistant masked.
    #[test]
    fn an_error_for_the_assistant_is_masked() {
        // as every answer leaves (call_tool): data strictly, a note's own words kept
        let served = |r, notes| super::mask_answer(&text(r), notes);
        let out = served(
            result(Err("bad credentials: Bearer ghp_SuperSecretToken123".into())),
            false,
        );
        assert!(!out.contains("ghp_SuperSecretToken123"), "{out}");
        assert!(out.contains("bad credentials"));
        let out = served(
            refused(
                "ci_read",
                "the server said password=hunter2hunter2".into(),
                json!({}),
            ),
            false,
        );
        assert!(!out.contains("hunter2hunter2"), "{out}");
        // an error about a note keeps its words: "session: ask" is no secret
        let out = served(
            result(Err("scope session: ask the user before writing it".into())),
            true,
        );
        assert!(
            out.contains("scope session: ask the user before writing it"),
            "{out}"
        );
        assert_eq!(
            super::mask_answer("scope session: ask", false),
            "scope session: •••"
        );
    }

    #[test]
    fn a_sources_error_names_it_rather_than_its_url_or_path() {
        let saved = json!({ "kind": "prometheus", "url": "http://prom.internal:9090/" });
        let e =
            "http://prom.internal:9090/api/v1/query?query=up did not answer (connection refused)";
        assert_eq!(
            super::source_error(e, &saved, "prod"),
            "the source \"prod\" did not answer (connection refused)"
        );
        let home = std::env::var("HOME").unwrap();
        let saved = json!({ "kind": "file", "path": "~/app/.env.prod" });
        let e = format!("{home}/app/.env.prod cannot be read (No such file)");
        assert_eq!(
            super::source_error(&e, &saved, "prod env"),
            "the source \"prod env\" cannot be read (No such file)"
        );
    }
}
