//! Secrets kept out of Conduit's data file. The file keeps a marker where each secret was
//! (`@@conduit-keychain:<id>@@`) and the system keychain keeps the value: the desktop app uses the
//! macOS Keychain, under its own identifier, every secret and the MCP token in one item (`secrets`):
//! macOS asks whether Conduit may use it once for each new version, not once per secret; the
//! development server (`serve`, the tests) a file of its own in the data folder, so it never
//! touches the user's keychain.
//!
//! Which values are secrets: variables marked secret or named like a credential, fields whose name
//! is a credential's (a connection's password, the Auth box's token), the Auth box's raw header,
//! and the password inside a URL. The window never sees a marker: the store fills them in when it
//! is read and takes the secrets out again when it is written. A secret the keychain will not give
//! (locked, access denied) reaches the window as [`LOCKED`] followed by its marker, so saving it
//! back keeps the marker, and a request that would send it is refused (see `mod.rs`).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use once_cell::sync::Lazy;
use serde_json::Value;

/// What stands in the data file where a secret was.
const MARKER_START: &str = "@@conduit-keychain:";
const MARKER_END: &str = "@@";
/// What the window gets in place of a secret the keychain would not give.
pub const LOCKED: &str = "🔒 locked in Keychain — ";
/// The MCP token's name in the keychain.
pub const MCP_TOKEN: &str = "mcp-token";

/// Where secrets are kept.
enum Backend {
    /// The macOS Keychain, as generic passwords of this service (the app's identifier).
    System { service: String },
    /// A file in the data folder, owner-only: the development server and the tests.
    File,
    /// Memory only: unit tests.
    #[cfg_attr(not(test), allow(dead_code))]
    Memory,
}

static BACKEND: OnceLock<Backend> = OnceLock::new();

/// Keep secrets in the system keychain under `service`: the desktop app, once, before it serves.
pub fn use_system(service: &str) {
    let set = BACKEND.set(Backend::System {
        service: service.to_owned(),
    });
    if set.is_err() {
        eprintln!("keychain: chosen too late; secrets stay where they were first kept this run");
    }
}

/// What a keychain error says when the secret is simply not there (macOS `errSecItemNotFound`).
pub const NOT_FOUND: &str = "not found";

/// Whether a request carries a secret's marker: as written, URL-encoded, or in base64 at any
/// alignment (a locked password the window base64-encoded for Basic auth).
pub fn carries_marker(bytes: &[u8]) -> bool {
    use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    use base64::Engine;
    static FORMS: Lazy<Vec<Vec<u8>>> = Lazy::new(|| {
        let word = b"conduit-keychain";
        let mut forms = vec![word.to_vec()];
        for engine in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
            for k in 0..3usize {
                let mut padded = vec![0u8; k];
                padded.extend_from_slice(word);
                let enc = engine.encode(&padded);
                let skip = [0, 2, 3][k];
                forms.push(enc.as_bytes()[skip..enc.len() - 1].to_vec());
            }
        }
        forms
    });
    FORMS
        .iter()
        .any(|f| bytes.windows(f.len()).any(|w| w == f.as_slice()))
}

fn backend() -> &'static Backend {
    BACKEND.get_or_init(|| {
        if cfg!(test) {
            Backend::Memory
        } else {
            Backend::File
        }
    })
}

/// The service the desktop app's secrets are kept under, for a command that reads one itself.
pub fn system_service() -> Option<&'static str> {
    match backend() {
        Backend::System { service } => Some(service),
        _ => None,
    }
}

/// Values read or written this run, so the keychain is asked once per secret.
static CACHE: Lazy<Mutex<HashMap<String, String>>> = Lazy::new(|| Mutex::new(HashMap::new()));
/// The development server's file and the unit tests' memory, one writer at a time.
static FILE: Mutex<()> = Mutex::new(());
static MEMORY: Lazy<Mutex<HashMap<String, String>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn dev_file() -> std::path::PathBuf {
    super::settings::data_dir().join("conduit-keychain-dev.json")
}

/// The development server keeps the MCP token in its own file, as before, for the connect command
/// and the tests to read.
fn dev_token_file() -> std::path::PathBuf {
    super::settings::data_dir().join("conduit-mcp-token")
}

fn read_dev() -> HashMap<String, String> {
    std::fs::read_to_string(dev_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// The one keychain item every secret (the MCP token too) is kept in.
const VAULT: &str = "secrets";

/// A keychain's items, one by one: the system keychain, or memory in the tests.
trait Items {
    fn get(&self, id: &str) -> Result<String, String>;
    fn set(&self, id: &str, value: &str) -> Result<(), String>;
    fn delete(&self, id: &str);
}

struct SystemItems<'a>(&'a str);

impl Items for SystemItems<'_> {
    fn get(&self, id: &str) -> Result<String, String> {
        system_get(self.0, id)
    }
    fn set(&self, id: &str, value: &str) -> Result<(), String> {
        system_set(self.0, id, value)
    }
    fn delete(&self, id: &str) {
        system_delete(self.0, id)
    }
}

