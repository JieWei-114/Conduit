//! The Config panel's sources, read only: a settings file on this machine (`.env`, `.properties`,
//! YAML, JSON, TOML), or what a registered command prints (`kubectl get configmap -o yaml`,
//! `vault kv get -format=json`). Each is read into flat entries (`db.pool.max`, `hosts[0]`) for
//! the panel to compare key by key, with the values that look like secrets marked; the
//! assistant reads a source the user marked, those values always masked.

use axum::{routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// The largest file read.
const FILE_MAX: u64 = 5 * 1024 * 1024;
/// How long a source's command may run.
const COMMAND_SECS: u64 = 30;

/// One setting: its flat key, its value as text, and whether it looks like a secret.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub value: String,
    pub secret: bool,
}

pub fn routes() -> Router {
    Router::new().route("/read", post(read))
}

/// A source as saved: a file, or a registered command with values for its parameters.
#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub path: String,
    /// a registered command's name (Commands panel)
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub params: std::collections::BTreeMap<String, String>,
    /// `auto`, `env`, `properties`, `yaml`, `json` or `toml`
    #[serde(default)]
    pub format: String,
}

/// The text of a source: the file's, or what the command printed.
pub async fn text_of(source: &Source) -> Result<(String, String), String> {
    match source.kind.as_str() {
        "file" => {
            let path = source.path.trim();
            let p = match path.strip_prefix("~/") {
                Some(rest) => std::path::PathBuf::from(
                    std::env::var_os("HOME").ok_or("no home folder to read ~ from")?,
                )
                .join(rest),
                None => std::path::PathBuf::from(path),
            };
            if !p.is_absolute() {
                return Err(format!(
                    "{path} is not a full path; write it from / (or ~/)"
                ));
            }
            let meta = std::fs::metadata(&p)
                .map_err(|e| format!("{} cannot be read ({e})", p.display()))?;
            if !meta.is_file() {
                return Err(format!("{} is not a file", p.display()));
            }
            if meta.len() > FILE_MAX {
                return Err(format!(
                    "{} is larger than {} MB",
                    p.display(),
                    FILE_MAX / 1024 / 1024
                ));
            }
            let text = std::fs::read_to_string(&p)
                .map_err(|e| format!("{} cannot be read as text ({e})", p.display()))?;
            Ok((text, p.to_string_lossy().into_owned()))
        }
        "command" => {
            let saved = crate::server::store::saved_now().unwrap_or(Value::Null);
            let commands: Vec<Value> = saved
                .get(crate::server::ai::assistant::COMMANDS)
                .and_then(Value::as_str)
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_default();
            let c = commands
                .iter()
                .find(|c| c["name"] == source.command.as_str())
                .ok_or_else(|| {
                    format!(
                        "there is no registered command named \"{}\"",
                        source.command
                    )
                })?;
            if c["changes"] == true {
                return Err(format!(
                    "\"{}\" is marked as changing things, so it is not read as a config source",
                    source.command
                ));
            }
            if c["mode"] == "stream" {
                return Err(format!(
                    "\"{}\" streams its lines, so it has no end to read as settings: register one that runs once",
                    source.command
                ));
            }
            let mut spec =
                crate::server::operate::commands::Spec::from_saved(c, source.params.clone());
            spec.timeout_secs = Some(COMMAND_SECS);
            let out = crate::server::operate::commands::run_once(&spec).await;
            if out["exitCode"] != 0 {
                let why = out["error"].as_str().map(str::to_owned).unwrap_or_else(|| {
                    format!(
                        "it ended with exit code {}: {}",
                        out["exitCode"],
                        out["stderr"]
                            .as_str()
                            .unwrap_or_default()
                            .trim()
                            .chars()
                            .take(400)
                            .collect::<String>()
                    )
                });
                return Err(format!("\"{}\" did not run: {why}", source.command));
            }
            if out["truncated"] == true {
                return Err(format!(
                    "\"{}\" printed more than 1 MB; read part of it (a narrower query) instead",
                    source.command
                ));
            }
            Ok((
                out["stdout"].as_str().unwrap_or_default().to_owned(),
                source.command.clone(),
            ))
        }
        other => Err(format!("unknown kind of source {other:?}: file or command")),
    }
}

/// The format of `text`: the one asked for, else by the file's name, else by its look.
pub fn format_of(asked: &str, name: &str, text: &str) -> &'static str {
    match asked {
        "env" => return "env",
        "properties" => return "properties",
        "yaml" => return "yaml",
        "json" => return "json",
        "toml" => return "toml",
        _ => {}
    }
    let n = name.to_ascii_lowercase();
    let file = n.rsplit('/').next().unwrap_or(&n);
    if file.ends_with(".json") {
        return "json";
    }
    if file.ends_with(".yaml") || file.ends_with(".yml") {
        return "yaml";
    }
    if file.ends_with(".toml") {
        return "toml";
    }
    if file.ends_with(".properties") {
        return "properties";
    }
    if file == ".env" || file.starts_with(".env.") || file.ends_with(".env") {
        return "env";
    }
    let t = text.trim_start();
    if t.starts_with('{') || t.starts_with('[') {
        return "json";
    }
    // every line a comment or KEY=VALUE: a .env
    let lines: Vec<&str> = t
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if !lines.is_empty()
        && lines.iter().all(|l| {
            let l = l.strip_prefix("export ").unwrap_or(l);
            l.split_once('=').is_some_and(|(k, _)| {
                !k.is_empty()
                    && k.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            })
        })
    {
        return "env";
    }
    "yaml"
}

