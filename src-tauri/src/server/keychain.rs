//! Secrets kept out of Conduit's data file. The file keeps a marker where each secret was
//! (`@@conduit-keychain:<id>@@`) and the system keychain keeps the value: the desktop app uses the
//! macOS Keychain, under its own identifier, every secret and the MCP token in one item (`secrets`):
//! macOS asks whether Conduit may use it once for each new version, not once per secret; the
//! development server (`serve`, the tests) a file of its own in the data folder, so it never
//! touches the user's keychain.
//!
//! Which values are secrets: variables marked secret or named like a credential, fields whose name
//! is a credential's (a connection's password, the Auth box's token), the Auth box's raw header,
//! the password inside a URL, and wherever a user names things (a header line, a query key, a
//! row's name, a field of a request body) every name the window masks too: the two read one list,
//! `src/lib/credential-names.json`, so no value the window treats as a credential is written to
//! the file. The window never sees a marker: the store fills them in when it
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
/// The development server's file as read this run (None: not read yet): read once, then written
/// whole once per batch of changes, as the system keychain's one item is. This process is its only
/// writer.
static DEV: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
/// The unit tests' keychain.
static MEMORY: Lazy<Mutex<HashMap<String, String>>> = Lazy::new(|| Mutex::new(HashMap::new()));

fn dev_file() -> std::path::PathBuf {
    super::settings::data_dir().join("conduit-keychain-dev.json")
}

/// The development server keeps the MCP token in its own file, as before, for the connect command
/// and the tests to read.
fn dev_token_file() -> std::path::PathBuf {
    super::settings::data_dir().join("conduit-mcp-token")
}

/// The development server's secrets, read from its file the first time: a file that is not there
/// is empty, one that cannot be read is an error (never taken for empty, so it is not written over).
fn with_dev<T>(
    f: impl FnOnce(&mut HashMap<String, String>) -> Result<T, String>,
) -> Result<T, String> {
    let mut held = DEV.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() {
        *held = Some(match std::fs::read_to_string(dev_file()) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| format!("{} could not be read ({e})", dev_file().display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(format!("{}: {e}", dev_file().display())),
        });
    }
    f(held.as_mut().expect("read above"))
}

fn write_dev(all: &HashMap<String, String>) -> Result<(), String> {
    let text = serde_json::to_string_pretty(all).map_err(|e| e.to_string())?;
    super::store::write_atomic(&dev_file(), text.as_bytes()).map_err(|e| e.to_string())?;
    restrict(&dev_file());
    Ok(())
}

/// Put `pairs` into `all`, returning what to put back if they cannot be written.
fn insert_all(
    all: &mut HashMap<String, String>,
    pairs: &[(String, String)],
) -> Vec<(String, Option<String>)> {
    pairs
        .iter()
        .map(|(id, v)| (id.clone(), all.insert(id.clone(), v.clone())))
        .collect()
}

/// Undo [`insert_all`] (in reverse, so an id given twice ends as it was before both).
fn put_back(all: &mut HashMap<String, String>, undo: Vec<(String, Option<String>)>) {
    for (id, before) in undo.into_iter().rev() {
        match before {
            Some(b) => all.insert(id, b),
            None => all.remove(&id),
        };
    }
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

    /// Keep every pair with one write of the item, or none of them.
    fn set_many(&self, items: &dyn Items, pairs: &[(String, String)]) -> Result<(), String> {
        self.with(items, |all, items| {
            let undo = insert_all(all, pairs);
            Self::save(all, items).inspect_err(|_| put_back(all, undo))
        })
    }

    /// Forget every id with one write of the item. An id the item does not hold may be one an
    /// older Conduit kept on its own, so that item is deleted; ids the item holds have none (it
    /// was deleted when their secret moved in), so a large batch costs one keychain write.
    fn delete_many(&self, items: &dyn Items, ids: &[String]) {
        let r = self.with(items, |all, items| {
            let removed: Vec<(String, String)> = ids
                .iter()
                .filter_map(|id| all.remove(id).map(|v| (id.clone(), v)))
                .collect();
            let held: HashSet<&str> = removed.iter().map(|(id, _)| id.as_str()).collect();
            for id in ids.iter().filter(|id| !held.contains(id.as_str())) {
                items.delete(id);
            }
            if removed.is_empty() {
                return Ok(());
            }
            Self::save(all, items).inspect_err(|_| {
                // not written: the item still holds them, and so does what this run knows of it
                all.extend(removed.iter().cloned());
            })
        });
        if let Err(e) = r {
            eprintln!("keychain: {} secret(s) were not removed ({e})", ids.len());
        }
    }
}

static VAULT_ITEMS: Vault = Vault::new();

/// The secret `id`, or why the keychain would not give it.
pub fn get(id: &str) -> Result<String, String> {
    if let Some(v) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(id) {
        return Ok(v.clone());
    }
    let value = read_back(id)?;
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_owned(), value.clone());
    Ok(value)
}

/// The secret `id` as the keychain holds it, past what this run has read of it already: to check
/// that a secret just written can be read back. (The system keychain's item is read once a run
/// and written whole on each change, so what it holds is what this run last wrote to it.)
pub fn read_back(id: &str) -> Result<String, String> {
    match backend() {
        Backend::System { service } => VAULT_ITEMS.get(&SystemItems(service), id),
        Backend::File if id == MCP_TOKEN => std::fs::read_to_string(dev_token_file())
            .map(|t| t.trim().to_owned())
            .map_err(|e| e.to_string()),
        Backend::File => with_dev(|all| {
            all.get(id)
                .cloned()
                .ok_or_else(|| format!("{NOT_FOUND}: {id}"))
        }),
        Backend::Memory => MEMORY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| format!("{NOT_FOUND}: {id}")),
    }
}

/// Keep `value` as the secret `id`.
pub fn set(id: &str, value: &str) -> Result<(), String> {
    if id == MCP_TOKEN && matches!(backend(), Backend::File) {
        super::store::write_atomic(&dev_token_file(), value.as_bytes())
            .map_err(|e| e.to_string())?;
        restrict(&dev_token_file());
        CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_owned(), value.to_owned());
        return Ok(());
    }
    set_many(&[(id.to_owned(), value.to_owned())])
}