/// The secrets of the `secrets` item, as read this run (None: not read yet). Read once, then
/// written whole on each change: this process is its only writer.
struct Vault(Mutex<Option<HashMap<String, String>>>);

impl Vault {
    const fn new() -> Self {
        Vault(Mutex::new(None))
    }

    fn with<T>(
        &self,
        items: &dyn Items,
        f: impl FnOnce(&mut HashMap<String, String>, &dyn Items) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_none() {
            // not there yet: an empty vault; any other failure (locked, denied) is not taken
            // for empty, so nothing is written over secrets that could not be read
            *held = Some(match items.get(VAULT) {
                Ok(text) => serde_json::from_str(&text)
                    .map_err(|e| format!("the secrets item could not be read ({e})"))?,
                Err(e) if e.starts_with(NOT_FOUND) => HashMap::new(),
                Err(e) => return Err(e),
            });
        }
        f(held.as_mut().expect("read above"), items)
    }

    fn save(all: &HashMap<String, String>, items: &dyn Items) -> Result<(), String> {
        let text = serde_json::to_string(all).map_err(|e| e.to_string())?;
        items.set(VAULT, &text)
    }

    /// The secret `id`: from the vault, or (kept by an older Conduit in an item of its own) moved
    /// into it, its old item deleted.
    fn get(&self, items: &dyn Items, id: &str) -> Result<String, String> {
        self.with(items, |all, items| {
            if let Some(v) = all.get(id) {
                return Ok(v.clone());
            }
            let v = items.get(id)?;
            all.insert(id.to_owned(), v.clone());
            if let Err(e) = Self::save(all, items) {
                // kept where it was; read from there again next time
                all.remove(id);
                return Err(format!(
                    "read from its own item, but not moved into the secrets item ({e})"
                ));
            }
            items.delete(id);
            Ok(v)
        })
    }

    fn set(&self, items: &dyn Items, id: &str, value: &str) -> Result<(), String> {
        self.with(items, |all, items| {
            let before = all.insert(id.to_owned(), value.to_owned());
            Self::save(all, items).inspect_err(|_| {
                // not written: as it was
                match before {
                    Some(b) => all.insert(id.to_owned(), b),
                    None => all.remove(id),
                };
            })
        })
    }

    fn delete(&self, items: &dyn Items, id: &str) {
        let r = self.with(items, |all, items| {
            if all.remove(id).is_some() {
                Self::save(all, items)?;
            }
            Ok(())
        });
        if let Err(e) = r {
            eprintln!("keychain: secret {id} was not removed ({e})");
        }
        // one an older Conduit kept on its own
        items.delete(id);
    }
}

static VAULT_ITEMS: Vault = Vault::new();

/// The secret `id`, or why the keychain would not give it.
pub fn get(id: &str) -> Result<String, String> {
    if let Some(v) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        return Ok(v.clone());
    }
    let value = match backend() {
        Backend::System { service } => VAULT_ITEMS.get(&SystemItems(service), id),
        Backend::File if id == MCP_TOKEN => std::fs::read_to_string(dev_token_file())
            .map(|t| t.trim().to_owned())
            .map_err(|e| e.to_string()),
        Backend::File => {
            let _one = FILE.lock().unwrap_or_else(|e| e.into_inner());
            read_dev()
                .remove(id)
                .ok_or_else(|| format!("{NOT_FOUND}: {id}"))
        }
        Backend::Memory => MEMORY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| format!("{NOT_FOUND}: {id}")),
    }?;
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_owned(), value.clone());
    Ok(value)
}

/// Keep `value` as the secret `id`.
pub fn set(id: &str, value: &str) -> Result<(), String> {
    match backend() {
        Backend::System { service } => VAULT_ITEMS.set(&SystemItems(service), id, value)?,
        Backend::File if id == MCP_TOKEN => {
            super::store::write_atomic(&dev_token_file(), value.as_bytes())
                .map_err(|e| e.to_string())?;
            restrict(&dev_token_file());
        }
        Backend::File => {
            let _one = FILE.lock().unwrap_or_else(|e| e.into_inner());
            let mut all = read_dev();
            all.insert(id.to_owned(), value.to_owned());
            let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
            super::store::write_atomic(&dev_file(), text.as_bytes()).map_err(|e| e.to_string())?;
            restrict(&dev_file());
        }
        Backend::Memory => {
            MEMORY
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.to_owned(), value.to_owned());
        }
    }
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_owned(), value.to_owned());
    Ok(())
}

