//! One change to a JSON file that keeps the rest of its text exactly as it was: its order, its
//! indentation, its blank lines, how its lists are laid out. Claude Code's settings files are
//! edited by people too, and a toggle that rewrote a whole file (reordered, re-indented) would
//! make every switch a noisy diff and could lose what a person laid out by hand.
//!
//! The text is read into spans (where each value starts and ends), the one value is replaced or
//! one member or list item is added or removed, and the result is checked against the same
//! change made on the parsed value: anything else having changed is refused, never written.

use serde_json::{Map, Value};

/// One change: a key set to a value, a name added to or removed from a list of names, a key or
/// a list's item removed, or a value added at the end of a list. The path is the keys from the
/// top (`["projects", "/a/b", "disabledMcpServers"]`); where the path is at a list, its next step
/// is an item's place (`["hooks", "SessionStart", "1"]`). Missing objects on the way are made.
#[derive(Debug, Clone)]
pub enum Edit<'a> {
    Set { path: &'a [&'a str], value: Value },
    AddToList { path: &'a [&'a str], item: &'a str },
    RemoveFromList { path: &'a [&'a str], item: &'a str },
    /// the key (or the list's item) at the path taken away; nothing when it is not there
    Remove { path: &'a [&'a str] },
    /// any value added at the end of the list at the path (made when missing)
    Push { path: &'a [&'a str], value: Value },
}

impl Edit<'_> {
    fn path(&self) -> &[&str] {
        match self {
            Edit::Set { path, .. }
            | Edit::AddToList { path, .. }
            | Edit::RemoveFromList { path, .. }
            | Edit::Remove { path }
            | Edit::Push { path, .. } => path,
        }
    }
}

/// `text` with `edit` made, or why not (the text is not JSON, a key on the way is not an
/// object, the list is not a list). An empty text is an empty object: a file not made yet.
/// Unchanged text when there is nothing to change (the name is already in the list).
pub fn apply(text: &str, edit: &Edit) -> Result<String, String> {
    // a byte-order mark is kept where it was; JSON parsers refuse it
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let body_owned;
    let body = if body.trim().is_empty() {
        body_owned = format!(
            "{{}}{}",
            if body.ends_with('\n') || body.is_empty() {
                "\n"
            } else {
                ""
            }
        );
        body_owned.as_str()
    } else {
        body
    };
    let before: Value = parse_value(body)?;
    if !before.is_object() {
        return Err("it is not a JSON object at the top".into());
    }
    // nothing to take away: the text as it was (no objects made on the way to it)
    if let Edit::Remove { path } = edit {
        if lookup(&before, path).is_none() {
            return Ok(text.to_string());
        }
    }
    let mut expected = before.clone();
    change_value(&mut expected, edit)?;
    if expected == before {
        return Ok(text.to_string());
    }
    let edited = edit_text(body, edit)?;
    let after: Value = serde_json::from_str(&edited)
        .map_err(|e| format!("the change would not leave valid JSON ({e}); nothing was written"))?;
    if after != expected {
        return Err("the change would have touched more than its key; nothing was written".into());
    }
    Ok(format!("{bom}{edited}"))
}

/// The value at `path` (an item's place where the path is at a list), if it is there.
pub fn lookup<'v>(v: &'v Value, path: &[&str]) -> Option<&'v Value> {
    path.iter().try_fold(v, |at, k| match at {
        Value::Array(a) => a.get(k.parse::<usize>().ok()?),
        Value::Object(o) => o.get(*k),
        _ => None,
    })
}

/// The parsed text, or where it is not JSON (line and column) in words.
pub fn parse_value(text: &str) -> Result<Value, String> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(body).map_err(|e| format!("it is not valid JSON ({e})"))
}

