pub mod reflect;
pub mod status;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::Query;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_stream::StreamExt;

use crate::server::attempt::{Attempt, Reply};

pub fn routes() -> Router {
    Router::new()
        .route("/protos", get(protos))
        .route("/inspect", get(inspect))
        .route("/call", post(call))
        .route("/json", post(to_json))
}

#[derive(Deserialize)]
struct JsonReq {
    #[serde(default)]
    root: String,
    #[serde(default)]
    proto: String,
    /// The message's full name.
    #[serde(rename = "type", default)]
    ty: String,
    #[serde(default)]
    body: String,
}

/// A request body (proto text or JSON) as the message's proto3 JSON, for a Connect call made
/// from .proto files: Connect sends JSON.
async fn to_json(Json(req): Json<JsonReq>) -> Json<Value> {
    let root = match resolve_root(Some(&req.root)) {
        Ok(r) => r,
        Err(e) => return Json(json!({ "ok": false, "error": e })),
    };
    match encode_json_off_thread(&root, &req.proto, &req.ty, &req.body).await {
        Ok(j) => Json(json!({ "ok": true, "json": j })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

const SKIP_DIRS: &[&str] = &["node_modules", "output-grpc", "dist", ".git"];

fn home_dir() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_default()
}

fn resolve_root(root: Option<&str>) -> Result<PathBuf, String> {
    let r = root
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or("choose the folder that holds your .proto files")?;
    let abs = if let Some(rest) = r.strip_prefix('~') {
        PathBuf::from(home_dir()).join(rest.trim_start_matches('/'))
    } else {
        PathBuf::from(r)
    };
    if !abs.is_dir() {
        return Err(format!("root directory not found: {}", abs.display()));
    }
    Ok(abs)
}

/// How many files and folders a proto scan looks at before it says the folder is too wide.
const SCAN_MAX: usize = 50_000;

/// The .proto files under `root`, or why not: a folder as wide as a disk (`/`, a home folder)
/// would take minutes, so the scan stops past [`SCAN_MAX`] entries and asks for a narrower one.
fn list_protos(root: &Path) -> Result<Vec<String>, String> {
    list_protos_within(root, SCAN_MAX)
}

fn list_protos_within(root: &Path, max: usize) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = 0;
    walk_protos(root, root, 0, &mut out, &mut seen, max);
    if seen > max {
        return Err(format!(
            "{} holds too many files to scan; pick the folder your .proto files are in",
            root.display()
        ));
    }
    out.sort();
    Ok(out)
}

fn walk_protos(
    root: &Path,
    dir: &Path,
    depth: u32,
    out: &mut Vec<String>,
    seen: &mut usize,
    max: usize,
) {
    if depth > 8 || *seen > max {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        *seen += 1;
        if *seen > max {
            return;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if SKIP_DIRS.contains(&name.as_str()) || name.starts_with('.') {
            continue;
        }
        let p = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            walk_protos(root, &p, depth + 1, out, seen, max);
        } else if name.ends_with(".proto") {
            if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().to_string());
            }
        }
    }
}

// ---------------------------------------------------------------- inspect --

#[derive(serde::Serialize)]
struct RpcDef {
    method: String,
    req: String,
    res: String,
    #[serde(rename = "clientStream")]
    client_stream: bool,
    #[serde(rename = "serverStream")]
    server_stream: bool,
}

#[derive(serde::Serialize)]
struct ServiceDef {
    service: String,
    rpcs: Vec<RpcDef>,
}

#[derive(serde::Serialize)]
struct FieldDef {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    repeated: bool,
    comment: String,
    /// The `oneof` the field belongs to: only one of its fields may be set.
    #[serde(skip_serializing_if = "Option::is_none")]
    oneof: Option<String>,
}

#[derive(serde::Serialize)]
struct MessageDef {
    name: String,
    fields: Vec<FieldDef>,
}

#[derive(serde::Serialize)]
struct EnumDef {
    name: String,
    values: Vec<String>,
}

#[derive(serde::Serialize)]
struct ProtoInfo {
    pkg: String,
    services: Vec<ServiceDef>,
    messages: Vec<MessageDef>,
    enums: Vec<EnumDef>,
    /// Why the hints may be partial: the file did not compile, so a plainer reading was used, or
    /// imports were left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_type_char(c: char) -> bool {
    is_ident(c) || c == '.'
}