/// The deepest nesting read: a file nested deeper (`[[[[…]]]]`) is refused before any parser
/// recurses into it.
const DEPTH_MAX: usize = 200;
/// The most nodes a YAML file may expand to through its aliases (a "billion laughs" file is a few
/// hundred bytes that expand to billions).
const NODES_MAX: u64 = 1_000_000;

/// Why `text` is too deep to read: brackets and braces opened, outside quotes.
fn too_deep(text: &str) -> Option<String> {
    let (mut depth, mut max, mut quote) = (0usize, 0usize, None::<char>);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => {
                chars.next();
            }
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '{') => {
                depth += 1;
                max = max.max(depth);
            }
            (None, ']' | '}') => depth = depth.saturating_sub(1),
            (None, '\n') => quote = None,
            _ => {}
        }
    }
    (max > DEPTH_MAX).then(|| format!("nested more than {DEPTH_MAX} levels deep"))
}

/// The documents of a YAML text, unless its aliases would fill the memory.
pub(super) fn yaml(text: &str, called: &str) -> Result<Vec<Yaml>, String> {
    let mut size = Expansion::default();
    yaml_rust2::parser::Parser::new_from_str(text)
        .load(&mut size, true)
        .map_err(|e| format!("not {called}: {e}"))?;
    if size.total > NODES_MAX {
        return Err(format!(
            "not read: its aliases expand to more than {NODES_MAX} values"
        ));
    }
    YamlLoader::load_from_str(text).map_err(|e| format!("not {called}: {e}"))
}

/// Counts what a YAML text expands to, aliases included, without expanding anything.
#[derive(Default)]
struct Expansion {
    /// open sequences and mappings: their anchor and their size so far
    open: Vec<(usize, u64)>,
    sizes: std::collections::HashMap<usize, u64>,
    total: u64,
}

impl yaml_rust2::parser::EventReceiver for Expansion {
    fn on_event(&mut self, ev: yaml_rust2::parser::Event) {
        use yaml_rust2::parser::Event;
        let add = |this: &mut Self, n: u64| {
            this.total = this.total.saturating_add(n);
            if let Some(top) = this.open.last_mut() {
                top.1 = top.1.saturating_add(n);
            }
        };
        match ev {
            Event::Scalar(_, _, anchor, _) => {
                if anchor > 0 {
                    self.sizes.insert(anchor, 1);
                }
                add(self, 1);
            }
            Event::Alias(id) => {
                let n = self.sizes.get(&id).copied().unwrap_or(1);
                add(self, n);
            }
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                self.total = self.total.saturating_add(1);
                self.open.push((anchor, 1));
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some((anchor, n)) = self.open.pop() {
                    if anchor > 0 {
                        self.sizes.insert(anchor, n);
                    }
                    if let Some(top) = self.open.last_mut() {
                        top.1 = top.1.saturating_add(n);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The flat entries of `text` read as `format`.
pub fn parse(text: &str, format: &str) -> Result<Vec<(String, String)>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(why) = too_deep(text) {
        return Err(format!("not read: {why}"));
    }
    let mut out = Vec::new();
    match format {
        "env" | "properties" => {
            let lines: Vec<&str> = text.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let line = lines[i].trim();
                i += 1;
                if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                    continue;
                }
                let line = line.strip_prefix("export ").unwrap_or(line);
                let sep = if format == "properties" {
                    properties_sep(line)
                } else {
                    line.find('=').map(|at| (at, at + 1))
                };
                let Some((at, after)) = sep else { continue };
                let key = line[..at].trim();
                // a line that is not `KEY=…` (a PEM's base64 line, a stray word) is not a setting
                let first = key.chars().next();
                if !first.is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    || !key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                {
                    continue;
                }
                let mut value = line[after..].trim().to_owned();
                // a .properties value continued on the next line
                while format == "properties" && value.ends_with('\\') && i < lines.len() {
                    value.pop();
                    value.push_str(lines[i].trim());
                    i += 1;
                }
                // a .env double-quoted value that goes on over several lines (a PEM)
                if format == "env" && value.starts_with('"') && closing_quote(&value, '"').is_none()
                {
                    while i < lines.len() {
                        value.push('\n');
                        value.push_str(lines[i]);
                        i += 1;
                        if closing_quote(&value, '"').is_some() {
                            break;
                        }
                    }
                }
                out.push((key.to_owned(), unquote(&value, format == "env")));
            }
        }
        "toml" => {
            // where it failed and why, without the line itself: the line may hold a secret, and
            // this message is shown with "Show secrets" off and read by the assistant
            let v: toml::Value = text.parse::<toml::Value>().map_err(|e| {
                let at = e
                    .span()
                    .map(|r| {
                        let before = &text[..r.start.min(text.len())];
                        let line = before.matches('\n').count() + 1;
                        let col = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
                        format!(" at line {line}, column {col}")
                    })
                    .unwrap_or_default();
                format!("not TOML: {}{at}", e.message().trim())
            })?;
            flatten_toml("", &v, &mut out);
        }
        // JSON is read as YAML too, so a number keeps every digit as written
        "json" | "yaml" => {
            let docs = yaml(text, &format.to_uppercase())?;
            let many = docs.len() > 1;
            for (i, d) in docs.iter().enumerate() {
                let prefix = if many {
                    format!("[{i}]")
                } else {
                    String::new()
                };
                flatten_yaml(&prefix, d, &mut out);
            }
        }
        other => return Err(format!("unknown format {other}")),
    }
    Ok(out)
}

/// Where a `.properties` line's key ends and its value starts: at the first `=` or `:`, or at the
/// first space when it comes before them (`key value`, the spec's third separator), a `=` or `:`
/// right after that space taken as part of the separator (`key = value`).
fn properties_sep(line: &str) -> Option<(usize, usize)> {
    let at = line.find(|c: char| c == '=' || c == ':' || c.is_whitespace())?;
    if !line[at..].starts_with(char::is_whitespace) {
        return Some((at, at + 1));
    }
    let rest = &line[at..];
    let gap = rest.len() - rest.trim_start().len();
    let after = at + gap;
    Some(match line[after..].chars().next() {
        Some('=' | ':') => (at, after + 1),
        _ => (at, after),
    })
}

/// Where the quote opening `v` closes, an escaped one skipped.
fn closing_quote(v: &str, q: char) -> Option<usize> {
    let mut chars = v.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        if c == '\\' && q == '"' {
            chars.next();
        } else if c == q {
            return Some(i);
        }
    }
    None
}

/// A .env value without its quotes (escapes read inside double ones) and, unquoted, without a
/// trailing comment.
fn unquote(v: &str, env: bool) -> String {
    for q in ['"', '\''] {
        if v.len() >= 2 && v.starts_with(q) {
            if let Some(end) = closing_quote(v, q) {
                let inner = &v[1..end];
                if q == '\'' {
                    return inner.to_owned();
                }
                let mut out = String::with_capacity(inner.len());
                let mut chars = inner.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        match chars.next() {
                            Some('n') => out.push('\n'),
                            Some(other) => out.push(other),
                            None => out.push('\\'),
                        }
                    } else {
                        out.push(c);
                    }
                }
                return out;
            }
        }
    }
    if env {
        if let Some(i) = v.find(" #") {
            return v[..i].trim_end().to_owned();
        }
    }
    v.to_owned()
}