/// The change made on the parsed value: what the text must come to.
fn change_value(root: &mut Value, edit: &Edit) -> Result<(), String> {
    let path = edit.path();
    let (last, parents) = path.split_last().ok_or("no key was given")?;
    let mut at = root;
    for (i, k) in parents.iter().enumerate() {
        // a list is stepped into by an item's place, which must be there
        if let Value::Array(a) = at {
            at = k
                .parse::<usize>()
                .ok()
                .and_then(|n| a.get_mut(n))
                .ok_or_else(|| format!("{} has no item {k}", shown(&path[..i])))?;
            continue;
        }
        let obj = at
            .as_object_mut()
            .ok_or_else(|| format!("{} is not an object", shown(&path[..i])))?;
        at = obj
            .entry(k.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Value::Array(a) = at {
        return match edit {
            Edit::Remove { .. } => {
                if let Some(n) = last.parse::<usize>().ok().filter(|n| *n < a.len()) {
                    a.remove(n);
                }
                Ok(())
            }
            // an item there replaced in its place
            Edit::Set { value, .. } => {
                let item = last
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| a.get_mut(n))
                    .ok_or_else(|| format!("{} has no item {last}", shown(parents)))?;
                *item = value.clone();
                Ok(())
            }
            _ => Err(format!("{} is a list", shown(parents))),
        };
    }
    let obj = at
        .as_object_mut()
        .ok_or_else(|| format!("{} is not an object", shown(parents)))?;
    match edit {
        Edit::Remove { .. } => {
            obj.shift_remove(*last);
        }
        Edit::Push { value, .. } => {
            let list = obj
                .entry(last.to_string())
                .or_insert_with(|| Value::Array(vec![]));
            list.as_array_mut()
                .ok_or_else(|| format!("{} is not a list", shown(path)))?
                .push(value.clone());
        }
        Edit::Set { value, .. } => {
            obj.insert(last.to_string(), value.clone());
        }
        Edit::AddToList { item, .. } => {
            let list = obj
                .entry(last.to_string())
                .or_insert_with(|| Value::Array(vec![]));
            let a = list
                .as_array_mut()
                .ok_or_else(|| format!("{} is not a list", shown(path)))?;
            if !a.iter().any(|v| v.as_str() == Some(item)) {
                a.push(Value::String(item.to_string()));
            }
        }
        Edit::RemoveFromList { item, .. } => {
            if let Some(list) = obj.get_mut(*last) {
                let a = list
                    .as_array_mut()
                    .ok_or_else(|| format!("{} is not a list", shown(path)))?;
                a.retain(|v| v.as_str() != Some(item));
            }
        }
    }
    Ok(())
}

/// A key path as the user reads it in an error: `projects › /a/b › disabledMcpServers`.
fn shown(path: &[&str]) -> String {
    if path.is_empty() {
        "the top".into()
    } else {
        path.join(" › ")
    }
}

// ---- spans ----

#[derive(Debug)]
enum Node {
    Object {
        start: usize,
        end: usize,
        members: Vec<Member>,
    },
    Array {
        start: usize,
        end: usize,
        items: Vec<Node>,
    },
    Scalar {
        start: usize,
        end: usize,
    },
}

#[derive(Debug)]
struct Member {
    key: String,
    key_start: usize,
    value: Node,
}

impl Node {
    fn start(&self) -> usize {
        match self {
            Node::Object { start, .. } | Node::Array { start, .. } | Node::Scalar { start, .. } => {
                *start
            }
        }
    }
    fn end(&self) -> usize {
        match self {
            Node::Object { end, .. } | Node::Array { end, .. } | Node::Scalar { end, .. } => *end,
        }
    }
    /// The member `key` of an object (the last one, as a JSON parser reads a key given twice).
    fn member(&self, key: &str) -> Option<&Member> {
        match self {
            Node::Object { members, .. } => members.iter().rev().find(|m| m.key == key),
            _ => None,
        }
    }
    /// One step of a path: an object's member, or a list's item by its place.
    fn child(&self, step: &str) -> Option<&Node> {
        match self {
            Node::Array { items, .. } => items.get(step.parse::<usize>().ok()?),
            _ => self.member(step).map(|m| &m.value),
        }
    }
}

/// Reads spans from text that is already known to be valid JSON (checked by serde first); a
/// broken text still gives an error, never a panic.
struct Spans<'a> {
    s: &'a [u8],
    text: &'a str,
    i: usize,
}

