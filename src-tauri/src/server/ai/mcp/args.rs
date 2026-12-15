//! A call's arguments checked against its tool's schema before the tool runs, one rule for every
//! tool: a parameter the tool does not take is refused (not silently dropped, so a misspelt or
//! guessed name never reads as done), a value of the wrong shape names the parameter it was given
//! for, and a missing one is named too. What clients add that is no parameter at all (`_meta`, a
//! dummy for a tool that takes none) is taken out first ([`drop_ignored`]). The older names a tool still takes (`source` for
//! `connection`…) are listed in its schema under `aliases`, beside the serde alias that reads
//! them, and taken from there; they are left out of what the assistant is shown.

use serde_json::{Map, Value};

/// The schema key that lists a parameter's older names (`#[schemars(extend("aliases" = [...]))]`).
pub(super) const ALIASES: &str = "aliases";

/// What some clients put into a call's arguments that is no parameter of any tool: a dummy sent
/// to a tool that takes none, because their own schema handling wants one (older Cursor sends
/// `random_string`).
const DUMMIES: [&str; 2] = ["random_string", "dummy"];

/// Take out of a call's top-level arguments what is no parameter, so neither the check nor the
/// tool sees it: any key starting with `_` (MCP keeps `_meta` and such for clients' own use; no
/// tool's parameter starts with one), and on a tool that takes no parameters, a known dummy
/// ([`DUMMIES`]). Anything else a tool does not take is still refused by name. Returns what was
/// taken out.
pub(super) fn drop_ignored(
    schema: &Map<String, Value>,
    args: &mut Map<String, Value>,
) -> Vec<String> {
    let takes_none = schema
        .get("properties")
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty);
    let ignored: Vec<String> = args
        .keys()
        .filter(|k| k.starts_with('_') || (takes_none && DUMMIES.contains(&k.as_str())))
        .cloned()
        .collect();
    for k in &ignored {
        args.remove(k);
    }
    ignored
}

/// Why these arguments do not fit the tool, if they do not.
pub(super) fn check(
    tool: &str,
    schema: &Map<String, Value>,
    args: &Map<String, Value>,
) -> Result<(), String> {
    let root = Value::Object(schema.clone());
    object(tool, "", &root, &root, args)
}

/// `s` with a `$ref` into the schema's `$defs` followed.
fn resolve<'a>(root: &'a Value, s: &'a Value) -> &'a Value {
    match s
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
    {
        Some(name) => root["$defs"].get(name).unwrap_or(s),
        None => s,
    }
}

/// `name` as an error names it: a parameter at the top, or its place in a list or an object.
fn place(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.to_string()
    } else {
        format!("{at}.{key}")
    }
}

fn object(
    tool: &str,
    at: &str,
    root: &Value,
    s: &Value,
    given: &Map<String, Value>,
) -> Result<(), String> {
    let s = resolve(root, s);
    // a map (headers, inputs): any name, each value checked
    if let Some(each) = s.get("additionalProperties").filter(|v| v.is_object()) {
        for (k, v) in given {
            value(tool, &place(at, k), root, each, v)?;
        }
        return Ok(());
    }
    let Some(props) = s
        .get("properties")
        .and_then(Value::as_object)
        .filter(|p| !p.is_empty())
    else {
        if given.is_empty() {
            return Ok(());
        }
        let names: Vec<&str> = given.keys().map(String::as_str).collect();
        return Err(format!(
            "{tool} takes no parameters{}; leave out {}",
            where_(at),
            names.join(", ")
        ));
    };
    // each older name, as the parameter it stands for
    let alias_of = |k: &str| {
        props.iter().find_map(|(name, p)| {
            resolve(root, p)
                .get(ALIASES)
                .or_else(|| p.get(ALIASES))
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|x| x == k))
                .then_some(name.as_str())
        })
    };
    let mut unknown = vec![];
    for (k, v) in given {
        match props
            .get(k)
            .map(|p| (k.as_str(), p))
            .or_else(|| alias_of(k).map(|n| (n, &props[n])))
        {
            Some((name, p)) => {
                if alias_of(k).is_some() && given.contains_key(name) {
                    return Err(format!(
                        "{} and {} are the same parameter: give one",
                        place(at, name),
                        place(at, k)
                    ));
                }
                value(tool, &place(at, k), root, p, v)?;
            }
            None => unknown.push(k.as_str()),
        }
    }
    if !unknown.is_empty() {
        let takes: Vec<&str> = props.keys().map(String::as_str).collect();
        let (one, them) = if unknown.len() == 1 {
            ("parameter", "it")
        } else {
            ("parameters", "them")
        };
        return Err(format!(
            "{tool} has no {one} {}{}: leave {them} out or use what it takes: {}",
            unknown.join(", "),
            where_(at),
            takes.join(", ")
        ));
    }
    let missing: Vec<String> = s
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|r| !given.contains_key(*r) && alias_of_given(root, props, r, given).is_none())
        .map(|r| place(at, r))
        .collect();
    if !missing.is_empty() {
        return Err(format!("{tool} needs {}", missing.join(", ")));
    }
    Ok(())
}