/// Keep every `(id, value)` pair with one write of the keychain, or none of them: a save that
/// takes thousands of secrets out costs one write, not one per secret.
fn set_many(pairs: &[(String, String)]) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    match backend() {
        Backend::System { service } => VAULT_ITEMS.set_many(&SystemItems(service), pairs)?,
        Backend::File => with_dev(|all| {
            let undo = insert_all(all, pairs);
            write_dev(all).inspect_err(|_| put_back(all, undo))
        })?,
        Backend::Memory => {
            insert_all(&mut MEMORY.lock().unwrap_or_else(|e| e.into_inner()), pairs);
        }
    }
    CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(pairs.iter().cloned());
    Ok(())
}

/// Forget the secret `id`; one already gone is fine.
pub fn delete(id: &str) {
    delete_many(&[id.to_owned()]);
}

/// Forget every one of `ids` with one write of the keychain; ones already gone are fine.
fn delete_many(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            cache.remove(id);
        }
    }
    match backend() {
        Backend::System { service } => VAULT_ITEMS.delete_many(&SystemItems(service), ids),
        Backend::File => {
            if ids.iter().any(|id| id == MCP_TOKEN) {
                let _ = std::fs::remove_file(dev_token_file());
            }
            let r = with_dev(|all| {
                let removed: Vec<(String, String)> = ids
                    .iter()
                    .filter_map(|id| all.remove(id).map(|v| (id.clone(), v)))
                    .collect();
                if removed.is_empty() {
                    return Ok(());
                }
                write_dev(all).inspect_err(|_| all.extend(removed.iter().cloned()))
            });
            if let Err(e) = r {
                eprintln!("keychain: {} secret(s) were not removed ({e})", ids.len());
            }
        }
        Backend::Memory => {
            let mut all = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
            for id in ids {
                all.remove(id);
            }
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

/// The secrets a fill puts back, each read from the keychain once, and how many it could not.
struct Filler {
    got: HashMap<String, Option<String>>,
    locked: usize,
}

impl Filler {
    /// The secret of marker `id` (found in the saved value `k`), or `None` when the keychain will
    /// not give it.
    fn secret(&mut self, id: &str, k: &str) -> Option<String> {
        if let Some(v) = self.got.get(id) {
            return v.clone();
        }
        let secret = if id == MCP_TOKEN {
            Err(String::new())
        } else {
            get(id)
        };
        let v = match secret {
            Ok(secret) => Some(secret),
            Err(e) => {
                // the id and why, never the value: enough to tell a locked keychain from access
                // refused or a secret that is gone
                if id.is_empty() {
                    eprintln!("keychain: a damaged marker (no id) in {k}; shown as locked until the field is written again");
                } else if id != MCP_TOKEN {
                    eprintln!(
                        "keychain: secret {id} in {k} could not be read ({e}); shown as locked"
                    );
                }
                None
            }
        };
        self.got.insert(id.to_owned(), v.clone());
        v
    }

    /// What goes in place of marker `id`, as plain text: the secret, or [`LOCKED`] and the marker
    /// (counted) when the keychain will not give it.
    fn value(&mut self, id: &str, k: &str) -> String {
        self.secret(id, k).unwrap_or_else(|| {
            self.locked += 1;
            format!("{LOCKED}{}", marker(id))
        })
    }
}

/// `text` (a saved value) with each marker that stands for a whole JSON string of a request body
/// (see [`take_out`]: such a body is itself JSON, inside a string of the value) filled with its
/// secret written as that JSON string, so quotes, backslashes and line breaks in it leave the
/// body JSON. Every other marker, and one whose secret the keychain will not give, is left for
/// [`fill`].
fn fill_body_strings(text: &str, k: &str, filler: &mut Filler) -> String {
    let Some(spans) = string_spans(text) else {
        return text.to_owned();
    };
    let mut out = text.to_owned();
    // from the end, so the places before stay where they are
    for (path, range) in spans.iter().rev() {
        let Some(Seg::Key(field)) = path.last() else {
            continue;
        };
        let raw = &text[range.clone()];
        if !body_field(field) || !raw.contains(MARKER_START) {
            continue;
        }
        let Ok(body) = serde_json::from_str::<String>(raw) else {
            continue;
        };
        let t = body.trim_start();
        let offset = body.len() - t.len();
        if !(t.starts_with('{') || t.starts_with('[')) {
            continue;
        }
        let Some(inner) = string_spans(t) else {
            continue;
        };
        let mut filled = body.clone();
        let mut changed = false;
        for (_, r) in inner.iter().rev() {
            let Ok(v) = serde_json::from_str::<String>(&t[r.clone()]) else {
                continue;
            };
            let ids = marker_ids(&v);
            if ids.len() == 1 && v == marker(&ids[0]) {
                // one the keychain will not give stays a marker here: its stand-in is written the
                // same however deep it sits, and `fill` puts it in
                if let Some(secret) = filler.secret(&ids[0], k) {
                    let with = serde_json::to_string(&secret).unwrap_or_default();
                    filled.replace_range(offset + r.start..offset + r.end, &with);
                    changed = true;
                }
            }
        }
        if changed {
            out.replace_range(range.clone(), &format!("\"{}\"", escaped(&filled)));
        }
    }
    out
}

/// The saved data as the window gets it: each marker replaced by its secret, or by [`LOCKED`]
/// and the marker when the keychain would not give it. The number of those it could not fill.
/// Only the ids this store made are filled: never the MCP token's, whatever a field holds.
///
/// A secret goes back written as the place it was taken from is written: inside a string of the
/// value (escaped once), or as a whole JSON string of a request body, which is a string of the
/// value in turn (escaped twice), so the body is JSON again and a later save finds the secret.
pub fn fill(all: Value) -> (Value, usize) {
    let Value::Object(map) = all else {
        return (all, 0);
    };
    let mut filler = Filler {
        got: HashMap::new(),
        locked: 0,
    };
    let out = map
        .into_iter()
        .map(|(k, v)| match v {
            Value::String(text) if text.contains(MARKER_START) => {
                let mut filled = fill_body_strings(&text, &k, &mut filler);
                let mut ids = marker_ids(&filled);
                ids.sort();
                ids.dedup();
                for id in ids {
                    let m = marker(&id);
                    let with = escaped(&filler.value(&id, &k));
                    // every copy at once: the stand-in holds the marker too
                    filled = filled.replace(&m, &with);
                }
                (k, Value::String(filled))
            }
            other => (k, other),
        })
        .collect();
    (Value::Object(out), filler.locked)
}

/// A JSON text an older Conduit broke, made JSON again, or `None` when it cannot be. An older
/// build put a request body's secret back without writing it as a JSON string, so a secret with
/// a quote, a backslash or a line break left the body unreadable, and the next save kept it in
/// the data file as written. Each string that is not valid as written is read as the secret was
/// put in (every character as it is, up to a quote that ends a value) and written as a JSON
/// string; the strings that are valid stay as they are.
fn mend_json(text: &str) -> Option<String> {
    let c: Vec<char> = text.chars().collect();
    // a quote at `at` ends a string: what follows it ends a value or a key
    let ends = |at: usize| {
        let next = c[at + 1..].iter().find(|ch| !ch.is_whitespace());
        matches!(next, None | Some(',' | '}' | ']' | ':'))
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] != '"' {
            out.push(c[i]);
            i += 1;
            continue;
        }
        // the string as JSON reads it
        let mut j = i + 1;
        let mut plain = true;
        while j < c.len() && c[j] != '"' {
            if c[j] == '\\' {
                j += 1;
            } else if (c[j] as u32) < 0x20 {
                plain = false;
            }
            j += 1;
        }
        if j < c.len() && plain && ends(j) {
            let s: String = c[i..=j].iter().collect();
            if serde_json::from_str::<String>(&s).is_ok() {
                out.push_str(&s);
                i = j + 1;
                continue;
            }
        }
        // as an older build put it in: every character as it is, to a quote that ends a value
        let close = (i + 1..c.len()).find(|&k| c[k] == '"' && ends(k))?;
        let raw: String = c[i + 1..close].iter().collect();
        out.push_str(&serde_json::to_string(&raw).ok()?);
        i = close + 1;
    }
    Some(out)
}

/// The saved data with each request body an older Conduit broke (see [`mend_json`]) made JSON
/// again, so the secrets in it can be found and moved to the keychain; how many were mended.
/// The body it broke holds no marker any more (its save found no secret in it, so it kept the
/// text as it came), so a body is mended only when the mended body has a credential-named field
/// with a secret in plain text: what is moved to the keychain is what justifies the change. Every
/// other body, JSON or not (a template, a typo, a negative test), is left byte for byte.
pub fn mend_bodies(all: Value) -> (Value, usize) {
    let Value::Object(map) = all else {
        return (all, 0);
    };
    let mut mended = 0;
    let out = map
        .into_iter()
        .map(|(k, v)| {
            let Value::String(text) = &v else {
                return (k, v);
            };
            let Some(spans) = string_spans(text) else {
                return (k, v);
            };
            let mut fixed = text.clone();
            for (path, range) in spans.iter().rev() {
                let Some(Seg::Key(field)) = path.last() else {
                    continue;
                };
                if !body_field(field) {
                    continue;
                }
                let Ok(body) = serde_json::from_str::<String>(&text[range.clone()]) else {
                    continue;
                };
                let t = body.trim();
                if !(t.starts_with('{') || t.starts_with('['))
                    || serde_json::from_str::<Value>(t).is_ok()
                {
                    continue;
                }
                let Some(good) = mend_json(&body) else {
                    continue;
                };
                // a credential-named JSON field's value, by its place, not yet kept or masked
                let has_secret = parts(&good, Some(field)).iter().any(|(_, s, at)| {
                    at.is_some() && !s.is_empty() && !s.contains(MARKER_START) && !is_masked(s)
                });
                if has_secret && serde_json::from_str::<Value>(good.trim()).is_ok() {
                    fixed.replace_range(range.clone(), &format!("\"{}\"", escaped(&good)));
                    mended += 1;
                }
            }
            (k, Value::String(fixed))
        })
        .collect();
    (Value::Object(out), mended)
}

/// One step of a path into a JSON value.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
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
    /// `find` is a whole JSON string as written (escapes and all) inside the string, at this byte
    /// range of it: replaced there, whole, by the quoted marker
    literal: Option<std::ops::Range<usize>>,
}

