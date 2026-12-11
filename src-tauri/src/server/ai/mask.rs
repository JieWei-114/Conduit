//! Masking what reaches the AI assistant: which names and values are credentials, the secrets the
//! user saved, and every form they can take in a response (encoded, inside JSON in text, in a
//! URL), blanked before anything goes to the assistant's provider.

use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde_json::{json, Value};

/// The mask put where a secret was.
pub const MASK: &str = "•••";

/// Whether a variable's name says it holds a credential the user may have forgotten to mark: a
/// credential field's name, one ending in `key` (`STRIPE_KEY`), or one that mixes ASCII letters
/// with others (`Pаssword` with a Cyrillic а reads as a password to a person; `环境` does not mix).
/// The same rule hides a variable from `connections` and masks its value everywhere else.
pub(super) fn credential_variable(name: &str) -> bool {
    let mixed = name.chars().any(|c| c.is_ascii_alphabetic())
        && name.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
    credential_field(name) || name_parts(name).last().is_some_and(|p| p == "key") || mixed
}

/// Whether a setting looks like a secret: its key's last part is a credential's name, the value
/// is a secret Conduit keeps, or it is shaped like one (a URL's password, an Authorization value,
/// a long token, a JWT).
pub(crate) fn looks_secret(key: &str, value: &str) -> bool {
    // any part of the path: `vault kv get`'s `data.data.db`, `password.current`, `passwords[0]`;
    // unless the last part only labels it (`auth.type`, `password.policy`)
    let parts: Vec<&str> = key
        .split(['.', '/', '[', ']', '"'])
        .filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()))
        .collect();
    let last_label = parts
        .last()
        .is_some_and(|l| name_parts(l).last().is_some_and(|w| is_label(w)));
    if !last_label
        && parts
            .iter()
            .any(|p| credential_field(p) || credential_variable(p))
    {
        return true;
    }
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    static JWT: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"^eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}$")
            .expect("compiles")
    });
    JWT.is_match(v)
        || !credential_parts(v).is_empty()
        || masker().raw.iter().any(|s| s == v)
        || hex_key(&parts, v)
}

/// Whether `v` is a long hex string under a name that does not call it an id or a digest:
/// an HMAC key, a salt or an encryption key written in hex (`SIGNING=4f3c…`) looks exactly like
/// one, while a commit, a trace id or an image digest says what it is in its name.
fn hex_key(parts: &[&str], v: &str) -> bool {
    const IDS: [&str; 26] = [
        "id",
        "ids",
        "uuid",
        "guid",
        "oid",
        "sha",
        "sha1",
        "sha256",
        "sha512",
        "md5",
        "hash",
        "hashes",
        "digest",
        "checksum",
        "sum",
        "commit",
        "rev",
        "revision",
        "trace",
        "span",
        "etag",
        "fingerprint",
        "build",
        "version",
        "ref",
        "image",
    ];
    v.len() >= 32
        && v.chars().all(|c| c.is_ascii_hexdigit())
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && v.chars().any(|c| c.is_ascii_digit())
        && !parts
            .iter()
            .any(|p| name_parts(p).iter().any(|w| IDS.contains(&w.as_str())))
}

/// What looks like a credential inside a plain value: an Authorization header's credential, a
/// URL's password (with or without a scheme), a query value with a credential name, and a long
/// token (20 or more letters and digits with both in it, as in a webhook's path).
pub(crate) fn credential_parts(value: &str) -> Vec<String> {
    let v = value.trim();
    let mut out = Vec::new();
    let lower = v.to_ascii_lowercase();
    if let Some(w) = ["bearer ", "basic ", "token ", "digest "]
        .iter()
        .find(|w| lower.starts_with(*w))
    {
        // one word after the scheme: `token validation failed` is a sentence
        let rest = v[w.len()..].trim();
        if rest.len() >= 8 && !rest.contains(char::is_whitespace) {
            out.push(rest.to_owned());
        }
    }
    if let Some(pw) = userinfo_password(v, false) {
        out.push(pw);
    }
    if let Some((_, query)) = v.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, val)) = pair.split_once('=') {
                if credential_field(k) && !val.is_empty() {
                    out.push(val.to_owned());
                }
            }
        }
    }
    for run in v.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=')))
    {
        // hex alone is an id (a git SHA, a trace id, a digest, a UUID), not a token
        let hex = run.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        if run.chars().count() >= 20
            && !hex
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic())
        {
            out.push(run.to_owned());
        }
    }
    out
}