/// `prefix.key`, or `prefix["key"]` when the key itself holds a `.` or a bracket, so `a.b: 1` and
/// `a: {b: 2}` stay two keys.
fn join(prefix: &str, key: &str) -> String {
    if key.contains(['.', '[', ']', '"']) {
        format!(
            "{prefix}[{}]",
            serde_json::to_string(key).unwrap_or_default()
        )
    } else if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

fn yaml_key(k: &Yaml) -> String {
    match k {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        _ => "?".into(),
    }
}

fn flatten_yaml(prefix: &str, v: &Yaml, out: &mut Vec<(String, String)>) {
    match v {
        Yaml::Hash(h) => {
            if h.is_empty() && !prefix.is_empty() {
                out.push((prefix.to_owned(), "{}".into()));
            }
            // `<<: *base` merges base's keys in, under this mapping's own keys
            let own: Vec<String> = h.keys().map(yaml_key).filter(|k| k != "<<").collect();
            for (k, v) in h {
                let key = yaml_key(k);
                if key != "<<" {
                    flatten_yaml(&join(prefix, &key), v, out);
                    continue;
                }
                let merged: Vec<&Yaml> = match v {
                    Yaml::Array(a) => a.iter().collect(),
                    other => vec![other],
                };
                for m in merged {
                    if let Yaml::Hash(mh) = m {
                        for (mk, mv) in mh {
                            let mk = yaml_key(mk);
                            if !own.contains(&mk) {
                                flatten_yaml(&join(prefix, &mk), mv, out);
                            }
                        }
                    }
                }
            }
        }
        Yaml::Array(a) => {
            if a.is_empty() {
                out.push((prefix.to_owned(), "[]".into()));
            }
            for (i, v) in a.iter().enumerate() {
                flatten_yaml(&format!("{prefix}[{i}]"), v, out);
            }
        }
        Yaml::String(s) | Yaml::Real(s) => out.push((prefix.to_owned(), s.clone())),
        Yaml::Integer(i) => out.push((prefix.to_owned(), i.to_string())),
        Yaml::Boolean(b) => out.push((prefix.to_owned(), b.to_string())),
        Yaml::Null => out.push((prefix.to_owned(), "null".into())),
        Yaml::Alias(_) | Yaml::BadValue => out.push((prefix.to_owned(), "?".into())),
    }
}

fn flatten_toml(prefix: &str, v: &toml::Value, out: &mut Vec<(String, String)>) {
    match v {
        toml::Value::Table(t) => {
            for (k, v) in t {
                flatten_toml(&join(prefix, k), v, out);
            }
        }
        toml::Value::Array(a) => {
            if a.is_empty() {
                out.push((prefix.to_owned(), "[]".into()));
            }
            for (i, v) in a.iter().enumerate() {
                flatten_toml(&format!("{prefix}[{i}]"), v, out);
            }
        }
        toml::Value::String(s) => out.push((prefix.to_owned(), s.clone())),
        other => out.push((prefix.to_owned(), other.to_string())),
    }
}

/// The entries with the values that look like secrets marked: by a credential name anywhere in
/// the key's path, by being a secret Conduit keeps, or by their shape (a token, a JWT, a URL with
/// a password, a Kubernetes Secret's base64 data).
pub fn entries(pairs: Vec<(String, String)>) -> Vec<Entry> {
    // each document's `kind`, by the prefix its keys share (`""`, `[1].`, `items[0].`)
    let kinds: std::collections::HashMap<String, String> = pairs
        .iter()
        .filter_map(|(k, v)| {
            let prefix = k.strip_suffix("kind")?;
            (prefix.is_empty() || prefix.ends_with('.')).then(|| (prefix.to_owned(), v.clone()))
        })
        .collect();
    pairs
        .into_iter()
        .map(|(key, value)| {
            let secret = crate::server::ai::mask::looks_secret(&key, &value)
                || kube_secret_data(&key, &value, &kinds);
            Entry { key, value, secret }
        })
        .collect()
}

/// A secret store's value by where it is: `vault kv get`'s `data.data.`, a Kubernetes Secret's
/// base64 under `data.`, anything under `stringData.`. Base64 under `data.` counts only in a
/// document that is a Secret, or says no kind at all: a ConfigMap's `data.` holds plain values,
/// some of which happen to decode (`QUJD`).
fn kube_secret_data(
    key: &str,
    value: &str,
    kinds: &std::collections::HashMap<String, String>,
) -> bool {
    use base64::Engine;
    // a Secret written as JSON inside a value: `kubectl apply` keeps the whole Secret, data and
    // all, in the `last-applied-configuration` annotation
    if value.trim_start().starts_with('{') {
        let doc = serde_json::from_str::<serde_json::Value>(value).ok();
        if doc.as_ref().and_then(|d| d.get("kind")?.as_str()) == Some("Secret") {
            return true;
        }
    }
    let k =
        key.trim_start_matches(|c: char| c == '[' || c.is_ascii_digit() || c == ']' || c == '.');
    // what `vault kv get` prints under `data.data.` is the secret store's content
    if k.starts_with("data.data.") {
        return true;
    }
    let Some(at) = ["stringData.", "data."].iter().find_map(|seg| {
        key.match_indices(seg)
            .map(|(i, _)| i)
            .find(|&i| i == 0 || key[..i].ends_with(['.', ']']))
    }) else {
        return false;
    };
    let kind = kinds.get(&key[..at]).map(String::as_str);
    if key[at..].starts_with("stringData.") {
        return kind.is_none_or(|k| k == "Secret");
    }
    kind.is_none_or(|k| k == "Secret")
        && value.len() >= 4
        && base64::engine::general_purpose::STANDARD
            .decode(value.trim())
            .is_ok_and(|b| std::str::from_utf8(&b).is_ok())
}

/// `text` with every secret value in it masked: as parsed, line by line for one over several
/// lines (a PEM in a YAML block), and as JSON or a .env writes it with escapes. Its lines stay the
/// text's lines (a value over several lines is masked on each), so the window can show line n of
/// the masked text for line n of a diff worked out on the text as read.
fn masked_text(text: &str, entries: &[Entry]) -> String {
    let mut forms: Vec<String> = Vec::new();
    for e in entries.iter().filter(|e| e.secret) {
        let v = e.value.as_str();
        forms.push(v.to_owned());
        let json = serde_json::to_string(v).unwrap_or_default();
        forms.push(json[1..json.len() - 1].to_owned());
        forms.extend(v.lines().map(|l| l.trim().to_owned()));
    }
    forms.retain(|f| f.chars().count() >= 3);
    forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
    forms.dedup();
    let mut out = text.to_owned();
    for f in forms {
        let mask = f
            .split('\n')
            .map(|_| crate::server::ai::mask::MASK)
            .collect::<Vec<_>>()
            .join("\n");
        out = out.replace(&f, &mask);
    }
    out
}

/// `text` that could not be read into entries, masked line by line: a `KEY=value`, `key: value`
/// or `"key": "value"` line whose key or value looks like a secret has its value masked, a
/// private key's lines between its BEGIN and END are masked, and what looks like a credential in
/// any other line (a URL's password, a long token) is masked where it stands. Never the text as
/// it is: with "Show secrets" off the window shows this.
fn masked_unparsed(text: &str) -> String {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut out = Vec::new();
    let mut in_key = false;
    // a YAML block (`password: |`) under a credential's name: the indent of its key
    let mut block: Option<usize> = None;
    for line in text.split('\n') {
        if let Some(at) = block {
            if line.trim().is_empty() || indent(line) > at {
                out.push(if line.trim().is_empty() {
                    line.to_owned()
                } else {
                    format!("{}{}", &line[..indent(line)], crate::server::ai::mask::MASK)
                });
                continue;
            }
            block = None;
        }
        let begin = line
            .find("-----BEGIN")
            .filter(|&b| line[b..].contains("PRIVATE KEY"));
        if let Some(begin) = begin {
            // keep the line up to the end of the BEGIN marker; the key body may follow on this
            // line (a JSON `"private_key": "-----BEGIN…\nMII…\n-----END…"` or a one-line .env
            // value), so it is masked here, and only a key with no END on this line goes on
            // over the next lines
            let head_end = line[begin + 10..]
                .find("-----")
                .map_or(line.len(), |at| begin + 10 + at + 5);
            let (head, rest) = line.split_at(head_end);
            match rest.find("-----END") {
                Some(end) => {
                    let body = if rest[..end].is_empty() {
                        ""
                    } else {
                        crate::server::ai::mask::MASK
                    };
                    out.push(format!("{head}{body}{}", &rest[end..]));
                }
                None => {
                    in_key = true;
                    let body = if rest.trim().is_empty() {
                        rest
                    } else {
                        crate::server::ai::mask::MASK
                    };
                    out.push(format!("{head}{body}"));
                }
            }
            continue;
        }
        if in_key {
            if line.contains("-----END") {
                in_key = false;
                out.push(line.to_owned());
            } else {
                out.push(crate::server::ai::mask::MASK.to_owned());
            }
            continue;
        }
        let (masked, opens_block) = mask_line(line);
        if opens_block {
            block = Some(indent(line));
        }
        out.push(masked);
    }
    out.join("\n")
}

/// One line of [`masked_unparsed`], and whether it opens a YAML block under a credential's name.
fn mask_line(line: &str) -> (String, bool) {
    if let Some(at) = line.find(['=', ':']) {
        let key = line[..at]
            .trim()
            .trim_start_matches("export ")
            .trim_start_matches("- ")
            .trim_matches(['"', '\'']);
        let raw = &line[at + 1..];
        let value = raw
            .trim()
            .trim_end_matches(',')
            .trim()
            .trim_matches(['"', '\'']);
        let named = !key.is_empty() && !key.contains(char::is_whitespace);
        if named && ["|", ">", "|-", ">-", "|+", ">+"].contains(&value) {
            // judged by the name alone: the value is on the lines below
            return (
                line.to_owned(),
                crate::server::ai::mask::looks_secret(key, ""),
            );
        }
        if named && !value.is_empty() && crate::server::ai::mask::looks_secret(key, value) {
            let lead = raw.len() - raw.trim_start().len();
            return (
                format!(
                    "{}{}{}",
                    &line[..at + 1],
                    &raw[..lead],
                    crate::server::ai::mask::MASK
                ),
                false,
            );
        }
    }
    let mut parts = crate::server::ai::mask::credential_parts(line);
    parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut l = line.to_owned();
    for p in parts.iter().filter(|p| p.chars().count() >= 3) {
        l = l.replace(p.as_str(), crate::server::ai::mask::MASK);
    }
    (l, false)
}

/// A source read: its format, its text, and its entries with their real values.
pub struct Read {
    pub format: &'static str,
    pub text: String,
    pub entries: Vec<Entry>,
}

/// Read and parse a source; the parsing runs off the server's threads, so a hard file cannot
/// hold them.
async fn read_source(source: &Source) -> Result<Read, (String, Option<(String, &'static str)>)> {
    let (text, name) = text_of(source).await.map_err(|e| (e, None))?;
    let format = format_of(&source.format, &name, &text);
    let t = text.clone();
    let parsed = tokio::task::spawn_blocking(move || parse(&t, format))
        .await
        .map_err(|e| (format!("the reader failed ({e})"), None))?;
    match parsed {
        Ok(pairs) => Ok(Read {
            format,
            text,
            entries: entries(pairs),
        }),
        Err(e) => Err((e, Some((text, format)))),
    }
}

#[derive(Deserialize)]
struct ReadReq {
    source: Source,
}

/// Read a source for the window: its text (and the same with its secrets masked), its format,
/// and its entries with their real values (the window masks the secret ones until asked).
async fn read(Json(r): Json<ReadReq>) -> Json<Value> {
    match read_source(&r.source).await {
        Ok(read) => Json(json!({
            "ok": true,
            "format": read.format,
            "text": read.text,
            "maskedText": masked_text(&read.text, &read.entries),
            "entries": with_times(&read.entries),
        })),
        // the text as read, for "Show secrets", and masked line by line for every other view
        Err((e, Some((text, format)))) => Json(json!({
            "ok": false,
            "error": e,
            "format": format,
            "maskedText": masked_unparsed(&text),
            "text": text,
        })),
        Err((e, None)) => Json(json!({ "ok": false, "error": e })),
    }
}

/// The entries for the window, a key set more than once in the source (`A=1` … `A=2` in a .env:
/// the last one counts) carrying how many times, as `times`.
fn with_times(entries: &[Entry]) -> Vec<Value> {
    let mut times: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for e in entries {
        *times.entry(e.key.as_str()).or_default() += 1;
    }
    entries
        .iter()
        .map(|e| {
            let mut v = json!({ "key": e.key, "value": e.value, "secret": e.secret });
            if times[e.key.as_str()] > 1 {
                v["times"] = json!(times[e.key.as_str()]);
            }
            v
        })
        .collect()
}

/// `entries` as the assistant reads them: every value that looks like a secret masked.
pub fn masked(entries: &[Entry]) -> Vec<Entry> {
    entries
        .iter()
        .map(|e| Entry {
            value: if e.secret {
                crate::server::ai::mask::MASK.to_owned()
            } else {
                e.value.clone()
            },
            ..e.clone()
        })
        .collect()
}

/// A saved source read for the assistant: its format and its entries (real values; mask them
/// with [`masked`] before they go out).
pub async fn read_saved(saved: &Value) -> Result<Read, String> {
    let source: Source = serde_json::from_value(saved.clone()).map_err(|e| e.to_string())?;
    read_source(&source).await.map_err(|(e, _)| e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_format_reads_into_flat_keys() {
        let env = parse(
            "# c\nexport A=1\nB=\"two words\" \nC=x # note\nD='q'\n",
            "env",
        )
        .unwrap();
        assert_eq!(
            env,
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "x".into()),
                ("D".into(), "q".into())
            ]
        );
        let props = parse("a.b = 1\nc: two\nlong = x\\\n  y\n", "properties").unwrap();
        assert_eq!(
            props,
            vec![
                ("a.b".into(), "1".into()),
                ("c".into(), "two".into()),
                ("long".into(), "xy".into())
            ]
        );
        let yaml = parse(
            "db:\n  pool: {max: 10}\n  hosts: [a, b]\nid: 12345678901234567890\nnone: ~\n",
            "yaml",
        )
        .unwrap();
        assert_eq!(
            yaml,
            vec![
                ("db.pool.max".into(), "10".into()),
                ("db.hosts[0]".into(), "a".into()),
                ("db.hosts[1]".into(), "b".into()),
                ("id".into(), "12345678901234567890".into()),
                ("none".into(), "null".into()),
            ]
        );
        let json = parse(
            r#"{"a":{"b":[1,{"c":true}]},"big":123456789012345678901234}"#,
            "json",
        )
        .unwrap();
        assert_eq!(json[0], ("a.b[0]".into(), "1".into()));
        assert_eq!(json[1], ("a.b[1].c".into(), "true".into()));
        assert_eq!(json[2].1, "123456789012345678901234");
        let toml = parse("[server]\nport = 8080\nhosts = [\"a\"]\n", "toml").unwrap();
        assert_eq!(
            toml,
            vec![
                ("server.hosts[0]".into(), "a".into()),
                ("server.port".into(), "8080".into())
            ]
        );
        assert!(parse("a: [", "yaml").is_err());
        // two YAML documents, as `kubectl get … -o yaml` of a list can print
        assert_eq!(parse("a: 1\n---\na: 2\n", "yaml").unwrap()[1].0, "[1].a");
    }

    #[test]
    fn hostile_files_are_refused_before_they_cost_anything() {
        // a few hundred bytes that expand to billions of values through aliases
        let mut bomb = String::from("a: &a [x, x, x, x, x, x, x, x, x, x]\n");
        for (i, prev) in ["a", "b", "c", "d", "e", "f", "g"].iter().enumerate() {
            let name = (b'b' + i as u8) as char;
            bomb.push_str(&format!("{name}: &{name} [*{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}, *{prev}]\n"));
        }
        assert!(parse(&bomb, "yaml").unwrap_err().contains("expand"));
        let deep = format!("a = {}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(parse(&deep, "toml").unwrap_err().contains("deep"));
        assert!(parse(&format!("{}{}", "[".repeat(5000), "]".repeat(5000)), "json").is_err());
    }

    #[test]
    fn env_values_over_several_lines_escapes_merges_and_dotted_keys() {
        let env = parse("KEY=\"-----BEGIN KEY-----\nMIIB+abc=\n-----END KEY-----\"\nURL=\"postgres://u:p\\\"w@h\"\n", "env").unwrap();
        assert_eq!(env.len(), 2, "{env:?}");
        assert!(env[0].1.contains("MIIB+abc=") && env[0].0 == "KEY");
        assert_eq!(env[1].1, "postgres://u:p\"w@h");
        let merged = parse(
            "base: &b {host: h, password: p}\nprod:\n  <<: *b\n  host: prod-h\n",
            "yaml",
        )
        .unwrap();
        assert!(merged.contains(&("prod.host".into(), "prod-h".into())));
        assert!(
            merged.contains(&("prod.password".into(), "p".into())),
            "{merged:?}"
        );
        assert!(!merged.iter().any(|(k, _)| k.contains("<<")));
        let dotted = parse("a.b: 1\na: {b: 2}\n", "yaml").unwrap();
        assert_eq!(dotted[0].0, "[\"a.b\"]");
        assert_eq!(dotted[1].0, "a.b");
    }

    #[test]
    fn secrets_under_any_part_of_the_path_and_in_kubernetes_data() {
        let e = entries(vec![
            ("data.data.db".into(), "hunter2".into()),
            ("password.current".into(), "pw".into()),
            ("passwords[0]".into(), "p0".into()),
            ("secrets.stripe".into(), "sk".into()),
            ("data.TOKEN_B64".into(), "c2VjcmV0cGFzcw==".into()),
            ("auth.type".into(), "basic".into()),
            ("password_policy".into(), "strong".into()),
            (
                "commit".into(),
                "0123456789abcdef0123456789abcdef01234567".into(),
            ),
            (
                "trace".into(),
                "550e8400-e29b-41d4-a716-446655440000".into(),
            ),
            ("note".into(), "token validation failed for user".into()),
        ]);
        let marked: Vec<bool> = e.iter().map(|e| e.secret).collect();
        assert_eq!(
            marked,
            vec![true, true, true, true, true, false, false, false, false, false],
            "{e:?}"
        );
        let text = "KEY=\"-----BEGIN-----\nMIIBsecretline\n-----END-----\"\nA=\"p\\\"w\"\n";
        let shown = masked_text(
            text,
            &[
                Entry {
                    key: "KEY".into(),
                    value: "-----BEGIN-----\nMIIBsecretline\n-----END-----".into(),
                    secret: true,
                },
                Entry {
                    key: "A".into(),
                    value: "p\"w-long".into(),
                    secret: true,
                },
            ],
        );
        assert!(!shown.contains("MIIBsecretline"), "{shown}");
        // the masked text keeps the text's lines: the window shows its line n for line n of a
        // diff worked out on the text as read
        assert_eq!(
            shown.split('\n').count(),
            text.split('\n').count(),
            "{shown}"
        );
        assert!(!shown.contains("-----BEGIN-----\nMIIB"), "{shown}");
    }

    #[test]
    fn the_format_is_found_by_name_then_by_look() {
        assert_eq!(format_of("auto", "/x/.env.production", ""), "env");
        assert_eq!(format_of("auto", "/x/app.yml", ""), "yaml");
        assert_eq!(format_of("auto", "kubectl", "{\"a\":1}"), "json");
        assert_eq!(format_of("auto", "cmd", "A=1\n# c\nB_2=x\n"), "env");
        assert_eq!(format_of("auto", "cmd", "a:\n  b: 1\n"), "yaml");
        assert_eq!(format_of("toml", "x.json", ""), "toml");
    }

    #[test]
    fn values_that_look_like_secrets_are_marked() {
        let e = entries(vec![
            ("db.password".into(), "pw".into()),
            ("API_KEY".into(), "k".into()),
            ("db.url".into(), "postgres://u:pw@h/db".into()),
            (
                "webhook".into(),
                "https://hooks.x/T0/B0/abcdefghij0123456789xyz".into(),
            ),
            (
                "jwt".into(),
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl".into(),
            ),
            ("db.pool.max".into(), "10".into()),
            ("author".into(), "jiewei".into()),
        ]);
        let marked: Vec<bool> = e.iter().map(|e| e.secret).collect();
        assert_eq!(marked, vec![true, true, true, true, true, false, false]);
    }

    #[test]
    fn a_file_that_does_not_parse_is_masked_line_by_line() {
        let text = "db:\n  password: hunter22\n  host: db.internal\n  url: postgres://u:pa55word@h/db\n  key: |\n    s3cr3t-block-line\n  after: plain\n\"token\": \"abc123def456\",\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\n-----END PRIVATE KEY-----\nbroken: [\n";
        assert!(parse(text, "yaml").is_err());
        let shown = masked_unparsed(text);
        for secret in [
            "hunter22",
            "pa55word",
            "s3cr3t-block-line",
            "abc123def456",
            "MIIEvQIBADANBgkq",
        ] {
            assert!(!shown.contains(secret), "{secret} shows: {shown}");
        }
        for kept in ["host: db.internal", "after: plain", "broken: ["] {
            assert!(shown.contains(kept), "{kept} was masked: {shown}");
        }
    }

    #[test]
    fn a_private_key_on_one_line_is_masked_and_the_rest_is_not() {
        // a GCP service-account JSON and a .env with the PEM on one line, both broken
        let json = "{\n  \"type\": \"service_account\",\n  \"private_key\": \"-----BEGIN PRIVATE KEY-----\\nMIIEvQIBADANBgkq\\n-----END PRIVATE KEY-----\\n\",\n  \"project_id\": \"demo\",\n";
        let env = "CERT_DATA=\"-----BEGIN RSA PRIVATE KEY-----\\nMIIEpAIBAAKCAQEA\\n-----END RSA PRIVATE KEY-----\"\nHOST=db.internal\nbroken line\n";
        for text in [json, env] {
            let shown = masked_unparsed(text);
            for secret in ["MIIEvQIBADANBgkq", "MIIEpAIBAAKCAQEA"] {
                assert!(!shown.contains(secret), "{secret} shows: {shown}");
            }
            // a one-line key ends where it ends: the lines after it are not over-masked
            for kept in ["\"project_id\": \"demo\"", "HOST=db.internal"] {
                assert!(
                    !text.contains(kept) || shown.contains(kept),
                    "{kept} masked: {shown}"
                );
            }
        }
        // a key whose body starts on the BEGIN line but ends lines later is masked to its END
        let split = "k: \"-----BEGIN PRIVATE KEY-----\\nMIIEvQIBADANBgkq\nZZsecondlineZZ\n-----END PRIVATE KEY-----\"\nafter: plain\n";
        let shown = masked_unparsed(split);
        assert!(
            !shown.contains("MIIEvQIBADANBgkq") && !shown.contains("ZZsecondlineZZ"),
            "{shown}"
        );
        assert!(shown.contains("after: plain"), "{shown}");
    }

    #[test]
    fn short_and_hex_secrets_under_their_own_names() {
        let e = entries(vec![
            ("REDIS_PW".into(), "hunter22".into()),
            ("PIN".into(), "4821".into()),
            ("SALT".into(), "x9".into()),
            ("PEPPER".into(), "abc".into()),
            (
                "SENTRY_DSN".into(),
                "https://k@o1.ingest.sentry.io/2".into(),
            ),
            ("HMAC_KEY".into(), "4f3c".repeat(16)),
            ("SIGNING".into(), "4f3c9a".repeat(8)),
            // ids and digests say what they are in their names
            ("GIT_SHA".into(), "4f3c".repeat(10)),
            ("image.digest".into(), "4f3c9a".repeat(8)),
            ("BUILD_ID".into(), "4f3c9a".repeat(8)),
            (
                "REQUEST_COUNT".into(),
                "12345678901234567890123456789012".into(),
            ),
            ("pinned".into(), "true".into()),
        ]);
        let marked: Vec<(&str, bool)> = e.iter().map(|e| (e.key.as_str(), e.secret)).collect();
        assert_eq!(
            marked,
            vec![
                ("REDIS_PW", true),
                ("PIN", true),
                ("SALT", true),
                ("PEPPER", true),
                ("SENTRY_DSN", true),
                ("HMAC_KEY", true),
                ("SIGNING", true),
                ("GIT_SHA", false),
                ("image.digest", false),
                ("BUILD_ID", false),
                ("REQUEST_COUNT", false),
                ("pinned", false),
            ]
        );
    }

    #[test]
    fn a_configmaps_data_is_not_a_secret_but_a_secrets_is() {
        let cm = parse(
            "kind: ConfigMap\ndata:\n  NAME: QUJD\n---\nkind: Secret\ndata:\n  TOKEN: QUJD\n",
            "yaml",
        )
        .unwrap();
        let e = entries(cm);
        let get = |k: &str| e.iter().find(|x| x.key == k).unwrap().secret;
        assert!(!get("[0].data.NAME"));
        assert!(get("[1].data.TOKEN"));
        // no kind said (a bare `data:`): still read as a Secret's, to be safe
        let bare = entries(parse("data:\n  X: QUJD\n", "yaml").unwrap());
        assert!(bare[0].secret);
        // a list of them, as `kubectl get … -o yaml` prints it
        let list = entries(
            parse(
                "items:\n- kind: ConfigMap\n  data:\n    A: QUJD\n- kind: Secret\n  data:\n    B: QUJD\n",
                "yaml",
            )
            .unwrap(),
        );
        assert!(
            !list
                .iter()
                .find(|x| x.key == "items[0].data.A")
                .unwrap()
                .secret
        );
        assert!(
            list.iter()
                .find(|x| x.key == "items[1].data.B")
                .unwrap()
                .secret
        );
        // `kubectl apply` keeps the Secret, data and all, in an annotation
        let applied = entries(
            parse(
                "apiVersion: v1\ndata:\n  db-url: cG9zdGdyZXM6Ly91OnBAaC9kYg==\nkind: Secret\nmetadata:\n  annotations:\n    kubectl.kubernetes.io/last-applied-configuration: |\n      {\"apiVersion\":\"v1\",\"data\":{\"db-url\":\"cG9zdGdyZXM6Ly91OnBAaC9kYg==\"},\"kind\":\"Secret\",\"metadata\":{\"name\":\"app\"},\"type\":\"Opaque\"}\n  name: app\ntype: Opaque\n",
                "yaml",
            )
            .unwrap(),
        );
        let note = applied
            .iter()
            .find(|x| x.key.contains("last-applied-configuration"))
            .unwrap_or_else(|| panic!("{applied:?}"));
        assert!(note.secret, "{applied:?}");
        assert!(
            !applied
                .iter()
                .find(|x| x.key == "metadata.name")
                .unwrap()
                .secret
        );
    }

    #[test]
    fn a_properties_key_may_end_at_a_space() {
        let p = parse("a value\nb = two words\nc:three\nd\t= x=y\n", "properties").unwrap();
        assert_eq!(
            p,
            vec![
                ("a".into(), "value".into()),
                ("b".into(), "two words".into()),
                ("c".into(), "three".into()),
                ("d".into(), "x=y".into())
            ]
        );
    }

    #[test]
    fn a_key_set_twice_is_counted() {
        let e = entries(parse("A=1\nB=2\nA=3\n", "env").unwrap());
        let shown = with_times(&e);
        assert_eq!(shown[0]["times"], 2);
        assert_eq!(shown[2]["times"], 2);
        assert!(shown[1].get("times").is_none());
    }

    #[test]
    fn a_toml_error_says_where_without_the_line() {
        let e = parse("ok = 1\nsecret_thing = \"hunter22\n", "toml").unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        assert!(!e.contains("hunter22"), "{e}");
    }
}