/// Where a value sits in saved data: which rule judges the names around it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Place {
    /// Conduit's own saved structure: a field holds a credential by its name's words
    /// ([`credential_field`](super::ai::mask::credential_field): `password`, `api_key`, the Auth
    /// box's `basicPass`), so a Kafka tab's record `key` or a variable called `author` does not.
    Conduit,
    /// Names a user writes one by one, the way a request carries its credentials: a header map,
    /// the HTTP panel's query and form rows, a command's parameters. Judged by the list the
    /// window masks by as well ([`credential_name`]).
    Named,
    /// JSON a user wrote as a request body: its fields by `credential_field`, as Conduit's own.
    Body,
}

/// Fields of Conduit's saved data that hold header lines (`name: value`, one per line): a
/// request's headers, gRPC's extra metadata, a Kafka record's headers, a Pulsar message's
/// properties.
fn header_field(k: &str) -> bool {
    let l = k.to_ascii_lowercase();
    l.ends_with("headers") || l == "metadata" || l == "props"
}

/// Fields that hold an address (`url`, `adminUrl`) or a bare query string (Socket.IO's
/// `sioQuery`). Not `curl` (a command line) nor a database tab's `query` (SQL).
fn url_field(k: &str) -> bool {
    matches!(k, "url" | "uri" | "sioQuery")
        || ["Url", "URL", "Uri"]
            .iter()
            .any(|s| k.len() > s.len() && k.ends_with(s))
}

/// Fields that hold a request body a user wrote (the Auth box's `raw` is its header, found first).
fn body_field(k: &str) -> bool {
    matches!(k, "body" | "raw" | "sseBody" | "sioAuth" | "sioPayload")
}

/// Whether `v`, the value of field `k`, holds names a user writes one by one (see
/// [`Place::Named`]): a header map, a command's parameters, or a list of query or form rows (an
/// object called `form` is a whole request's form, Conduit's own).
fn named_field(k: &str, v: &Value) -> bool {
    match v {
        Value::Array(_) => header_field(k) || matches!(k, "query" | "form" | "params"),
        Value::Object(_) => header_field(k) || k == "params",
        _ => false,
    }
}

/// The fields a name/value row has, and nothing else: an environment's variables, the HTTP
/// panel's query and form rows, a source's entries. A Kafka or Pulsar tab has a `key` and a
/// `value` as well, but its key is the record's (data), and its other fields say it is no row.
const ROW_FIELDS: [&str; 9] = [
    "id",
    "name",
    "key",
    "value",
    "secret",
    "enabled",
    "on",
    "times",
    "description",
];