/// Forget the secret `id`; one already gone is fine.
pub fn delete(id: &str) {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    match backend() {
        Backend::System { service } => VAULT_ITEMS.delete(&SystemItems(service), id),
        Backend::File if id == MCP_TOKEN => {
            let _ = std::fs::remove_file(dev_token_file());
        }
        Backend::File => {
            let _one = FILE.lock().unwrap_or_else(|e| e.into_inner());
            let mut all = read_dev();
            if all.remove(id).is_some() {
                if let Ok(text) = serde_json::to_string_pretty(&all) {
                    let _ = super::store::write_atomic(&dev_file(), text.as_bytes());
                }
            }
        }
        Backend::Memory => {
            MEMORY.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        }
    }
}

/// A new file owner-only (`write_atomic` keeps an old one's mode; this one never had another).
fn restrict(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(target_os = "macos")]
fn system_get(service: &str, id: &str) -> Result<String, String> {
    // errSecItemNotFound by its code, so a Mac in another language reads the same
    security_framework::passwords::get_generic_password(service, id)
        .map_err(|e| {
            if e.code() == -25300 {
                format!("{NOT_FOUND}: {id}")
            } else {
                e.to_string()
            }
        })
        .and_then(|b| String::from_utf8(b).map_err(|e| e.to_string()))
}

#[cfg(target_os = "macos")]
fn system_set(service: &str, id: &str, value: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password(service, id, value.as_bytes())
        .map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
fn system_delete(service: &str, id: &str) {
    let _ = security_framework::passwords::delete_generic_password(service, id);
}

#[cfg(not(target_os = "macos"))]
fn system_get(_: &str, _: &str) -> Result<String, String> {
    Err("no system keychain on this platform".into())
}

#[cfg(not(target_os = "macos"))]
fn system_set(_: &str, _: &str, _: &str) -> Result<(), String> {
    Err("no system keychain on this platform".into())
}

#[cfg(not(target_os = "macos"))]
fn system_delete(_: &str, _: &str) {}

/// `text` with every marker taken out.
fn without_markers(text: &str) -> String {
    static RE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(&format!(
            "{}[^@]*{}",
            regex::escape(MARKER_START),
            regex::escape(MARKER_END)
        ))
        .expect("compiles")
    });
    RE.replace_all(text, " ").into_owned()
}

fn marker(id: &str) -> String {
    format!("{MARKER_START}{id}{MARKER_END}")
}

/// The ids of the markers in `text`, in order.
pub fn marker_ids(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(MARKER_START) {
        let after = &rest[i + MARKER_START.len()..];
        match after.find(MARKER_END) {
            Some(j) => {
                out.push(after[..j].to_owned());
                rest = &after[j + MARKER_END.len()..];
            }
            None => break,
        }
    }
    out
}

/// `s` as it is written inside a JSON string, without the quotes.
fn escaped(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap_or_default();
    q[1..q.len() - 1].to_owned()
}

/// The saved data as the window gets it: each marker replaced by its secret, or by [`LOCKED`]
/// and the marker when the keychain would not give it. The number of those it could not fill.
/// Only the ids this store made are filled: never the MCP token's, whatever a field holds.
pub fn fill(all: Value) -> (Value, usize) {
    let Value::Object(map) = all else {
        return (all, 0);
    };
    let mut locked = 0;
    let out = map
        .into_iter()
        .map(|(k, v)| match v {
            Value::String(text) if text.contains(MARKER_START) => {
                let mut filled = text.clone();
                let mut ids = marker_ids(&text);
                ids.sort();
                ids.dedup();
                for id in ids {
                    let m = marker(&id);
                    let secret = if id == MCP_TOKEN {
                        Err(String::new())
                    } else {
                        get(&id)
                    };
                    let with = match secret {
                        Ok(secret) => escaped(&secret),
                        Err(e) => {
                            // the id and why, never the value: enough to tell a locked keychain
                            // from access refused or a secret that is gone
                            if id.is_empty() {
                                eprintln!("keychain: a damaged marker (no id) in {k}; shown as locked until the field is written again");
                            } else if id != MCP_TOKEN {
                                eprintln!("keychain: secret {id} in {k} could not be read ({e}); shown as locked");
                            }
                            locked += 1;
                            escaped(&format!("{LOCKED}{m}"))
                        }
                    };
                    // every copy at once: the stand-in holds the marker too
                    filled = filled.replace(&m, &with);
                }
                (k, Value::String(filled))
            }
            other => (k, other),
        })
        .collect();
    (Value::Object(out), locked)
}

/// One step of a path into a JSON value.
#[derive(Clone, PartialEq, Debug)]
enum Seg {
    Key(String),
    Index(usize),
}