/// The words of a name: split at anything but letters and digits and at camelCase, lower case.
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in name.chars() {
        if !ch.is_alphanumeric() {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
        cur.extend(ch.to_lowercase());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Whether a name's last word says what kind of thing it describes rather than holding it:
/// `auth_type`, `password_policy`, `token_url`, `password_file`, `session_count`.
fn is_label(word: &str) -> bool {
    const LABELS: [&str; 36] = [
        "id",
        "ids",
        "count",
        "at",
        "time",
        "timeout",
        "ttl",
        "type",
        "mode",
        "kind",
        "method",
        "url",
        "uri",
        "enabled",
        "name",
        "length",
        "len",
        "expiry",
        "expires",
        "version",
        "prefix",
        "header",
        "policy",
        "store",
        "strength",
        "required",
        "hint",
        "file",
        "path",
        "rotation",
        "expiration",
        "algorithm",
        "format",
        "provider",
        "source",
        "location",
    ];
    LABELS.contains(&word)
}

/// Whether a field name in saved data or in what the assistant reads holds a credential, judged
/// by its words: `password`, `api_key`, `accessToken`, `X-Auth-Token` do; `credit`, `passenger`,
/// `author_id`, a Kafka record's `key`, `session_count` or `authType` do not.
pub(crate) fn credential_field(name: &str) -> bool {
    let parts = name_parts(name);
    let Some(last) = parts.last() else {
        return false;
    };
    if is_label(last) {
        return false;
    }
    // short words that hold a credential only as the name's last word: `REDIS_PW`, `user_pin`,
    // `SENTRY_DSN` do, `dsn_host` or `salt_rounds` (a setting about it) do not
    const LAST: [&str; 6] = [
        "pw", "pin",
        // what a hash is keyed or seasoned with is as secret as a password
        "salt", "pepper", "hmac",
        // a Sentry or database DSN carries its key or password inside
        "dsn",
    ];
    if LAST.contains(&last.as_str()) {
        return true;
    }
    const WORDS: [&str; 23] = [
        "pass",
        "password",
        "passwords",
        "passwd",
        "passphrase",
        "pwd",
        "secret",
        "secrets",
        "token",
        "tokens",
        "cookie",
        "cookies",
        "bearer",
        "signature",
        "sig",
        "credential",
        "credentials",
        "creds",
        "auth",
        "authorization",
        "session",
        "jwt",
        "otp",
    ];
    let has = |w: &str| parts.iter().any(|p| p == w);
    let joined: String = parts.concat();
    WORDS.iter().any(|w| has(w))
        || (has("key")
            && ["api", "access", "private", "secret", "signing", "client", "master", "encryption", "hmac"]
                .iter()
                .any(|w| has(w)))
        // run together, as JSON keys often are (`accesstoken`, `apikey`)
        || ["password", "passwords", "passwd", "token", "secret", "apikey", "accesskey", "privatekey", "credential"]
            .iter()
            .any(|w| joined.ends_with(w))
}

/// Every value saved anywhere in Conduit that the assistant must not see (see
/// [`collect_secrets`]).
fn known_secrets() -> Vec<String> {
    let Some(Value::Object(all)) = crate::server::store::saved_now() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for v in all.values() {
        let parsed = v
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        collect_secrets(parsed.as_ref().unwrap_or(v), &mut out);
    }
    out.sort();
    out.dedup();
    out
}

/// The shortest value a credential-shaped name makes a secret when the user did not mark it:
/// shorter ones (`true`, `3600`, `user`) are settings, and masking them would garble the text.
const GUESSED_SECRET_MIN: usize = 8;

/// The shortest value the user's secret mark makes a secret, as in the window.
const MARKED_SECRET_MIN: usize = 4;

/// The secrets in saved data `v`: variables marked secret, variables and fields whose name is a
/// credential's (an Auth box's token, a connection's password), and the password inside any URL.
fn collect_secrets(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            // a variable: { name, value, secret }
            if let (Some(name), Some(value)) = (
                o.get("name").and_then(Value::as_str),
                o.get("value").and_then(Value::as_str),
            ) {
                if o.get("secret") == Some(&Value::Bool(true)) {
                    push_secret(value, MARKED_SECRET_MIN, out);
                } else if credential_variable(name) {
                    push_secret(value, GUESSED_SECRET_MIN, out);
                    // and the credential inside it on its own (a DSN's password is written
                    // without the rest of the DSN as often as with it)
                    for part in credential_parts(value) {
                        push_secret(&part, MARKED_SECRET_MIN, out);
                    }
                } else {
                    // what `connections` masks in a plain value is masked everywhere too
                    for part in credential_parts(value) {
                        push_secret(&part, MARKED_SECRET_MIN, out);
                    }
                }
            }
            for (k, v) in o {
                if let Some(s) = v.as_str() {
                    if credential_field(k) {
                        push_secret(s, GUESSED_SECRET_MIN, out);
                    }
                }
                collect_secrets(v, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect_secrets(v, out)),
        Value::String(s) => {
            for word in s.split_whitespace() {
                if let Some(pw) = userinfo_password(word, true) {
                    push_secret(&pw, MARKED_SECRET_MIN, out);
                }
            }
        }
        _ => {}
    }
}

fn push_secret(value: &str, min: usize, out: &mut Vec<String>) {
    let v = value.trim();
    if v.chars().count() >= min {
        out.push(v.to_owned());
        // a header value's credential without its scheme word (`Bearer abc` → `abc`)
        if let Some((_, rest)) = v.split_once(char::is_whitespace) {
            if rest.trim().chars().count() >= min {
                out.push(rest.trim().to_owned());
            }
        }
    }
}

/// The password in `user:password@host` in `s`. With `scheme`, only after `scheme://`; without,
/// also with none (`u:p@h:5432/db`), but never in `mailto:` or an image's `@sha256:` digest. Only
/// in the authority: an `@` in the path or the query (`?email=me@x.com`) is not one.
pub(crate) fn userinfo_password(s: &str, scheme: bool) -> Option<String> {
    let start = match s.find("://") {
        Some(i) => i + 3,
        None if scheme => return None,
        None => 0,
    };
    if s[..start].to_ascii_lowercase().starts_with("mailto:")
        || s.to_ascii_lowercase().starts_with("mailto:")
    {
        return None;
    }
    let rest = &s[start..];
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let at = authority.rfind('@')?;
    if authority[at + 1..].starts_with("sha") {
        return None;
    }
    let (_, pw) = authority[..at].split_once(':')?;
    (!pw.is_empty()).then(|| pw.to_owned())
}

/// The forms a secret is commonly carried in besides as written: URL-encoded, and base64 (and
/// base64url) at each of the three alignments, so `Basic base64(user:pass)` hides `pass` too.
fn encoded_forms(secret: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
    use base64::Engine;
    let bytes = secret.as_bytes();
    let json = serde_json::to_string(secret).unwrap_or_default();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut out: Vec<String> = vec![
        url::form_urlencoded::byte_serialize(bytes).collect(),
        STANDARD.encode(bytes),
        // as written inside a JSON string (`p\"ss`), and as hex
        json[1..json.len() - 1].to_owned(),
        hex.to_ascii_uppercase(),
        hex,
    ];
    for engine in [&STANDARD_NO_PAD, &URL_SAFE_NO_PAD] {
        for k in 0..3usize {
            // `k` bytes before the secret: the characters that depend on the secret alone
            let mut padded = vec![0u8; k];
            padded.extend_from_slice(bytes);
            let enc = engine.encode(&padded);
            let skip = [0, 2, 3][k];
            let drop_last = usize::from(padded.len() % 3 != 0);
            if enc.len() > skip + drop_last {
                out.push(enc[skip..enc.len() - drop_last].to_owned());
            }
            if k == 0 {
                out.push(enc);
            }
        }
    }
    out
}

/// Masks every secret it was built with, in a single pass over a text.
pub(crate) struct Masker {
    /// the secrets as written, for what has to be decoded before it can be searched
    raw: Vec<String>,
    finder: Option<aho_corasick::AhoCorasick>,
    /// for each pattern: a short secret, masked only as a whole word (`user` not in `username`)
    whole_word: Vec<bool>,
}

impl Masker {
    pub(super) fn new(secrets: &[String]) -> Self {
        let mut patterns: Vec<(String, bool)> = Vec::new();
        for s in secrets {
            let len = s.chars().count();
            if len < MARKED_SECRET_MIN {
                continue;
            }
            patterns.push((s.clone(), len < GUESSED_SECRET_MIN));
            for f in encoded_forms(s) {
                if f.len() >= 6 && f != *s {
                    patterns.push((f, false));
                }
            }
        }
        patterns.sort();
        patterns.dedup_by(|a, b| a.0 == b.0);
        let finder = (!patterns.is_empty()).then(|| {
            aho_corasick::AhoCorasick::builder()
                .match_kind(aho_corasick::MatchKind::LeftmostLongest)
                .build(patterns.iter().map(|p| &p.0))
                .expect("plain strings build")
        });
        Masker {
            raw: secrets
                .iter()
                .filter(|s| s.chars().count() >= MARKED_SECRET_MIN)
                .cloned()
                .collect(),
            finder,
            whole_word: patterns.iter().map(|p| p.1).collect(),
        }
    }

    fn mask(&self, text: &str) -> String {
        let text = &self.mask_basic(text);
        let Some(f) = &self.finder else {
            return text.to_owned();
        };
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for m in f.find_iter(text) {
            if self.whole_word[m.pattern().as_usize()]
                && (word(text[..m.start()].chars().next_back())
                    || word(text[m.end()..].chars().next()))
            {
                continue;
            }
            out.push_str(&text[last..m.start()]);
            out.push_str(MASK);
            last = m.end();
        }
        out.push_str(&text[last..]);
        out
    }
}

impl Masker {
    /// `text` with each `Basic <base64>` credential masked whole when it decodes to text holding a
    /// secret: a short password's base64 pieces are too short to search for on their own.
    fn mask_basic(&self, text: &str) -> String {
        use base64::Engine;
        static BASIC: Lazy<regex::Regex> = Lazy::new(|| {
            regex::Regex::new(r"(?i)\bbasic\s+([A-Za-z0-9+/]{4,}={0,2})").expect("compiles")
        });
        if self.raw.is_empty() {
            return text.to_owned();
        }
        BASIC
            .replace_all(text, |c: &regex::Captures| {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(&c[1])
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                if self.raw.iter().any(|s| decoded.contains(s.as_str())) {
                    format!("{}{MASK}", &c[0][..c[0].len() - c[1].len()])
                } else {
                    c[0].to_owned()
                }
            })
            .into_owned()
    }
}

/// The masker for what is saved now: built again only when the store file changes, so a wait
/// that checks every message on a busy topic does not read and parse the store each time.
pub(super) fn masker() -> std::sync::Arc<Masker> {
    use std::sync::Arc;
    /// the store file's modified time and length, and the masker built from it
    type Built = (u64, Option<std::time::SystemTime>, u64, Arc<Masker>);
    static CACHE: Lazy<Mutex<Option<Built>>> = Lazy::new(|| Mutex::new(None));
    let meta = std::fs::metadata(crate::server::store::file()).ok();
    // this process's writes, and the file's time and size for an edit made elsewhere
    let stamp = (
        crate::server::store::WRITES.load(std::sync::atomic::Ordering::SeqCst),
        meta.as_ref().and_then(|m| m.modified().ok()),
        meta.as_ref().map_or(0, |m| m.len()),
    );
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((w, t, len, m)) = cache.as_ref() {
        if (*w, *t, *len) == stamp {
            return m.clone();
        }
    }
    let m = Arc::new(Masker::new(&known_secrets()));
    *cache = Some((stamp.0, stamp.1, stamp.2, m.clone()));
    m
}

/// `v` as the assistant may read it: every saved secret masked wherever it appears (keys too),
/// fields with credential names blanked, and, inside text that is itself JSON (a body, a payload,
/// a value), those fields' values masked too. The text is masked as written, never parsed and
/// written back, so numbers keep every digit.
pub fn mask_for_ai(v: Value) -> Value {
    mask_with(v, &masker(), false)
}

/// `text` as the assistant may read it (see [`mask_for_ai`]).
pub fn mask_text_for_ai(text: &str) -> String {
    mask_string(text, &masker(), false)
}

/// Notes the user and the assistant wrote (tasks, memory, summaries, the inbox) as the assistant
/// reads them: every saved secret, a token after `Bearer`, a JWT and a URL's password masked as
/// anywhere, but after a credential's name (`token:`, `secret =`) only a value shaped like a
/// secret. A note names settings and talks about tokens (`token: REQUEST_SIGNING.verify.requesters`,
/// `access token: rotated daily`); masked like data, it would stop making sense.
pub fn mask_notes_for_ai(v: Value) -> Value {
    mask_with(v, &masker(), true)
}

/// `text` as [`mask_notes_for_ai`] reads it.
pub fn mask_notes_text_for_ai(text: &str) -> String {
    mask_string(text, &masker(), true)
}

/// The first part of a note that would be masked, and why: what the user sees when memory turns
/// text down as a secret.
pub fn secret_in_note(text: &str) -> Option<String> {
    let masked = mask_string(text, &masker(), true);
    if masked == text {
        return None;
    }
    // the stretch that differs, widened to whole words, with a few words of what came before
    let start = text
        .bytes()
        .zip(masked.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let tail = text
        .bytes()
        .rev()
        .zip(masked.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let end = text.len().saturating_sub(tail).max(start);
    let mut from = text[..start]
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    from = text[..from]
        .trim_end()
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    let mut to = end;
    while to < text.len() && !text.is_char_boundary(to) {
        to += 1;
    }
    let around = &text[from..to];
    let shown: String = around.chars().take(60).collect();
    // the secret itself is not repeated: only its name and its first characters
    let hidden = mask_string(&shown, &masker(), true);
    Some(hidden)
}

/// Whether an item of a flat list reads as a field's name holding a credential (`password` in a
/// Redis hash), not a line of text that happens to end in such a word (a log line).
fn field_name_like(item: &str) -> bool {
    item.len() <= 64 && !item.contains(char::is_whitespace) && credential_field(item)
}

/// Whether a value after a credential's name is shaped like a secret, rather than a word, a
/// setting's name or a placeholder: long, or letters and digits mixed, or base64 or hex.
fn secret_shaped(v: &str) -> bool {
    let v = v.trim();
    let placeholder = (v.starts_with("{{") && v.ends_with("}}"))
        || (v.starts_with('<') && v.ends_with('>'))
        || v.starts_with("${")
        || v.chars().all(|c| "*•x.X-_".contains(c));
    if placeholder {
        return false;
    }
    // a setting's or a constant's name: words joined by `.`, `_`, `-` or `/`, no digits
    let name_like = v
        .chars()
        .all(|c| c.is_ascii_alphabetic() || "._-/".contains(c));
    if name_like {
        return v.len() >= 32 && !v.contains(['.', '_', '/', '-']);
    }
    let letters = v.chars().any(|c| c.is_ascii_alphabetic());
    let digits = v.chars().any(|c| c.is_ascii_digit());
    let b64 = v.len() >= 16
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c));
    (v.len() >= 6 && letters && digits) || v.len() >= 24 || b64
}

fn mask_with(v: Value, m: &Masker, notes: bool) -> Value {
    let blanks = |v: &Value| match v {
        Value::String(s) => !notes || secret_shaped(s),
        Value::Number(_) => !notes,
        _ => false,
    };
    match v {
        Value::String(s) => Value::String(mask_string(&s, m, notes)),
        Value::Array(a) => {
            // a flat list of fields and values (a Redis hash as HGETALL gives it): a value after a
            // credential's name, field and value taken in pairs, is blanked as in an object
            let blank: Vec<bool> = (0..a.len())
                .map(|i| {
                    i % 2 == 1 && a[i - 1].as_str().is_some_and(field_name_like) && blanks(&a[i])
                })
                .collect();
            Value::Array(
                a.into_iter()
                    .zip(blank)
                    .map(|(v, b)| {
                        if b {
                            json!(MASK)
                        } else {
                            mask_with(v, m, notes)
                        }
                    })
                    .collect(),
            )
        }
        Value::Object(o) => {
            // a Kubernetes Secret read as JSON: its data's keys are the user's own names
            let secret = o.get("kind").and_then(Value::as_str) == Some("Secret");
            let mut out = serde_json::Map::new();
            for (k, v) in o {
                if secret && (k == "data" || k == "stringData") && v.is_object() {
                    let data = v.as_object().into_iter().flatten();
                    let masked = data.map(|(k, _)| (m.mask(k), json!(MASK))).collect();
                    out.insert(k, Value::Object(masked));
                    continue;
                }
                let blank = credential_field(&k) && blanks(&v);
                let v = if blank {
                    json!(MASK)
                } else {
                    mask_with(v, m, notes)
                };
                // a key can be a value too (results by URL: `https://h/health?token=…`), so what
                // is shaped like a credential in it is masked as in any text; two keys masked
                // alike stay two
                let base = m.mask(&k);
                // a field name is short and plain: only what could hold a value is looked at
                let base = if base.len() >= 20 || base.contains([':', '=', '@', '/', ' ']) {
                    credentials_in(&base, notes)
                } else {
                    base
                };
                let mut key = base.clone();
                let mut n = 2;
                while out.contains_key(&key) {
                    key = format!("{base} ({n})");
                    n += 1;
                }
                out.insert(key, v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn mask_string(s: &str, m: &Masker, notes: bool) -> String {
    let mut fields = Vec::new();
    embedded_json_fields(s, &mut fields);
    if notes {
        fields.retain(|f| secret_shaped(f));
    }
    let masked = if fields.is_empty() {
        m.mask(s)
    } else {
        m.mask(&Masker::new(&fields).mask(s))
    };
    credentials_in(&masked, notes)
}

#[cfg(any(test, fuzzing))]
fn credentials_in_text(text: &str) -> String {
    credentials_in(text, false)
}

/// `text` with the values under `data:` and `stringData:` masked when it is a Kubernetes Secret
/// as YAML (`kubectl get secret -o yaml`): its keys are the user's own names, so the credential
/// names the rest goes by do not catch them. Other text is given back as it is.
fn secret_data_in_yaml(text: &str) -> std::borrow::Cow<'_, str> {
    static KIND: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r"(?m)^\s*kind:\s*Secret\s*$").expect("compiles"));
    if !KIND.is_match(text) {
        return std::borrow::Cow::Borrowed(text);
    }
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut out = Vec::new();
    // the indentation of the `data:` line whose block is being read
    let mut block: Option<usize> = None;
    for line in text.split('\n') {
        let body = line.trim();
        if let Some(at) = block {
            if body.is_empty() || indent(line) > at {
                // `key: value` keeps its key; a line of a multi-line value goes whole
                let masked = match body.split_once(':') {
                    Some((k, v))
                        if !k.contains(' ')
                            && !v.trim().is_empty()
                            && !matches!(v.trim(), "|" | ">" | "|-" | ">-") =>
                    {
                        format!("{}{k}: {MASK}", &line[..indent(line)])
                    }
                    Some((k, _)) if !k.contains(' ') => line.to_owned(),
                    _ if body.is_empty() => line.to_owned(),
                    _ => format!("{}{MASK}", &line[..indent(line)]),
                };
                out.push(masked);
                continue;
            }
            block = None;
        }
        let key = body.trim_start_matches("- ");
        if matches!(key, "data:" | "stringData:") {
            block = Some(indent(line) + (body.len() - key.len()));
        }
        out.push(line.to_owned());
    }
    std::borrow::Cow::Owned(out.join("\n"))
}

/// `text` with what is shaped like a credential masked, whether or not Conduit knows it: the
/// token after `Bearer`/`Basic`/`Token`, a JWT, the value after a credential-named key
/// (`password=…`, `api_key: …`, `"secret": "…"`), a URL's password, a cookie's values. For text
/// from elsewhere (a log line, a command's output) that holds secrets Conduit never saved. With
/// `notes`, a value after a credential's name only when shaped like one ([`secret_shaped`]).
fn credentials_in(text: &str, notes: bool) -> String {
    static SCHEME: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)\b(bearer|basic|digest|token)(\s+)([A-Za-z0-9._~+/=-]{8,})")
            .expect("compiles")
    });
    static JWT: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}")
            .expect("compiles")
    });
    static KEY_VALUE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(
            r#"([A-Za-z0-9_.-]{2,40})(["']?[ \t]*[:=][ \t]*)(?:"([^"]*)"|'([^']*)'|([^\s;&"'{}]+))"#,
        )
        .expect("compiles")
    });
    static USERINFO: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r"(://[^\s/:@]+:)[^\s/@]+@").expect("compiles"));
    static COOKIE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)\b((?:set-)?cookie\s*:\s*)((?:[^=;\s]+=[^;\s]*;?\s*)+)")
            .expect("compiles")
    });
    // a private key block, its BEGIN and END lines kept (to its end, when the text is cut there)
    static PEM: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(
            r"(-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----)(?s:.*?)(-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
        )
        .expect("compiles")
    });
    // tokens that say what they are by their prefix, wherever they stand: AWS access key ids,
    // GitHub, GitLab, Slack, OpenAI and Anthropic, Stripe, Google API, npm and SendGrid keys, a
    // Slack webhook's path
    static PREFIXED: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(concat!(
            r"\b(?:A3T[A-Z0-9]|AKIA|ASIA|AGPA|AIDA|AROA|ANPA|ANVA|AIPA)[A-Z0-9]{16}\b",
            r"|\bgh[pousr]_[A-Za-z0-9]{30,}\b|\bgithub_pat_[A-Za-z0-9_]{30,}",
            r"|\bgl(?:pat|dt|rt|ptt|cbt|ft|oas)-[A-Za-z0-9_-]{20,}",
            r"|\bxox[abposre]-[A-Za-z0-9-]{10,}|\bxapp-[A-Za-z0-9-]{10,}",
            r"|\bsk-(?:proj-|ant-[a-z0-9]+-|svcacct-)?[A-Za-z0-9_-]{20,}",
            r"|\b[rsp]k_(?:live|test)_[A-Za-z0-9]{16,}|\bwhsec_[A-Za-z0-9]{20,}",
            r"|\bAIza[0-9A-Za-z_-]{35}|\bnpm_[A-Za-z0-9]{36}\b",
            r"|\bSG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}",
            r"|hooks\.slack\.com/services/[A-Za-z0-9/_-]+",
        ))
        .expect("compiles")
    });
    let t = PEM.replace_all(text, |c: &regex::Captures| {
        format!("{}\n{MASK}\n{}", &c[1], c.get(2).map_or("", |m| m.as_str()))
    });
    let t = PREFIXED.replace_all(&t, MASK);
    let t = secret_data_in_yaml(&t);
    // a token after the scheme, not a word: `basic authentication is off` stays
    let t = SCHEME.replace_all(&t, |c: &regex::Captures| {
        let tok = &c[3];
        if tok
            .chars()
            .any(|ch| ch.is_ascii_digit() || "._~+/=-".contains(ch))
            || tok.len() >= 20
        {
            format!("{}{}{MASK}", &c[1], &c[2])
        } else {
            c[0].to_owned()
        }
    });
    let t = JWT.replace_all(&t, MASK);
    let t = USERINFO.replace_all(&t, format!("${{1}}{MASK}@"));
    // each cookie's value, its name and attributes kept
    let t = COOKIE.replace_all(&t, |c: &regex::Captures| {
        let pairs = c[2]
            .split_inclusive(';')
            .map(|p| match p.split_once('=') {
                Some((name, rest)) => {
                    let tail = &rest[rest.trim_end_matches([';', ' ']).len()..];
                    format!("{name}={MASK}{tail}")
                }
                None => p.to_owned(),
            })
            .collect::<String>();
        format!("{}{pairs}", &c[1])
    });
    KEY_VALUE
        .replace_all(&t, |c: &regex::Captures| {
            // quoted: to the closing quote; plain: to the next space, `;` or `&`
            let (value, shown) = match (c.get(3), c.get(4), c.get(5)) {
                (Some(v), _, _) => (v.as_str(), format!("\"{MASK}\"")),
                (_, Some(v), _) => (v.as_str(), format!("'{MASK}'")),
                (_, _, Some(v)) => (v.as_str(), MASK.to_owned()),
                _ => return c[0].to_owned(),
            };
            if credential_field(&c[1])
                && value != MASK
                && !value.is_empty()
                && (!notes || secret_shaped(value))
            {
                format!("{}{}{shown}", &c[1], &c[2])
            } else {
                // not a credential's name, but its value may hold one (`msg: password=…`); the
                // value is shorter than the match, so this ends
                let inner = credentials_in(value, notes);
                if inner == value {
                    c[0].to_owned()
                } else {
                    let at = value.as_ptr() as usize - c[0].as_ptr() as usize;
                    format!("{}{inner}{}", &c[0][..at], &c[0][at + value.len()..])
                }
            }
        })
        .into_owned()
}