/// A secret inside a string: `(find, secret, literal)` as in [`Spot`].
type Part = (String, String, Option<std::ops::Range<usize>>);

/// The `name=value` pairs of a query string whose name holds a credential, judged as written
/// and decoded (`api%5Fkey` is `api_key`), as the window's `maskQuery` judges them.
fn query_pairs(q: &str, out: &mut Vec<Part>) {
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded: String = url::form_urlencoded::parse(k.as_bytes())
                .map(|(k, _)| k.into_owned())
                .collect();
            if (credential_name(k) || credential_name(&decoded)) && !v.is_empty() {
                out.push((format!("{k}={v}"), v.to_owned(), None));
            }
        }
    }
}

/// What holds a credential inside a string of Conduit's saved data, by the field it is in
/// (`field`; None for a string inside a header map, a row or a body, whose place said its rule
/// already): the password inside a URL, anywhere, since its shape says what it is; in an address,
/// the values of credential-named query keys; in header lines, the values of credential-named
/// headers; in a request body, the values of credential-named JSON or form fields. Nothing else is
/// judged by its words: a database query, a filter, a message's value, a response or a note is
/// data, whatever names it holds.
fn parts(s: &str, field: Option<&str>) -> Vec<Part> {
    let mut out = Vec::new();
    for word in s.split_whitespace() {
        if let Some(pw) = super::ai::mask::userinfo_password(word, true) {
            out.push((format!(":{pw}@"), pw, None));
        }
    }
    let Some(field) = field else {
        return out;
    };
    if url_field(field) {
        let t = s.trim();
        let query = match t.split_once('?') {
            Some((_, q)) => Some(q),
            // a bare query string (`token=…&room=1`), not an address without one
            None if !t.contains("://") && t.contains('=') => Some(t),
            None => None,
        };
        if let Some(q) = query {
            query_pairs(q.split('#').next().unwrap_or_default(), &mut out);
        }
    } else if header_field(field) {
        for line in s.lines() {
            if let Some((name, value)) = line.split_once(':') {
                let (name, value) = (name.trim(), value.trim());
                // a header's name: letters, digits, `-`, `_`, `.`
                if !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                    && credential_name(name)
                    && !value.is_empty()
                {
                    out.push((value.to_owned(), value.to_owned(), None));
                }
            }
        }
    } else if body_field(field) {
        let t = s.trim();
        let offset = s.len() - s.trim_start().len();
        if t.starts_with('{') || t.starts_with('[') {
            // each secret by its place in the body, as written
            if let (Ok(inner), Some(spans)) = (serde_json::from_str::<Value>(t), string_spans(t)) {
                let mut found = Vec::new();
                find_spots(&inner, None, &mut Vec::new(), &mut found, Place::Body);
                let by_path: HashMap<&Vec<Seg>, &std::ops::Range<usize>> =
                    spans.iter().map(|(p, r)| (p, r)).collect();
                for spot in found.into_iter().filter(|f| f.find == f.secret) {
                    if let Some(range) = by_path.get(&spot.path) {
                        let at = offset + range.start..offset + range.end;
                        out.push((t[(*range).clone()].to_owned(), spot.secret, Some(at)));
                    }
                }
            }
        } else if !t.is_empty() && !t.contains(char::is_whitespace) && t.contains('=') {
            // a form body as one whole (`user=u&password=p`): its fields are named as form rows are
            query_pairs(t, &mut out);
        }
    }
    out
}

/// The secrets in `v`, each where it is (see [`Place`] for how names are judged in each place):
/// a row's value when the row is marked secret or its name holds a credential, a field whose name
/// holds one, the Auth box's raw header, and the parts of strings [`parts`] finds. `field`: the
/// field `v` is the value of.
fn find_spots(
    v: &Value,
    field: Option<&str>,
    path: &mut Vec<Seg>,
    out: &mut Vec<Spot>,
    place: Place,
) {
    let whole = |path: &[Seg], s: &str, out: &mut Vec<Spot>| {
        out.push(Spot {
            path: path.to_vec(),
            find: s.to_owned(),
            secret: s.to_owned(),
            literal: None,
        });
    };
    match v {
        Value::Object(o) => {
            let label = o
                .get("name")
                .or_else(|| o.get("key"))
                .and_then(Value::as_str);
            let row = label.is_some()
                && o.get("value").is_some_and(Value::is_string)
                && o.keys().all(|k| ROW_FIELDS.contains(&k.as_str()));
            // a row named by `key` is judged by its name only where a user names credentials
            // (a query row's `api_key`); elsewhere such a key is data (a Kafka record's)
            let row_secret = row
                && (o.get("secret") == Some(&Value::Bool(true))
                    || label.is_some_and(|n| {
                        (place == Place::Named && credential_name(n))
                            || (o.contains_key("name") && super::ai::mask::credential_field(n))
                    }));
            // the Auth box: its raw Authorization header is a credential whatever it is called
            let auth_box =
                place == Place::Conduit && o.contains_key("basicPass") && o.contains_key("bearer");
            for (k, child) in o {
                path.push(Seg::Key(k.clone()));
                match child {
                    Value::String(s)
                        if (row_secret && k == "value")
                            || super::ai::mask::credential_field(k)
                            || (place == Place::Named && !row && credential_name(k))
                            || (auth_box && k == "raw") =>
                    {
                        whole(path, s, out)
                    }
                    Value::String(s) => {
                        let field = (place == Place::Conduit).then_some(k.as_str());
                        string_spots(s, field, path, out);
                    }
                    _ => {
                        // a header map or a list of query rows holds names a user wrote; what is
                        // inside one of their entries is Conduit's again
                        let inner = match place {
                            Place::Conduit if named_field(k, child) => Place::Named,
                            Place::Named => Place::Conduit,
                            p => p,
                        };
                        find_spots(child, Some(k), path, out, inner);
                    }
                }
                path.pop();
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                path.push(Seg::Index(i));
                match child {
                    Value::String(s) => {
                        string_spots(s, field.filter(|_| place == Place::Conduit), path, out)
                    }
                    // rows in a list keep the list's place: the HTTP panel's query rows are named
                    _ => find_spots(child, field, path, out, place),
                }
                path.pop();
            }
        }
        Value::String(s) => string_spots(s, field.filter(|_| place == Place::Conduit), path, out),
        _ => {}
    }
}