/// The byte range of every string value in JSON `text` (keys are not values), by its path, in
/// order; `None` when the text is not JSON this reads.
fn string_spans(text: &str) -> Option<Vec<(Vec<Seg>, std::ops::Range<usize>)>> {
    enum Frame {
        Object { key: Option<String>, want_key: bool },
        Array { index: usize },
    }
    let b = text.as_bytes();
    let mut stack: Vec<Frame> = Vec::new();
    let mut out = Vec::new();
    let mut i = 0;
    let path = |stack: &[Frame]| -> Vec<Seg> {
        stack
            .iter()
            .map(|f| match f {
                Frame::Object { key, .. } => Seg::Key(key.clone().unwrap_or_default()),
                Frame::Array { index } => Seg::Index(*index),
            })
            .collect()
    };
    while i < b.len() {
        match b[i] {
            b' ' | b'\n' | b'\r' | b'\t' | b':' => i += 1,
            b'{' => {
                stack.push(Frame::Object {
                    key: None,
                    want_key: true,
                });
                i += 1;
            }
            b'[' => {
                stack.push(Frame::Array { index: 0 });
                i += 1;
            }
            b'}' | b']' => {
                stack.pop()?;
                i += 1;
            }
            b',' => {
                match stack.last_mut()? {
                    Frame::Object { want_key, .. } => *want_key = true,
                    Frame::Array { index } => *index += 1,
                }
                i += 1;
            }
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                if i >= b.len() {
                    return None;
                }
                i += 1;
                let range = start..i;
                match stack.last_mut() {
                    Some(Frame::Object { key, want_key }) if *want_key => {
                        *key = Some(serde_json::from_str::<String>(&text[range]).ok()?);
                        *want_key = false;
                    }
                    _ => out.push((path(&stack), range)),
                }
            }
            _ => i += 1, // a number, true, false or null
        }
    }
    stack.is_empty().then_some(out)
}

/// One secret found in saved data: in the string at `path`, the text `find` (the whole string,
/// or a part of it), which holds `secret`. The secret is replaced by its marker inside `find`.
struct Spot {
    path: Vec<Seg>,
    find: String,
    secret: String,
    /// `find` is a whole JSON string as written (escapes and all), replaced whole by the quoted
    /// marker
    whole_json: bool,
}

/// What looks like a credential inside a string: a URL's password, a query value with a
/// credential name, an `Authorization:`-style header line's value, and in text that is itself
/// JSON (a request body), the values of credential-named fields. `(find, secret)` pairs.
fn parts(s: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for word in s.split_whitespace() {
        if let Some(pw) = super::ai::mask::userinfo_password(word, true) {
            out.push((format!(":{pw}@"), pw, false));
        }
        // a URL's query, or a form body that is one whole (`user=u&password=p`)
        let query = match word.split_once('?') {
            Some((_, q)) => Some(q),
            None if word.contains('=') && !word.contains("://") => Some(word),
            None => None,
        };
        if let Some(query) = query {
            for pair in query.split(['&', '#']) {
                if let Some((k, v)) = pair.split_once('=') {
                    if super::ai::mask::credential_field(k) && !v.is_empty() {
                        out.push((format!("{k}={v}"), v.to_owned(), false));
                    }
                }
            }
        }
    }
    for line in s.lines() {
        if let Some((name, value)) = line.split_once(':') {
            let (name, value) = (name.trim(), value.trim());
            // a header's name: letters, digits, `-`, `_`, `.` (`"password": "x"` in JSON text is
            // the JSON case below; `token=@@conduit-keychain:…@@` is a query with a marker, not a
            // `name: value` line)
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                && super::ai::mask::credential_field(name)
                && !value.is_empty()
            {
                out.push((value.to_owned(), value.to_owned(), false));
            }
        }
    }
    // text that is itself JSON (a request body): each secret by its place, as written
    let t = s.trim();
    if t.starts_with('{') || t.starts_with('[') {
        if let (Ok(inner), Some(spans)) = (serde_json::from_str::<Value>(t), string_spans(t)) {
            let mut found = Vec::new();
            find_spots(&inner, &mut Vec::new(), &mut found);
            for spot in found.into_iter().filter(|f| f.find == f.secret) {
                if let Some((_, range)) = spans.iter().find(|(p, _)| *p == spot.path) {
                    out.push((t[range.clone()].to_owned(), spot.secret, true));
                }
            }
        }
    }
    out
}