/// The values of credential-named fields in every JSON object or array inside `s`: the whole
/// text, one per line (NDJSON, a log), or one inside a line (`body={"password":…}`). Looks at the
/// first megabyte, and tries at most a thousand starts, so a large text stays quick.
fn embedded_json_fields(s: &str, out: &mut Vec<String>) {
    let limit = s.len().min(1 << 20);
    let mut tries = 0;
    let mut i = 0;
    while i < limit && tries < 1000 {
        let Some(off) = s[i..limit].find(['{', '[']) else {
            break;
        };
        let start = i + off;
        tries += 1;
        let mut stream = serde_json::Deserializer::from_str(&s[start..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(v)) => {
                fields_to_mask(&v, out);
                i = start + stream.byte_offset().max(1);
            }
            _ => i = start + 1,
        }
    }
}

/// The values of credential-named fields in `v`, at any depth, as written and as written inside
/// JSON text.
fn fields_to_mask(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(o) => {
            // a Kubernetes Secret (`kubectl get secret -o json`): every value of its data, whatever
            // the keys are called
            if o.get("kind").and_then(Value::as_str) == Some("Secret") {
                for data in ["data", "stringData"] {
                    for v in o
                        .get(data)
                        .and_then(Value::as_object)
                        .into_iter()
                        .flat_map(|d| d.values())
                    {
                        if let Some(s) = v.as_str().filter(|s| !s.trim().is_empty()) {
                            out.push(s.to_owned());
                            out.push(json_escaped(s));
                        }
                    }
                }
            }
            for (k, v) in o {
                match v {
                    Value::String(s) if credential_field(k) && !s.trim().is_empty() => {
                        out.push(s.clone());
                        out.push(json_escaped(s));
                    }
                    Value::Number(n) if credential_field(k) => out.push(n.to_string()),
                    // JSON kept as a string inside JSON (a Secret's `last-applied-configuration`
                    // annotation under `-o json`): its fields are written escaped once more
                    Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
                        if let Ok(inner) = serde_json::from_str::<Value>(s) {
                            let mut found = Vec::new();
                            fields_to_mask(&inner, &mut found);
                            for f in found {
                                out.push(json_escaped(&f));
                                out.push(f);
                            }
                        }
                    }
                    _ => fields_to_mask(v, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| fields_to_mask(v, out)),
        _ => {}
    }
}

/// `s` as it stands inside a JSON string, without the quotes.
fn json_escaped(s: &str) -> String {
    let escaped = serde_json::to_string(s).unwrap_or_default();
    escaped[1..escaped.len() - 1].to_owned()
}

/// Whether any text in `v` contains `needle`: how a wait matches what it waits for, on what the
/// assistant would read, so a guess cannot find out a masked value one character at a time.
pub fn has_text(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Array(a) => a.iter().any(|v| has_text(v, needle)),
        Value::Object(o) => o
            .iter()
            .any(|(k, v)| k.contains(needle) || has_text(v, needle)),
        Value::Number(n) => n.to_string().contains(needle),
        _ => false,
    }
}