// find matching close brace, returns index after '{' body start .. body end
fn balanced_block(src: &[char], open: usize) -> Option<(usize, usize)> {
    let mut depth = 0usize;
    let mut i = open;
    let mut body_start = 0usize;
    while i < src.len() {
        match src[i] {
            '{' => {
                if depth == 0 {
                    body_start = i + 1;
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((body_start, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn read_word(src: &[char], mut i: usize) -> (String, usize) {
    while i < src.len() && src[i].is_whitespace() {
        i += 1;
    }
    let start = i;
    while i < src.len() && is_ident(src[i]) {
        i += 1;
    }
    (src[start..i].iter().collect(), i)
}

fn find_keyword(src: &[char], from: usize, kw: &[char]) -> Option<usize> {
    let n = kw.len();
    let mut i = from;
    while i + n <= src.len() {
        if src[i..i + n] == *kw {
            let before = i == 0 || !is_ident(src[i - 1]);
            let after = i + n >= src.len() || !is_ident(src[i + n]);
            if before && after {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// What a .proto file declares, for the method list, the field hints and the template. Read from
/// the compiled descriptor (nested messages, oneofs, options and imports all resolved) when the
/// file compiles; otherwise from a plainer reading of the text, with the compile error named.
fn inspect_proto(root: &Path, rel: &str) -> ProtoInfo {
    match inspect_descriptor(root, rel) {
        Ok(info) => info,
        Err(e) => {
            let mut info = inspect_text(root, rel);
            let cut = info.warning.take();
            info.warning = Some(match cut {
                Some(c) => {
                    format!("{e}; field hints are read from the text and may be partial ({c})")
                }
                None => format!("{e}; field hints are read from the text and may be partial"),
            });
            info
        }
    }
}

fn inspect_text(root: &Path, rel: &str) -> ProtoInfo {
    let mut services: Vec<ServiceDef> = Vec::new();
    let mut enums: Vec<EnumDef> = Vec::new();
    let mut messages: Vec<MessageDef> = Vec::new();
    let mut pkg = String::new();
    let mut visited: Vec<String> = Vec::new();
    parse_file(
        root,
        rel,
        true,
        &mut visited,
        &mut pkg,
        &mut services,
        &mut messages,
        &mut enums,
    );
    ProtoInfo {
        pkg,
        services,
        messages,
        enums,
        warning: (visited.len() >= IMPORT_MAX)
            .then(|| format!("only the first {IMPORT_MAX} imported files were read")),
    }
}

/// The file and its imports compiled, and the entry file among them.
fn compile(
    root: &Path,
    proto_rel: &str,
) -> Result<(Vec<protobuf::reflect::FileDescriptor>, String), String> {
    let input = root.join(proto_rel);
    let mut parser = protobuf_parse::Parser::new();
    parser.pure();
    parser.include(root);
    if let Some(parent) = input.parent() {
        if parent != root {
            parser.include(parent);
        }
    }
    let inc = root.join("include");
    if inc.is_dir() {
        parser.include(&inc);
    }
    parser.input(&input);
    // `{:#}` gives the whole cause chain: the outer text alone is only "using pure parser"
    let parsed = parser.parse_and_typecheck().map_err(|e| format!("{e:#}"))?;
    let entry = parsed
        .relative_paths
        .first()
        .map(|p| p.to_str().to_string())
        .unwrap_or_default();
    let files = protobuf::reflect::FileDescriptor::new_dynamic_fds(parsed.file_descriptors, &[])
        .map_err(|e| format!("{e}"))?;
    Ok((files, entry))
}

fn inspect_descriptor(root: &Path, rel: &str) -> Result<ProtoInfo, String> {
    use protobuf::reflect::{EnumDescriptor, MessageDescriptor};
    let (files, entry) = compile(root, rel)?;
    let main = files
        .iter()
        .find(|f| f.proto().name() == entry)
        .or_else(|| files.last())
        .ok_or("the file declares nothing")?;
    let comments = field_comments(&std::fs::read_to_string(root.join(rel)).unwrap_or_default());

    let services = main
        .services()
        .map(|s| ServiceDef {
            service: s.proto().name().to_string(),
            rpcs: s
                .methods()
                .map(|m| RpcDef {
                    method: m.proto().name().to_string(),
                    req: m.input_type().full_name().to_string(),
                    res: m.output_type().full_name().to_string(),
                    client_stream: m.proto().client_streaming(),
                    server_stream: m.proto().server_streaming(),
                })
                .collect(),
        })
        .collect();

    fn walk(
        m: MessageDescriptor,
        pkg: &str,
        comments: &HashMap<(String, String), String>,
        messages: &mut Vec<MessageDef>,
        enums: &mut Vec<EnumDef>,
    ) {
        if m.is_map_entry() {
            return;
        }
        // the comment table is keyed by the message's path inside its file: Outer.Inner
        let local = m
            .full_name()
            .strip_prefix(&format!("{pkg}."))
            .unwrap_or(m.full_name())
            .to_string();
        let fields = m
            .fields()
            .map(|f| FieldDef {
                name: f.name().to_string(),
                ty: field_type(&f),
                repeated: f.is_repeated(),
                comment: comments
                    .get(&(local.clone(), f.name().to_string()))
                    .cloned()
                    .unwrap_or_default(),
                oneof: f.containing_oneof().map(|o| o.name().to_string()),
            })
            .collect();
        messages.push(MessageDef {
            name: m.full_name().to_string(),
            fields,
        });
        for e in m.nested_enums() {
            enums.push(enum_def(&e));
        }
        for n in m.nested_messages() {
            walk(n, pkg, comments, messages, enums);
        }
    }
    fn enum_def(e: &EnumDescriptor) -> EnumDef {
        EnumDef {
            name: e.full_name().to_string(),
            values: e.values().map(|v| v.name().to_string()).collect(),
        }
    }

    let mut messages = Vec::new();
    let mut enums = Vec::new();
    for f in &files {
        let none = HashMap::new();
        // comments are read from the entry file only: an import's path may not be on disk as named
        let c = if std::ptr::eq(f, main) {
            &comments
        } else {
            &none
        };
        for e in f.enums() {
            enums.push(enum_def(&e));
        }
        for m in f.messages() {
            walk(m, f.package(), c, &mut messages, &mut enums);
        }
    }
    Ok(ProtoInfo {
        pkg: main.package().to_string(),
        services,
        messages,
        enums,
        warning: None,
    })
}

/// A field's type as the hints and the template read it: a scalar's proto name, a message or
/// enum's full name, or `map<K,V>`.
fn field_type(f: &protobuf::reflect::FieldDescriptor) -> String {
    use protobuf::reflect::{RuntimeFieldType, RuntimeType};
    fn rt(t: &RuntimeType) -> String {
        match t {
            RuntimeType::I32 => "int32".into(),
            RuntimeType::I64 => "int64".into(),
            RuntimeType::U32 => "uint32".into(),
            RuntimeType::U64 => "uint64".into(),
            RuntimeType::F32 => "float".into(),
            RuntimeType::F64 => "double".into(),
            RuntimeType::Bool => "bool".into(),
            RuntimeType::String => "string".into(),
            RuntimeType::VecU8 => "bytes".into(),
            RuntimeType::Enum(e) => e.full_name().to_string(),
            RuntimeType::Message(m) => m.full_name().to_string(),
        }
    }
    if let RuntimeFieldType::Map(k, v) = f.runtime_field_type() {
        return format!("map<{},{}>", rt(&k), rt(&v));
    }
    use protobuf::descriptor::field_descriptor_proto::Type;
    match f.proto().type_() {
        Type::TYPE_MESSAGE | Type::TYPE_ENUM | Type::TYPE_GROUP => {
            f.proto().type_name().trim_start_matches('.').to_string()
        }
        t => format!("{t:?}").trim_start_matches("TYPE_").to_lowercase(),
    }
}

/// The comment written with each field, keyed by (message path in the file, field name): a
/// comment on the field's own line, or else on the lines right above it.
fn field_comments(src: &str) -> HashMap<(String, String), String> {
    let mut out = HashMap::new();
    // one entry per open brace: the message it opened, or None for any other block
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut above: Vec<String> = Vec::new();
    let mut in_block_comment = false;
    for line in src.lines() {
        let t = line.trim();
        if in_block_comment {
            if t.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if t.starts_with("/*") {
            in_block_comment = !t.contains("*/");
            continue;
        }
        let (code, comment) = match t.find("//") {
            Some(i) => (t[..i].trim(), t[i + 2..].trim()),
            None => (t, ""),
        };
        if code.is_empty() {
            if comment.is_empty() {
                above.clear();
            } else {
                above.push(comment.to_string());
            }
            continue;
        }
        let path = stack
            .iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(".");
        if code.contains('=') && code.ends_with(';') && !path.is_empty() {
            let lhs = code[..code.find('=').unwrap_or(0)].trim();
            let name: String = lhs
                .chars()
                .rev()
                .take_while(|&c| is_ident(c))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let text = if comment.is_empty() {
                above.join(" ")
            } else {
                comment.to_string()
            };
            if !name.is_empty() && !text.is_empty() {
                out.insert((path, name), text);
            }
        }
        above.clear();
        for ch in code.chars() {
            match ch {
                '{' => {
                    let msg = code
                        .strip_prefix("message")
                        .filter(|r| r.starts_with(char::is_whitespace))
                        .map(|r| r.trim().chars().take_while(|&c| is_ident(c)).collect());
                    stack.push(msg);
                }
                '}' => {
                    stack.pop();
                }
                _ => {}
            }
        }
    }
    out
}

/// How many files a plain text reading follows through imports.
const IMPORT_MAX: usize = 25;

#[allow(clippy::too_many_arguments)]
fn parse_file(
    root: &Path,
    file_rel: &str,
    is_entry: bool,
    visited: &mut Vec<String>,
    pkg: &mut String,
    services: &mut Vec<ServiceDef>,
    messages: &mut Vec<MessageDef>,
    enums: &mut Vec<EnumDef>,
) {
    if visited.iter().any(|v| v == file_rel) || visited.len() >= IMPORT_MAX {
        return;
    }
    visited.push(file_rel.to_string());
    let raw = match std::fs::read_to_string(root.join(file_rel)) {
        Ok(s) => s,
        Err(_) => return,
    };
    // Strip comments first so a `service` / `message` word inside a comment
    // can't be mistaken for a real declaration.
    let src_str = strip_comments(&raw);
    let src: Vec<char> = src_str.chars().collect();

    if is_entry {
        *pkg = parse_package(&src_str).unwrap_or_default();
    }

    if is_entry {
        parse_services(&src, services);
    }

    parse_enums(&src, enums);
    parse_messages(&src, messages);

    for import in parse_imports(&src_str) {
        if !import.starts_with("google/") {
            parse_file(
                root, &import, false, visited, pkg, services, messages, enums,
            );
        }
    }
}

fn parse_package(src: &str) -> Option<String> {
    for line in src.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("package") {
            let rest = rest.trim();
            let name: String = rest.chars().take_while(|&c| is_type_char(c)).collect();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn parse_imports(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in src.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("import") {
            let rest = rest.trim();
            if let Some(start) = rest.find('"') {
                if let Some(end) = rest[start + 1..].find('"') {
                    out.push(rest[start + 1..start + 1 + end].to_string());
                }
            }
        }
    }
    out
}

fn strip_comments(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    let n = b.len();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    let mut quote = '"';
    while i < n {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < n {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == quote {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            in_str = true;
            quote = c;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < n && b[i + 1] == '/' {
            while i < n && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && b[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            out.push(' ');
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn parse_services(src: &[char], services: &mut Vec<ServiceDef>) {
    let kw: Vec<char> = "service".chars().collect();
    let mut from = 0usize;
    while let Some(pos) = find_keyword(src, from, &kw) {
        let (name, after) = read_word(src, pos + kw.len());
        let brace = match src[after..].iter().position(|&c| c == '{') {
            Some(p) => after + p,
            None => break,
        };
        let (bs, be) = match balanced_block(src, brace) {
            Some(x) => x,
            None => break,
        };
        if !name.is_empty() {
            let rpcs = parse_rpcs(&src[bs..be]);
            services.push(ServiceDef {
                service: name,
                rpcs,
            });
        }
        from = be + 1;
    }
}

fn parse_rpcs(body: &[char]) -> Vec<RpcDef> {
    let mut out = Vec::new();
    let kw: Vec<char> = "rpc".chars().collect();
    let mut from = 0usize;
    while let Some(pos) = find_keyword(body, from, &kw) {
        let (method, mut i) = read_word(body, pos + kw.len());
        // expect (
        while i < body.len() && body[i].is_whitespace() {
            i += 1;
        }
        if i >= body.len() || body[i] != '(' {
            from = pos + kw.len();
            continue;
        }
        i += 1;
        // `rpc X(stream Req)`: the word is a marker, not the request type
        let (maybe_stream, ni) = read_word(body, i);
        let client_stream = maybe_stream == "stream";
        if client_stream {
            i = ni;
        }
        let (req, ni) = read_type(body, i);
        i = ni;
        // to )
        while i < body.len() && body[i] != ')' {
            i += 1;
        }
        i += 1;
        // returns
        while i < body.len() && body[i].is_whitespace() {
            i += 1;
        }
        let (kwret, ni) = read_word(body, i);
        if kwret != "returns" {
            from = pos + kw.len();
            continue;
        }
        i = ni;
        while i < body.len() && body[i] != '(' {
            i += 1;
        }
        i += 1;
        // optional stream
        let (maybe_stream, ni) = read_word(body, i);
        let server_stream = maybe_stream == "stream";
        if server_stream {
            i = ni;
        }
        let (res, ni) = read_type(body, i);
        i = ni;
        if !method.is_empty() && !req.is_empty() && !res.is_empty() {
            out.push(RpcDef {
                method,
                req,
                res,
                client_stream,
                server_stream,
            });
        }
        from = i;
    }
    out
}

fn read_type(src: &[char], mut i: usize) -> (String, usize) {
    while i < src.len() && src[i].is_whitespace() {
        i += 1;
    }
    let start = i;
    while i < src.len() && is_type_char(src[i]) {
        i += 1;
    }
    (src[start..i].iter().collect(), i)
}

fn parse_enums(src: &[char], enums: &mut Vec<EnumDef>) {
    let kw: Vec<char> = "enum".chars().collect();
    let mut from = 0usize;
    while let Some(pos) = find_keyword(src, from, &kw) {
        let (name, after) = read_word(src, pos + kw.len());
        let brace = match src[after..].iter().position(|&c| c == '{') {
            Some(p) => after + p,
            None => break,
        };
        let (bs, be) = match balanced_block(src, brace) {
            Some(x) => x,
            None => break,
        };
        let body: String = src[bs..be].iter().collect();
        if !name.is_empty() && !enums.iter().any(|e| e.name == name) {
            let mut values = Vec::new();
            for line in body.lines() {
                let t = line.trim();
                let ident: String = t.chars().take_while(|&c| is_ident(c)).collect();
                let after: &str = &t[ident.len()..];
                let after = after.trim_start();
                if !ident.is_empty() && after.starts_with('=') {
                    let num = after[1..].trim_start();
                    if num
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit())
                        .unwrap_or(false)
                    {
                        values.push(ident);
                    }
                }
            }
            enums.push(EnumDef { name, values });
        }
        from = be + 1;
    }
}

fn parse_messages(src: &[char], messages: &mut Vec<MessageDef>) {
    let kw: Vec<char> = "message".chars().collect();
    let mut from = 0usize;
    while let Some(pos) = find_keyword(src, from, &kw) {
        let (name, after) = read_word(src, pos + kw.len());
        let brace = match src[after..].iter().position(|&c| c == '{') {
            Some(p) => after + p,
            None => break,
        };
        let (bs, be) = match balanced_block(src, brace) {
            Some(x) => x,
            None => break,
        };
        // flat only: skip if body contains nested braces
        let body_slice = &src[bs..be];
        let has_nested = body_slice.iter().any(|&c| c == '{' || c == '}');
        if !name.is_empty() && !has_nested && !messages.iter().any(|m| m.name == name) {
            let body: String = body_slice.iter().collect();
            let fields = parse_fields(&body);
            messages.push(MessageDef { name, fields });
        }
        from = be + 1;
    }
}

fn parse_fields(body: &str) -> Vec<FieldDef> {
    let mut out = Vec::new();
    for raw in body.lines() {
        let line = raw.trim_end();
        let mut rest = line.trim_start();
        if rest.is_empty() {
            continue;
        }
        let mut repeated = false;
        // label
        for label in ["repeated", "optional"] {
            if let Some(after) = rest.strip_prefix(label) {
                if after.starts_with(|c: char| c.is_whitespace()) {
                    if label == "repeated" {
                        repeated = true;
                    }
                    rest = after.trim_start();
                    break;
                }
            }
        }
        // type: map<...> or ident
        let ty: String;
        if rest.starts_with("map") {
            let after = rest["map".len()..].trim_start();
            if !after.starts_with('<') {
                continue;
            }
            let close = match after.find('>') {
                Some(c) => c,
                None => continue,
            };
            ty = format!("map<{}>", &after[1..close]);
            rest = after[close + 1..].trim_start();
        } else {
            let t: String = rest.chars().take_while(|&c| is_type_char(c)).collect();
            if t.is_empty() {
                continue;
            }
            ty = t.clone();
            rest = rest[t.len()..].trim_start();
        }
        // field name
        let name: String = rest.chars().take_while(|&c| is_ident(c)).collect();
        if name.is_empty() {
            continue;
        }
        rest = rest[name.len()..].trim_start();
        if !rest.starts_with('=') {
            continue;
        }
        rest = rest[1..].trim_start();
        let num: String = rest.chars().take_while(|&c| c.is_ascii_digit()).collect();
        if num.is_empty() {
            continue;
        }
        rest = rest[num.len()..].trim_start();
        // field options, `[deprecated = true]`, come before the `;`
        if rest.starts_with('[') {
            match rest.find(']') {
                Some(close) => rest = rest[close + 1..].trim_start(),
                None => continue,
            }
        }
        if !rest.starts_with(';') {
            continue;
        }
        rest = rest[1..].trim_start();
        let comment = if let Some(c) = rest.strip_prefix("//") {
            c.trim().to_string()
        } else {
            String::new()
        };
        let ty_clean: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
        out.push(FieldDef {
            name,
            ty: ty_clean,
            repeated,
            comment,
            oneof: None,
        });
    }
    out
}

// ------------------------------------------------------------- proto reflect --

pub(crate) fn load_descriptor(
    root: &Path,
    proto_rel: &str,
    full_name: &str,
) -> Result<protobuf::reflect::MessageDescriptor, String> {
    let (descriptors, _) = compile(root, proto_rel)?;
    let bare = full_name.strip_prefix('.').unwrap_or(full_name);
    let dotted = format!(".{bare}");
    for fd in &descriptors {
        if let Some(md) = fd.message_by_full_name(&dotted) {
            return Ok(md);
        }
    }
    Err(format!("message not found: {bare}"))
}

/// The request message from its body: proto3 JSON when it starts with `{`, else protobuf text.
fn build_message(
    md: &protobuf::reflect::MessageDescriptor,
    text: &str,
) -> Result<Box<dyn protobuf::MessageDyn>, String> {
    if text.trim_start().starts_with('{') {
        return protobuf_json_mapping::parse_dyn_from_str(md, text)
            .map_err(|e| format!("bad request JSON: {e}"));
    }
    let mut msg = md.new_instance();
    protobuf::text_format::merge_from_str(&mut *msg, text).map_err(|e| format!("{e}"))?;
    Ok(msg)
}

fn encode_text(
    root: &Path,
    proto_rel: &str,
    req_type: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let md = load_descriptor(root, proto_rel, req_type)?;
    build_message(&md, text)?
        .write_to_bytes_dyn()
        .map_err(|e| format!("{e}"))
}

/// The body (proto text or proto3 JSON) as the request's proto3 JSON (camelCase names, the form a
/// gRPC-Web JSON client sends).
fn encode_text_json(
    root: &Path,
    proto_rel: &str,
    req_type: &str,
    text: &str,
) -> Result<String, String> {
    let md = load_descriptor(root, proto_rel, req_type)?;
    protobuf_json_mapping::print_to_string(&*build_message(&md, text)?).map_err(|e| format!("{e}"))
}

/// A JSON response message, indented. Text that is not JSON is shown as it came, so a server
/// that answers something else is still readable.
fn pretty_json(bytes: &[u8]) -> String {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn decode_bytes(
    root: &Path,
    proto_rel: &str,
    res_type: &str,
    bytes: &[u8],
) -> Result<String, String> {
    let md = load_descriptor(root, proto_rel, res_type)?;
    let mut msg = md.new_instance();
    msg.merge_from_bytes_dyn(bytes)
        .map_err(|e| format!("{e}"))?;
    Ok(protobuf::text_format::print_to_string(&*msg))
}

/* Encoding and decoding parse the .proto (and its imports) from disk, which is
blocking work, so the request handlers run them on the blocking pool — the
same reason as the scan in `protos`. Decoding takes every frame at once so a
multi-message response parses its descriptor on one thread, not one each. */
async fn encode_off_thread(
    root: &Path,
    proto_rel: &str,
    req_type: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    let (root, proto_rel, req_type, text) = (
        root.to_path_buf(),
        proto_rel.to_string(),
        req_type.to_string(),
        text.to_string(),
    );
    tokio::task::spawn_blocking(move || encode_text(&root, &proto_rel, &req_type, &text))
        .await
        .map_err(|e| format!("encode task failed: {e}"))?
}

async fn encode_json_off_thread(
    root: &Path,
    proto_rel: &str,
    req_type: &str,
    text: &str,
) -> Result<String, String> {
    let (root, proto_rel, req_type, text) = (
        root.to_path_buf(),
        proto_rel.to_string(),
        req_type.to_string(),
        text.to_string(),
    );
    tokio::task::spawn_blocking(move || encode_text_json(&root, &proto_rel, &req_type, &text))
        .await
        .map_err(|e| format!("encode task failed: {e}"))?
}

async fn decode_off_thread(
    root: &Path,
    proto_rel: &str,
    res_type: &str,
    frames: Vec<Vec<u8>>,
) -> Vec<Result<String, String>> {
    let (root, proto_rel, res_type) = (
        root.to_path_buf(),
        proto_rel.to_string(),
        res_type.to_string(),
    );
    let n = frames.len();
    tokio::task::spawn_blocking(move || {
        frames
            .iter()
            .map(|f| decode_bytes(&root, &proto_rel, &res_type, f))
            .collect()
    })
    .await
    .unwrap_or_else(|e| vec![Err(format!("decode task failed: {e}")); n])
}

/// Where a call made with `"stream": true` sends the lines of its answer.
pub(super) type LiveTx = tokio::sync::mpsc::UnboundedSender<Value>;

/// How a message's bytes become the text the window shows.
pub(super) type Decode = Box<dyn Fn(&[u8]) -> String + Send + Sync>;

/// A server stream's messages passed on as they arrive, decoded, so the window shows each one
/// then rather than all of them at the end.
pub(super) struct Live {
    tx: LiveTx,
    decode: Decode,
}

impl Live {
    pub(super) fn new(
        tx: LiveTx,
        decode: impl Fn(&[u8]) -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            tx,
            decode: Box::new(decode),
        }
    }

    /// Message `n` (from 1) passed on; false once the window stopped reading (Cancel, the tab
    /// closed), so the call stops reading the stream too.
    pub(super) fn push(&self, n: usize, bytes: &[u8]) -> bool {
        self.push_text(n, (self.decode)(bytes))
    }

    /// Message `n` passed on as text already made (one that could not be read, with why).
    pub(super) fn push_text(&self, n: usize, text: String) -> bool {
        self.tx
            .send(json!({ "message": { "n": n, "text": text } }))
            .is_ok()
    }

    /// Whether the window still reads.
    pub(super) fn open(&self) -> bool {
        !self.tx.is_closed()
    }
}

/// Said instead of the rest of a stream the window stopped reading: nobody sees it, but the
/// record says why the call ended there.
pub(super) const LIVE_CLOSED: &str = "stopped: the window stopped waiting for the stream";

/// `run`'s answer as NDJSON (`application/x-ndjson`): a `{"message": {"n", "text"}}` line for
/// each server-stream message while it runs, then one `{"result": …}` line holding the object a
/// call without `stream` answers. A window that goes away (Cancel, the tab closed) drops the
/// stream: the call is dropped with it at once, closing the upstream connection, even while it
/// waits for headers or for a message that may never come (a quiet watch).
pub(super) fn streamed<F, Fut>(run: F) -> Response
where
    F: FnOnce(LiveTx) -> Fut,
    Fut: std::future::Future<Output = Value> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let fut = run(tx.clone());
    tokio::spawn(async move {
        tokio::select! {
            result = fut => {
                let _ = tx.send(json!({ "result": result }));
            }
            // nobody reads the answer any more: dropping `fut` cancels the upstream call
            _ = tx.closed() => {}
        }
    });
    let lines = tokio_stream::wrappers::UnboundedReceiverStream::new(rx)
        .map(|v| Ok::<_, std::convert::Infallible>(format!("{v}\n")));
    (
        [
            (axum::http::header::CONTENT_TYPE, "application/x-ndjson"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        axum::body::Body::from_stream(lines),
    )
        .into_response()
}

/// A decoder for a call made from .proto files: the response type's descriptor is read once, off
/// the runtime, and each message decoded with it as it arrives.
async fn proto_decoder(
    root: &Path,
    proto_rel: &str,
    res_type: &str,
) -> impl Fn(&[u8]) -> String + Send + Sync + 'static {
    let (root, proto_rel, res_type) = (
        root.to_path_buf(),
        proto_rel.to_string(),
        res_type.to_string(),
    );
    let md = tokio::task::spawn_blocking(move || load_descriptor(&root, &proto_rel, &res_type))
        .await
        .unwrap_or_else(|e| Err(format!("decode task failed: {e}")));
    move |bytes: &[u8]| match &md {
        Ok(md) => {
            let mut msg = md.new_instance();
            match msg.merge_from_bytes_dyn(bytes) {
                Ok(()) => protobuf::text_format::print_to_string(&*msg),
                Err(e) => format!("<decode failed: {e}>"),
            }
        }
        Err(e) => format!("<decode failed: {e}>"),
    }
}

// ------------------------------------------------------------ gRPC-Web wire --

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0x00);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A gRPC-Web message's bytes, or why they cannot be read.
type Frame = Result<Vec<u8>, String>;

/// The messages and trailers of a gRPC-Web body. A message with the compressed flag (0x01) is
/// inflated when `encoding` (the answer's `grpc-encoding`) is gzip or deflate, and otherwise kept
/// as an error naming why it cannot be read.
fn deframe(buf: &[u8], encoding: &str) -> (Vec<Frame>, HashMap<String, String>) {
    let mut off = 0usize;
    let mut frames: Vec<Frame> = Vec::new();
    let mut trailer_text = String::new();
    while off + 5 <= buf.len() {
        let flag = buf[off];
        let len =
            u32::from_be_bytes([buf[off + 1], buf[off + 2], buf[off + 3], buf[off + 4]]) as usize;
        let end = std::cmp::min(off + 5 + len, buf.len());
        let chunk = &buf[off + 5..end];
        if flag & 0x80 != 0 {
            trailer_text.push_str(&String::from_utf8_lossy(chunk));
        } else if flag & 0x01 != 0 {
            frames.push(inflate(chunk, encoding));
        } else {
            frames.push(Ok(chunk.to_vec()));
        }
        off += 5 + len;
    }
    let mut trailers = HashMap::new();
    for line in trailer_text.split("\r\n") {
        if let Some(i) = line.find(':') {
            if i > 0 {
                trailers.insert(
                    line[..i].trim().to_string(),
                    line[i + 1..].trim().to_string(),
                );
            }
        }
    }
    (frames, trailers)
}

/// A compressed message's bytes, for the encodings gRPC servers use.
fn inflate(chunk: &[u8], encoding: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut out = Vec::new();
    let read = match encoding.trim().to_ascii_lowercase().as_str() {
        "gzip" => flate2::read::GzDecoder::new(chunk).read_to_end(&mut out),
        "deflate" => flate2::read::ZlibDecoder::new(chunk).read_to_end(&mut out),
        "" => {
            return Err(
                "the message is marked compressed but the answer names no grpc-encoding".into(),
            )
        }
        other => {
            return Err(format!(
                "the message is compressed with {other}, which Conduit cannot read"
            ))
        }
    };
    read.map(|_| out)
        .map_err(|e| format!("the {encoding} message could not be inflated: {e}"))
}

/// A `grpc-web-text` body as bytes: base64, possibly in several padded pieces (one per flush).
fn web_text_bytes(buf: &[u8]) -> Result<Vec<u8>, String> {
    use base64::Engine;
    let text: Vec<u8> = buf
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        // a piece ends after its padding; the last may have none
        let mut end = start;
        while end < text.len() && text[end] != b'=' {
            end += 1;
        }
        while end < text.len() && text[end] == b'=' {
            end += 1;
        }
        let piece = &text[start..end];
        out.extend(
            base64::engine::general_purpose::STANDARD
                .decode(piece)
                .map_err(|e| format!("the grpc-web-text answer is not valid base64: {e}"))?,
        );
        start = end;
    }
    Ok(out)
}

fn decode_grpc_message(m: &str) -> String {
    percent_decode(m)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = hex_val(bytes[i + 1]);
            let l = hex_val(bytes[i + 2]);
            if let (Some(h), Some(l)) = (h, l) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => s,
        Err(_) => s.to_string(),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// --------------------------------------------------------- direct transport --

#[derive(Clone, Default)]
struct RawCodec;

impl tonic::codec::Codec for RawCodec {
    type Encode = Vec<u8>;
    type Decode = bytes::Bytes;
    type Encoder = RawEncoder;
    type Decoder = RawDecoder;
    fn encoder(&mut self) -> Self::Encoder {
        RawEncoder
    }
    fn decoder(&mut self) -> Self::Decoder {
        RawDecoder
    }
}

struct RawEncoder;
impl tonic::codec::Encoder for RawEncoder {
    type Item = Vec<u8>;
    type Error = tonic::Status;
    fn encode(
        &mut self,
        item: Self::Item,
        dst: &mut tonic::codec::EncodeBuf<'_>,
    ) -> Result<(), Self::Error> {
        use bytes::BufMut;
        dst.put_slice(&item);
        Ok(())
    }
}

struct RawDecoder;
impl tonic::codec::Decoder for RawDecoder {
    type Item = bytes::Bytes;
    type Error = tonic::Status;
    fn decode(
        &mut self,
        src: &mut tonic::codec::DecodeBuf<'_>,
    ) -> Result<Option<Self::Item>, Self::Error> {
        use bytes::Buf;
        let len = src.remaining();
        let bytes = src.copy_to_bytes(len);
        Ok(Some(bytes))
    }
}

struct DirectOk {
    /// One message for a unary call, every one received for a server stream.
    messages: Vec<Vec<u8>>,
    headers: HashMap<String, String>,
    trailers: HashMap<String, String>,
    /// Why a stream was cut short, when it was.
    note: Option<String>,
}

/// How a direct call failed.
enum DirectErr {
    /// Refused before anything was sent: a bad target, the TLS setup, a bad method path.
    NotSent(String),
    /// Broke in Conduit or on the way, never answered by the server: the cause chain, and
    /// whether it was Conduit's own timeout.
    Failed { chain: Vec<String>, timed_out: bool },
    /// A status the server sent.
    Status {
        code: i32,
        details: String,
        trailers: HashMap<String, String>,
        /// `grpc-status-details-bin`, when the server attached a `google.rpc.Status`.
        status_bin: Vec<u8>,
    },
}

impl From<self::reflect::UnaryErr> for DirectErr {
    fn from(e: self::reflect::UnaryErr) -> Self {
        use self::reflect::UnaryErr as U;
        match e {
            U::NotSent(m) => Self::NotSent(m),
            U::Failed { chain, timed_out } => Self::Failed { chain, timed_out },
            U::Status {
                code,
                details,
                trailers,
                status_bin,
            } => Self::Status {
                code,
                details,
                trailers,
                status_bin,
            },
        }
    }
}

impl DirectErr {
    fn from_status(status: &tonic::Status) -> Self {
        if let Some((chain, timed_out)) = local_failure(status) {
            return Self::Failed { chain, timed_out };
        }
        Self::Status {
            code: status.code() as i32,
            details: if status.message().is_empty() {
                status.code().to_string()
            } else {
                status.message().to_string()
            },
            trailers: md_to_obj(status.metadata()),
            status_bin: status.details().to_vec(),
        }
    }
}

/// Whether a failed call's status was made on this side rather than sent by the server, and if
/// so its cause chain and whether it was Conduit's own timeout. tonic builds a status for
/// Conduit's timeout and for a transport error after connecting, and keeps the cause as its
/// `source()`; a status the server sent has none.
pub(super) fn local_failure(status: &tonic::Status) -> Option<(Vec<String>, bool)> {
    let source = std::error::Error::source(status)?;
    let mut chain = crate::server::attempt::chain(source);
    if chain.is_empty() {
        chain.push(status.message().to_string());
    }
    Some((chain, conduit_timed_out(source)))
}

/// Whether `err` or a cause under it is one of Conduit's own time limits (the call's timeout,
/// or the connect timeout) running out.
pub(super) fn conduit_timed_out(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = Some(err);
    while let Some(e) = cur {
        if e.is::<tonic::TimeoutExpired>() || e.is::<tokio::time::error::Elapsed>() {
            return true;
        }
        cur = e.source();
    }
    false
}

/// Text metadata as a map. A value with bytes outside visible ASCII is kept, lossily, instead
/// of being dropped.
pub(super) fn md_to_obj(md: &tonic::metadata::MetadataMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for kv in md.iter() {
        if let tonic::metadata::KeyAndValueRef::Ascii(k, v) = kv {
            out.insert(
                k.as_str().to_string(),
                super::http::header_text(v.as_bytes()),
            );
        }
    }
    out
}

/// The caller's headers as gRPC metadata. A key ending in `-bin` carries its value as bytes; a
/// name or value a header cannot carry is refused, never dropped.
pub(super) fn apply_metadata(
    md: &mut tonic::metadata::MetadataMap,
    headers: &HashMap<String, String>,
) -> Result<(), String> {
    use tonic::metadata::{
        AsciiMetadataKey, BinaryMetadataKey, BinaryMetadataValue, MetadataValue,
    };
    let mut names: Vec<&String> = headers.keys().collect();
    names.sort();
    for k in names {
        let v = &headers[k];
        let kl = k.to_lowercase();
        if v.is_empty() || kl == "content-type" || kl == "x-grpc-web" {
            continue;
        }
        if kl.ends_with("-bin") {
            let key = BinaryMetadataKey::from_bytes(kl.as_bytes())
                .map_err(|_| format!("metadata name {k:?} is not a valid gRPC metadata key"))?;
            md.insert_bin(key, BinaryMetadataValue::from_bytes(v.as_bytes()));
            continue;
        }
        let key = AsciiMetadataKey::from_bytes(kl.as_bytes()).map_err(|_| format!("metadata name {k:?} is not a valid gRPC metadata key (lowercase letters, digits, - _ .)"))?;
        let val = MetadataValue::try_from(v.as_str()).map_err(|_| {
            format!("metadata {k:?} has characters a metadata value cannot carry (a line break or another control character): send it under a key ending in -bin to send its bytes")
        })?;
        md.insert(key, val);
    }
    Ok(())
}

/// TLS choices for a direct call: skip the certificate check (a self-signed dev server), and the
/// name the server is asked for (`:authority` and the TLS server name) when it differs from the
/// address dialled, as behind a port-forward or a load balancer.
#[derive(Deserialize, Clone, Default)]
pub(super) struct TlsOpts {
    #[serde(rename = "skipVerify", default)]
    pub skip_verify: bool,
    #[serde(default)]
    pub authority: Option<String>,
}

/// Why a channel could not be opened.
pub(super) enum ChannelErr {
    /// Refused before anything was sent: a bad target or authority, the TLS setup.
    NotSent(String),
    /// The connection failed: the cause chain, and whether Conduit's connect timeout ran out.
    Failed { chain: Vec<String>, timed_out: bool },
}

/// A channel to `target` (host:port, or a full http(s) URL). Plaintext unless `plaintext` is
/// false; `call_timeout` limits each call on it.
pub(super) async fn open_channel(
    target: &str,
    plaintext: bool,
    tls: &TlsOpts,
    connect_timeout: Duration,
    call_timeout: Option<Duration>,
) -> Result<tonic::transport::Channel, ChannelErr> {
    use crate::server::attempt::{chain, describe};
    let t = target.trim();
    let uri = if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else if plaintext {
        format!("http://{t}")
    } else {
        format!("https://{t}")
    };
    let secure = uri.starts_with("https://");
    let authority = tls
        .authority
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    // with the certificate check skipped, Conduit makes the TLS connection itself, so tonic is
    // given the plain address and told the scheme through the origin
    let dial = if secure && tls.skip_verify {
        uri.replacen("https://", "http://", 1)
    } else {
        uri.clone()
    };
    let mut ep = tonic::transport::Channel::from_shared(dial)
        .map_err(|e| ChannelErr::NotSent(format!("bad target {t:?}: {}", describe(&e))))?
        .connect_timeout(connect_timeout);
    if let Some(d) = call_timeout {
        ep = ep.timeout(d);
    }
    let scheme = if secure { "https" } else { "http" };
    let host_of = |a: &str| -> String {
        let a = a
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        let a = a.split('/').next().unwrap_or(a);
        match a.rfind(':') {
            Some(i) if !a.ends_with(']') && a[..i].contains(':') => a.to_string(),
            Some(i) => a[..i].trim_matches(['[', ']']).to_string(),
            None => a.trim_matches(['[', ']']).to_string(),
        }
    };
    if authority.is_some() || (secure && tls.skip_verify) {
        let shown = authority.map(str::to_string).unwrap_or_else(|| {
            uri.split("://")
                .nth(1)
                .unwrap_or(t)
                .split('/')
                .next()
                .unwrap_or(t)
                .to_string()
        });
        let origin: http::Uri = format!("{scheme}://{shown}").parse().map_err(|e| {
            ChannelErr::NotSent(format!("bad authority {shown:?}: {}", describe(&e)))
        })?;
        ep = ep.origin(origin);
    }
    let failed = |e: tonic::transport::Error| ChannelErr::Failed {
        chain: chain(&e),
        timed_out: conduit_timed_out(&e),
    };
    if secure && tls.skip_verify {
        let name = host_of(authority.unwrap_or(&uri));
        let server_name = rustls::pki_types::ServerName::try_from(name.clone())
            .map_err(|e| ChannelErr::NotSent(format!("bad TLS server name {name:?}: {e}")))?;
        let mut config = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(std::sync::Arc::new(
                crate::server::observe::diag::AcceptAll,
            ))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let connector = SkipVerifyConnector {
            config: std::sync::Arc::new(config),
            server_name,
        };
        return ep.connect_with_connector(connector).await.map_err(failed);
    }
    if secure {
        let mut cfg = tonic::transport::ClientTlsConfig::new().with_native_roots();
        if let Some(a) = authority {
            cfg = cfg.domain_name(host_of(a));
        }
        ep = ep
            .tls_config(cfg)
            .map_err(|e| ChannelErr::NotSent(format!("TLS setup failed: {}", describe(&e))))?;
    }
    ep.connect().await.map_err(failed)
}

/// Dials the address tonic is given and speaks TLS over it with any certificate accepted.
#[derive(Clone)]
struct SkipVerifyConnector {
    config: std::sync::Arc<rustls::ClientConfig>,
    server_name: rustls::pki_types::ServerName<'static>,
}

impl tonic::codegen::Service<http::Uri> for SkipVerifyConnector {
    type Response = hyper_util::rt::TokioIo<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;
    type Error = std::io::Error;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: http::Uri) -> Self::Future {
        let config = self.config.clone();
        let name = self.server_name.clone();
        Box::pin(async move {
            let host = uri
                .host()
                .unwrap_or_default()
                .trim_matches(['[', ']'])
                .to_string();
            let port = uri.port_u16().unwrap_or(443);
            let tcp = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
            let tls = tokio_rustls::TlsConnector::from(config)
                .connect(name, tcp)
                .await?;
            Ok(hyper_util::rt::TokioIo::new(tls))
        })
    }
}

/// A direct call: unary, or every message of a server stream when the .proto says
/// `returns (stream …)`.
async fn call_direct(
    req: &CallReq,
    payload: Vec<u8>,
    timeout_ms: u64,
    live: Option<&Live>,
) -> Result<DirectOk, DirectErr> {
    use crate::server::attempt::describe;
    let target = req.target.clone().unwrap_or_default();
    let target = target.trim().to_string();
    let plaintext = req.plaintext.unwrap_or(true);

    let grpc_path = req.grpc_path.clone().unwrap_or_default();
    let path = http::uri::PathAndQuery::from_maybe_shared(grpc_path.clone()).map_err(|e| {
        DirectErr::NotSent(format!("bad method path {grpc_path:?}: {}", describe(&e)))
    })?;
    let timeout = Duration::from_millis(timeout_ms);
    let channel = open_channel(&target, plaintext, &req.tls, timeout, Some(timeout))
        .await
        .map_err(|e| match e {
            ChannelErr::NotSent(m) => DirectErr::NotSent(m),
            ChannelErr::Failed { chain, timed_out } => DirectErr::Failed { chain, timed_out },
        })?;

    let headers = req.headers.clone().unwrap_or_default();
    if req.server_stream {
        let ok =
            self::reflect::server_stream(channel, &grpc_path, payload, &headers, timeout_ms, live)
                .await
                .map_err(DirectErr::from)?;
        return Ok(DirectOk {
            messages: ok.messages,
            headers: ok.headers,
            trailers: ok.trailers,
            note: ok.note,
        });
    }

    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.map_err(|e| DirectErr::Failed {
        chain: crate::server::attempt::chain(&e),
        timed_out: conduit_timed_out(&e),
    })?;

    let mut request = tonic::Request::new(payload);
    apply_metadata(request.metadata_mut(), &headers).map_err(DirectErr::NotSent)?;

    // connected already: a copy of a burst waits here for the others
    crate::server::operate::burst::ready().await;
    match grpc.unary(request, path, RawCodec).await {
        Ok(resp) => {
            let headers = md_to_obj(resp.metadata());
            let (meta, body, extensions) = resp.into_parts();
            let _ = extensions;
            let trailers = md_to_obj(&meta);
            Ok(DirectOk {
                messages: vec![body.to_vec()],
                headers,
                trailers,
                note: None,
            })
        }
        Err(status) => Err(DirectErr::from_status(&status)),
    }
}

// -------------------------------------------------------------------- types --

#[derive(Deserialize, Clone)]
struct CallReq {
    #[serde(default)]
    url: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    proto: String,
    #[serde(rename = "reqType", default)]
    req_type: String,
    #[serde(rename = "resType", default)]
    res_type: String,
    #[serde(rename = "textBody", default)]
    text_body: String,
    #[serde(default)]
    headers: Option<HashMap<String, String>>,
    #[serde(rename = "timeoutMs", default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    plaintext: Option<bool>,
    #[serde(rename = "grpcPath", default)]
    grpc_path: Option<String>,
    /// Gateway calls: how each message is written, `proto` (binary, the default) or `json`
    /// (proto3 JSON, `application/grpc-web+json`).
    #[serde(default)]
    encoding: Option<String>,
    /// Direct: the method streams its answer (`returns (stream …)` in the .proto).
    #[serde(rename = "serverStream", default)]
    server_stream: bool,
    /// Answer as NDJSON, each server-stream message as it arrives (see [`streamed`]).
    #[serde(default)]
    stream: bool,
    /// Direct over TLS: skip the certificate check, and the authority to ask for.
    #[serde(flatten)]
    tls: TlsOpts,
}

#[derive(Deserialize)]
struct RootQuery {
    root: Option<String>,
}

#[derive(Deserialize)]
struct InspectQuery {
    root: Option<String>,
    proto: Option<String>,
}

// ----------------------------------------------------------------- handlers --

/* The scan is a synchronous directory walk, so it runs on a blocking thread.
Run directly, a wide root (`/` reaches a great deal at depth 8) holds a
runtime worker for minutes, and enough of those stall the whole server —
every other request queues behind it, WebSocket upgrades included. */
async fn protos(Query(q): Query<RootQuery>) -> Json<Value> {
    let root = match resolve_root(q.root.as_deref()) {
        Ok(r) => r,
        Err(e) => return Json(json!({ "error": e })),
    };
    match tokio::task::spawn_blocking(move || {
        let found = list_protos(&root);
        (root, found)
    })
    .await
    {
        Ok((root, Ok(found))) => {
            Json(json!({ "ok": true, "root": root.to_string_lossy(), "protos": found }))
        }
        Ok((_, Err(e))) => Json(json!({ "error": e })),
        Err(e) => Json(json!({ "error": format!("proto scan failed: {e}") })),
    }
}

async fn inspect(Query(q): Query<InspectQuery>) -> Json<Value> {
    let rel = match q.proto {
        Some(p) if !p.is_empty() => p,
        _ => return Json(json!({ "error": "missing ?proto=" })),
    };
    let root = match resolve_root(q.root.as_deref()) {
        Ok(r) => r,
        Err(e) => return Json(json!({ "error": e })),
    };
    // Parsing a descriptor is blocking work too, for the same reason.
    match tokio::task::spawn_blocking(move || inspect_proto(&root, &rel)).await {
        Ok(info) => Json(serde_json::to_value(info).unwrap_or(json!({}))),
        Err(e) => Json(json!({ "error": format!("proto inspect failed: {e}") })),
    }
}

async fn call(Json(req): Json<CallReq>) -> Response {
    if req.stream {
        return streamed(move |tx| do_call(req, Some(tx)));
    }
    Json(do_call(req, None).await).into_response()
}

/// One copy of a burst (see `burst.rs`): what `/call` takes and answers.
pub(crate) async fn one(req: Value) -> Value {
    match serde_json::from_value(req) {
        Ok(r) => do_call(r, None).await,
        Err(e) => json!({ "ok": false, "stage": "request", "error": e.to_string() }),
    }
}

async fn do_call(req: CallReq, live_tx: Option<LiveTx>) -> Value {
    let transport = req.transport.clone().unwrap_or_default();
    let direct = transport == "direct";
    let timeout_ms = req.timeout_ms.filter(|&t| t > 0).unwrap_or(15000);
    let request_body = Value::String(req.text_body.clone());
    let target = req.target.as_deref().unwrap_or("").trim().to_string();
    let grpc_path = req.grpc_path.clone().unwrap_or_default();
    let scheme = if req.plaintext.unwrap_or(true) {
        "http"
    } else {
        "https"
    };
    let direct_url = format!("{scheme}://{target}{grpc_path}");
    let (method, url) = if direct {
        ("POST (gRPC)", direct_url.as_str())
    } else {
        ("POST (gRPC-Web)", req.url.as_str())
    };

    // refused before anything is sent: the same failure shape (and record) as a failed call
    let not_sent = |stage: &str, message: &str| {
        let attempt = Attempt::start(
            method,
            url,
            req.headers.clone().unwrap_or_default(),
            request_body.clone(),
            0,
        );
        let (error, log) = attempt.not_sent(stage, message);
        json!({ "ok": false, "stage": stage, "error": message, "detail": error, "durationMs": 0, "log": log })
    };
    if let Some(missing) = direct_missing(direct, &target, &grpc_path) {
        return not_sent("request", missing);
    }

    let root = match resolve_root(Some(&req.root)) {
        Ok(r) => r,
        Err(e) => return not_sent("encode", &e),
    };

    // JSON is a gRPC-Web form; a direct call is native gRPC, always binary
    let json_web = !direct && req.encoding.as_deref() == Some("json");
    let (payload, request_body) = if json_web {
        match encode_json_off_thread(&root, &req.proto, &req.req_type, &req.text_body).await {
            // the log shows the JSON as sent, not the proto text it was written as
            Ok(j) => (j.clone().into_bytes(), Value::String(j)),
            Err(e) => return not_sent("encode", &e),
        }
    } else {
        match encode_off_thread(&root, &req.proto, &req.req_type, &req.text_body).await {
            Ok(p) => (p, request_body),
            Err(e) => return not_sent("encode", &e),
        }
    };

    if direct {
        let attempt = Attempt::start(
            method,
            url,
            req.headers.clone().unwrap_or_default(),
            request_body,
            payload.len(),
        );
        let live = match live_tx.clone() {
            Some(tx) if req.server_stream => Some(Live::new(
                tx,
                proto_decoder(&root, &req.proto, &req.res_type).await,
            )),
            _ => None,
        };
        let r = call_direct(&req, payload, timeout_ms, live.as_ref()).await;
        let duration_ms = attempt.elapsed_ms();
        match r {
            Err(DirectErr::NotSent(message)) => {
                let (error, log) = attempt.not_sent("request", &message);
                return json!({ "ok": false, "stage": "request", "error": message, "detail": error, "durationMs": duration_ms, "log": log });
            }
            Err(DirectErr::Failed { chain, timed_out }) => {
                let stage = if timed_out { "timeout" } else { "network" };
                let (error, log) = attempt
                    .failed_with(stage, chain, timed_out, timeout_ms)
                    .await;
                return json!({
                    "ok": false,
                    "stage": stage,
                    "error": error["message"],
                    "detail": error,
                    "durationMs": duration_ms,
                    "log": log,
                });
            }
            Err(DirectErr::Status {
                code,
                details,
                trailers,
                status_bin,
            }) => {
                let log = attempt.succeeded(Reply {
                    status: 200,
                    headers: &HashMap::new(),
                    trailers: Some(&trailers),
                    body: json!({ "grpcStatus": code.to_string(), "grpcMessage": details }),
                    bytes: 0,
                });
                return json!({
                    "ok": true,
                    "httpStatus": 200,
                    "grpcStatus": code.to_string(),
                    "grpcMessage": details,
                    "decoded": "",
                    "frames": 0,
                    "rawBytes": 0,
                    "durationMs": duration_ms,
                    "reqHeaders": req.headers,
                    "trailers": trailers,
                    "statusDetails": self::status::decode(&status_bin, None),
                    "log": log,
                });
            }
            Ok(ok) => {
                let total = ok.messages.len();
                let raw_bytes: usize = ok.messages.iter().map(Vec::len).sum();
                let parts = decode_off_thread(&root, &req.proto, &req.res_type, ok.messages).await;
                let decoded = if req.server_stream {
                    if total == 0 {
                        "(the stream ended without a message)".to_string()
                    } else {
                        parts
                            .into_iter()
                            .enumerate()
                            .map(|(i, d)| {
                                let text = d.unwrap_or_else(|e| format!("<decode failed: {e}>"));
                                format!("──── message {} of {total} ────\n{text}", i + 1)
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    }
                } else {
                    match parts
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| Err("no frame".into()))
                    {
                        Ok(s) => s,
                        Err(e) => format!("<decode failed: {e}>"),
                    }
                };
                let log = attempt.succeeded(Reply {
                    status: 200,
                    headers: &ok.headers,
                    trailers: Some(&ok.trailers),
                    body: Value::String(decoded.clone()),
                    bytes: raw_bytes,
                });
                return json!({
                    "ok": true,
                    "httpStatus": 200,
                    "grpcStatus": "0",
                    // a stream cut short (a cap, the timeout) says so where the status message goes
                    "grpcMessage": ok.note.unwrap_or_default(),
                    "decoded": decoded,
                    "frames": total,
                    "rawBytes": raw_bytes,
                    "durationMs": duration_ms,
                    "reqHeaders": req.headers,
                    "headers": ok.headers,
                    "trailers": ok.trailers,
                    "log": log,
                });
            }
        }
    }

    // gateway (gRPC-Web)
    let mut headers: HashMap<String, String> = HashMap::new();
    let content_type = if json_web {
        "application/grpc-web+json"
    } else {
        "application/grpc-web+proto"
    };
    headers.insert("content-type".into(), content_type.into());
    headers.insert("x-grpc-web".into(), "1".into());
    for (k, v) in req.headers.clone().unwrap_or_default() {
        if !v.is_empty() {
            headers.insert(k.to_lowercase(), v);
        }
    }
    headers
        .entry("user-agent".into())
        .or_insert_with(super::http::user_agent);
    let body = frame(&payload);
    let attempt = Attempt::start(
        "POST (gRPC-Web)",
        &req.url,
        headers.clone(),
        request_body,
        body.len(),
    );

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(if crate::server::operate::burst::copy() { reqwest::redirect::Policy::none() } else { Default::default() })
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let (error, log) = attempt.not_sent("request", &crate::server::attempt::describe(&e));
            return json!({ "ok": false, "stage": "request", "error": error["message"], "detail": error, "durationMs": attempt.elapsed_ms(), "log": log });
        }
    };

    let mut hmap = reqwest::header::HeaderMap::new();
    for (k, v) in &headers {
        match (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            reqwest::header::HeaderValue::from_str(v),
        ) {
            (Ok(name), Ok(val)) => {
                hmap.insert(name, val);
            }
            _ => {
                let message = format!("header {k:?} cannot be sent: its name or value has characters an HTTP header cannot carry (only visible ASCII)");
                let (error, log) = attempt.not_sent("request", &message);
                return json!({ "ok": false, "stage": "request", "error": message, "detail": error, "durationMs": 0, "log": log });
            }
        }
    }

    crate::server::operate::burst::ready().await;
    let resp = client.post(&req.url).headers(hmap).body(body).send().await;
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            let duration_ms = attempt.elapsed_ms();
            let timed_out = e.is_timeout();
            let stage = if timed_out { "timeout" } else { "network" };
            let (error, log) = attempt
                .failed(stage, &e.without_url(), timed_out, timeout_ms)
                .await;
            return json!({ "ok": false, "stage": stage, "error": error["message"], "detail": error, "durationMs": duration_ms, "log": log });
        }
    };

    let status = resp.status().as_u16();
    let mut resp_headers: HashMap<String, String> = HashMap::new();
    for (k, v) in resp.headers().iter() {
        resp_headers.insert(
            k.as_str().to_string(),
            super::http::header_text(v.as_bytes()),
        );
    }
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let header_grpc_status = resp
        .headers()
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let header_grpc_message = resp
        .headers()
        .get("grpc-message")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // a stream the window reads live: each whole message passed on as it arrives (binary
    // frames; a grpc-web-text body is base64 of the whole and is read at the end)
    let live = match live_tx.clone() {
        Some(tx) if ct.contains("grpc") && !ct.contains("grpc-web-text") => {
            let decode: Decode = if ct.contains("json") {
                Box::new(pretty_json)
            } else {
                Box::new(proto_decoder(&root, &req.proto, &req.res_type).await)
            };
            Some(Live::new(tx, decode))
        }
        _ => None,
    };
    let wire_encoding = resp_headers
        .get("grpc-encoding")
        .cloned()
        .unwrap_or_default();
    let (buf, stream_note) = match read_web_body(resp, live.as_ref(), &wire_encoding).await {
        Ok(b) => b,
        Err(e) => {
            let duration_ms = attempt.elapsed_ms();
            let timed_out = e.is_timeout();
            let (error, log) = attempt
                .failed("body", &e.without_url(), timed_out, timeout_ms)
                .await;
            return json!({ "ok": false, "stage": error["stage"], "error": error["message"], "detail": error, "durationMs": duration_ms, "log": log });
        }
    };
    let duration_ms = attempt.elapsed_ms();

    if !ct.contains("grpc") {
        let mut text = String::from_utf8_lossy(&buf).to_string();
        cut_at_char_boundary(&mut text, 2000);
        let log = attempt.succeeded(Reply {
            status,
            headers: &resp_headers,
            trailers: None,
            body: Value::String(text.clone()),
            bytes: buf.len(),
        });
        return json!({ "ok": false, "stage": "gateway", "httpStatus": status, "error": text, "durationMs": duration_ms, "log": log });
    }

    // grpc-web-text answers are base64 of the same frames
    let buf = if ct.contains("grpc-web-text") {
        match web_text_bytes(&buf) {
            Ok(b) => b,
            Err(e) => {
                let log = attempt.succeeded(Reply {
                    status,
                    headers: &resp_headers,
                    trailers: None,
                    body: Value::String(e.clone()),
                    bytes: buf.len(),
                });
                return json!({ "ok": false, "stage": "decode", "httpStatus": status, "error": e, "durationMs": duration_ms, "log": log });
            }
        }
    } else {
        buf
    };
    let (frames, trailers) = deframe(&buf, &wire_encoding);
    let grpc_status = trailers
        .get("grpc-status")
        .cloned()
        .or(header_grpc_status)
        .unwrap_or_default();
    let grpc_message = decode_grpc_message(
        &trailers
            .get("grpc-message")
            .cloned()
            .or(header_grpc_message)
            .unwrap_or_default(),
    );
    // a stream stopped at the cap has no trailers: its note stands in the message, as a direct
    // call's does
    let grpc_message = match stream_note {
        Some(note) if grpc_message.is_empty() => note,
        _ => grpc_message,
    };

    let non_empty: Vec<Result<Vec<u8>, String>> = frames
        .into_iter()
        .filter(|f| f.as_ref().map(|b| !b.is_empty()).unwrap_or(true))
        .collect();
    let total = non_empty.len();
    let mut parts: Vec<String> = Vec::new();
    // the answer's own content type decides: a server may answer JSON with binary, or the reverse
    let readable: Vec<Vec<u8>> = non_empty.iter().filter_map(|f| f.clone().ok()).collect();
    let mut read = if ct.contains("json") {
        readable.iter().map(|f| Ok(pretty_json(f))).collect()
    } else {
        decode_off_thread(&root, &req.proto, &req.res_type, readable).await
    }
    .into_iter();
    // a message that could not be inflated keeps its place, with why
    let decoded: Vec<Result<String, String>> = non_empty
        .into_iter()
        .map(|f| match f {
            Ok(_) => read.next().unwrap_or_else(|| Err("no frame".into())),
            Err(e) => Err(e),
        })
        .collect();
    for (i, d) in decoded.into_iter().enumerate() {
        let text = match d {
            Ok(s) => s,
            Err(e) => format!("<decode failed: {e}>"),
        };
        if total > 1 {
            parts.push(format!("──── message {} ────\n{}", i + 1, text));
        } else {
            parts.push(text);
        }
    }
    let decoded = parts.join("\n");
    let log = attempt.succeeded(Reply {
        status,
        headers: &resp_headers,
        trailers: Some(&trailers),
        body: json!({ "grpcStatus": grpc_status, "grpcMessage": grpc_message, "message": decoded }),
        bytes: buf.len(),
    });

    json!({
        "ok": true,
        "httpStatus": status,
        "grpcStatus": grpc_status,
        "grpcMessage": grpc_message,
        "decoded": decoded,
        "frames": parts.len(),
        "rawBytes": buf.len(),
        "durationMs": duration_ms,
        "reqHeaders": headers,
        "headers": resp_headers,
        "statusDetails": trailers
            .get("grpc-status-details-bin")
            .or_else(|| resp_headers.get("grpc-status-details-bin"))
            .and_then(|b| self::status::decode_trailer(b, None)),
        "trailers": trailers,
        "log": log,
    })
}

/// How long a gateway stream at its cap has to send its trailers before it is ended there.
const AFTER_CAP: Duration = Duration::from_secs(2);

/// A gRPC-Web answer's whole body, and why it was cut short when it was. With `live`, each whole
/// data frame is passed on as it arrives (numbered as the answer lists them: empty ones
/// skipped), reading stops once the window no longer reads, and a stream stops at the caps a
/// direct one has (`STREAM_MAX` messages or `STREAM_MAX_BYTES`), keeping the whole frames read.
/// At a cap the next frame decides: the trailers (a stream that ended right there, read whole, so
/// its status is the call's) or another message (the stream had more, cut where the cap was). A
/// stream that sends neither within [`AFTER_CAP`] (a watch that is quiet) ends there too, and
/// the note says it was still open.
async fn read_web_body(
    mut resp: reqwest::Response,
    live: Option<&Live>,
    encoding: &str,
) -> Result<(Vec<u8>, Option<String>), reqwest::Error> {
    let Some(live) = live else {
        return resp.bytes().await.map(|b| (b.to_vec(), None));
    };
    /// The trailers after a cap are read whole up to this size; larger, they are no trailers
    const TRAILERS_MAX: usize = 64 * 1024;
    let mut buf = Vec::new();
    // where the next frame not yet passed on starts, and how many were
    let (mut scan, mut n) = (0usize, 0usize);
    // a cap was reached: what was read up to it
    let mut capped = false;
    let had_more = |mut buf: Vec<u8>, scan: usize, n: usize| {
        buf.truncate(scan);
        let note = format!(
            "stopped after {n} messages ({} KB); the stream had more",
            scan / 1024
        );
        Ok((buf, Some(note)))
    };
    // once at a cap, how long the trailers may take
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let next = match deadline {
            None => resp.chunk().await?,
            Some(d) => match tokio::time::timeout_at(d, resp.chunk()).await {
                Ok(next) => next?,
                Err(_) => {
                    buf.truncate(scan);
                    let note = format!(
                        "stopped after {n} messages ({} KB): the cap was reached with the stream still open, so it may have had more",
                        scan / 1024
                    );
                    return Ok((buf, Some(note)));
                }
            },
        };
        let Some(chunk) = next else {
            break;
        };
        buf.extend_from_slice(&chunk);
        while buf.len() >= scan + 5 {
            let len =
                u32::from_be_bytes([buf[scan + 1], buf[scan + 2], buf[scan + 3], buf[scan + 4]])
                    as usize;
            let end = scan + 5 + len;
            if capped && (buf[scan] & 0x80 == 0 || len > TRAILERS_MAX) {
                // the trailers never come now: the note says why the call ended here
                return had_more(buf, scan, n);
            }
            if buf.len() < end {
                break;
            }
            if capped {
                // the trailers, right at the cap: the stream ended there
                buf.truncate(end);
                return Ok((buf, None));
            }
            if buf[scan] & 0x80 == 0 {
                let (frames, _) = deframe(&buf[scan..end], encoding);
                match frames.into_iter().next() {
                    Some(Ok(b)) if !b.is_empty() => {
                        n += 1;
                        live.push(n, &b);
                    }
                    Some(Err(e)) => {
                        n += 1;
                        live.push_text(n, format!("<decode failed: {e}>"));
                    }
                    _ => {}
                }
            }
            scan = end;
            if n >= self::reflect::STREAM_MAX || scan >= self::reflect::STREAM_MAX_BYTES {
                capped = true;
                deadline.get_or_insert_with(|| tokio::time::Instant::now() + AFTER_CAP);
            }
        }
        if !live.open() {
            break;
        }
    }
    if capped {
        // ended at the cap without trailers: nothing more came, so nothing was cut
        buf.truncate(scan);
    }
    Ok((buf, None))
}

/// What a direct call is missing before it can be sent, if anything.
fn direct_missing(direct: bool, target: &str, grpc_path: &str) -> Option<&'static str> {
    match (direct, target.is_empty(), grpc_path.is_empty()) {
        (false, ..) => None,
        (true, true, true) => Some("direct mode needs a target host:port and a method"),
        (true, true, false) => Some("direct mode needs a target host:port"),
        (true, false, true) => {
            Some("direct mode needs a method (its /package.Service/Method path)")
        }
        (true, false, false) => None,
    }
}

/// Shorten `text` to at most `max` bytes without splitting a character: `String::truncate`
/// panics when `max` falls inside a multi-byte character.
fn cut_at_char_boundary(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_proto_scan_of_a_folder_too_wide_stops_and_says_so() {
        let dir = crate::server::scratch::Scratch::new("conduit-protos", "");
        std::fs::create_dir_all(dir.join("api")).unwrap();
        for f in ["api/a.proto", "api/b.proto", "c.txt", "d.txt"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        assert_eq!(
            super::list_protos_within(&dir, 10).unwrap(),
            ["api/a.proto", "api/b.proto"]
        );
        let e = super::list_protos_within(&dir, 3).unwrap_err();
        assert!(e.contains("too many files"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    use super::*;

    /// A scratch proto root holding `test.proto`, removed when dropped.
    struct ProtoRoot(PathBuf);
    impl ProtoRoot {
        fn new(proto: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("conduit-grpc-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("test.proto"), proto).unwrap();
            Self(dir)
        }
    }
    impl Drop for ProtoRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn a_server_stream_shows_each_message_as_it_arrives() {
        // a gateway that sends one message, then holds the stream until the window has shown
        // it: read all at the end, the first message would never arrive and the test times out
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nmessage Req { string name = 1; }\nmessage Res { string word = 1; }\n",
        );
        let shown = std::sync::Arc::new(tokio::sync::Notify::new());
        let held = shown.clone();
        let gateway = Router::new().route(
            "/t.S/Watch",
            post(move || {
                let held = held.clone();
                async move {
                    let body = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(frame(b"\x0a\x03one"));
                        held.notified().await;
                        yield Ok(frame(b"\x0a\x03two"));
                        let trailer = b"grpc-status:0\r\n";
                        let mut t = vec![0x80];
                        t.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
                        t.extend_from_slice(trailer);
                        yield Ok(t);
                    };
                    (
                        [("content-type", "application/grpc-web+proto")],
                        axum::body::Body::from_stream(body),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
        let req: CallReq = serde_json::from_value(json!({
            "url": format!("http://{addr}/t.S/Watch"),
            "root": root.0.to_string_lossy(),
            "proto": "test.proto",
            "reqType": "t.Req",
            "resType": "t.Res",
            "textBody": "name: \"x\"",
            "timeoutMs": 5000,
            "stream": true,
        }))
        .unwrap();
        let resp = call(Json(req)).await;
        assert_eq!(resp.headers()["content-type"], "application/x-ndjson");
        let mut body = resp.into_body().into_data_stream();
        let mut text = String::new();
        let mut lines: Vec<Value> = Vec::new();
        let read = async {
            while let Some(chunk) = body.next().await {
                text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
                while let Some(i) = text.find('\n') {
                    let line: Value = serde_json::from_str(&text[..i]).unwrap();
                    text.drain(..=i);
                    if line["message"]["n"] == 1 {
                        shown.notify_one();
                    }
                    lines.push(line);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .expect("the first message never arrived on its own");
        assert_eq!(lines[0]["message"]["text"], "word: \"one\"");
        assert_eq!(lines[1]["message"]["n"], 2);
        let result = &lines.last().unwrap()["result"];
        assert_eq!(result["grpcStatus"], "0", "{result}");
        assert_eq!(result["frames"], 2);
    }

    #[tokio::test]
    async fn a_stream_the_window_stops_reading_drops_the_call_at_once() {
        // a call still waiting (no headers yet, or a quiet watch) holds this guard; when the
        // window goes away the call must be dropped then, not at its deadline
        let (guard, dropped) = tokio::sync::oneshot::channel::<()>();
        let resp = streamed(move |_tx| async move {
            let _held = guard;
            std::future::pending::<()>().await;
            Value::Null
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(resp);
        tokio::time::timeout(Duration::from_secs(2), dropped)
            .await
            .expect("the call outlived the window")
            .expect_err("the call finished instead of being dropped");
    }

    #[tokio::test]
    async fn a_gateway_stream_stops_at_the_cap_and_says_so() {
        // a gateway that streams more messages than the cap, then holds the stream open
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nmessage Req { string name = 1; }\nmessage Res { string word = 1; }\n",
        );
        let gateway = Router::new().route(
            "/t.S/Watch",
            post(|| async {
                let body = async_stream::stream! {
                    for _ in 0..(self::reflect::STREAM_MAX + 100) {
                        yield Ok::<_, std::io::Error>(frame(b"\x0a\x01w"));
                    }
                    std::future::pending::<()>().await;
                };
                (
                    [("content-type", "application/grpc-web+proto")],
                    axum::body::Body::from_stream(body),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
        let req: CallReq = serde_json::from_value(json!({
            "url": format!("http://{addr}/t.S/Watch"),
            "root": root.0.to_string_lossy(),
            "proto": "test.proto",
            "reqType": "t.Req",
            "resType": "t.Res",
            "textBody": "name: \"x\"",
            "timeoutMs": 30000,
            "stream": true,
        }))
        .unwrap();
        let resp = call(Json(req)).await;
        let read = async {
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let lines: Vec<Value> = text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            lines
        };
        let lines = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .expect("the stream ran past the cap to the timeout");
        let messages = lines.iter().filter(|l| l.get("message").is_some()).count();
        assert_eq!(messages, self::reflect::STREAM_MAX);
        let result = &lines.last().unwrap()["result"];
        assert_eq!(result["frames"], self::reflect::STREAM_MAX, "{result}");
        assert!(
            result["grpcMessage"]
                .as_str()
                .unwrap()
                .starts_with("stopped after 500 messages"),
            "{result}"
        );
    }

    #[tokio::test]
    async fn a_gateway_stream_that_ends_right_at_the_cap_ends_with_its_status() {
        // exactly STREAM_MAX messages, then the trailers: a whole stream, not one cut short
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nmessage Req { string name = 1; }\nmessage Res { string word = 1; }\n",
        );
        let gateway = Router::new().route(
            "/t.S/Watch",
            post(|| async {
                let body = async_stream::stream! {
                    for _ in 0..self::reflect::STREAM_MAX {
                        yield Ok::<_, std::io::Error>(frame(b"\x0a\x01w"));
                    }
                    let trailers = b"grpc-status:7\r\ngrpc-message:denied\r\n";
                    let mut t = vec![0x80u8];
                    t.extend_from_slice(&(trailers.len() as u32).to_be_bytes());
                    t.extend_from_slice(trailers);
                    yield Ok(t);
                    std::future::pending::<()>().await;
                };
                (
                    [("content-type", "application/grpc-web+proto")],
                    axum::body::Body::from_stream(body),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
        let req: CallReq = serde_json::from_value(json!({
            "url": format!("http://{addr}/t.S/Watch"),
            "root": root.0.to_string_lossy(),
            "proto": "test.proto",
            "reqType": "t.Req",
            "resType": "t.Res",
            "textBody": "name: \"x\"",
            "timeoutMs": 30000,
            "stream": true,
        }))
        .unwrap();
        let resp = call(Json(req)).await;
        let read = async {
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes)
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .collect::<Vec<_>>()
        };
        let lines = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .expect("the stream waited past its trailers");
        let messages = lines.iter().filter(|l| l.get("message").is_some()).count();
        assert_eq!(messages, self::reflect::STREAM_MAX);
        let result = &lines.last().unwrap()["result"];
        assert_eq!(result["grpcStatus"], "7", "{result}");
        assert_eq!(result["grpcMessage"], "denied", "{result}");
    }

    #[tokio::test]
    async fn a_quiet_gateway_stream_at_the_cap_ends_soon_and_says_it_was_still_open() {
        // exactly STREAM_MAX messages, then nothing at all (a watch with nothing new): the call
        // ends shortly after the cap, not at its timeout
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nmessage Req { string name = 1; }\nmessage Res { string word = 1; }\n",
        );
        let gateway = Router::new().route(
            "/t.S/Watch",
            post(|| async {
                let body = async_stream::stream! {
                    for _ in 0..self::reflect::STREAM_MAX {
                        yield Ok::<_, std::io::Error>(frame(b"\x0a\x01w"));
                    }
                    std::future::pending::<()>().await;
                };
                (
                    [("content-type", "application/grpc-web+proto")],
                    axum::body::Body::from_stream(body),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, gateway).await.unwrap() });
        let req: CallReq = serde_json::from_value(json!({
            "url": format!("http://{addr}/t.S/Watch"),
            "root": root.0.to_string_lossy(),
            "proto": "test.proto",
            "reqType": "t.Req",
            "resType": "t.Res",
            "textBody": "name: \"x\"",
            "timeoutMs": 60000,
            "stream": true,
        }))
        .unwrap();
        let began = std::time::Instant::now();
        let resp = call(Json(req)).await;
        let read = async {
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes)
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .collect::<Vec<_>>()
        };
        let lines = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .expect("a quiet stream at the cap waited for its next frame");
        assert!(began.elapsed() < AFTER_CAP + Duration::from_secs(5));
        let messages = lines.iter().filter(|l| l.get("message").is_some()).count();
        assert_eq!(messages, self::reflect::STREAM_MAX);
        let result = &lines.last().unwrap()["result"];
        let note = result["grpcMessage"].as_str().unwrap();
        assert!(
            note.starts_with("stopped after 500 messages") && note.contains("still open"),
            "{result}"
        );
    }

    #[test]
    fn a_json_body_is_the_messages_proto3_json_with_camel_case_names() {
        // Arrange
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t.v1;\nmessage Req { string platform_id = 1; int32 page_size = 2; repeated string tags = 3; }\n",
        );
        // Act
        let json = encode_text_json(
            &root.0,
            "test.proto",
            "t.v1.Req",
            "platform_id: \"50\" page_size: 3 tags: \"a\" tags: \"b\"",
        )
        .unwrap();
        // Assert
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            v,
            json!({ "platformId": "50", "pageSize": 3, "tags": ["a", "b"] })
        );
    }

    #[test]
    fn a_json_body_that_is_not_the_message_is_refused_before_sending() {
        // Arrange
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t.v1;\nmessage Req { string platform_id = 1; }\n",
        );
        // Act
        let err =
            encode_text_json(&root.0, "test.proto", "t.v1.Req", "no_such_field: 1").unwrap_err();
        // Assert
        assert!(err.contains("no_such_field"), "{err}");
    }

    #[test]
    fn a_json_answer_is_indented_and_anything_else_is_shown_as_it_came() {
        // Act
        let pretty = pretty_json(br#"{"status":200,"data":{"slots":[]}}"#);
        let other = pretty_json(b"not json");
        // Assert
        assert_eq!(
            pretty,
            "{\n  \"status\": 200,\n  \"data\": {\n    \"slots\": []\n  }\n}"
        );
        assert_eq!(other, "not json");
    }

    #[test]
    fn conduits_own_timeout_is_a_timeout_not_a_server_status() {
        // Arrange: the status tonic builds when the channel's timeout runs out
        let status = tonic::Status::from_error(Box::new(tonic::TimeoutExpired(())));
        // Act
        let failure = local_failure(&status);
        // Assert
        let (chain, timed_out) = failure.expect("made on this side");
        assert!(timed_out);
        assert_eq!(chain, vec!["Timeout expired".to_string()]);
    }

    #[test]
    fn a_transport_error_after_connecting_is_a_network_failure() {
        let io = std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset by peer",
        );
        let status = tonic::Status::from_error(Box::new(io));
        let (chain, timed_out) = local_failure(&status).expect("made on this side");
        assert!(!timed_out);
        assert!(
            chain.iter().any(|c| c.contains("connection reset")),
            "{chain:?}"
        );
    }

    #[test]
    fn a_status_the_server_sent_stays_a_status() {
        assert!(local_failure(&tonic::Status::not_found("no such user")).is_none());
        assert!(matches!(
            DirectErr::from_status(&tonic::Status::not_found("no such user")),
            DirectErr::Status { code: 5, .. }
        ));
    }

    #[test]
    fn direct_mode_names_what_is_missing() {
        assert_eq!(direct_missing(false, "", ""), None);
        assert_eq!(direct_missing(true, "h:1", "/a.B/C"), None);
        assert_eq!(
            direct_missing(true, "h:1", ""),
            Some("direct mode needs a method (its /package.Service/Method path)")
        );
        assert_eq!(
            direct_missing(true, "", "/a.B/C"),
            Some("direct mode needs a target host:port")
        );
    }

    #[test]
    fn metadata_with_non_ascii_bytes_is_kept() {
        let mut md = tonic::metadata::MetadataMap::new();
        md.insert(
            "x-name",
            tonic::metadata::MetadataValue::try_from("caf\u{e9}".as_bytes()).unwrap(),
        );
        assert_eq!(md_to_obj(&md)["x-name"], "caf\u{e9}");
    }

    #[test]
    fn non_ascii_metadata_is_refused_or_sent_as_bytes_never_dropped() {
        let mut md = tonic::metadata::MetadataMap::new();
        let mut h = HashMap::new();
        h.insert("x-name".to_string(), "line\nbreak".to_string());
        let e = apply_metadata(&mut md, &h).unwrap_err();
        assert!(e.contains("x-name") && e.contains("-bin"), "{e}");
        let mut h = HashMap::new();
        h.insert("bad key".to_string(), "v".to_string());
        assert!(apply_metadata(&mut md, &h).unwrap_err().contains("bad key"));
        let mut h = HashMap::new();
        h.insert("x-utf8".to_string(), "caf\u{e9}".to_string());
        apply_metadata(&mut md, &h).unwrap();
        assert_eq!(md.get("x-utf8").unwrap().as_bytes(), "caf\u{e9}".as_bytes());
        let mut h = HashMap::new();
        h.insert("x-name-bin".to_string(), "caf\u{e9}".to_string());
        h.insert("x-plain".to_string(), "ok".to_string());
        apply_metadata(&mut md, &h).unwrap();
        assert_eq!(
            md.get_bin("x-name-bin")
                .unwrap()
                .to_bytes()
                .unwrap()
                .as_ref(),
            "caf\u{e9}".as_bytes()
        );
        assert_eq!(md.get("x-plain").unwrap(), "ok");
    }

    #[tokio::test]
    async fn a_bad_direct_target_is_not_sent_rather_than_a_server_reply() {
        let req: CallReq = serde_json::from_value(json!({
            "transport": "direct",
            "target": "bad host:1",
            "grpcPath": "/a.B/C",
        }))
        .unwrap();
        let out = match call_direct(&req, Vec::new(), 1000, None).await {
            Err(DirectErr::NotSent(m)) => m,
            _ => panic!("expected a refusal before sending"),
        };
        assert!(out.contains("bad target"), "{out}");
    }

    #[test]
    fn a_long_non_ascii_page_is_cut_without_splitting_a_character() {
        // "€" is 3 bytes, so 2000 falls inside a character
        let mut text = "€".repeat(1000);
        cut_at_char_boundary(&mut text, 2000);
        assert_eq!(text.len(), 1998);
        assert!(text.chars().all(|c| c == '€'));

        let mut short = "ok".to_string();
        cut_at_char_boundary(&mut short, 2000);
        assert_eq!(short, "ok");
    }

    #[test]
    fn a_proto_with_oneofs_nested_messages_and_options_gets_every_field() {
        // Arrange: what the old text reading skipped (a oneof, a nested message and enum, field
        // options) and a client-streaming method whose request type it read as "stream"
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t.v1;\n\
             service S {\n  rpc Get(Req) returns (Res);\n  rpc Watch(Req) returns (stream Res);\n  rpc Up(stream Req) returns (Res);\n}\n\
             message Req {\n  // who asks\n  string user_id = 1;\n  int32 old = 2 [deprecated = true]; // do not use\n\
               oneof by { string name = 3; int64 id = 4; }\n  Inner inner = 5;\n  map<string, int32> counts = 6;\n\
               message Inner { Kind kind = 1; enum Kind { A = 0; B = 1; } }\n}\nmessage Res { optional string v = 1; }\n",
        );
        // Act
        let info = inspect_proto(&root.0, "test.proto");
        // Assert
        assert!(info.warning.is_none(), "{:?}", info.warning);
        assert_eq!(info.pkg, "t.v1");
        let rpcs = &info.services[0].rpcs;
        assert_eq!(rpcs[0].req, "t.v1.Req");
        assert!(rpcs[1].server_stream && !rpcs[1].client_stream);
        assert_eq!(rpcs[2].req, "t.v1.Req");
        assert!(rpcs[2].client_stream);
        let req = info.messages.iter().find(|m| m.name == "t.v1.Req").unwrap();
        let f = |n: &str| req.fields.iter().find(|x| x.name == n).unwrap();
        assert_eq!(f("user_id").comment, "who asks");
        assert_eq!(f("old").comment, "do not use");
        assert_eq!(f("name").oneof.as_deref(), Some("by"));
        assert_eq!(f("id").oneof.as_deref(), Some("by"));
        assert_eq!(f("inner").ty, "t.v1.Req.Inner");
        assert_eq!(f("counts").ty, "map<string,int32>");
        assert!(info.messages.iter().any(|m| m.name == "t.v1.Req.Inner"));
        assert!(info
            .enums
            .iter()
            .any(|e| e.name == "t.v1.Req.Inner.Kind" && e.values == ["A", "B"]));
        // proto3 `optional` is not a choice between fields
        let res = info.messages.iter().find(|m| m.name == "t.v1.Res").unwrap();
        assert_eq!(res.fields[0].oneof, None);
    }

    #[test]
    fn a_proto_that_does_not_compile_still_lists_its_methods_and_says_why() {
        // Arrange: an import that is not there
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nimport \"missing.proto\";\n\
             service S { rpc Up(stream Req) returns (Res); }\n\
             message Req { string a = 1 [json_name = \"x\"]; }\nmessage Res {}\n",
        );
        // Act
        let info = inspect_proto(&root.0, "test.proto");
        // Assert
        assert!(
            info.warning
                .as_deref()
                .unwrap_or("")
                .contains("missing.proto"),
            "{:?}",
            info.warning
        );
        let up = &info.services[0].rpcs[0];
        assert_eq!((up.req.as_str(), up.client_stream), ("Req", true));
        let req = info.messages.iter().find(|m| m.name == "Req").unwrap();
        assert_eq!(req.fields[0].name, "a", "a field with options is kept");
    }

    #[test]
    fn a_proto_mode_body_may_be_proto3_json_or_text() {
        let root = ProtoRoot::new(
            "syntax = \"proto3\";\npackage t;\nmessage Req { string platform_id = 1; int32 n = 2; }\n",
        );
        let from_json = encode_text(
            &root.0,
            "test.proto",
            "t.Req",
            "{\"platformId\": \"7\", \"n\": 2}",
        )
        .unwrap();
        let from_text =
            encode_text(&root.0, "test.proto", "t.Req", "platform_id: \"7\" n: 2").unwrap();
        assert_eq!(from_json, from_text);
        let e = encode_text(&root.0, "test.proto", "t.Req", "{\"nope\": 1}").unwrap_err();
        assert!(e.starts_with("bad request JSON"), "{e}");
    }

    #[test]
    fn a_compressed_or_text_grpc_web_answer_is_read() {
        use std::io::Write;
        // Arrange: one gzip message and the trailers
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"hello").unwrap();
        let packed = gz.finish().unwrap();
        let mut body = vec![0x01];
        body.extend_from_slice(&(packed.len() as u32).to_be_bytes());
        body.extend_from_slice(&packed);
        let trailer = b"grpc-status:0\r\n";
        body.push(0x80);
        body.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
        body.extend_from_slice(trailer);
        // Act
        let (frames, trailers) = deframe(&body, "gzip");
        let (unknown, _) = deframe(&body, "snappy");
        // Assert
        assert_eq!(frames[0].as_deref().unwrap(), b"hello");
        assert_eq!(trailers["grpc-status"], "0");
        assert!(unknown[0].as_ref().unwrap_err().contains("snappy"));
        // grpc-web-text: base64, in pieces as a server flushes them
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let text = format!("{}{}", b64.encode(&body[..3]), b64.encode(&body[3..]));
        assert_eq!(web_text_bytes(text.as_bytes()).unwrap(), body);
    }

    #[tokio::test]
    async fn a_bad_authority_is_refused_before_sending() {
        let tls = TlsOpts {
            skip_verify: false,
            authority: Some("bad host".into()),
        };
        let e = open_channel("127.0.0.1:1", false, &tls, Duration::from_millis(500), None).await;
        assert!(matches!(e, Err(ChannelErr::NotSent(m)) if m.contains("bad authority")));
    }
}