impl<'a> Spans<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> Result<(), String> {
        self.ws();
        if self.s.get(self.i) == Some(&b) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at byte {}", b as char, self.i))
        }
    }

    /// A string's span, quotes included.
    fn string(&mut self) -> Result<(usize, usize), String> {
        let start = self.i;
        self.i += 1;
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\\' => self.i += 2,
                b'"' => {
                    self.i += 1;
                    return Ok((start, self.i));
                }
                _ => self.i += 1,
            }
        }
        Err("a string does not end".into())
    }

    fn value(&mut self) -> Result<Node, String> {
        self.ws();
        let start = self.i;
        match self.s.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut members = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Node::Object {
                        start,
                        end: self.i,
                        members,
                    });
                }
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        return Err(format!("expected a key at byte {}", self.i));
                    }
                    let (ks, ke) = self.string()?;
                    let key: String = serde_json::from_str(&self.text[ks..ke])
                        .map_err(|e| format!("a key could not be read ({e})"))?;
                    self.eat(b':')?;
                    let value = self.value()?;
                    members.push(Member {
                        key,
                        key_start: ks,
                        value,
                    });
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Node::Object {
                                start,
                                end: self.i,
                                members,
                            });
                        }
                        _ => return Err(format!("expected ',' or '}}' at byte {}", self.i)),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Node::Array {
                        start,
                        end: self.i,
                        items,
                    });
                }
                loop {
                    items.push(self.value()?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Node::Array {
                                start,
                                end: self.i,
                                items,
                            });
                        }
                        _ => return Err(format!("expected ',' or ']' at byte {}", self.i)),
                    }
                }
            }
            Some(b'"') => {
                let (s, e) = self.string()?;
                Ok(Node::Scalar { start: s, end: e })
            }
            Some(_) => {
                while self.i < self.s.len()
                    && !matches!(
                        self.s[self.i],
                        b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'
                    )
                {
                    self.i += 1;
                }
                Ok(Node::Scalar { start, end: self.i })
            }
            None => Err("the text ends early".into()),
        }
    }
}

fn spans(text: &str) -> Result<Node, String> {
    Spans {
        s: text.as_bytes(),
        text,
        i: 0,
    }
    .value()
}

/// How the file lays itself out: its line ending, and one level of indentation (taken from the
/// first indented line; two spaces when nothing is indented yet).
struct Layout {
    nl: &'static str,
    unit: String,
}

fn layout(text: &str) -> Layout {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let unit = text
        .split('\n')
        .skip(1)
        .map(|l| {
            l.chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect::<String>()
        })
        .find(|w| !w.is_empty())
        .unwrap_or_else(|| "  ".into());
    Layout { nl, unit }
}