/// The secrets in `v`, each where it is: a variable or a row (`name` or `key`, `value`) marked
/// secret or named like a credential, a credential-named field, the Auth box's raw header, and the
/// parts of other strings that look like credentials (see [`parts`]).
fn find_spots(v: &Value, path: &mut Vec<Seg>, out: &mut Vec<Spot>) {
    let whole = |path: &[Seg], s: &str, out: &mut Vec<Spot>| {
        out.push(Spot {
            path: path.to_vec(),
            find: s.to_owned(),
            secret: s.to_owned(),
            whole_json: false,
        });
    };
    match v {
        Value::Object(o) => {
            let label = o
                .get("name")
                .or_else(|| o.get("key"))
                .and_then(Value::as_str);
            let row_secret = label.is_some_and(|n| {
                o.get("secret") == Some(&Value::Bool(true)) || super::ai::mask::credential_field(n)
            });
            // the Auth box: its raw Authorization header is a credential whatever it is called
            let auth_box = o.contains_key("basicPass") && o.contains_key("bearer");
            for (k, child) in o {
                path.push(Seg::Key(k.clone()));
                match child {
                    Value::String(s)
                        if (row_secret && k == "value")
                            || super::ai::mask::credential_field(k)
                            || (auth_box && k == "raw") =>
                    {
                        whole(path, s, out)
                    }
                    _ => find_spots(child, path, out),
                }
                path.pop();
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                path.push(Seg::Index(i));
                find_spots(child, path, out);
                path.pop();
            }
        }
        Value::String(s) => {
            for (find, secret, whole_json) in parts(s) {
                out.push(Spot {
                    path: path.clone(),
                    find,
                    secret,
                    whole_json,
                });
            }
        }
        _ => {}
    }
}

/// The string at `path` in `v`.
fn at<'a>(v: &'a Value, path: &[Seg]) -> Option<&'a str> {
    path.iter()
        .try_fold(v, |v, seg| match seg {
            Seg::Key(k) => v.get(k),
            Seg::Index(i) => v.get(i),
        })?
        .as_str()
}

/// What `take_out` did.
pub struct TakenOut {
    pub data: Value,
    /// secrets the keychain would not take, left in the data as they were
    pub left: Vec<String>,
}

/// The saved data as the file keeps it: each secret moved into the keychain and replaced by its
/// marker in the very string it was found in (nothing else that happens to read the same is
/// touched), and each [`LOCKED`] stand-in back to its marker. A secret already kept keeps its id.
/// With `leave_on_failure`, a secret the keychain will not take stays where it is (moving the old
/// file's secrets on start); without, the whole save fails, so a secret is never written to the
/// file while the keychain refuses it. Text the save cannot read as JSON fails it too, since its
/// secrets could not be found.
pub fn take_out(all: Value, leave_on_failure: bool) -> Result<TakenOut, String> {
    let Value::Object(map) = all else {
        return Ok(TakenOut {
            data: all,
            left: Vec::new(),
        });
    };
    // the ids kept so far, by value: an unchanged secret keeps its place in the keychain
    let known: HashMap<String, String> = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(id, _)| id.as_str() != MCP_TOKEN)
        .map(|(id, v)| (v.clone(), id.clone()))
        .collect();
    let mut left = Vec::new();
    let mut out = serde_json::Map::new();
    let stand_in = escaped(LOCKED);
    for (k, v) in map {
        let text = match v {
            Value::String(t) => t,
            // the window saves every value as text; anything else is kept only if it holds no
            // secret
            other => {
                let mut found = Vec::new();
                find_spots(&other, &mut Vec::new(), &mut found);
                if !found.is_empty() {
                    return Err(format!(
                        "{k} is not saved as text, so its secrets cannot be moved to the Keychain"
                    ));
                }
                out.insert(k, other);
                continue;
            }
        };
        // a locked stand-in goes back to its marker; other text that reads the same stays
        let text = text.replace(&format!("{stand_in}{MARKER_START}"), MARKER_START);
        let t = text.trim_start();
        if !(t.starts_with('{') || t.starts_with('[')) {
            out.insert(k, Value::String(text));
            continue;
        }
        let (Ok(parsed), Some(spans)) = (serde_json::from_str::<Value>(&text), string_spans(&text))
        else {
            if leave_on_failure {
                out.insert(k, Value::String(text));
                continue;
            }
            return Err(format!(
                "{k} could not be read as JSON, so its secrets could not be moved to the Keychain; nothing is saved"
            ));
        };
        // a key twice in one object: the parser keeps the last, the spans the first, so the secret
        // in force could be missed
        let mut paths: Vec<&Vec<Seg>> = spans.iter().map(|(p, _)| p).collect();
        paths.sort_by_key(|p| format!("{p:?}"));
        if paths.windows(2).any(|w| w[0] == w[1]) {
            if leave_on_failure {
                out.insert(k, Value::String(text));
                continue;
            }
            return Err(format!("{k} has a key twice in one object, so its secrets cannot be found for certain; nothing is saved"));
        }
        let mut found = Vec::new();
        find_spots(&parsed, &mut Vec::new(), &mut found);
        // each string's new text, by its place in the text
        let mut rewritten: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for spot in found {
            if spot.secret.is_empty() || spot.secret.contains(MARKER_START) {
                continue;
            }
            // a "secret" that is part of a marker (its id, its closing `@@`) is the marker,
            // already kept: never a new secret, never a marker inside a marker
            let whole = at(&parsed, &spot.path).unwrap_or_default();
            if !without_markers(whole).contains(&spot.find) {
                continue;
            }
            let Some((_, range)) = spans.iter().find(|(p, _)| *p == spot.path) else {
                continue;
            };
            let id = match known.get(&spot.secret) {
                Some(id) => id.clone(),
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    if let Err(e) = set(&id, &spot.secret) {
                        if leave_on_failure {
                            left.push(e);
                            continue;
                        }
                        return Err(format!(
                            "the Keychain would not keep a secret ({e}), so this change is not saved: a secret is never written to the data file. Unlock the Keychain or allow Conduit, then try again"
                        ));
                    }
                    id
                }
            };
            let current = match rewritten.iter().find(|(r, _)| r == range) {
                Some((_, s)) => s.clone(),
                None => at(&parsed, &spot.path).unwrap_or_default().to_owned(),
            };
            let with = if spot.whole_json {
                format!("\"{}\"", marker(&id))
            } else {
                spot.find.replace(&spot.secret, &marker(&id))
            };
            let replaced = current.replace(&spot.find, &with);
            rewritten.retain(|(r, _)| r != range);
            rewritten.push((range.clone(), replaced));
        }
        // from the end, so earlier places stay where they are
        rewritten.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
        let mut text = text;
        for (range, s) in rewritten {
            text.replace_range(range, &format!("\"{}\"", escaped(&s)));
        }
        out.insert(k, Value::String(text));
    }
    Ok(TakenOut {
        data: Value::Object(out),
        left,
    })
}