/// A value the user saved as plain, as the assistant may see it in `connections`: secrets it
/// carries masked, along with what looks like a credential in it (a URL's user and password, a
/// query value with a credential name, a long token in a path such as a webhook's).
pub(super) fn scrub_shown(value: &str, m: &Masker) -> String {
    let mut out = m.mask(value);
    // a URL's user and password taken out; one the parser does not read (`jdbc:…`, no scheme)
    // keeps its user with the password masked
    if let Ok(mut u) = url::Url::parse(&out) {
        if u.has_host() && (!u.username().is_empty() || u.password().is_some()) {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            out = u.to_string();
        }
    }
    if let Some(pw) = userinfo_password(&out, false) {
        out = out.replacen(&format!(":{pw}@"), &format!(":{MASK}@"), 1);
    }
    if let Some((head, query)) = out.split_once('?') {
        let masked: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, _)) if credential_field(k) => format!("{k}={MASK}"),
                _ => pair.to_owned(),
            })
            .collect();
        out = format!("{head}?{}", masked.join("&"));
    }
    // a run of 20 or more letters and digits with both in it reads as a token
    let mut shown = String::with_capacity(out.len());
    let mut run = String::new();
    let flush = |run: &mut String, shown: &mut String| {
        let token = run.chars().count() >= 20
            && run.chars().any(|c| c.is_ascii_digit())
            && run.chars().any(|c| c.is_ascii_alphabetic());
        shown.push_str(if token { MASK } else { run.as_str() });
        run.clear();
    };
    for c in out.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '=') {
            run.push(c);
        } else {
            flush(&mut run, &mut shown);
            shown.push(c);
        }
    }
    flush(&mut run, &mut shown);
    shown
}