/// The whitespace a line starts with: the line `pos` is on.
fn line_indent(text: &str, pos: usize) -> String {
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    text[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// `v` as JSON text placed at a line indented `base`: a scalar or an empty list as it is, an
/// object or list over lines one `unit` deeper.
fn render(v: &Value, base: &str, lay: &Layout) -> String {
    use serde::Serialize;
    let empty = matches!(v, Value::Array(a) if a.is_empty())
        || matches!(v, Value::Object(o) if o.is_empty());
    if !(v.is_object() || v.is_array()) || empty {
        return v.to_string();
    }
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(lay.unit.as_bytes());
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    v.serialize(&mut ser).expect("a Value always serializes");
    String::from_utf8(out)
        .expect("serde writes UTF-8")
        .replace('\n', &format!("{}{base}", lay.nl))
}

/// The value the missing keys `rest` make around `leaf`: `{"a": {"b": leaf}}`.
fn nest(rest: &[&str], leaf: Value) -> Value {
    rest.iter().rev().fold(leaf, |v, k| {
        let mut m = Map::new();
        m.insert(k.to_string(), v);
        Value::Object(m)
    })
}

fn splice(text: &str, from: usize, to: usize, with: &str) -> String {
    format!("{}{with}{}", &text[..from], &text[to..])
}

/// Add member `key: value` to the object `obj`, laid out like its other members.
fn insert_member(text: &str, obj: &Node, key: &str, value: &Value, lay: &Layout) -> String {
    let Node::Object {
        start,
        end,
        members,
    } = obj
    else {
        unreachable!("called on objects only")
    };
    let key_text = Value::String(key.to_string()).to_string();
    match members.as_slice() {
        [] => {
            // `{}` or `{ }`: opened over lines, one level deeper than the line it is on
            let outer = line_indent(text, *start);
            let inner = format!("{outer}{}", lay.unit);
            let body = format!(
                "{{{nl}{inner}{key_text}: {}{nl}{outer}}}",
                render(value, &inner, lay),
                nl = lay.nl
            );
            splice(text, *start, *end, &body)
        }
        [.., prev, last] => {
            // the separator its last two members have, so a one-line object stays on one line
            let sep = &text[prev.value.end()..last.key_start];
            let indent = line_indent(text, last.key_start);
            let multi = sep.contains('\n');
            let v = if multi {
                render(value, &indent, lay)
            } else {
                value.to_string()
            };
            splice(
                text,
                last.value.end(),
                last.value.end(),
                &format!("{sep}{key_text}: {v}"),
            )
        }
        [only] => {
            let multi = text[start + 1..only.key_start].contains('\n');
            if multi {
                let indent = line_indent(text, only.key_start);
                let v = render(value, &indent, lay);
                splice(
                    text,
                    only.value.end(),
                    only.value.end(),
                    &format!(",{}{indent}{key_text}: {v}", lay.nl),
                )
            } else {
                splice(
                    text,
                    only.value.end(),
                    only.value.end(),
                    &format!(", {key_text}: {value}"),
                )
            }
        }
    }
}

/// Add `item` (JSON text) to the end of the list `arr`, laid out like its other items.
fn insert_item(text: &str, arr: &Node, item: &str, lay: &Layout) -> String {
    let Node::Array { start, end, items } = arr else {
        unreachable!("called on lists only")
    };
    match items.as_slice() {
        [] => splice(text, *start, *end, &format!("[{item}]")),
        [.., prev, last] => {
            let sep = &text[prev.end()..last.start()];
            splice(text, last.end(), last.end(), &format!("{sep}{item}"))
        }
        [only] => {
            if text[start + 1..only.start()].contains('\n') {
                let indent = line_indent(text, only.start());
                splice(
                    text,
                    only.end(),
                    only.end(),
                    &format!(",{}{indent}{item}", lay.nl),
                )
            } else {
                splice(text, only.end(), only.end(), &format!(", {item}"))
            }
        }
    }
}

/// Add any `value` to the end of the list `arr`: over lines like its items when they are, an
/// object or list into an empty list opened over lines, else on the one line.
fn push_item(text: &str, arr: &Node, value: &Value, lay: &Layout) -> String {
    let Node::Array { start, end, items } = arr else {
        unreachable!("called on lists only")
    };
    let nested = value.is_object() || value.is_array();
    match items.last() {
        None if nested => {
            let outer = line_indent(text, *start);
            let inner = format!("{outer}{}", lay.unit);
            let body = format!(
                "[{nl}{inner}{}{nl}{outer}]",
                render(value, &inner, lay),
                nl = lay.nl
            );
            splice(text, *start, *end, &body)
        }
        None => insert_item(text, arr, &value.to_string(), lay),
        Some(last) => {
            let over_lines = text[start + 1..last.start()].contains('\n');
            let item = if over_lines {
                render(value, &line_indent(text, last.start()), lay)
            } else {
                value.to_string()
            };
            insert_item(text, arr, &item, lay)
        }
    }
}

/// Remove item `i` of the list `arr` with the separator beside it.
fn remove_item(text: &str, arr: &Node, i: usize) -> String {
    let Node::Array { start, end, items } = arr else {
        unreachable!("called on lists only")
    };
    if items.len() == 1 {
        return splice(text, start + 1, end - 1, "");
    }
    if i + 1 < items.len() {
        splice(text, items[i].start(), items[i + 1].start(), "")
    } else {
        splice(text, items[i - 1].end(), items[i].end(), "")
    }
}

/// The node at `path`, or how far the path got: the deepest object found and how many keys of
/// the path it covers.
fn find<'n>(root: &'n Node, path: &[&str]) -> Result<&'n Node, (&'n Node, usize)> {
    let mut at = root;
    for (i, k) in path.iter().enumerate() {
        match at.child(k) {
            Some(n) => at = n,
            None => return Err((at, i)),
        }
    }
    Ok(at)
}