/// Forget the secrets `before` referred to and `after` does not: a deleted connection's password
/// leaves the keychain with it. The MCP token is never one of them.
pub fn forget_unused(before: &str, after: &str) {
    let kept: HashSet<String> = marker_ids(after).into_iter().collect();
    for id in marker_ids(before) {
        if id != MCP_TOKEN && !kept.contains(&id) {
            delete(&id);
        }
    }
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn string_spans(text: &str) {
        let _ = super::string_spans(text);
    }
}

#[cfg(test)]
mod tests {

    /// A keychain in memory that counts how often it is read.
    #[derive(Default)]
    struct Counted {
        items: Mutex<HashMap<String, String>>,
        reads: std::sync::atomic::AtomicUsize,
    }
    impl Items for Counted {
        fn get(&self, id: &str) -> Result<String, String> {
            self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.items
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or_else(|| format!("{NOT_FOUND}: {id}"))
        }
        fn set(&self, id: &str, value: &str) -> Result<(), String> {
            self.items.lock().unwrap().insert(id.into(), value.into());
            Ok(())
        }
        fn delete(&self, id: &str) {
            self.items.lock().unwrap().remove(id);
        }
    }

    #[test]
    fn secrets_are_one_item_read_once_and_older_items_move_into_it() {
        let kc = Counted::default();
        // two secrets an older Conduit kept one per item
        kc.set("a", "pw-a").unwrap();
        kc.set("b", "pw-b").unwrap();
        let v = Vault::new();
        assert_eq!(v.get(&kc, "a").unwrap(), "pw-a");
        assert_eq!(v.get(&kc, "b").unwrap(), "pw-b");
        // moved: the old items are gone, the one item holds both
        let items = kc.items.lock().unwrap().clone();
        assert!(!items.contains_key("a") && !items.contains_key("b"));
        let all: HashMap<String, String> = serde_json::from_str(&items[VAULT]).unwrap();
        assert_eq!(all.len(), 2);
        // a later run reads the one item once, for every secret
        let later = Vault::new();
        let before = kc.reads.load(std::sync::atomic::Ordering::SeqCst);
        v.set(&kc, "c", "pw-c").unwrap();
        for id in ["a", "b", "c"] {
            later.get(&kc, id).unwrap();
        }
        assert_eq!(
            kc.reads.load(std::sync::atomic::Ordering::SeqCst) - before,
            1
        );
        later.delete(&kc, "a");
        assert!(later.get(&kc, "a").unwrap_err().starts_with(NOT_FOUND));
    }