/// Entry points for the fuzz targets in `fuzz/`: built only by `cargo fuzz` (`--cfg fuzzing`).
#[cfg(fuzzing)]
pub mod fuzz {
    pub fn credentials_in_text(text: &str) -> String {
        super::credentials_in_text(text)
    }
    pub fn userinfo_password(s: &str) {
        let _ = super::userinfo_password(s, true);
        let _ = super::userinfo_password(s, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn notes_keep_setting_names_and_talk_of_tokens_and_lose_real_values() {
        let m = Masker::new(&["SAVED-s3cret".to_string()]);
        let note = |t: &str| mask_string(t, &m, true);
        // a setting's name, a placeholder, prose about tokens: kept
        for t in [
            "token: REQUEST_SIGNING.verify.requesters",
            "auth: REQUEST_SIGNING.verify.requesters must list promotion",
            "access token: rotated daily",
            "LOG_FILTER=info,promotion=debug",
            "secret: {{api_key}}",
            "password: <ask the user>",
        ] {
            assert_eq!(note(t), t, "{t}");
        }
        // values shaped like secrets, a saved secret, a JWT: masked
        for (t, gone) in [
            ("password: hunter2", "hunter2"),
            ("token=9f8e7d6c5b4a39281706", "9f8e7d6c5b4a39281706"),
            ("uses SAVED-s3cret for it", "SAVED-s3cret"),
            (
                "Authorization: Bearer abcdefghij0123456789",
                "abcdefghij0123456789",
            ),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJl",
                "eyJhbGciOiJIUzI1NiJ9",
            ),
        ] {
            assert!(!note(t).contains(gone), "{t} -> {}", note(t));
        }
        // data stays strict: a log line's `token: anything` is masked
        assert_eq!(mask_string("token: rotated", &m, false), "token: •••");
    }

    #[test]
    fn a_note_turned_down_as_a_secret_says_which_part_without_repeating_it() {
        assert_eq!(
            secret_in_note("token: REQUEST_SIGNING.verify.requesters"),
            None
        );
        let part =
            secret_in_note("Login for UAT: user admin, password: hunter2x, then open the page")
                .unwrap();
        assert!(
            part.contains("password") && !part.contains("hunter2x"),
            "{part}"
        );
    }

    #[test]
    fn a_hash_as_a_flat_list_has_its_credential_values_blanked() {
        let v = mask_with(
            json!(["name", "ann", "password", "hunter2-not-saved", "age", "41"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v, json!(["name", "ann", "password", MASK, "age", "41"]));
        // a credential's name as a value is no field name: what follows it is a field again
        let v = mask_with(
            json!(["kind", "password", "password", "x1y2z3w4"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v, json!(["kind", "password", "password", MASK]));
        // lines of a log are no hash: a line ending in such a word leaves the next one whole
        let v = mask_with(
            json!(["12:00 rotated the access token", "12:01 listening on :8080"]),
            &Masker::new(&[]),
            false,
        );
        assert_eq!(v[1], "12:01 listening on :8080");
    }

    /// `secret` as `how` writes it: as is, URL-encoded, base64 after a short prefix (as in
    /// `Basic base64(user:pass)`), base64url, inside a JSON string, or hex.
    fn encode(secret: &str, how: usize, prefix: &str) -> String {
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        use base64::Engine;
        match how {
            0 => secret.to_owned(),
            1 => url::form_urlencoded::byte_serialize(secret.as_bytes()).collect(),
            2 => STANDARD.encode(format!("{prefix}{secret}")),
            3 => URL_SAFE_NO_PAD.encode(secret),
            4 => serde_json::to_string(secret).unwrap(),
            5 => secret.bytes().map(|b| format!("{b:02x}")).collect(),
            _ => secret.bytes().map(|b| format!("{b:02X}")).collect(),
        }
    }

    /// Whether any word of `text` reads back as `secret`: as is, URL-decoded, base64 or
    /// base64url decoded, or hex decoded.
    fn reveals(text: &str, secret: &str) -> bool {
        use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
        use base64::Engine;
        if text.contains(secret) {
            return true;
        }
        text.split(|c: char| c.is_whitespace() || c == '•')
            .any(|w| {
                let w = w.trim_matches('"');
                let url: String = url::form_urlencoded::parse(format!("x={w}").as_bytes())
                    .map(|(_, v)| v.into_owned())
                    .collect();
                let b64 = |e: &base64::engine::GeneralPurpose| {
                    e.decode(w.trim_end_matches('='))
                        .map(|b| String::from_utf8_lossy(&b).contains(secret))
                        .unwrap_or(false)
                };
                let hex = (0..w.len() / 2)
                    .map(|i| {
                        w.get(2 * i..2 * i + 2)
                            .and_then(|h| u8::from_str_radix(h, 16).ok())
                    })
                    .collect::<Option<Vec<u8>>>()
                    .is_some_and(|b| String::from_utf8_lossy(&b).contains(secret));
                url.contains(secret) || b64(&STANDARD_NO_PAD) || b64(&URL_SAFE_NO_PAD) || hex
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 1500, ..ProptestConfig::default() })]

        #[test]
        fn a_secret_never_reads_back_from_what_the_assistant_gets(
            secret in "[A-Za-z0-9!#%&()*+,./:;<=>?@_~-]{8,24}",
            how in 0usize..7,
            prefix in prop::sample::select(vec!["", "u:", "ab:", "user:"]),
            before in "[a-z =:{,]{0,20}",
            after in "[a-z =:},]{0,20}",
        ) {
            let text = format!("{before} {} {after}", encode(&secret, how, prefix));
            let shown = Masker::new(std::slice::from_ref(&secret)).mask(&text);
            prop_assert!(!reveals(&shown, &secret), "{secret:?} as {how} in {text:?} became {shown:?}");
        }

        #[test]
        fn masking_never_panics(text in "\\PC{0,300}", secrets in prop::collection::vec("\\PC{0,12}", 0..4)) {
            let m = Masker::new(&secrets);
            let _ = m.mask(&text);
            let _ = mask_string(&text, &m, false);
            let _ = scrub_shown(&text, &m);
        }
    }

    #[test]
    fn ordinary_names_and_short_settings_are_not_secrets() {
        for name in [
            "password",
            "api_key",
            "accessToken",
            "X-Auth-Token",
            "client_secret",
            "apikey",
            "sessionToken",
            "Authorization",
            "REDIS_PW",
            "user_pin",
            "SALT",
            "pepper",
            "hmacKey",
            "SENTRY_DSN",
        ] {
            assert!(credential_field(name), "{name}");
        }
        for name in [
            "credit",
            "credit_limit",
            "passenger",
            "author_id",
            "author",
            "key",
            "session_count",
            "authType",
            "数量",
            "keyword",
            "token_count",
            "pinned",
            "dsn_host",
            "salt_rounds",
        ] {
            assert!(!credential_field(name), "{name}");
        }
        let saved = json!({ "envs": [{ "name": "dev", "vars": [
            { "name": "author", "value": "jiewei" },
            { "name": "sessionTimeout", "value": "3600" },
            { "name": "cacheKeyPrefix", "value": "user" },
            { "name": "环境", "value": "staging" },
            { "name": "token", "value": "short" },
            { "name": "mail", "value": "mailto:alice@example.com" },
            { "name": "image", "value": "node:20-alpine@sha256:abc" },
        ]}]});
        let mut out = Vec::new();
        collect_secrets(&saved, &mut out);
        assert!(out.is_empty(), "{out:?}");
        // a short marked secret (the user's own mark, as in the window) is masked as a word,
        // never inside one
        let m = Masker::new(&["user".to_string()]);
        assert_eq!(m.mask("username user"), format!("username {MASK}"));
    }

    #[test]
    fn what_connections_hides_is_masked_everywhere() {
        let saved = json!({ "envs": [{ "name": "dev", "vars": [
            { "name": "STRIPE_KEY", "value": "sk_live_abcdefgh" },
            { "name": "Pаssword", "value": "cyrillic-pw-1" },
            { "name": "HEADER", "value": "Bearer hb-token-1" },
            { "name": "DSN", "value": "u:dsn-pw-1@h:5432/db" },
            { "name": "HOOK", "value": "https://h/services/T0/B0/abcdefghij0123456789xyz" },
            { "name": "SIGNED", "value": "https://h/x?sig=qs-sig-1&page=2" },
        ]}]});
        let mut found = Vec::new();
        collect_secrets(&saved, &mut found);
        let m = Masker::new(&found);
        let out = m.mask("sk_live_abcdefgh cyrillic-pw-1 hb-token-1 dsn-pw-1 abcdefghij0123456789xyz qs-sig-1 page=2");
        assert_eq!(out.matches(MASK).count(), 6, "{out}");
        assert!(out.ends_with("page=2"));
    }

    #[test]
    fn credential_fields_in_json_inside_text_are_masked() {
        let m = Masker::new(&["p\"ss-word".to_string()]);
        let ndjson = "{\"level\":\"info\"}\n{\"password\":\"nd-pw-1\"}\nINFO body={\"token\":\"line-tok-1\"} done";
        let shown = mask_string(ndjson, &m, false);
        assert!(
            !shown.contains("nd-pw-1") && !shown.contains("line-tok-1"),
            "{shown}"
        );
        // a marked secret as it is written inside a JSON string
        assert!(!mask_string(r#"{"echo":"p\"ss-word"}"#, &m, false).contains("ss-word"));
        // and as hex
        assert_eq!(m.mask("x 702273732d776f7264 y"), format!("x {MASK} y"));
    }

    #[test]
    fn a_short_secret_inside_basic_auth_is_masked() {
        use base64::Engine;
        let m = Masker::new(&["wxyz".to_string()]);
        let b = base64::engine::general_purpose::STANDARD.encode("user:wxyz");
        assert_eq!(
            m.mask(&format!("Authorization: Basic {b}")),
            format!("Authorization: Basic {MASK}")
        );
        let other = base64::engine::general_purpose::STANDARD.encode("user:open");
        assert!(m.mask(&format!("Basic {other}")).contains(&other));
    }

    #[test]
    fn credentials_in_text_from_elsewhere_are_masked() {
        let line = "auth=Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl password=hunter2pw postgres://u:dbpw-99@h/db set-cookie: sid=abc123; Path=/ api_key: \"k-123456\" level=info token_count=5";
        let shown = credentials_in_text(line);
        for leak in ["eyJhbGci", "hunter2pw", "dbpw-99", "abc123", "k-123456"] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            shown.contains("level=info") && shown.contains("token_count=5"),
            "{shown}"
        );
    }

    #[test]
    fn well_known_tokens_private_keys_and_secret_data_are_masked() {
        // what a command or a log prints: tokens known by their prefix, under no credential name
        let leaks = [
            "AKIAIOSFODNN7EXAMPLE",
            "ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "glpat-abcdefghij0123456789",
            "xoxb-1234567890-abcdefghij",
            "sk-proj-abcdefghijklmnopqrstuvwx",
        ];
        let text = format!(
            "found {} and {}\nalso {} / {} {} {}",
            leaks[0], leaks[1], leaks[2], leaks[3], leaks[4], leaks[5]
        );
        let shown = credentials_in_text(&text);
        for leak in leaks {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(shown.starts_with("found "), "{shown}");

        let pem = "key:\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\nQyNTUxOQAAACB\n-----END OPENSSH PRIVATE KEY-----\ndone";
        let shown = credentials_in_text(pem);
        assert!(
            !shown.contains("b3BlbnNzaC1rZXktdjEAAAA") && !shown.contains("QyNTUxOQAAACB"),
            "{shown}"
        );
        assert!(
            shown.contains("-----END OPENSSH PRIVATE KEY-----") && shown.ends_with("done"),
            "{shown}"
        );
        // cut before its end: masked to the end
        let cut = credentials_in_text("-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA");
        assert!(!cut.contains("MIIEpAIBAAKCAQEA"), "{cut}");

        let yaml = "apiVersion: v1\ndata:\n  db-url: cG9zdGdyZXM6Ly91OnBAaC9k\n  plain: aGVsbG8=\nkind: Secret\nmetadata:\n  name: app\nstringData:\n  cert: |\n    MIIBszCCAVmgAwIBAgIU\n";
        let shown = credentials_in_text(yaml);
        for leak in [
            "cG9zdGdyZXM6Ly91OnBAaC9k",
            "aGVsbG8=",
            "MIIBszCCAVmgAwIBAgIU",
        ] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            shown.contains("  db-url: ") && shown.contains("  name: app"),
            "{shown}"
        );
        // a ConfigMap keeps its data
        let cm = "data:\n  mode: fast\nkind: ConfigMap\n";
        assert_eq!(credentials_in_text(cm), cm);

        let json = r#"{"kind":"Secret","data":{"db-url":"cG9zdGdyZXM6Ly91OnBAaC9k"}}"#;
        let m = Masker::new(&[]);
        assert!(!mask_string(json, &m, false).contains("cG9zdGdyZXM6Ly91OnBAaC9k"));
    }

    #[test]
    fn a_secrets_last_applied_annotation_is_masked_too() {
        // `kubectl get secret app -o yaml` for a Secret made with `kubectl apply`: the annotation
        // repeats the data (or the stringData in clear) as one line of JSON
        let yaml = "apiVersion: v1\ndata:\n  db-url: cG9zdGdyZXM6Ly91OnBAaC9kYg==\nkind: Secret\nmetadata:\n  annotations:\n    kubectl.kubernetes.io/last-applied-configuration: |\n      {\"apiVersion\":\"v1\",\"data\":{\"db-url\":\"cG9zdGdyZXM6Ly91OnBAaC9kYg==\"},\"kind\":\"Secret\",\"metadata\":{\"annotations\":{},\"name\":\"app\",\"namespace\":\"default\"},\"stringData\":{\"api-host\":\"zq-plain-value-77\"},\"type\":\"Opaque\"}\n  creationTimestamp: \"2026-12-01T10:00:00Z\"\n  name: app\n  namespace: default\ntype: Opaque\n";
        // the same Secret as `-o json` writes it: the annotation is an escaped JSON string
        let json = r#"{"apiVersion":"v1","data":{"db-url":"cG9zdGdyZXM6Ly91OnBAaC9kYg=="},"kind":"Secret","metadata":{"annotations":{"kubectl.kubernetes.io/last-applied-configuration":"{\"apiVersion\":\"v1\",\"data\":{\"db-url\":\"cG9zdGdyZXM6Ly91OnBAaC9kYg==\"},\"kind\":\"Secret\",\"stringData\":{\"api-host\":\"zq-plain-value-77\"}}\n"},"name":"app"},"type":"Opaque"}"#;
        let m = Masker::new(&[]);
        for text in [yaml, json] {
            for shown in [
                mask_string(text, &m, false),
                mask_with(json!({ "stdout": text }), &m, false)["stdout"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            ] {
                for leak in ["cG9zdGdyZXM6Ly91OnBAaC9kYg==", "zq-plain-value-77"] {
                    assert!(!shown.contains(leak), "{leak} in {shown}");
                }
                assert!(
                    shown.contains("\"name\"") || shown.contains("name:"),
                    "{shown}"
                );
            }
        }
        // read as JSON, not text
        let parsed = mask_with(serde_json::from_str(json).unwrap(), &m, false).to_string();
        for leak in ["cG9zdGdyZXM6Ly91OnBAaC9kYg==", "zq-plain-value-77"] {
            assert!(!parsed.contains(leak), "{leak} in {parsed}");
        }
    }

    #[test]
    fn a_credential_in_a_key_is_masked() {
        // Diag's health results go to the assistant keyed by the URL checked
        let v = mask_with(
            json!({ "https://h/health?token=abc123secret": { "passed": true }, "https://u:pa55word@h/ready": {}, "plain": 1 }),
            &Masker::new(&[]),
            false,
        );
        let shown = v.to_string();
        for leak in ["abc123secret", "pa55word"] {
            assert!(!shown.contains(leak), "{leak} in {shown}");
        }
        assert!(
            v.get("plain").is_some() && v.as_object().unwrap().len() == 3,
            "{shown}"
        );
    }

    #[test]
    fn two_keys_masked_alike_both_stay() {
        let m = Masker::new(&["key-one-secret".to_string(), "key-two-secret".to_string()]);
        let v = mask_with(
            json!({ "key-one-secret": 1, "key-two-secret": 2 }),
            &m,
            false,
        );
        assert_eq!(v.as_object().unwrap().len(), 2, "{v}");
    }

    #[test]
    fn a_secret_in_basic_auth_base64_is_masked_at_any_alignment() {
        use base64::Engine;
        let m = Masker::new(&["hunter2-pass".to_string()]);
        for prefix in ["", "u:", "ab:", "abc:"] {
            let b =
                base64::engine::general_purpose::STANDARD.encode(format!("{prefix}hunter2-pass"));
            let shown = m.mask(&format!("Authorization: Basic {b}"));
            assert!(shown.contains(MASK), "{prefix}: {shown}");
        }
    }

    #[test]
    fn saved_secrets_are_found_in_every_shape_they_are_saved_in() {
        let saved = json!({
            "envs": [{ "name": "dev", "vars": [
                { "name": "token", "value": "plain-but-credential-named", "secret": false },
                { "name": "x", "value": "marked-secret", "secret": true },
                { "name": "Pаssword", "value": "cyrillic-a-name", "secret": false },
                { "name": "base", "value": "http://h", "secret": false },
            ]}],
            "conns": [{ "name": "pg", "url": "jdbc:postgresql://u:JdbcPw@h/db", "authType": "bearer", "key": "order-123" }],
            "auth": { "bearer": "tab-bearer-value", "basicPass": "tab-basic-pass" },
        });
        let mut out = Vec::new();
        collect_secrets(&saved, &mut out);
        for s in [
            "plain-but-credential-named",
            "marked-secret",
            "JdbcPw",
            "tab-bearer-value",
            "tab-basic-pass",
        ] {
            assert!(out.iter().any(|o| o == s), "{s} not found in {out:?}");
        }
        for s in ["http://h", "bearer", "order-123"] {
            assert!(!out.iter().any(|o| o == s), "{s} is not a secret: {out:?}");
        }
    }

    #[test]
    fn what_the_assistant_reads_has_secrets_masked_and_numbers_kept() {
        let secrets = vec!["SV-secret".to_string()];
        let body = r#"{"x":"SV-secret","access_token":"FT-fresh","id":123456789012345678901234,"key":"k1"}"#;
        let v = mask_with(
            json!({ "rows": [{ "password": "row-pw", "api_key": 5, "note": "has U1Ytc2VjcmV0 and U1Ytc2VjcmV0 again" }], "payload": body, "key": "k1" }),
            &Masker::new(&secrets),
            false,
        );
        let text = v.to_string();
        for leak in ["SV-secret", "FT-fresh", "row-pw", "U1Yt"] {
            assert!(!text.contains(leak), "{leak} reached the assistant: {text}");
        }
        assert!(
            text.contains("123456789012345678901234"),
            "a big number lost digits: {text}"
        );
        assert_eq!(v["key"], "k1");
        assert!(has_text(&v, "k1") && !has_text(&v, "FT-"));
    }
}

#[cfg(test)]
mod fuzz_found {
    use super::credentials_in_text;

    /// Found by `fuzz/secrets_text`: a name that is not a credential's took the line after it, or
    /// a `name=value` after it, as its value, and the password in it was never looked at.
    #[test]
    fn a_password_inside_another_value_or_on_the_next_line_is_masked() {
        for t in [
            "uAthorization: \npassword=Zq7Xw9Pv3Lk2\n",
            "msg: password=Zq7Xw9Pv3Lk2",
            "args=password=Zq7Xw9Pv3Lk2",
            "note=\"api_key: Zq7Xw9Pv3Lk2\"",
            "level=info\ntoken=Zq7Xw9Pv3Lk2",
        ] {
            assert!(
                !credentials_in_text(t).contains("Zq7Xw9Pv3Lk2"),
                "{t:?} -> {:?}",
                credentials_in_text(t)
            );
        }
        // a value with no credential in it is left exactly as it was
        assert_eq!(
            credentials_in_text("url=http://h:80/x?a=1 msg: done"),
            "url=http://h:80/x?a=1 msg: done"
        );
    }
}