/// Remove member `key` of the object `obj` with the separator beside it.
fn remove_member(text: &str, obj: &Node, key: &str) -> String {
    let Node::Object {
        start,
        end,
        members,
    } = obj
    else {
        unreachable!("called on objects only")
    };
    // the last of a key given twice, as `member` finds it
    let Some(i) = members.iter().rposition(|m| m.key == key) else {
        return text.to_string();
    };
    if members.len() == 1 {
        return splice(text, start + 1, end - 1, "");
    }
    if i + 1 < members.len() {
        splice(text, members[i].key_start, members[i + 1].key_start, "")
    } else {
        splice(text, members[i - 1].value.end(), members[i].value.end(), "")
    }
}

fn edit_text(text: &str, edit: &Edit) -> Result<String, String> {
    let lay = layout(text);
    let root = spans(text)?;
    let path = edit.path();
    let set = |value: Value| -> Result<String, String> {
        match find(&root, path) {
            Ok(node) => {
                let indent = line_indent(text, node.start());
                Ok(splice(
                    text,
                    node.start(),
                    node.end(),
                    &render(&value, &indent, &lay),
                ))
            }
            Err((obj, i)) => {
                if !matches!(obj, Node::Object { .. }) {
                    return Err(format!("{} is not an object", shown(&path[..i])));
                }
                Ok(insert_member(
                    text,
                    obj,
                    path[i],
                    &nest(&path[i + 1..], value),
                    &lay,
                ))
            }
        }
    };
    match edit {
        Edit::Set { value, .. } => set(value.clone()),
        Edit::Remove { .. } => {
            let (last, parents) = path.split_last().ok_or("no key was given")?;
            match find(&root, parents) {
                Ok(arr @ Node::Array { items, .. }) => {
                    match last.parse::<usize>().ok().filter(|n| *n < items.len()) {
                        Some(n) => Ok(remove_item(text, arr, n)),
                        None => Ok(text.to_string()),
                    }
                }
                Ok(obj @ Node::Object { .. }) => Ok(remove_member(text, obj, last)),
                Ok(_) => Err(format!("{} is not an object", shown(parents))),
                Err(_) => Ok(text.to_string()),
            }
        }
        Edit::Push { value, .. } => match find(&root, path) {
            Ok(arr @ Node::Array { .. }) => Ok(push_item(text, arr, value, &lay)),
            Ok(_) => Err(format!("{} is not a list", shown(path))),
            Err(_) => set(Value::Array(vec![value.clone()])),
        },
        Edit::AddToList { item, .. } => match find(&root, path) {
            Ok(arr @ Node::Array { .. }) => Ok(insert_item(
                text,
                arr,
                &Value::String(item.to_string()).to_string(),
                &lay,
            )),
            Ok(_) => Err(format!("{} is not a list", shown(path))),
            Err(_) => set(Value::Array(vec![Value::String(item.to_string())])),
        },
        Edit::RemoveFromList { item, .. } => {
            // one at a time, read again after each: a name may be listed more than once
            let mut out = text.to_string();
            loop {
                let root = spans(&out)?;
                let Ok(arr) = find(&root, path) else {
                    return Ok(out);
                };
                let Node::Array { items, .. } = arr else {
                    return Err(format!("{} is not a list", shown(path)));
                };
                let hit = items.iter().position(|n| {
                    matches!(n, Node::Scalar { start, end } if serde_json::from_str::<String>(&out[*start..*end]).ok().as_deref() == Some(*item))
                });
                match hit {
                    Some(i) => out = remove_item(&out, arr, i),
                    None => return Ok(out),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn set(text: &str, path: &[&str], v: Value) -> String {
        apply(text, &Edit::Set { path, value: v }).unwrap()
    }
    fn add(text: &str, path: &[&str], item: &str) -> String {
        apply(text, &Edit::AddToList { path, item }).unwrap()
    }
    fn remove(text: &str, path: &[&str], item: &str) -> String {
        apply(text, &Edit::RemoveFromList { path, item }).unwrap()
    }

    #[test]
    fn a_value_changes_in_place_and_every_other_byte_stays() {
        // Arrange: a hand-laid file (odd spacing, a blank line, keys out of order)
        let text = "{\n    \"permissions\": { \"allow\": [\"Bash(ls)\"] },\n\n    \"enabledPlugins\": {\n        \"a@m\": true,\n        \"b@m\": false\n    },\n    \"model\":\"opus\"\n}\n";
        // Act
        let out = set(text, &["enabledPlugins", "b@m"], json!(true));
        // Assert: only `false` became `true`
        assert_eq!(out, text.replace("\"b@m\": false", "\"b@m\": true"));
    }

    #[test]
    fn a_new_key_is_laid_out_like_its_neighbours() {
        let text = "{\n  \"enabledPlugins\": {\n    \"a@m\": true\n  }\n}\n";
        let out = set(text, &["enabledPlugins", "b@m"], json!(false));
        assert_eq!(
            out,
            "{\n  \"enabledPlugins\": {\n    \"a@m\": true,\n    \"b@m\": false\n  }\n}\n"
        );
        // a one-line object stays on one line, with its own separator
        let one = "{\"x\": 1,\"enabledPlugins\": {\"a@m\": true,\"c@m\": true}}";
        assert_eq!(
            set(one, &["enabledPlugins", "b@m"], json!(false)),
            "{\"x\": 1,\"enabledPlugins\": {\"a@m\": true,\"c@m\": true,\"b@m\": false}}"
        );
    }

    #[test]
    fn missing_objects_on_the_way_are_made_at_the_files_indentation() {
        // tabs, and Windows line endings
        let text = "{\r\n\t\"model\": \"opus\"\r\n}\r\n";
        let out = add(text, &["projects", "/a/b", "disabledMcpServers"], "grafana");
        assert_eq!(
            out,
            "{\r\n\t\"model\": \"opus\",\r\n\t\"projects\": {\r\n\t\t\"/a/b\": {\r\n\t\t\t\"disabledMcpServers\": [\r\n\t\t\t\t\"grafana\"\r\n\t\t\t]\r\n\t\t}\r\n\t}\r\n}\r\n"
        );
        assert_eq!(
            parse_value(&out).unwrap()["projects"]["/a/b"]["disabledMcpServers"],
            json!(["grafana"])
        );
    }

    #[test]
    fn an_empty_or_missing_file_becomes_an_object_with_the_key() {
        assert_eq!(
            set("", &["enabledPlugins", "a@m"], json!(true)),
            "{\n  \"enabledPlugins\": {\n    \"a@m\": true\n  }\n}\n"
        );
        assert_eq!(set("{}", &["k"], json!(1)), "{\n  \"k\": 1\n}");
        assert_eq!(
            set("  {  }\n", &["k"], json!(1)),
            "  {\n    \"k\": 1\n  }\n"
        );
    }

    #[test]
    fn a_list_gains_a_name_in_its_own_layout_once() {
        let multi = "{\n  \"disabledMcpjsonServers\": [\n    \"a\",\n    \"b\"\n  ]\n}";
        assert_eq!(
            add(multi, &["disabledMcpjsonServers"], "c"),
            "{\n  \"disabledMcpjsonServers\": [\n    \"a\",\n    \"b\",\n    \"c\"\n  ]\n}"
        );
        // already there: the text is returned as it was
        assert_eq!(add(multi, &["disabledMcpjsonServers"], "a"), multi);
        let flat = "{\"l\": [\"a\"], \"m\": []}";
        assert_eq!(add(flat, &["l"], "b"), "{\"l\": [\"a\", \"b\"], \"m\": []}");
        assert_eq!(add(flat, &["m"], "b"), "{\"l\": [\"a\"], \"m\": [\"b\"]}");
    }

    #[test]
    fn a_name_leaves_a_list_with_its_separator_and_every_copy_goes() {
        let multi = "{\n  \"l\": [\n    \"a\",\n    \"b\",\n    \"a\"\n  ],\n  \"z\": 1\n}";
        assert_eq!(
            remove(multi, &["l"], "a"),
            "{\n  \"l\": [\n    \"b\"\n  ],\n  \"z\": 1\n}"
        );
        assert_eq!(remove("{\"l\": [\"a\"]}", &["l"], "a"), "{\"l\": []}");
        assert_eq!(
            remove("{\"l\": [\"a\", \"b\"]}", &["l"], "b"),
            "{\"l\": [\"a\"]}"
        );
        // no such list, or no such name: nothing changes
        assert_eq!(remove("{\"x\": 1}", &["l"], "a"), "{\"x\": 1}");
    }

    #[test]
    fn keys_with_escapes_and_any_script_are_found_and_written_exactly() {
        let text = "{\"projects\": {\"/Users/张/项目 \\\"x\\\"\": {\"a\": 1}}}";
        let out = set(text, &["projects", "/Users/张/项目 \"x\"", "a"], json!(2));
        assert_eq!(out, text.replace("\"a\": 1", "\"a\": 2"));
        // a key given twice: the last one counts, as for every JSON reader
        let twice = "{\"k\": 1, \"k\": 2}";
        assert_eq!(set(twice, &["k"], json!(3)), "{\"k\": 1, \"k\": 3}");
    }

    #[test]
    fn a_file_that_is_not_json_or_a_key_of_the_wrong_kind_is_refused_not_rewritten() {
        let e = apply(
            "{\"a\": 1,}",
            &Edit::Set {
                path: &["a"],
                value: json!(2),
            },
        )
        .unwrap_err();
        assert!(e.contains("not valid JSON"), "{e}");
        let e = apply(
            "{\"a\": 1} // note",
            &Edit::Set {
                path: &["a"],
                value: json!(2),
            },
        )
        .unwrap_err();
        assert!(e.contains("not valid JSON"), "{e}");
        assert!(apply(
            "[1]",
            &Edit::Set {
                path: &["a"],
                value: json!(2)
            }
        )
        .is_err());
        let e = apply(
            "{\"p\": 3}",
            &Edit::Set {
                path: &["p", "x"],
                value: json!(2),
            },
        )
        .unwrap_err();
        assert!(e.contains("not an object"), "{e}");
        let e = apply(
            "{\"l\": {}}",
            &Edit::AddToList {
                path: &["l"],
                item: "a",
            },
        )
        .unwrap_err();
        assert!(e.contains("not a list"), "{e}");
    }

    #[test]
    fn a_key_or_an_item_leaves_with_its_separator_and_the_rest_stays_byte_for_byte() {
        let text = "{\n  \"mcpServers\": {\n    \"other\": { \"url\": \"http://x\" },\n    \"conduit\": { \"url\": \"http://c\" }\n  },\n  \"hooks\": {\n    \"SessionStart\": [\n      { \"hooks\": [{ \"command\": \"theirs\" }] },\n      { \"hooks\": [{ \"command\": \"ours\" }] }\n    ]\n  }\n}\n";
        let r = |t: &str, p: &[&str]| apply(t, &Edit::Remove { path: p }).unwrap();
        // the last member: its comma goes with it
        assert_eq!(
            r(text, &["mcpServers", "conduit"]),
            text.replace(",\n    \"conduit\": { \"url\": \"http://c\" }", "")
        );
        // a member before others, and a list's item by its place
        assert_eq!(
            r(text, &["mcpServers", "other"]),
            text.replace("\"other\": { \"url\": \"http://x\" },\n    ", "")
        );
        assert_eq!(
            r(text, &["hooks", "SessionStart", "1"]),
            text.replace(",\n      { \"hooks\": [{ \"command\": \"ours\" }] }", "")
        );
        // an item inside an item
        assert_eq!(
            r(text, &["hooks", "SessionStart", "0", "hooks", "0"]),
            text.replace("[{ \"command\": \"theirs\" }]", "[]")
        );
        // not there: the text as it was, no object made on the way
        assert_eq!(r(text, &["nope", "deeper"]), text);
        assert_eq!(r(text, &["hooks", "SessionStart", "7"]), text);
        assert_eq!(r("{\"only\": 1}", &["only"]), "{}");
    }

    #[test]
    fn a_value_pushed_onto_a_list_is_laid_out_like_its_items() {
        let p = |t: &str, path: &[&str], v: Value| {
            apply(t, &Edit::Push { path, value: v }).unwrap()
        };
        let text = "{\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": []\n      }\n    ]\n  }\n}\n";
        let out = p(text, &["hooks", "SessionStart"], json!({ "hooks": [{ "command": "c" }] }));
        assert_eq!(
            out,
            "{\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": []\n      },\n      {\n        \"hooks\": [\n          {\n            \"command\": \"c\"\n          }\n        ]\n      }\n    ]\n  }\n}\n"
        );
        // an empty list opens over lines; a missing one is made; a one-line list stays one line
        assert_eq!(
            p("{\n  \"l\": []\n}", &["l"], json!({ "a": 1 })),
            "{\n  \"l\": [\n    {\n      \"a\": 1\n    }\n  ]\n}"
        );
        assert_eq!(
            p("{\"x\": 1}", &["l"], json!(2)),
            "{\"x\": 1, \"l\": [2]}"
        );
        assert_eq!(p("{\"l\": [1]}", &["l"], json!({ "a": 1 })), "{\"l\": [1, {\"a\":1}]}");
        // an item replaced where it is, the others untouched
        let set = |t: &str, path: &[&str], v: Value| apply(t, &Edit::Set { path, value: v }).unwrap();
        assert_eq!(set("{\"l\": [1, 2, 3]}", &["l", "1"], json!(9)), "{\"l\": [1, 9, 3]}");
    }

    #[test]
    fn a_byte_order_mark_and_big_numbers_are_kept() {
        let text = "\u{feff}{\"id\": 12345678901234567890123, \"a\": false}";
        let out = set(text, &["a"], json!(true));
        assert_eq!(
            out,
            "\u{feff}{\"id\": 12345678901234567890123, \"a\": true}"
        );
    }

    #[test]
    fn many_edits_in_a_row_leave_the_rest_of_a_real_shaped_file_alone() {
        // Arrange: ~/.claude.json-shaped, with other projects and secrets that must not move
        let text = r#"{
  "numStartups": 12,
  "mcpServers": {
    "conduit": { "type": "http", "url": "http://localhost:7788/mcp", "headers": { "Authorization": "Bearer abc" } }
  },
  "projects": {
    "/other": { "allowedTools": [], "disabledMcpServers": ["x"] },
    "/mine": {
      "allowedTools": [],
      "hasTrustDialogAccepted": true
    }
  }
}
"#;
        // Act
        let mut out = add(
            text,
            &["projects", "/mine", "disabledMcpServers"],
            "conduit",
        );
        out = add(
            &out,
            &["projects", "/mine", "disabledMcpServers"],
            "plugin:p:s",
        );
        out = remove(
            &out,
            &["projects", "/mine", "disabledMcpServers"],
            "conduit",
        );
        // Assert: the other lines are byte for byte as they were
        let mut want: Value = serde_json::from_str(text).unwrap();
        want["projects"]["/mine"]["disabledMcpServers"] = json!(["plugin:p:s"]);
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), want);
        for line in text
            .lines()
            .filter(|l| !l.contains("hasTrustDialogAccepted"))
        {
            assert!(out.contains(line), "lost: {line}\n{out}");
        }
    }
}