    #[test]
    fn a_secrets_item_that_cannot_be_read_is_never_written_over() {
        struct Locked(Counted);
        impl Items for Locked {
            fn get(&self, id: &str) -> Result<String, String> {
                if id == VAULT {
                    Err("User interaction is not allowed.".into())
                } else {
                    self.0.get(id)
                }
            }
            fn set(&self, id: &str, value: &str) -> Result<(), String> {
                self.0.set(id, value)
            }
            fn delete(&self, id: &str) {
                self.0.delete(id)
            }
        }
        let kc = Locked(Counted::default());
        kc.0.set(VAULT, r#"{"a":"pw-a"}"#).unwrap();
        let v = Vault::new();
        assert!(v.set(&kc, "b", "pw-b").is_err());
        assert_eq!(kc.0.items.lock().unwrap()[VAULT], r#"{"a":"pw-a"}"#);
    }

    use super::*;
    use serde_json::json;

    fn store(entries: &[(&str, Value)]) -> Value {
        Value::Object(
            entries
                .iter()
                .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
                .collect(),
        )
    }

    #[test]
    fn secrets_leave_the_file_and_come_back_exactly() {
        let all = store(&[
            (
                "conduit.envs.v1",
                json!({ "active": "dev", "envs": [{ "name": "dev", "vars": [
                    { "name": "base", "value": "http://h", "secret": false },
                    { "name": "x", "value": "marked \"secret\" ü", "secret": true },
                    { "name": "API_KEY", "value": "named-like-a-credential" },
                ]}]}),
            ),
            (
                "conduit.db.conns.v1",
                json!([{ "name": "pg", "driver": "postgres", "url": "postgres://u:pa%40ss@h:5432/db", "aiRead": true }]),
            ),
            (
                "conduit.http.tabs.v1",
                json!([{ "auth": { "type": "raw", "bearer": "", "basicUser": "u", "basicPass": "bp-1", "raw": "Digest abc", "oauthClientSecret": "cs-1" }, "id": 12345678901234567890u64 }]),
            ),
            ("conduit.theme.v1", json!("dark")),
        ]);
        let before = all.to_string();
        let taken = take_out(all.clone(), false).unwrap();
        let file = taken.data.to_string();
        for secret in [
            "marked",
            "named-like-a-credential",
            "pa%40ss",
            "bp-1",
            "Digest abc",
            "cs-1",
        ] {
            assert!(
                !file.contains(secret),
                "{secret} stayed in the file: {file}"
            );
        }
        assert!(
            file.contains("http://h")
                && file.contains("12345678901234567890")
                && file.contains("dark")
        );
        let (back, locked) = fill(taken.data);
        assert_eq!(locked, 0);
        assert_eq!(
            back.to_string(),
            before,
            "the window gets back exactly what it saved"
        );
        // saving the same again keeps the same ids
        let again = take_out(back, false).unwrap().data.to_string();
        assert_eq!(marker_ids(&again), marker_ids(&file));
    }

    #[test]
    fn the_http_panels_places_for_a_secret_leave_the_file_too() {
        let all = store(&[(
            "conduit.http.tabs.v1",
            json!([{
                "query": [{ "key": "api_key", "value": "QK-1" }, { "key": "page", "value": "2" }],
                "form": [{ "key": "password", "value": "FP-2" }],
                "headers": "Accept: application/json\nAuthorization: Bearer HB-3\nX-Api-Key: XK-4",
                "url": "https://h/v1?token=UT-5&page=2",
                "body": "{\"user\":\"u\",\"password\":\"BP-6\"}",
                "note": "see https://api.x/s?at=12:30&email=me@x.com",
            }]),
        )]);
        let before = all.to_string();
        let file = take_out(all, false).unwrap().data.to_string();
        for secret in ["QK-1", "FP-2", "HB-3", "XK-4", "UT-5", "BP-6"] {
            assert!(
                !file.contains(secret),
                "{secret} stayed in the file: {file}"
            );
        }
        assert!(
            file.contains("12:30&email=me@x.com"),
            "a URL's query is not a password: {file}"
        );
        assert_eq!(
            fill(serde_json::from_str(&file).unwrap()).0.to_string(),
            before
        );
    }

    #[test]
    fn form_bodies_escaped_json_and_twice_written_keys() {
        let all = store(&[(
            "conduit.http.tabs.v1",
            json!([{ "body": "user=u&password=FORM-PW-1", "raw": "{\"password\":\"ESC\\u0041PED-2\"}" }]),
        )]);
        let file = take_out(all, false).unwrap().data.to_string();
        assert!(!file.contains("FORM-PW-1"), "{file}");
        assert!(!file.contains("PED-2"), "{file}");
        let mut map = serde_json::Map::new();
        map.insert(
            "k".into(),
            Value::String(r#"{"password":"a","password":"b"}"#.into()),
        );
        assert!(take_out(Value::Object(map), false).is_err());
    }

    #[test]
    fn only_the_string_a_secret_was_found_in_changes() {
        // a secret that reads like a key, and like other values
        let all = store(&[(
            "conduit.envs.v1",
            json!({ "envs": [{ "name": "dev", "vars": [
                { "name": "x", "value": "value", "secret": true },
                { "name": "y", "value": "value", "secret": false },
            ]}]}),
        )]);
        let file = take_out(all.clone(), false).unwrap().data.to_string();
        assert_eq!(marker_ids(&file).len(), 1, "{file}");
        assert!(
            file.contains(r#"\"value\":\"value\""#),
            "the other var and the keys stay: {file}"
        );
        // locked, the window still gets whole objects, and the same marker twice is filled twice
        let locked = store(&[(
            "k",
            json!([{ "name": "a", "value": "@@conduit-keychain:11111111-1111-1111-1111-111111111111@@", "secret": true },
                   { "name": "b", "value": "@@conduit-keychain:11111111-1111-1111-1111-111111111111@@", "secret": true }]),
        )]);
        let (shown, n) = fill(locked);
        assert_eq!(n, 1);
        let text = shown.to_string();
        assert_eq!(text.matches("locked in Keychain").count(), 2, "{text}");
        assert!(
            !text.contains("locked in Keychain — 🔒"),
            "stand-ins stacked: {text}"
        );
        // text that merely mentions the stand-in is left alone
        let mention = store(&[("n", json!({ "note": "see 🔒 locked in Keychain — docs" }))]);
        assert_eq!(take_out(mention.clone(), false).unwrap().data, mention);
    }

    #[test]
    fn the_mcp_token_is_never_filled_into_saved_data_nor_forgotten_by_a_save() {
        set(MCP_TOKEN, "tok-tok-tok-tok-tok-tok-tok-tok-tok").unwrap();
        let (shown, _) = fill(store(&[(
            "n",
            json!({ "body": "@@conduit-keychain:mcp-token@@" }),
        )]));
        assert!(!shown.to_string().contains("tok-tok"), "{shown}");
        // a var that equals the token gets an id of its own, and deleting it keeps the token
        let all = store(&[(
            "v",
            json!([{ "name": "x", "value": "tok-tok-tok-tok-tok-tok-tok-tok-tok", "secret": true }]),
        )]);
        let file = take_out(all, false).unwrap().data.to_string();
        assert!(!marker_ids(&file).contains(&MCP_TOKEN.to_string()));
        forget_unused(&format!("{file} {}", marker(MCP_TOKEN)), "");
        assert_eq!(
            get(MCP_TOKEN).unwrap(),
            "tok-tok-tok-tok-tok-tok-tok-tok-tok"
        );
    }

    #[test]
    fn text_that_is_not_json_fails_the_save_rather_than_keep_its_secrets() {
        let all = store(&[]);
        let mut map = all.as_object().unwrap().clone();
        map.insert(
            "k".into(),
            Value::String(r#"[{"name":"x","value":"S-1","secret":true,"bad":"\ud800"}]"#.into()),
        );
        assert!(take_out(Value::Object(map.clone()), false).is_err());
        map.insert("j".into(), json!({ "password": "plain" }));
        map.remove("k");
        assert!(
            take_out(Value::Object(map), false).is_err(),
            "a value that is not text with a secret"
        );
    }

    #[test]
    fn a_secret_the_keychain_will_not_give_stays_a_marker() {
        let file = store(&[(
            "conduit.envs.v1",
            json!({ "envs": [{ "name": "dev", "vars": [{ "name": "x", "value": "@@conduit-keychain:00000000-0000-0000-0000-000000000000@@", "secret": true }] }] }),
        )]);
        let (shown, locked) = fill(file.clone());
        assert_eq!(locked, 1);
        assert!(shown.to_string().contains("locked in Keychain"));
        // saved back as it came, the marker is kept and nothing is written to the keychain
        assert_eq!(take_out(shown, false).unwrap().data, file);
    }

    #[test]
    fn a_deleted_secret_leaves_the_keychain() {
        set("gone-1", "v").unwrap();
        set("kept-1", "w").unwrap();
        forget_unused(
            &format!("{} {}", marker("gone-1"), marker("kept-1")),
            &marker("kept-1"),
        );
        assert!(get("gone-1").is_err());
        assert_eq!(get("kept-1").unwrap(), "w");
    }

    #[test]
    fn a_marker_in_a_query_is_never_taken_for_a_secret_of_its_own() {
        // a Socket.IO handshake query with a token: once its marker is in the text, saving
        // again (unchanged, or with the secret not in this run's cache) keeps one marker,
        // never a marker inside a marker
        let all = store(&[(
            "conduit.ws.saved.v1",
            json!([{ "form": { "sioQuery": "token=tk-1&room=1", "headers": "Authorization: Bearer hd-1" } }]),
        )]);
        let once = take_out(all, false).unwrap().data;
        let text = once.to_string();
        assert!(!text.contains("tk-1") && !text.contains("hd-1"), "{text}");
        CACHE.lock().unwrap().clear();
        let twice = take_out(once.clone(), false).unwrap().data;
        assert_eq!(twice, once, "saving the markers again changed them");
        let ids = marker_ids(&twice.to_string());
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.iter().all(|i| i.len() == 36), "{ids:?}");
    }
}