/// The older name a required parameter was given under, if it was.
fn alias_of_given<'a>(
    root: &Value,
    props: &Map<String, Value>,
    name: &str,
    given: &'a Map<String, Value>,
) -> Option<&'a str> {
    let p = props.get(name)?;
    let aliases = resolve(root, p)
        .get(ALIASES)
        .or_else(|| p.get(ALIASES))?
        .as_array()?;
    given
        .keys()
        .find(|k| aliases.iter().any(|a| a == k.as_str()))
        .map(String::as_str)
}

fn where_(at: &str) -> String {
    if at.is_empty() {
        String::new()
    } else {
        format!(" in {at}")
    }
}

/// What a JSON value is, in the words an error uses.
fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "true or false",
        Value::Number(n) if n.is_i64() || n.is_u64() => "a whole number",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

/// Whether `v` is of the JSON Schema type `t`.
fn is(t: &str, v: &Value) -> bool {
    match t {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "string" => v.is_string(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

/// The type `t` as an error says what was wanted.
fn wanted(t: &str, s: &Value) -> String {
    match t {
        "boolean" => "true or false".into(),
        "integer" => "a whole number".into(),
        "number" => "a number".into(),
        "string" => "text".into(),
        "array" => match s
            .get("items")
            .and_then(|i| i.get("type"))
            .and_then(Value::as_str)
        {
            Some("string") => "a list of texts".into(),
            _ => "a list".into(),
        },
        "object" if s.get("additionalProperties").is_some_and(Value::is_object) => {
            "an object of name → value".into()
        }
        "object" => "an object".into(),
        other => other.into(),
    }
}

fn value(tool: &str, at: &str, root: &Value, s: &Value, v: &Value) -> Result<(), String> {
    let s = resolve(root, s);
    // one of several shapes: fits when any fits
    if let Some(any) = s
        .get("anyOf")
        .or_else(|| s.get("oneOf"))
        .and_then(Value::as_array)
    {
        if any.iter().any(|b| value(tool, at, root, b, v).is_ok()) {
            return Ok(());
        }
        // a choice of fixed values (an enum whose values each have a description): name them all
        let fitting: Vec<&Value> = any
            .iter()
            .map(|b| resolve(root, b))
            .filter(|b| fits_type(b, v))
            .collect();
        if !fitting.is_empty() && fitting.iter().all(|b| b.get("const").is_some()) {
            let names: Vec<String> = fitting.iter().map(|b| shown(&b["const"])).collect();
            return Err(format!("{at} must be one of {}", names.join(", ")));
        }
        let mut shapes: Vec<String> = vec![];
        for w in any
            .iter()
            .map(|b| resolve(root, b))
            .filter_map(|b| b.get("type").and_then(Value::as_str).map(|t| wanted(t, b)))
            .filter(|w| w != "null")
        {
            // fixed values of one type are one shape: "text", not "text or text"
            if !shapes.contains(&w) {
                shapes.push(w);
            }
        }
        // one branch the value is the right type for: its own, more precise, error
        if let Some(b) = any
            .iter()
            .map(|b| resolve(root, b))
            .find(|b| fits_type(b, v))
        {
            return value(tool, at, root, b, v);
        }
        return Err(format!(
            "{at} must be {}, not {}",
            shapes.join(" or "),
            kind(v)
        ));
    }
    let ts = types(s);
    if !ts.is_empty() && !ts.iter().any(|t| is(t, v)) {
        let w: Vec<String> = ts
            .iter()
            .filter(|t| **t != "null")
            .map(|t| wanted(t, s))
            .collect();
        return Err(format!("{at} must be {}, not {}", w.join(" or "), kind(v)));
    }
    if let Some(allowed) = s.get("enum").and_then(Value::as_array) {
        if !v.is_null() && !allowed.contains(v) {
            let names: Vec<String> = allowed.iter().map(shown).collect();
            return Err(format!("{at} must be one of {}", names.join(", ")));
        }
    }
    // one fixed value (a branch of a choice): any other text is not it
    if let Some(c) = s.get("const") {
        if v != c {
            return Err(format!("{at} must be {}", shown(c)));
        }
    }
    if let Some(n) = v.as_f64() {
        if let Some(min) = s.get("minimum").and_then(Value::as_f64).filter(|m| n < *m) {
            return Err(format!("{at} must be {min} or more"));
        }
        if let Some(max) = s.get("maximum").and_then(Value::as_f64).filter(|m| n > *m) {
            return Err(format!("{at} must be {max} or less"));
        }
    }
    match v {
        Value::Object(o)
            if s.get("properties").is_some()
                || s.get("additionalProperties").is_some_and(Value::is_object) =>
        {
            object(tool, at, root, s, o)
        }
        Value::Array(items) => match s.get("items") {
            Some(each) => items
                .iter()
                .enumerate()
                .try_for_each(|(i, x)| value(tool, &format!("{at}[{i}]"), root, each, x)),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// A fixed value as an error names it: text as it is, anything else as JSON.
fn shown(v: &Value) -> String {
    v.as_str().map_or(v.to_string(), str::to_string)
}

/// Whether `v` is of a type `s` allows: by its `type`, or, with none, by its `const`'s.
fn fits_type(s: &Value, v: &Value) -> bool {
    let ts = types(s);
    if !ts.is_empty() {
        return ts.iter().any(|t| is(t, v));
    }
    s.get("const")
        .is_some_and(|c| std::mem::discriminant(c) == std::mem::discriminant(v))
}

/// The JSON Schema types `s` allows, none when it does not say.
fn types(s: &Value) -> Vec<&str> {
    match s.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    fn schema_of(tool: &str) -> serde_json::Map<String, Value> {
        let t = crate::server::ai::mcp::Conduit::new()
            .tool_router
            .list_all()
            .into_iter()
            .find(|t| t.name == tool)
            .unwrap_or_else(|| panic!("no tool {tool}"));
        (*t.input_schema).clone()
    }

    fn check(tool: &str, args: Value) -> Result<(), String> {
        super::check(tool, &schema_of(tool), args.as_object().unwrap())
    }

    // a parameter a tool does not take was dropped without a word, so a guessed name read as
    // done (summary_read {topic}, a misspelt `heders`)
    #[test]
    fn a_parameter_the_tool_does_not_take_is_refused_by_name() {
        let e = check("http_prepare", json!({ "url": "https://x", "heders": {} })).unwrap_err();
        assert!(e.contains("heders") && e.contains("headers"), "{e}");
        let e = check("connections", json!({ "all": true })).unwrap_err();
        assert!(
            e.contains("takes no parameters") && e.contains("all"),
            "{e}"
        );
        // nested too: a batch item's
        let e = check(
            "task_update",
            json!({ "changes": [{ "id": "T1", "titel": "x" }] }),
        );
        assert!(e.is_err_and(|e| e.contains("changes[0]") && e.contains("titel")));
        assert!(check(
            "http_prepare",
            json!({ "url": "https://x", "headers": { "a": "b" } })
        )
        .is_ok());
    }

    // serde said "invalid type: sequence, expected a map" and nothing of which parameter
    #[test]
    fn a_value_of_the_wrong_shape_names_its_parameter() {
        let e = check(
            "http_prepare",
            json!({ "url": "https://x", "headers": ["a: b"] }),
        )
        .unwrap_err();
        assert_eq!(e, "headers must be an object of name → value, not a list");
        let e = check(
            "http_prepare",
            json!({ "url": "https://x", "timeout_ms": -1 }),
        )
        .unwrap_err();
        assert!(e.starts_with("timeout_ms must be"), "{e}");
        let e = check(
            "http_prepare",
            json!({ "url": "https://x", "headers": { "a": 1 } }),
        )
        .unwrap_err();
        assert_eq!(e, "headers.a must be text, not a whole number");
        let e = check("http_prepare", json!({ "method": "GET" })).unwrap_err();
        assert_eq!(e, "http_prepare needs url");
    }

    // the older names still work, and only where they are listed
    #[test]
    fn the_older_names_a_tool_lists_are_taken() {
        assert!(check("logs_read", json!({ "source": "api" })).is_ok());
        assert!(check("rollout_read", json!({ "target": "api" })).is_ok());
        assert!(check(
            "deploy_prepare",
            json!({ "kind": "rollout", "name": "api", "action": "restart" })
        )
        .is_ok());
        assert!(check("logs_read", json!({ "source": "a", "connection": "a" })).is_err());
        assert!(check("db_read", json!({ "source": "pg", "query": "select 1" })).is_err());
    }

    // redis_prepare took a string and redis_read a list: both now take either
    #[test]
    fn redis_commands_take_a_line_or_a_list_in_both_tools() {
        assert!(check(
            "redis_read",
            json!({ "connection": "r", "command": "GET user:1" })
        )
        .is_ok());
        assert!(check(
            "redis_read",
            json!({ "connection": "r", "command": ["GET", "user:1"] })
        )
        .is_ok());
        assert!(check(
            "redis_prepare",
            json!({ "connection": "r", "commands": "SET a 1" })
        )
        .is_ok());
        assert!(check(
            "redis_prepare",
            json!({ "connection": "r", "commands": ["SET a 1", ["DEL", "b"]] })
        )
        .is_ok());
        assert!(check(
            "redis_prepare",
            json!({ "connection": "r", "command": "SET a 1" })
        )
        .is_ok());
        let e = check("redis_read", json!({ "connection": "r", "command": 5 })).unwrap_err();
        assert!(e.starts_with("command must be"), "{e}");
    }

    // older Cursor sent `random_string` to every tool without parameters, and some clients put
    // `_meta` into the arguments: refused as unknown parameters, those calls never ran
    #[test]
    fn what_clients_add_that_is_no_parameter_is_taken_out_and_typos_still_refused() {
        let drop = |tool: &str, args: Value| {
            let mut a = args.as_object().unwrap().clone();
            let gone = super::drop_ignored(&schema_of(tool), &mut a);
            (Value::Object(a), gone)
        };
        let (left, gone) = drop("connections", json!({ "random_string": "x", "_meta": {} }));
        assert_eq!(left, json!({}));
        assert_eq!(gone.len(), 2);
        assert!(check("connections", left).is_ok());
        // `_meta` on a tool with parameters: out; the parameters stay
        let (left, _) = drop(
            "task_list",
            json!({ "_meta": { "progressToken": 1 }, "q": "x" }),
        );
        assert_eq!(left, json!({ "q": "x" }));
        // a dummy name on a tool that has parameters is a typo like any other: refused
        let (left, gone) = drop("task_list", json!({ "random_string": "x" }));
        assert!(gone.is_empty());
        let e = check("task_list", left).unwrap_err();
        assert!(e.contains("random_string"), "{e}");
        // and a real parameter on a tool that takes none is still refused by name
        let (left, _) = drop("connections", json!({ "all": true }));
        assert!(check("connections", left).is_err());
        // no tool has a parameter starting with `_`, so nothing real is ever dropped
        for t in crate::server::ai::mcp::Conduit::new()
            .tool_router
            .list_all()
        {
            let props = t.input_schema.get("properties").and_then(Value::as_object);
            assert!(
                props.is_none_or(|p| p.keys().all(|k| !k.starts_with('_'))),
                "{}",
                t.name
            );
        }
    }

    // `oneOf` of fixed values took any text: the first string branch fitted whatever was given
    #[test]
    fn a_choice_of_fixed_values_takes_only_those() {
        let schema = json!({
            "properties": { "mode": { "oneOf": [
                { "type": "string", "const": "fast", "description": "quick" },
                { "type": "string", "const": "safe", "description": "careful" },
                { "const": "off" }
            ] } }
        });
        let schema = schema.as_object().unwrap();
        let run = |v: Value| super::check("t", schema, json!({ "mode": v }).as_object().unwrap());
        assert!(run(json!("safe")).is_ok());
        assert!(run(json!("off")).is_ok());
        assert_eq!(
            run(json!("fsat")).unwrap_err(),
            "mode must be one of fast, safe, off"
        );
        assert_eq!(
            run(json!(3)).unwrap_err(),
            "mode must be text, not a whole number"
        );
    }

    // every tool's schema is one the check can read: each listed older name stands beside a
    // parameter, and no tool refuses what its own schema describes as empty
    #[test]
    fn every_tool_takes_an_empty_or_minimal_call_by_its_schema() {
        for t in crate::server::ai::mcp::Conduit::new()
            .tool_router
            .list_all()
        {
            let s = (*t.input_schema).clone();
            let required = s
                .get("required")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if required.is_empty() {
                assert!(
                    super::check(&t.name, &s, &serde_json::Map::new()).is_ok(),
                    "{}",
                    t.name
                );
            } else {
                let e = super::check(&t.name, &s, &serde_json::Map::new()).unwrap_err();
                assert!(e.contains("needs"), "{}: {e}", t.name);
            }
        }
    }
}