fn string_spots(s: &str, field: Option<&str>, path: &[Seg], out: &mut Vec<Spot>) {
    for (find, secret, literal) in parts(s, field) {
        out.push(Spot {
            path: path.to_vec(),
            find,
            secret,
            literal,
        });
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

/// The list of credential names the window masks by (`src/lib/credential-names.json`, read by
/// `isSensitiveHeader` in `src/lib/share.ts`, which applies the same rule).
#[derive(serde::Deserialize)]
struct CredentialNames {
    words: Vec<String>,
    endings: Vec<String>,
    labels: Vec<String>,
}

static CREDENTIAL_NAMES: Lazy<CredentialNames> = Lazy::new(|| {
    serde_json::from_str(include_str!("../../../src/lib/credential-names.json"))
        .expect("credential-names.json is the list of credential names")
});

/// Whether a name holds a credential by the shared list, judged exactly as `isSensitiveHeader`
/// judges it: split into words where a lower-case letter meets an upper-case one and at anything
/// not a letter; a credential when its letters run together end with one of `endings`, or a word
/// is one of `words` and the last word is not one of `labels`. Whole words only, so `author`,
/// `keyword`, `monkey` and `sessionCount` hold none.
fn list_name(name: &str) -> bool {
    let mut spaced = String::with_capacity(name.len() + 4);
    let mut prev_lower = false;
    for c in name.chars() {
        if prev_lower && c.is_ascii_uppercase() {
            spaced.push(' ');
        }
        prev_lower = c.is_ascii_lowercase();
        spaced.push(c.to_ascii_lowercase());
    }
    let words: Vec<&str> = spaced
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let Some(last) = words.last() else {
        return false;
    };
    let joined = words.concat();
    let list = &*CREDENTIAL_NAMES;
    list.endings.iter().any(|e| joined.ends_with(e.as_str()))
        || (!list.labels.iter().any(|l| l == last)
            && words.iter().any(|w| list.words.iter().any(|x| x == w)))
}

/// Whether a name a user wrote where credentials go (a header, a query key, a form field, a
/// command parameter) holds one: by the window's list, or by the assistant masker's rules
/// ([`credential_field`](super::ai::mask::credential_field)). A header or query value the window
/// masks is never left in the file.
fn credential_name(name: &str) -> bool {
    list_name(name) || super::ai::mask::credential_field(name)
}

/// Whether `v` is a mask rather than a secret: `•••` alone, or after the auth scheme word a masked
/// header keeps (`Bearer •••`, as `maskHeaderValue` in `src/lib/share.ts` writes it).
fn is_masked(v: &str) -> bool {
    let mask = super::ai::mask::MASK;
    let v = v.trim();
    v == mask
        || v.split_once(char::is_whitespace)
            .is_some_and(|(scheme, rest)| {
                ["bearer", "basic", "token", "digest"]
                    .contains(&scheme.to_ascii_lowercase().as_str())
                    && rest.trim() == mask
            })
}

/// What `take_out` did.
pub struct TakenOut {
    pub data: Value,
    /// secrets the keychain would not take, left in the data as they were
    pub left: Vec<String>,
    /// the ids this call put in the keychain, to forget again if the data is not written after all
    pub added: Vec<String>,
}

/// One string of a saved value that changes: its place in the value's text, its text, and each
/// secret found in it with the id it is kept under.
struct Rewrite {
    range: std::ops::Range<usize>,
    current: String,
    edits: Vec<(Spot, String)>,
}

/// One saved value on its way to the file: kept as it is (not text), or its text with what
/// changes in it.
enum Saved {
    Kept(Value),
    Text(String, Vec<Rewrite>),
}

/// The saved data as the file keeps it: each secret moved into the keychain and replaced by its
/// marker in the very string it was found in (nothing else that happens to read the same is
/// touched), and each [`LOCKED`] stand-in back to its marker. A secret already kept keeps its id;
/// the new ones of a call are written to the keychain together, once. With `leave_on_failure`, a
/// secret the keychain will not take stays where it is (moving the old file's secrets on start);
/// without, the whole save fails, so a secret is never written to the file while the keychain
/// refuses it. Text the save cannot read as JSON fails it too, since its secrets could not be
/// found.
pub fn take_out(all: Value, leave_on_failure: bool) -> Result<TakenOut, String> {
    let Value::Object(map) = all else {
        return Ok(TakenOut {
            data: all,
            left: Vec::new(),
            added: Vec::new(),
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
    // the secrets this call found that are not kept yet, by value, with the id each gets
    let mut new: HashMap<String, String> = HashMap::new();
    let stand_in = escaped(LOCKED);
    // each value as text, with what changes in it
    let mut found_in: Vec<(String, Saved)> = Vec::new();
    for (k, v) in map {
        let text = match v {
            Value::String(t) => t,
            // the window saves every value as text; anything else is kept only if it holds no
            // secret
            other => {
                let mut found = Vec::new();
                find_spots(&other, None, &mut Vec::new(), &mut found, Place::Conduit);
                if !found.is_empty() {
                    return Err(format!(
                        "{k} is not saved as text, so its secrets cannot be moved to the Keychain"
                    ));
                }
                found_in.push((k, Saved::Kept(other)));
                continue;
            }
        };
        // a locked stand-in goes back to its marker; other text that reads the same stays
        let text = text.replace(&format!("{stand_in}{MARKER_START}"), MARKER_START);
        let t = text.trim_start();
        if !(t.starts_with('{') || t.starts_with('[')) {
            found_in.push((k, Saved::Text(text, Vec::new())));
            continue;
        }
        let (Ok(parsed), Some(spans)) = (serde_json::from_str::<Value>(&text), string_spans(&text))
        else {
            if leave_on_failure {
                found_in.push((k, Saved::Text(text, Vec::new())));
                continue;
            }
            return Err(format!(
                "{k} could not be read as JSON, so its secrets could not be moved to the Keychain; nothing is saved"
            ));
        };
        // a key twice in one object: the parser keeps the last, the spans the first, so the secret
        // in force could be missed
        let mut by_path: HashMap<&Vec<Seg>, &std::ops::Range<usize>> = HashMap::new();
        if spans.iter().any(|(p, r)| by_path.insert(p, r).is_some()) {
            if leave_on_failure {
                found_in.push((k, Saved::Text(text, Vec::new())));
                continue;
            }
            return Err(format!("{k} has a key twice in one object, so its secrets cannot be found for certain; nothing is saved"));
        }
        let mut found = Vec::new();
        find_spots(&parsed, None, &mut Vec::new(), &mut found, Place::Conduit);
        // each string's changes, by where it starts in the text; each string's text without its
        // markers, worked out once however many secrets it holds
        let mut rewrites: HashMap<usize, Rewrite> = HashMap::new();
        let mut unmarked: HashMap<usize, String> = HashMap::new();
        for spot in found {
            // a value already masked (`•••` or `Bearer •••`, what a kept log or History shows in
            // a credential's place) hides a secret rather than being one: kept as it is, never put
            // in the keychain
            if spot.secret.is_empty()
                || spot.secret.contains(MARKER_START)
                || is_masked(&spot.secret)
            {
                continue;
            }
            let Some(range) = by_path.get(&spot.path) else {
                continue;
            };
            let current = at(&parsed, &spot.path).unwrap_or_default();
            // a "secret" that is part of a marker (its id, its closing `@@`) is the marker,
            // already kept: never a new secret, never a marker inside a marker (a body's JSON
            // string, found by its place, cannot be part of one)
            if spot.literal.is_none()
                && !unmarked
                    .entry(range.start)
                    .or_insert_with(|| without_markers(current))
                    .contains(&spot.find)
            {
                continue;
            }
            let id = match known.get(&spot.secret) {
                Some(id) => id.clone(),
                None => new
                    .entry(spot.secret.clone())
                    .or_insert_with(|| uuid::Uuid::new_v4().to_string())
                    .clone(),
            };
            rewrites
                .entry(range.start)
                .or_insert_with(|| Rewrite {
                    range: (*range).clone(),
                    current: current.to_owned(),
                    edits: Vec::new(),
                })
                .edits
                .push((spot, id));
        }
        found_in.push((k, Saved::Text(text, rewrites.into_values().collect())));
    }
    // every new secret of this save in one write of the keychain
    let pending: Vec<(String, String)> =
        new.iter().map(|(v, id)| (id.clone(), v.clone())).collect();
    let mut left = Vec::new();
    let mut added = Vec::new();
    let refused: HashSet<String> = match set_many(&pending) {
        Ok(()) => {
            added = pending.into_iter().map(|(id, _)| id).collect();
            HashSet::new()
        }
        Err(e) if leave_on_failure => {
            left = vec![e; pending.len()];
            pending.into_iter().map(|(id, _)| id).collect()
        }
        Err(e) => {
            return Err(format!(
                "the Keychain would not keep a secret ({e}), so this change is not saved: a secret is never written to the data file. Unlock the Keychain or allow Conduit, then try again"
            ))
        }
    };
    // the new ids a secret was written in place of: one found twice over (a URL's password inside
    // a body's string that went whole) is not left in the keychain for nothing
    let mut used: HashSet<String> = HashSet::new();
    let mut out = serde_json::Map::new();
    for (k, entry) in found_in {
        let (mut text, mut rewrites) = match entry {
            Saved::Kept(other) => {
                out.insert(k, other);
                continue;
            }
            Saved::Text(text, rewrites) => (text, rewrites),
        };
        // from the end, so earlier places stay where they are
        rewrites.sort_by_key(|r| std::cmp::Reverse(r.range.start));
        for r in rewrites {
            let mut s = r.current;
            let mut changed = false;
            let (mut literals, words): (Vec<_>, Vec<_>) = r
                .edits
                .into_iter()
                .filter(|(_, id)| !refused.contains(id))
                .partition(|(spot, _)| spot.literal.is_some());
            // a body's JSON strings by their place, from the end, before anything moves them
            literals
                .sort_by_key(|(spot, _)| std::cmp::Reverse(spot.literal.as_ref().map(|r| r.start)));
            for (spot, id) in literals {
                if let Some(at) = spot.literal {
                    s.replace_range(at, &format!("\"{}\"", marker(&id)));
                    used.insert(id);
                    changed = true;
                }
            }
            for (spot, id) in words {
                let with = spot.find.replace(&spot.secret, &marker(&id));
                let replaced = s.replace(&spot.find, &with);
                if replaced != s {
                    s = replaced;
                    used.insert(id);
                    changed = true;
                }
            }
            if changed {
                text.replace_range(r.range, &format!("\"{}\"", escaped(&s)));
            }
        }
        out.insert(k, Value::String(text));
    }
    let unused: Vec<String> = added
        .iter()
        .filter(|id| !used.contains(*id))
        .cloned()
        .collect();
    if !unused.is_empty() {
        delete_many(&unused);
        added.retain(|id| used.contains(id));
    }
    Ok(TakenOut {
        data: Value::Object(out),
        left,
        added,
    })
}

/// Forget the secrets `before` referred to and `after` does not, with one write of the keychain:
/// a deleted connection's password leaves the keychain with it. The MCP token is never one of
/// them. How many it forgot.
pub fn forget_unused(before: &str, after: &str) -> usize {
    let kept: HashSet<String> = marker_ids(after).into_iter().collect();
    let mut gone: Vec<String> = marker_ids(before)
        .into_iter()
        .filter(|id| id != MCP_TOKEN && !kept.contains(id))
        .collect();
    gone.sort();
    gone.dedup();
    delete_many(&gone);
    gone.len()
}

/// Forget the ids a save put in the keychain when its data was not written after all.
pub fn forget(ids: &[String]) {
    let ids: Vec<String> = ids.iter().filter(|id| *id != MCP_TOKEN).cloned().collect();
    delete_many(&ids);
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
        v.set_many(&kc, &[("c".into(), "pw-c".into())]).unwrap();
        for id in ["a", "b", "c"] {
            later.get(&kc, id).unwrap();
        }
        assert_eq!(
            kc.reads.load(std::sync::atomic::Ordering::SeqCst) - before,
            1
        );
        later.delete_many(&kc, &["a".into()]);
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
        assert!(v.set_many(&kc, &[("b".into(), "pw-b".into())]).is_err());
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

    /// A request body's secrets with what JSON escapes in them: a quote, a backslash, line breaks
    /// (a PEM key), a tab and a control character.
    const HARD: [&str; 3] = [
        "p\"w\\x",
        "-----BEGIN PRIVATE KEY-----\nABC+/=\nDEF\n-----END PRIVATE KEY-----\n",
        "t\tab\u{1}\\\"end",
    ];

    /// Each form `secret` could take in the data file: as is, and escaped once or twice.
    fn every_form(secret: &str) -> Vec<String> {
        let once = escaped(secret);
        let twice = escaped(&once);
        let mut forms = vec![secret.to_owned(), once, twice];
        // and each line of a PEM key on its own
        forms.extend(
            secret
                .lines()
                .filter(|l| l.len() > 3 && !l.starts_with("-----"))
                .map(str::to_owned),
        );
        forms
    }

    #[test]
    fn a_body_secret_with_quotes_backslashes_and_line_breaks_comes_back_as_json_and_stays_out_of_the_file(
    ) {
        // Arrange: a tab whose JSON body holds each hard secret
        let body = json!({ "user": "u", "password": HARD[0], "privateKey": HARD[1], "client_secret": HARD[2] })
            .to_string();
        let all = store(&[(
            "conduit.http.tabs.v1",
            json!([{ "body": body, "url": "https://h/x" }]),
        )]);
        // Act: saved, read back by the window, saved again as it came
        let file = take_out(all, false).unwrap().data;
        let (back, locked) = fill(file.clone());
        let again = take_out(back.clone(), false).unwrap().data;
        // Assert: the window gets a body that is JSON, with each secret exactly
        assert_eq!(locked, 0);
        let tabs: Value =
            serde_json::from_str(back["conduit.http.tabs.v1"].as_str().unwrap()).unwrap();
        let got: Value = serde_json::from_str(tabs[0]["body"].as_str().unwrap())
            .expect("the body the window gets is JSON");
        assert_eq!(
            (&got["password"], &got["privateKey"], &got["client_secret"]),
            (&json!(HARD[0]), &json!(HARD[1]), &json!(HARD[2]))
        );
        // and the data file never holds one, in any form, after either save
        for saved in [&file, &again] {
            let text = serde_json::to_string_pretty(saved).unwrap();
            for secret in HARD {
                for form in every_form(secret) {
                    assert!(!text.contains(&form), "{form:?} is in the file: {text}");
                }
            }
        }
        assert_eq!(
            marker_ids(&again.to_string()),
            marker_ids(&file.to_string())
        );
        // a secret the keychain will not give: the body is still JSON, and saved back as it
        // came, the marker is kept
        let gone = file
            .to_string()
            .replace(&marker_ids(&file.to_string())[0], "gone-0000");
        let (shown, n) = fill(serde_json::from_str(&gone).unwrap());
        assert_eq!(n, 1);
        let tabs: Value =
            serde_json::from_str(shown["conduit.http.tabs.v1"].as_str().unwrap()).unwrap();
        assert!(serde_json::from_str::<Value>(tabs[0]["body"].as_str().unwrap()).is_ok());
        let kept = take_out(shown, false).unwrap().data.to_string();
        assert!(
            marker_ids(&kept).contains(&"gone-0000".to_string()),
            "{kept}"
        );
    }

    /// Hard secrets of their own (a quote, a backslash, a PEM key's line breaks): the keychain is
    /// shared by tests that run at once, so one test's secrets never take another's ids.
    const MENDED: [&str; 2] = [
        "m\"end\\x",
        "-----BEGIN PRIVATE KEY-----\nMEND+/=\nGHI\n-----END PRIVATE KEY-----\n",
    ];

    #[test]
    fn a_body_an_older_build_broke_is_mended_so_its_secrets_leave_the_file() {
        // Arrange: what an older build left: the secrets put back unescaped, then saved as text,
        // no marker left in it
        let broken = format!(
            "{{\"user\":\"u\",\"password\":\"{}\",\"privateKey\":\"{}\",\"note\":\"a \\\"quoted\\\" word\"}}",
            MENDED[0], MENDED[1]
        );
        assert!(serde_json::from_str::<Value>(&broken).is_err());
        let typo = "{\"a\": {{var}} }";
        // a negative test written by hand, and a broken body whose only credential is already a
        // marker: mending them would move no secret
        let negative = r#"{"name": "O"Brien", "re": "\d+"}"#;
        let kept = r#"{"note": "a "q" word", "token": "@@conduit-keychain:mend-kept-1@@"}"#;
        let all = store(&[(
            "conduit.http.tabs.v1",
            json!([{ "body": broken }, { "body": typo }, { "raw": negative }, { "body": kept }]),
        )]);
        // Act
        let (mended, n) = mend_bodies(all);
        let file = take_out(mended.clone(), false).unwrap().data;
        // Assert: one body mended, its secrets and its valid string exactly; the template and the
        // negative test byte for byte
        assert_eq!(n, 1);
        let raw = mended["conduit.http.tabs.v1"].as_str().unwrap();
        assert!(
            raw.contains(&serde_json::to_string(negative).unwrap()),
            "{raw}"
        );
        let tabs: Value =
            serde_json::from_str(mended["conduit.http.tabs.v1"].as_str().unwrap()).unwrap();
        let got: Value = serde_json::from_str(tabs[0]["body"].as_str().unwrap()).unwrap();
        assert_eq!(
            (&got["password"], &got["privateKey"], &got["note"]),
            (
                &json!(MENDED[0]),
                &json!(MENDED[1]),
                &json!("a \"quoted\" word")
            )
        );
        assert_eq!(tabs[1]["body"], typo);
        assert_eq!(tabs[3]["body"], kept);
        let text = serde_json::to_string_pretty(&file).unwrap();
        for secret in MENDED {
            for form in every_form(secret) {
                assert!(!text.contains(&form), "{form:?} is in the file: {text}");
            }
        }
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
    #[test]
    fn a_masked_value_in_a_kept_log_is_never_taken_for_a_secret() {
        // HTTP History keeps a failed send's record with its credentials already masked: the
        // mask is not a secret, and saving it must not put `•••` in the keychain
        let all = store(&[(
            "conduit.http.history.v1",
            json!([{ "snapshot": { "log": { "request": { "headers": { "authorization": "•••", "x-api-key": "•••" } } } } }]),
        )]);
        let out = take_out(all.clone(), false).unwrap().data;
        // taken out, each would be a keychain marker in its place
        assert_eq!(
            out, all,
            "the masked values stay as they are, nothing put in the keychain"
        );
        // a header masked keeping its scheme word is a mask too
        let all = store(&[(
            "conduit.http.history.v1",
            json!([{ "snapshot": { "log": { "request": { "headers": { "authorization": "Bearer •••", "proxy-authorization": "basic  •••" } } } } }]),
        )]);
        assert_eq!(take_out(all.clone(), false).unwrap().data, all);
        assert!(!is_masked("Bearer real-token") && !is_masked("••• and more"));
    }

    #[test]
    fn every_name_the_window_masks_in_a_request_is_kept_out_of_the_file() {
        // what Send to HTTP carries over from a webhook call: header and query names the window
        // masks by its list (`key`, `X-Webhook-Key`, `sig`), in each place a request holds them;
        // a body's fields are judged by their words (`password` is a credential, `key` is not)
        let tabs = json!([{ "form": {
            "url": "https://h/hook?key=UK-1&sig=US-2&page=2",
            "query": [{ "key": "key", "value": "QK-3" }, { "key": "page", "value": "2" }],
            "headers": "X-Webhook-Key: HK-4\nAccept: application/json",
            "body": "{\"key\":\"BK-5\",\"password\":\"BP-6\",\"order\":7}",
            "bodyKind": "json",
        } }]);
        let all = store(&[("conduit.http.tabs.v1", tabs.clone())]);
        let out = take_out(all, false).unwrap().data.to_string();
        for s in ["UK-1", "US-2", "QK-3", "HK-4", "BP-6"] {
            assert!(!out.contains(s), "{s} left in the file: {out}");
        }
        for kept in ["page=2", "Accept: application/json", "order", "BK-5"] {
            assert!(out.contains(kept), "{kept} is not a secret: {out}");
        }
        // the window's list is read from the file both share
        for name in [
            "X-Webhook-Key",
            "key",
            "x-sig",
            "Session-Id",
            "JSESSIONID",
            "my_passwd",
            "accessToken",
        ] {
            assert!(credential_name(name), "{name}");
        }
        for name in [
            "page",
            "signal",
            "design",
            "Accept",
            "author",
            "authorId",
            "keyword",
            "monkey",
            "monkey-1",
            "keys",
            "sessionCount",
            "token_count",
        ] {
            assert!(!credential_name(name), "{name}");
        }
    }

    #[test]
    fn ordinary_data_that_merely_reads_like_a_credential_stays_in_the_file() {
        // the data a user works with: a variable and a row named with a credential's letters in
        // them, a query and a filter, a Kafka tab's record, History's response and request bodies.
        // None of it is a credential, so none of it may depend on the keychain to be saved.
        let all = store(&[
            (
                "conduit.envs.v1",
                json!({ "envs": [{ "name": "dev", "vars": [
                    { "name": "author", "value": "bob", "secret": false },
                    { "name": "keyword", "value": "shoes", "secret": false },
                ]}]}),
            ),
            (
                "conduit.db.tabs.v1",
                json!([
                    { "query": "SELECT * FROM posts WHERE author='bob' AND token_count=5" },
                    { "query": "db.users.find({\n authorId: 5,\n sessionCount: 3\n})", "filter": "{\n authorId: 5,\n sessionCount: 3\n}" },
                    { "query": "UPDATE t SET token='x' WHERE password = 'y'" },
                ]),
            ),
            (
                "conduit.kafka.tabs.v1",
                json!({ "tabs": [{ "id": 1, "topic": "orders", "key": "monkey-1", "value": "{\"order\":1}", "headers": "trace: abc" }] }),
            ),
            (
                "conduit.http.history.v1",
                json!([{
                    "form": { "method": "POST", "url": "https://h/x?keyword=shoes&author=bob", "headers": "Author: bob", "body": "author: bob", "query": [{ "key": "author", "value": "bob" }] },
                    "snapshot": { "body": "{\"keys\":\"a,b\",\"author\":\"zed\",\"monkey\":\"m\"}" },
                }]),
            ),
        ]);
        let taken = take_out(all.clone(), false).unwrap();
        assert!(taken.added.is_empty(), "nothing was a secret");
        assert_eq!(taken.data, all, "the data stays as it was");
    }

    #[test]
    fn a_save_writes_the_keychain_once_however_many_secrets_it_has() {
        // thousands of credential fields in one History body: one write of the keychain, and
        // forgetting them all again is one more
        struct Writes(Counted, std::sync::atomic::AtomicUsize);
        impl Items for Writes {
            fn get(&self, id: &str) -> Result<String, String> {
                self.0.get(id)
            }
            fn set(&self, id: &str, value: &str) -> Result<(), String> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.0.set(id, value)
            }
            fn delete(&self, id: &str) {
                self.0.delete(id)
            }
        }
        let kc = Writes(Counted::default(), Default::default());
        let v = Vault::new();
        let pairs: Vec<(String, String)> = (0..3000)
            .map(|i| (format!("id-{i}"), format!("pw-{i}")))
            .collect();
        v.set_many(&kc, &pairs).unwrap();
        assert_eq!(kc.1.load(std::sync::atomic::Ordering::SeqCst), 1);
        let ids: Vec<String> = pairs.into_iter().map(|(id, _)| id).collect();
        v.delete_many(&kc, &ids);
        assert_eq!(kc.1.load(std::sync::atomic::Ordering::SeqCst), 2);
        let left: HashMap<String, String> =
            serde_json::from_str(&kc.0.items.lock().unwrap()[VAULT]).unwrap();
        assert!(left.is_empty());

        // and take_out itself stays quick on such a body (it once compared every secret's place
        // with every string's)
        let rows: Vec<Value> = (0..3000)
            .map(|i| json!({ "password": format!("bulk-{i}"), "qty": i }))
            .collect();
        let all = store(&[(
            "conduit.http.history.v1",
            json!([{ "form": { "body": Value::Array(rows).to_string() } }]),
        )]);
        let started = std::time::Instant::now();
        let taken = take_out(all, false).unwrap();
        assert_eq!(taken.added.len(), 3000);
        assert!(!taken.data.to_string().contains("bulk-"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        forget(&taken.added);
    }

    #[test]
    fn a_secret_given_twice_in_one_save_is_kept_once() {
        let all = store(&[(
            "conduit.envs.v1",
            json!({ "envs": [{ "name": "a", "vars": [{ "name": "x", "value": "same-secret-1", "secret": true }] },
                             { "name": "b", "vars": [{ "name": "y", "value": "same-secret-1", "secret": true }] }] }),
        )]);
        let taken = take_out(all, false).unwrap();
        assert_eq!(taken.added.len(), 1);
        let ids = marker_ids(&taken.data.to_string());
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1]);
    }
}
