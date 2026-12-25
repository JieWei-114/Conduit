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
        // in the user's own language: a note written in Chinese says `密码：…`, a German config
        // `Passwort=…`; read as one word with what comes before (`数据库密码`, `任务密钥`)
        || OTHER_LANGUAGES.iter().any(|w| joined.ends_with(w))
}

/// A credential's name in languages other than English, lower-cased, as the end of a name.
const OTHER_LANGUAGES: [&str; 17] = [
    "密码",
    "密碼",
    "口令",
    "密钥",
    "秘钥",
    "密鑰",
    "金鑰",
    "令牌",
    "凭证",
    "凭据",
    "憑證",
    "パスワード",
    "비밀번호",
    "passwort",
    "kennwort",
    "contraseña",
    "senha",
];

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

/// The parts one text was cut into, each as the assistant may read it. They are masked as the one
/// text they were, so a value is known by its name, and a key by its first line, on whichever part
/// those stand. What is given back comes from the masked text alone: were a cut found a little off,
/// a part would begin a little early or late, never show what was masked.
pub fn mask_parts_for_ai(parts: &[(&str, bool)]) -> Vec<String> {
    // each part's place in the whole; `true`: its last line goes on in the next part
    let (mut whole, mut places) = (String::new(), vec![]);
    for (text, goes_on) in parts {
        let from = whole.len();
        whole.push_str(text);
        places.push((from, whole.len()));
        if !goes_on && !text.ends_with('\n') {
            whole.push('\n');
        }
    }
    let m = masker();
    let masked = mask_string(&whole, &m, false);
    let kept = kept_in(&whole, &masked);
    let mut out = vec![String::new(); parts.len()];
    let mut first = 0;
    for (from, to, text) in kept {
        while first + 1 < places.len() && places[first].1 <= from {
            first += 1;
        }
        for (i, (a, b)) in places.iter().enumerate().skip(first) {
            if *a > from && *a >= to {
                break;
            }
            match text {
                // as it was: the piece of it that is this part's
                Some(t) if t.len() == to - from => out[i].push_str(&t[from.max(*a).min(to) - from..to.min(*b).max(from) - from]),
                // written by the masking itself: whole, on the part it belongs to
                Some(t) => {
                    out[i].push_str(t);
                    break;
                }
                None => {
                    if from.max(*a) < to.min(*b) || from == to {
                        out[i].push_str(MASK);
                    }
                }
            }
        }
    }
    // a key that goes on after its part has no last line there: read together with another part,
    // everything after it would be taken for the key
    static OPEN: Lazy<regex::Regex> = Lazy::new(|| regex::Regex::new(r"-----BEGIN ([A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?)-----\s*•••\s*\z").expect("compiles"));
    out.iter().map(|t| OPEN.replace(&mask_string(t, &m, false), format!("$1: {MASK}\n")).into_owned()).collect()
}

/// Lines masked before those asked for, so that a key's BEGIN line, or what says a block is a
/// Kubernetes Secret, is seen though it is not shown itself.
pub const LINES_BEFORE: usize = 2_000;

/// The one way lines of a text (a command's output, a log) reach the assistant: masked as the text
/// they stand in, then the last `n` of those that `wanted` takes. In that order: a line on its own
/// does not say that it is part of a key, and matching the text as it was would let a guess find
/// out a masked value one character at a time. Each comes with its place in `lines`.
pub fn lines_for_ai(
    lines: &[&str],
    n: usize,
    wanted: impl Fn(&str) -> bool,
) -> Vec<(usize, String)> {
    // masking only takes text away: a line not wanted as it was is not wanted masked. So a long
    // log is masked only from a little before the lines that can be the last `n`.
    let can: Vec<usize> = (0..lines.len()).filter(|&i| wanted(lines[i])).collect();
    let Some(&first) = can.get(can.len().saturating_sub(n)) else {
        return vec![];
    };
    let last_from = |from: usize| {
        let masked = mask_lines(&lines[from..]);
        let mut out: Vec<(usize, String)> = can
            .iter()
            .filter(|&&i| i >= from && (i >= first || from == 0))
            .map(|&i| (i, masked[i - from].clone()))
            .filter(|(_, l)| wanted(l))
            .collect();
        out.drain(..out.len().saturating_sub(n));
        out
    };
    let from = first.saturating_sub(LINES_BEFORE);
    let out = last_from(from);
    // some matched only in what is masked: others further back may take their place
    if out.len() < n.min(can.len()) && from > 0 {
        return last_from(0);
    }
    out
}

/// Each of `lines` as the assistant may read it, masked as the one text they are. What a log puts
/// before a line (its time, the pod or container it came from) is set aside meanwhile, and each
/// pod's lines are read as a text of their own: a Secret's YAML is known by its indentation.
fn mask_lines(lines: &[&str]) -> Vec<String> {
    static BEFORE: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(
            r"^(?:\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d[.,\d]*(?:Z|[+-]\d\d:?\d\d)? )?(?:([A-Za-z0-9][A-Za-z0-9._-]*) +\| )?",
        )
        .expect("compiles")
    });
    // by the pod's name: each line's place, what stands before it, and the line
    type Text<'a> = Vec<(usize, &'a str, &'a str)>;
    let mut texts: std::collections::BTreeMap<&str, Text> = Default::default();
    for (i, line) in lines.iter().enumerate() {
        let c = BEFORE.captures(line).expect("matches the empty text");
        let (before, rest) = line.split_at(c[0].len());
        let of = c.get(1).map_or("", |m| m.as_str());
        texts.entry(of).or_default().push((i, before, rest));
    }
    let mut out = vec![String::new(); lines.len()];
    for text in texts.values() {
        let parts: Vec<(&str, bool)> = text.iter().map(|(_, _, rest)| (*rest, false)).collect();
        for ((i, before, _), masked) in text.iter().zip(mask_parts_for_ai(&parts)) {
            let line = format!("{before}{}", masked.trim_end_matches('\n'));
            // what stood before it may be a secret saved
            out[*i] = if before.is_empty() { line } else { mask_text_for_ai(&line) };
        }
    }
    out
}

/// Whether the assistant would find `needle` in `text`: in what it reads of it, not in what is
/// masked there.
pub fn shows(text: &str, needle: &str) -> bool {
    text.contains(needle) && mask_text_for_ai(text).contains(needle)
}

/// A named value (a metric's label) as the assistant may read it.
pub fn named_for_ai(name: &str, value: &str) -> String {
    if credential_field(name) {
        MASK.to_owned()
    } else {
        mask_text_for_ai(value)
    }
}

/// `masked` laid over the text it was made from: each piece's place there, and the piece; `None`
/// for one masked away. The masking writes nothing but its mask, so every other piece is found in
/// the text, in order. (One that were not would have no length there, and still be given back.)
fn kept_in<'a>(text: &str, masked: &'a str) -> Vec<(usize, usize, Option<&'a str>)> {
    // each search begins where the last piece ended; one that misses reads to the end, so not often
    let mut misses = 0;
    let mut find = |piece: &str, at: usize| {
        let found = (misses < 20).then(|| text[at..].find(piece).map(|i| at + i)).flatten();
        misses += usize::from(found.is_none());
        found
    };
    let pieces: Vec<&str> = masked.split(MASK).collect();
    let (mut out, mut at) = (vec![], 0);
    // the pieces after a mask: where the mask ends is known when they are found
    let mut hidden = false;
    let put = |out: &mut Vec<_>, at: &mut usize, hidden: &mut bool, piece: &'a str, found: Option<usize>| {
        let from = found.unwrap_or(*at);
        if std::mem::take(hidden) {
            out.push((*at, from, None));
        }
        *at = if found.is_some() { from + piece.len() } else { from };
        out.push((from, *at, Some(piece)));
    };
    for (n, piece) in pieces.iter().enumerate() {
        if !piece.is_empty() {
            let last = n + 1 == pieces.len();
            let ends = text.len().checked_sub(piece.len()).filter(|i| last && *i >= at && text.ends_with(piece));
            match ends.or_else(|| find(piece, at)) {
                Some(i) => put(&mut out, &mut at, &mut hidden, piece, Some(i)),
                None => piece.split_inclusive('\n').for_each(|l| {
                    let i = find(l, at);
                    put(&mut out, &mut at, &mut hidden, l, i);
                }),
            }
        }
        if n + 1 < pieces.len() {
            // two masks with nothing between them are one
            hidden = true;
        }
    }
    if hidden {
        out.push((at, text.len(), None));
    }
    out
}

/// Text the user and the assistant wrote (tasks, notes, summaries, the inbox) as the assistant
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

/// The first part of a text that the notes' masking would change ([`mask_notes_text_for_ai`]),
/// the value itself masked: for what the assistant puts into a request it prepares, where any
/// credential is a `{{variable}}` instead. What it writes into Conduit's own lists is checked by
/// the narrower [`secret_in_writing`].
pub fn secret_in_note(text: &str) -> Option<String> {
    let masked = mask_string(text, &masker(), true);
    if masked == text {
        return None;
    }
    // the stretch that differs, widened to whole words, with a few words of what came before
    // compared by characters, not bytes: a value starting with `“`, `–` or `…` shares its first
    // two bytes with the mask's `•`, and a byte count would end inside that character
    let start: usize = text
        .chars()
        .zip(masked.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let tail: usize = text
        .chars()
        .rev()
        .zip(masked.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum();
    let end = text.len().saturating_sub(tail).max(start);
    let mut from = text[..start]
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    from = text[..from]
        .trim_end()
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    let around = &text[from..end];
    let shown: String = around.chars().take(60).collect();
    // the secret itself is not repeated: only its name and its first characters
    let hidden = mask_string(&shown, &masker(), true);
    Some(hidden)
}

/// The first part of what the assistant writes into Conduit's own lists (a task, a note, a
/// question, a summary, a skill) that really is a secret, with a few words before it and the
/// value masked; `None` for ordinary work text. Read back, those lists are masked as notes are
/// anyway, so this refuses only what is unmistakable, never a word that happens to look like a
/// setting (`Signature=adhoc`, `auth: oauth2`, `postgres://app:${DB_PASSWORD}@db`):
///
/// - a token that says what it is: a private key block, an AWS, GitHub, GitLab, Slack, OpenAI,
///   Anthropic, Stripe, Google, npm, SendGrid, Heroku or Shopify key, an AWS secret key beside its
///   key id, a whole JWT (three parts; a cut example `eyJhbGciOi...` is none);
/// - the credential after `Bearer`/`Token`/`Digest` when long and token-like, and after `Basic`
///   when it decodes to `user:password`;
/// - a URL's password, a value after a credential's name in any language (`password=`,
///   `api_key:`, `"secret": "…"`, `密码：`), a password on a command line (`curl -u`, `mysql -p`)
///   or in a sentence (`the password is …`), when [`unmistakable`] (not a word, a name, an
///   identifier, a placeholder or an address), whatever characters it holds;
/// - a value the user saved as a secret, written as a whole word, when it is distinctive enough
///   to be no ordinary word ([`distinctive`]): a database password `postgres` does not stop a
///   task about Postgres.
pub fn secret_in_writing(text: &str) -> Option<String> {
    let m = masker();
    let known: Vec<&str> = m
        .raw
        .iter()
        .map(String::as_str)
        .filter(|s| distinctive(s))
        .collect();
    let (a, _) = secret_span(text, &known)?;
    Some(shown_before(text, a))
}

/// The byte range of the first secret in `text` as [`secret_in_writing`] judges it.
fn secret_span(text: &str, known: &[&str]) -> Option<(usize, usize)> {
    use base64::Engine;
    let mut found: Vec<(usize, usize)> = vec![];
    let mut add = |m: regex::Match| found.push((m.start(), m.end()));
    if let Some(m) = PEM.find(text) {
        add(m);
    }
    if let Some(m) = PREFIXED.find(text) {
        add(m);
    }
    if let Some(m) = JWT.find(text) {
        add(m);
    }
    found.extend(aws_secret_hits(text).into_iter().take(1));
    for c in SCHEME.captures_iter(text) {
        let tok = c.get(3).expect("always captured");
        // an example cut short (`eyJhbGciOi...`) or a JWT's header alone is no credential: a whole
        // JWT is found above
        let t = tok.as_str().trim_end_matches('.');
        if t.starts_with("eyJ") || placeholder(t) {
            continue;
        }
        let real = if c[1].eq_ignore_ascii_case("basic") {
            base64::engine::general_purpose::STANDARD
                .decode(t)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .is_some_and(|d| d.contains(':'))
        } else {
            t.len() >= 16 && (t.chars().any(|c| c.is_ascii_digit()) || t.len() >= 24)
        };
        if real {
            found.push((tok.start(), tok.start() + t.len()));
            break;
        }
    }
    for c in USERINFO.captures_iter(text) {
        let whole = c.get(0).expect("always captured");
        let (a, b) = (c.get(1).expect("always").end(), whole.end() - 1);
        if unmistakable(&text[a..b], 6, true) {
            found.push((a, b));
            break;
        }
    }
    found.extend(key_value_secret(text));
    // a password given on a command line (`curl -u user:pw`, `mysql -pPW`) or said in a sentence
    // (`the password is …`, `密码是…`)
    for re in [&*CLI_PASSWORD, &*SAID_PASSWORD] {
        if let Some(v) = re
            .captures_iter(text)
            .filter_map(|c| c.get(1).or(c.get(2)))
            .find(|v| unmistakable(v.as_str(), 6, true))
        {
            found.push((v.start(), v.end()));
        }
    }
    // the user's own saved secrets, as whole words
    for k in known {
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if let Some(at) = text.match_indices(k).map(|(i, _)| i).find(|&i| {
            !word(text[..i].chars().next_back()) && !word(text[i + k.len()..].chars().next())
        }) {
            found.push((at, at + k.len()));
        }
    }
    found.into_iter().min()
}

/// The first value after a credential's name in `text` that is [`unmistakable`]; a value under
/// any other name is looked into too (`msg: password=…`).
fn key_value_secret(text: &str) -> Option<(usize, usize)> {
    for c in KEY_VALUE.captures_iter(text) {
        let Some(v) = (3..=7).find_map(|i| c.get(i)) else {
            continue;
        };
        if credential_field(&c[1]) {
            // a password's or a secret's name says what follows more surely than `auth` or
            // `session` does: a shorter value counts there (`password: hunter2`)
            let parts = name_parts(&c[1]);
            let named = parts.iter().any(|p| {
                [
                    "password",
                    "passwd",
                    "pwd",
                    "pass",
                    "passphrase",
                    "pw",
                    "secret",
                ]
                .contains(&p.as_str())
            }) || ["password", "secret"]
                .iter()
                .any(|w| parts.concat().ends_with(w))
                || OTHER_LANGUAGES.iter().any(|w| parts.concat().ends_with(w));
            if unmistakable(v.as_str(), if named { 6 } else { 8 }, named) {
                return Some((v.start(), v.end()));
            }
        } else if let Some((a, b)) = key_value_secret(v.as_str()) {
            return Some((v.start() + a, v.start() + b));
        }
    }
    None
}

/// Whether `v` is written in place of a value: `{{name}}`, `<name>`, `${NAME}`, `$NAME`,
/// `%NAME%`, `***`, `•••`, `xxx`, `…`. A `$` before a mixed-case run (`$ecretPa55`) starts a
/// password, not a variable: a shell or `.env` variable is written in one case.
fn placeholder(v: &str) -> bool {
    let variable = v.strip_prefix('$').is_some_and(|n| {
        let ident = !n.is_empty()
            && !n.starts_with(|c: char| c.is_ascii_digit())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let one_case = !n.chars().any(|c| c.is_ascii_uppercase())
            || !n.chars().any(|c| c.is_ascii_lowercase());
        ident && one_case
    });
    (v.starts_with("{{") && v.ends_with("}}"))
        || (v.starts_with('<') && v.ends_with('>'))
        || (v.starts_with("${") && v.ends_with('}'))
        || variable
        || (v.starts_with('%') && v.ends_with('%'))
        || v.chars().all(|c| "*•x.X-_…–—".contains(c))
}

/// Whether a value after a credential's name, or in a URL's password, can only be a secret: not a
/// placeholder, a word or a name (`adhoc`, `oauth2`, `sha256`, `REQUEST_SIGNING.verify`), an
/// identifier or a version (`AWS4-HMAC-SHA256`, `gpt-4o-2024-08-06`, `v2alpha1`, `kv/v2/app1`),
/// an address or a path (`https://…/token`, `~/.aws/credentials`); but letters mixed with digits
/// in `min` characters or more, or any long run. Whatever else the value holds counts: a
/// generated password has `$`, `:`, `#` or `“` in it as often as not.
///
/// `named` is for a password's or a secret's name, which says what follows more surely than
/// `auth` or `token` does: letters with a sign (`p@ssword!`), a long run of letters alone, and a
/// quoted passphrase with letters, digits and a sign (`"p@ss w0rd 123"`) count there too, and only
/// a path or a version passes as an identifier.
fn unmistakable(v: &str, min: usize, named: bool) -> bool {
    let v = v
        .trim()
        .trim_matches(['"', '\'', '“', '”', '‘', '’', '「', '」', ',', '.']);
    if v.is_empty() || placeholder(v) || v.contains("://") || v.starts_with(['/', '~', '.']) {
        return false;
    }
    let len = v.chars().count();
    let letters = v.chars().any(char::is_alphabetic);
    let digits = v.chars().any(|c| c.is_ascii_digit());
    let signed = v.chars().any(|c| "!@#$%^&*+=?~".contains(c));
    if v.contains(char::is_whitespace) {
        // words: a description (`min 12 chars`), unless a password's name holds a passphrase
        return named && len >= min && letters && digits && signed;
    }
    if identifier(v, named) {
        return false;
    }
    let name_like = v.chars().all(|c| c.is_alphabetic() || "._-/".contains(c));
    if name_like {
        // a long run of letters alone, with nothing to join words: generated, not written
        return len >= if named { 16 } else { 32 } && !v.contains(['.', '_', '/', '-']);
    }
    (len >= min && letters && (digits || (named && signed))) || len >= 24
}

/// Whether `v` reads as a name made of parts rather than a secret: a model, a profile, an
/// algorithm or a path (`gpt-4o-2024-08-06`, `aws-profile-prod2`, `AWS4-HMAC-SHA256`,
/// `kv/v2/app1`) or a version (`v2alpha1`, `k8s-v1.29`). Every part is a word, a number, or a word
/// with a number (`prod2`, `4o`, `k8s`), and the letters are in one case: a password mixes them
/// (`hunter2-Xy9`). Under a password's name only a path or a version passes: `my-pass-123` is a
/// password there.
fn identifier(v: &str, named: bool) -> bool {
    static VERSION: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"(?i)^v\d+(?:alpha|beta|rc|dev|pre)\d*$|(?:^|[^A-Za-z0-9.])v?\d+(?:\.\d+)+(?:$|[^A-Za-z0-9.])")
            .expect("compiles")
    });
    let one_case = !v.chars().any(char::is_uppercase) || !v.chars().any(char::is_lowercase);
    let parts: Vec<&str> = v
        .split(['-', '.', '_', '/', ':', ',', ';'])
        .filter(|p| !p.is_empty())
        .collect();
    let readable = |p: &str| {
        let is_hex = p.len() >= 4
            && p.chars().any(|c| c.is_ascii_digit())
            && p.chars().all(|c| c.is_ascii_hexdigit());
        // letters and digits switch at most twice (`k8s`), as a word with a number does; a
        // generated run switches all the time (`a1b2c3`)
        let switches = p
            .chars()
            .zip(p.chars().skip(1))
            .filter(|(a, b)| a.is_ascii_digit() != b.is_ascii_digit())
            .count();
        let max = if p.chars().any(|c| c.is_ascii_digit()) {
            12
        } else {
            20
        };
        p.chars().all(char::is_alphanumeric)
            && (p.chars().all(|c| c.is_ascii_digit())
                || VERSION.is_match(p)
                || (!is_hex && switches <= 2 && p.chars().count() <= max))
    };
    let version = VERSION.is_match(v);
    if parts.len() < 2 {
        return version && !named;
    }
    if !(one_case && parts.iter().all(|p| readable(p))) {
        return false;
    }
    !named || version || v.contains('/')
}

/// Whether a saved secret is distinctive enough that finding it as a word in text means it is
/// there, not an ordinary word that happens to be the same: eight characters or more, no space,
/// with a letter, and not letters alone (`postgres`, `password`, `changeme`): digits or signs
/// mixed in (`hunter2x`, `Tr0ub4dor&3`).
fn distinctive(s: &str) -> bool {
    s.chars().count() >= 8
        && !s.contains(char::is_whitespace)
        && s.chars().any(char::is_alphabetic)
        && !s.chars().all(|c| c.is_alphabetic() || "._-/".contains(c))
        && !placeholder(s)
}

/// Up to two words before byte `a` of `text`, and the mask for the secret that starts there.
fn shown_before(text: &str, a: usize) -> String {
    let before = &text[..a];
    let mut from = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
    from = text[..from]
        .trim_end()
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + 1);
    let lead: Vec<char> = text[from..a].chars().collect();
    let lead: String = lead[lead.len().saturating_sub(50)..].iter().collect();
    // what comes before may hold a secret of its own: masked as any note is
    format!("{}{MASK}", mask_string(&lead, &masker(), true))
}

/// Whether a value given under a credential's name is shaped like a secret ([`secret_shaped`]),
/// for what the assistant prepares: `Bearer {{token}}` is not, `Bearer 8f2c41d0…` is.
pub(crate) fn secret_shaped_value(v: &str) -> bool {
    secret_shaped(v)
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

/// Whether a value under a credential's name is blanked.
fn blanks(v: &Value, notes: bool) -> bool {
    match v {
        Value::String(s) => !notes || secret_shaped(s),
        Value::Number(_) => !notes,
        _ => false,
    }
}

/// A row given as an array, its cells named by the answer's `columns`: masked as the object it
/// stands for would be, and as any flat list is (a `name`, `value` table).
fn mask_row(names: &[String], cells: Vec<Value>, m: &Masker, notes: bool) -> Value {
    let name = |i: usize| names.get(i).map_or("", String::as_str);
    let secret = (0..cells.len()).any(|i| name(i) == "kind" && cells[i] == "Secret");
    let blank: Vec<bool> = (0..cells.len())
        .map(|i| {
            (credential_field(name(i)) && blanks(&cells[i], notes))
                || (secret && matches!(name(i), "data" | "stringData") && !cells[i].is_null())
        })
        .collect();
    let Value::Array(masked) = mask_with(Value::Array(cells), m, notes) else {
        unreachable!("an array stays an array")
    };
    let cells = masked.into_iter().zip(blank);
    Value::Array(cells.map(|(v, b)| if b { json!(MASK) } else { v }).collect())
}

fn mask_with(v: Value, m: &Masker, notes: bool) -> Value {
    let blanks = |v: &Value| blanks(v, notes);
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
            // a query's answer with its rows as arrays: each cell's name is in `columns`
            let columns: Option<Vec<String>> = o.get("columns").and_then(Value::as_array).map(|c| {
                c.iter()
                    .map(|n| n.as_str().unwrap_or_default().to_owned())
                    .collect()
            });
            let mut out = serde_json::Map::new();
            for (k, v) in o {
                let v = match (v, &columns) {
                    (Value::Array(rows), Some(names)) if k == "rows" => {
                        let rows = rows.into_iter().map(|r| match r {
                            Value::Array(cells) => mask_row(names, cells, m, notes),
                            other => mask_with(other, m, notes),
                        });
                        out.insert(k, Value::Array(rows.collect()));
                        continue;
                    }
                    (v, _) => v,
                };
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
                // all but the value as it was written, spaces too
                let until = |rest: &str| &line[..line.trim_end().len() - rest.trim().len()];
                let after = &line[line.trim_end().len()..];
                let masked = match body.split_once(':') {
                    Some((k, v))
                        if !k.contains(' ')
                            && !v.trim().is_empty()
                            && !matches!(v.trim(), "|" | ">" | "|-" | ">-") =>
                    {
                        format!("{}{MASK}{after}", until(v))
                    }
                    Some((k, _)) if !k.contains(' ') => line.to_owned(),
                    _ if body.is_empty() => line.to_owned(),
                    _ => format!("{}{MASK}{after}", until(body)),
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

// The shapes a credential takes in text, for masking it ([`credentials_in`]) and for refusing it
// in what the assistant writes ([`secret_in_writing`]).
static SCHEME: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(?i)\b(bearer|basic|digest|token)(\s+)([A-Za-z0-9._~+/=-]{8,})")
        .expect("compiles")
});
static JWT: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{4,}")
        .expect("compiles")
});
// `name: value`, `name=value`, `"name": "value"`: a name in any script (`密码`), `：` and `＝` as a
// Chinese input method types them, and the value in straight or curly quotes, or plain (a curly
// quote never closed is part of a plain value)
static KEY_VALUE: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r#"([\p{L}\p{N}_.-]{2,40})(["'”’]?[ \t]*[:=：＝][ \t]*)(?:"([^"]*)"|'([^']*)'|“([^”]*)”|‘([^’]*)’|([^\s;&"'{}]+))"#,
    )
    .expect("compiles")
});
// a URL's password, the user's name before it possibly empty (`redis://:pw@host`)
static USERINFO: Lazy<regex::Regex> =
    Lazy::new(|| regex::Regex::new(r"(://[^\s/:@]*:)[^\s/@]+@").expect("compiles"));
// a password on a command line: `curl -u user:pw`, `--user=user:pw`, `mysql -pPW`
static CLI_PASSWORD: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r#"(?:^|\s)(?:-u|--user)(?:\s+|=)["']?[^\s:"']*:([^\s"']+)|\bmysql(?:dump|admin)?\b[^\n]*?\s-p([^\s"']+)"#,
    )
    .expect("compiles")
});
// a password said in a sentence: `the password is …`, `密码是…`
static SAID_PASSWORD: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r#"(?i)\b(?:password|passphrase|passwd)\s+(?:is|was)\s+["'“‘]?([^\s"'“”‘’,;]+)|(?:密码|密碼|口令)(?:是|为|為)\s*["'“‘]?([^\s"'“”‘’,，;。]+)"#,
    )
    .expect("compiles")
});
// (a long one goes on in the next line only after a `;`)
static COOKIE: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(?i)\b((?:set-)?cookie[ \t]*:[ \t]*)((?:[^=;\s]+=[^;\s]*(?:;\s*|[ \t]*))+)")
        .expect("compiles")
});
// a private key block, its BEGIN and END lines kept (to its end, when the text is cut there)
static PEM: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r"(-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----\s*)(?s:.*?)(\s*-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|\z)",
    )
    .expect("compiles")
});
// tokens that say what they are by their prefix, wherever they stand: AWS access key ids,
// GitHub, GitLab, Slack, OpenAI and Anthropic, Stripe, Google API, npm and SendGrid keys, a
// Slack webhook's path, Heroku and Shopify tokens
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
        r"|\bHRKU-[A-Za-z0-9_-]{30,}|\bshp(?:at|ca|pa|ss)_[a-fA-F0-9]{32}\b",
    ))
    .expect("compiles")
});

/// `text` with what is shaped like a credential masked, whether or not Conduit knows it: the
/// token after `Bearer`/`Basic`/`Token`, a JWT, the value after a credential-named key
/// (`password=…`, `api_key: …`, `"secret": "…"`), a URL's password, a cookie's values. For text
/// from elsewhere (a log line, a command's output) that holds secrets Conduit never saved. With
/// `notes`, a value after a credential's name only when shaped like one ([`secret_shaped`]).
fn credentials_in(text: &str, notes: bool) -> String {
    let t = PEM.replace_all(text, |c: &regex::Captures| {
        format!("{}{MASK}{}", &c[1], c.get(2).map_or("", |m| m.as_str()))
    });
    // before the key id is masked, which is what finds its secret key
    let t = aws_secret_keys(&t);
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
            let quotes = [("\"", "\""), ("'", "'"), ("“", "”"), ("‘", "’"), ("", "")];
            let Some((value, (open, close))) = (3..=7)
                .zip(quotes)
                .find_map(|(i, q)| Some((c.get(i)?.as_str(), q)))
            else {
                return c[0].to_owned();
            };
            let shown = format!("{open}{MASK}{close}");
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

/// `text` with an AWS secret access key masked when it stands near its access key id (`AKIA…`,
/// `ASIA…`): 40 characters of base64 with no prefix of its own, under any name or none
/// (`AKIA… wJalr…`, a CSV of credentials, `"SecretAccessKey": …`). Alone, 40 such characters
/// could be anything (a hash, an id), so only the stretch within 300 characters of a key id on
/// either side is looked at; a run of hex only (a git commit) is left.
fn aws_secret_keys(text: &str) -> std::borrow::Cow<'_, str> {
    let hits = aws_secret_hits(text);
    if hits.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (a, b) in hits {
        out.push_str(&text[at..a]);
        out.push_str(MASK);
        at = b;
    }
    out.push_str(&text[at..]);
    std::borrow::Cow::Owned(out)
}

/// Where [`aws_secret_keys`] finds a secret access key: the byte ranges, in order.
fn aws_secret_hits(text: &str) -> Vec<(usize, usize)> {
    static KEY_ID: Lazy<regex::Regex> = Lazy::new(|| {
        regex::Regex::new(r"\b(?:AKIA|ASIA|A3T[A-Z0-9])[A-Z0-9]{16}\b").expect("compiles")
    });
    static SECRET: Lazy<regex::Regex> =
        Lazy::new(|| regex::Regex::new(r"[A-Za-z0-9/+]{40}").expect("compiles"));
    const NEAR: usize = 300;
    // in order and apart, so each one's end is in order too
    let ids: Vec<(usize, usize)> = KEY_ID
        .find_iter(text)
        .map(|m| (m.start(), m.end()))
        .collect();
    if ids.is_empty() {
        return vec![];
    }
    // `=` ends base64 (padding), so it can follow a longer run but never start one: on the left it
    // is a separator (`aws_key=wJalr…`)
    let edge_before = |i: usize| {
        text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || "/+".contains(c)))
    };
    let edge_after = |i: usize| {
        text[i..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || "/+=".contains(c)))
    };
    let mut hits = vec![];
    for m in SECRET.find_iter(text) {
        let (a, b) = (m.start(), m.end());
        // the first key id that does not end more than NEAR before this run, found by halving
        // (a dump of thousands of key ids stays quick); near when it starts within NEAR after
        let first = ids.partition_point(|(_, e)| e + NEAR <= a);
        let near = ids.get(first).is_some_and(|(s, _)| *s < b + NEAR);
        let v = m.as_str();
        let mixed =
            v.chars().any(|c| c.is_ascii_uppercase()) && v.chars().any(|c| c.is_ascii_lowercase());
        if near && mixed && edge_before(a) && edge_after(b) {
            hits.push((a, b));
        }
    }
    hits
}

/// The values of credential-named fields in every JSON object or array inside `s`: the whole
/// text, one per line (NDJSON, a log), or one inside a line (`body={"password":…}`). In a large
/// text, after the first megabyte or a thousand starts, only a Kubernetes Secret's values are
/// taken: a field named as a credential is masked where it stands anyway ([`KEY_VALUE`]).
fn embedded_json_fields(s: &str, out: &mut Vec<String>) {
    // the megabyte mark may fall inside a character (CJK, emoji): back to where it starts
    let mut limit = s.len().min(1 << 20);
    while !s.is_char_boundary(limit) {
        limit -= 1;
    }
    let mut tries = 0;
    let mut i = 0;
    // read again and again from each brace of one that never closes, a text would take forever
    let mut budget = 2 * s.len() + (8 << 20);
    while i < s.len() && out.len() < 50_000 {
        let Some(off) = s[i..].find(['{', '[']) else {
            break;
        };
        let start = i + off;
        tries += 1;
        let mut stream = serde_json::Deserializer::from_str(&s[start..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(v)) => {
                fields_to_mask(&v, out, start < limit && tries <= 1000);
                i = start + stream.byte_offset().max(1);
            }
            Some(Err(e)) => {
                let lines = s[start..].split_inclusive('\n').take(e.line().saturating_sub(1));
                let read = lines.map(str::len).sum::<usize>() + e.column();
                if read > budget {
                    break;
                }
                budget -= read;
                i = start + 1;
            }
            None => break,
        }
    }
}

/// The values of credential-named fields in `v`, at any depth, as written and as written inside
/// JSON text; without `all`, those of a Kubernetes Secret only.
fn fields_to_mask(v: &Value, out: &mut Vec<String>, all: bool) {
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
                    Value::String(s) if all && credential_field(k) && !s.trim().is_empty() => {
                        out.push(s.clone());
                        out.push(json_escaped(s));
                    }
                    Value::Number(n) if all && credential_field(k) => out.push(n.to_string()),
                    // JSON kept as a string inside JSON (a Secret's `last-applied-configuration`
                    // annotation under `-o json`): its fields are written escaped once more
                    Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
                        if let Ok(inner) = serde_json::from_str::<Value>(s) {
                            let mut found = Vec::new();
                            fields_to_mask(&inner, &mut found, all);
                            for f in found {
                                out.push(json_escaped(&f));
                                out.push(f);
                            }
                        }
                    }
                    _ => fields_to_mask(v, out, all),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|v| fields_to_mask(v, out, all)),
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
    fn parts_masked_as_one_are_cut_where_they_were() {
        let words = |n: usize| format!("line {n} says 你好 and é.\n");
        let key = format!("-----BEGIN {0}-----\n{1}-----END {0}-----\n", "PRIVATE KEY", "MIIEvQIBADANBgkq\n".repeat(20));
        let whole: String = (0..12).map(|n| match n {
            3 => "Password: hunter22-Zeb\n".into(),
            5 => key.clone(),
            8 => "url: https://bob:s3cret-pw@h.example/x?token=abcd1234efgh\n".into(),
            9 => "{\"api_key\":\"K1-zz-9981\",\"n\":\"7\"}\n".into(),
            n => words(n),
        }).collect();
        let hidden = ["hunter22", "MIIEv", "s3cret", "abcd1234", "K1-zz", "9981"];
        let asked = mask_text_for_ai(&whole);
        // cut in three at every place, inside a character's line or a secret
        for cut in (1..whole.len()).filter(|i| whole.is_char_boundary(*i)) {
            let mut to = (cut + 30).min(whole.len());
            while !whole.is_char_boundary(to) { to += 1; }
            let parts = [&whole[..cut], &whole[cut..to], &whole[to..]];
            let out = mask_parts_for_ai(&parts.map(|p| (p, true)));
            for (part, o) in parts.iter().zip(&out) {
                assert!(!hidden.iter().any(|h| o.contains(h)), "{cut}: {o}");
                // every whole line without a secret that stood on the part is on it, and no other
                for n in [0, 1, 2, 4, 6, 7, 10, 11] {
                    assert_eq!(o.contains(&words(n)), part.contains(&words(n)), "{cut}, line {n}: {o}");
                }
            }
        }
        assert!(asked.contains(MASK));
        // a key written on one line, long before and after it; and one longer than most files
        let one = |body: &str| format!("{{\"a\":\"{}\",\"pem\":\"-----BEGIN {k}-----{body}-----END {k}-----\",\"z\":\"{}\"}}", "x ".repeat(3000), "y ".repeat(3000), k = "PRIVATE KEY");
        for text in [one("\\nMIIEvQ\\n"), one("MIIEvQ"), one(&"\nMIIEvQ".repeat(60_000))] {
            let cuts: Vec<(&str, bool)> = text.as_bytes().chunks(2500).map(|c| (std::str::from_utf8(c).unwrap(), true)).collect();
            let out = mask_parts_for_ai(&cuts);
            for ((part, _), o) in cuts.iter().zip(&out) {
                assert!(!o.contains("MIIEvQ"));
                assert_eq!((o.matches('x').count(), o.matches('y').count()), (part.matches('x').count(), part.matches('y').count()));
            }
        }
        // the lines after a cookie are not the cookie
        let after = mask_text_for_ai("Cookie: sid=abc; b=c\nHOST=db\nPORT=5\n");
        assert!(!after.contains("abc") && after.ends_with("\nHOST=db\nPORT=5\n"), "{after}");
        assert!(!mask_text_for_ai("Cookie: a=1;\nremember=xyz\n").contains("xyz"));
        // a Secret as JSON after a long log, cut in two
        let secret = "{\n \"kind\": \"Secret\",\n \"data\": {\n  \"db-url\": \"dmFsdWUtemVicmE\"\n }\n}\n";
        let (a, b) = secret.split_at(30);
        let log = "[INFO] {started\n".repeat(3000) + a;
        let out = mask_parts_for_ai(&[(&log, true), (b, false)]);
        assert!(out[1].contains("db-url") && !out[1].contains("dmFsdWU"), "{}", out[1]);
        // two parts that were two pages: the end of one is no beginning of the next
        let out = mask_parts_for_ai(&[("Username: admin", false), ("Password: hunter22", false)]);
        assert!(out[0].contains("admin") && !out[1].contains("hunter22"), "{out:?}");
    }

    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_large_text_takes() {
        let page = "the quick brown fox 12 jumps, password: abc12345 and token=zz99zz99\n".repeat(36);
        let parts: Vec<(&str, bool)> = (0..8000).map(|_| (page.as_str(), false)).collect();
        let t = std::time::Instant::now();
        let out = mask_parts_for_ai(&parts);
        eprintln!("{} MB in {:?}", (page.len() * 8000) >> 20, t.elapsed());
        assert!(out.iter().all(|o| *o == out[0]));
    }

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
        // a value starting with a character that shares its first bytes with the mask's `•`
        // (`“`, `–`, `…`, all U+20xx) once cut the text inside that character and panicked
        for (t, value) in [
            ("password: “Zq7kd9Lm2x”", "Zq7kd9Lm2x"),
            ("password=–Zq7kd9Lm2x", "Zq7kd9Lm2x"),
            ("token: …Zq7kd9Lm2x…", "Zq7kd9Lm2x"),
            ("支付回调 – “ok” password: “Zq7kd9Lm2x” 然后…", "Zq7kd9Lm2x"),
        ] {
            let part = secret_in_note(t).unwrap_or_else(|| panic!("not found: {t}"));
            assert!(!part.contains(value), "{t} -> {part}");
        }
        assert_eq!(secret_in_note("支付回调 – “ok” then… done"), None);
    }

    #[test]
    fn writing_refuses_only_what_really_is_a_secret() {
        // the user's saved secrets, as secret_in_writing filters them: a dictionary-like one
        // (`postgres`, a common development password) is no reason to refuse a word
        let saved = ["postgres", "changeme", "Tr0ub4dor&3", "12345678"];
        let known: Vec<&str> = saved.iter().copied().filter(|s| distinctive(s)).collect();
        assert_eq!(known, ["Tr0ub4dor&3"]);
        // ordinary work text: never refused
        for t in [
            "Signature=adhoc",
            "codesign -dv says Identifier=app.conduit, Signature=adhoc, TeamIdentifier=not set",
            "Migrate postgres schema for orders",
            "tags: postgres, changeme-flow",
            "DSN is postgres://app:${DB_PASSWORD}@db:5432/orders",
            "postgres://app:password@db/orders in the example config",
            "Send it with Bearer eyJhbGciOi... in the header",
            "Authorization: Bearer {{token}}",
            "commit 3f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39 fixed it",
            "image sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "request id 550e8400-e29b-41d4-a716-446655440000 failed",
            "token: REQUEST_SIGNING.verify.requesters",
            "auth: oauth2 via Keycloak",
            "x-signature: sha256 over the raw body",
            "password: <ask the user>",
            "secret: {{api_key}}",
            "token_url: https://auth.example.com/oauth/token",
            "Token validation failed after the rotation",
            "Basic authentication is off on staging",
            "session_count=12, auth_type=jwt",
            "password_policy: min 12 chars",
            "keys live in ~/.aws/credentials",
            "检查支付回调 password 字段不能为空",
            // identifiers, versions and paths under a credential's name
            "auth: AWS4-HMAC-SHA256",
            "token: gpt-4o-2024-08-06",
            "token: claude-3-5-sonnet",
            "pass: k8s-v1.29",
            "credentials: aws-profile-prod2",
            "auth: basic-v2",
            "session: v2alpha1",
            "secret: kv/v2/app1",
            "token: see-the-wiki-page-for-details",
            // words, descriptions and variables under a password's name
            r#"{"password": "min 12 chars"}"#,
            "password: required",
            "password: …",
            "password: $DB_PASSWORD",
            "password=${DB_PASSWORD}",
            "密码：<ask the user>",
            "密码是必填项",
            "the password is reset daily",
            "curl -u admin:$PASS https://api.example.com",
            "mysql -p orders",
            "note: “支付回调” – done…",
        ] {
            assert_eq!(secret_span(t, &known), None, "{t}");
        }
        // what really is a secret: refused, and the part shown never repeats it
        for (t, value) in [
            ("password: hunter2", "hunter2"),
            (
                "Login for UAT: user admin, password: hunter2x, then open the page",
                "hunter2x",
            ),
            ("token=9f8e7d6c5b4a39281706", "9f8e7d6c5b4a39281706"),
            (
                "Authorization: Bearer abcdefghij0123456789",
                "abcdefghij0123456789",
            ),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJl",
                "eyJhbGciOiJIUzI1NiJ9",
            ),
            (
                "use ghp_0123456789abcdefghijABCDEFGHIJ0123 for CI",
                "ghp_0123456789",
            ),
            ("key id AKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
            ("bot xoxb-1234567890-abcdefghij", "xoxb-1234567890"),
            ("DSN postgres://app:s3cretPass9@db/orders", "s3cretPass9"),
            ("header Basic dXNlcjpwYXNzd29yZA==", "dXNlcjpwYXNzd29yZA"),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
                "MIIEowIBAAKCAQEA",
            ),
            (
                r#"body {"api_key": "a1b2c3d4e5f6g7h8"}"#,
                "a1b2c3d4e5f6g7h8",
            ),
            ("log line msg: password=hunter2x", "hunter2x"),
            ("ping with Tr0ub4dor&3 later", "Tr0ub4dor&3"),
            // whatever characters a generated password holds
            ("DB_PASSWORD=Xk9$mPq2wZ", "Xk9$mPq2wZ"),
            (
                "SECRET_KEY='django-insecure-k#2$x9pq!m@z8w'",
                "django-insecure-k#2$x9pq",
            ),
            ("ftp://user:pa:ss9x@host/file", "pa:ss9x"),
            ("password: “Zq7$kd9-Lm2”", "Zq7$kd9-Lm2"),
            (r#"{"password":"p@ss w0rd 123"}"#, "p@ss w0rd 123"),
            ("password: hunter2-Xy9", "hunter2-Xy9"),
            ("password: my-pass-123", "my-pass-123"),
            ("password=$ecretPa55", "$ecretPa55"),
            ("password: p@ssword!", "p@ssword!"),
            ("password=–Zq7kd9Lm2x", "Zq7kd9Lm2x"),
            ("token: …Zq7kd9Lm2x…", "Zq7kd9Lm2x"),
            (
                "DB_PASSWORD=correcthorsebatterystaple",
                "correcthorsebatterystaple",
            ),
            // in other shapes and languages
            ("redis://:Zq7kd9Lm@cache:6379", "Zq7kd9Lm"),
            ("curl -u admin:Zq7kd9Lm https://api.example.com", "Zq7kd9Lm"),
            ("mysql -uroot -pZq7kd9Lm orders", "Zq7kd9Lm"),
            ("the password is Zq7kd9Lm for now", "Zq7kd9Lm"),
            ("UAT 的密码是Zq7kd9Lm，用完改掉", "Zq7kd9Lm"),
            ("password：Zq7kd9Lm", "Zq7kd9Lm"),
            ("密码: Zq7kd9Lm", "Zq7kd9Lm"),
            ("任务密钥=Zq7kd9Lm2x", "Zq7kd9Lm2x"),
            ("Passwort=Zq7kd9Lm", "Zq7kd9Lm"),
            (
                "deploy with HRKU-AAbbCCddEEffGGhhIIjjKKllMMnnOOppQQ",
                "HRKU-AAbb",
            ),
            (
                // split so the fixture is not taken for a live token by secret scanners
                concat!("shop token shp", "at_0123456789abcdef0123456789abcdef"),
                "shpat_0123",
            ),
        ] {
            let (a, b) = secret_span(t, &known).unwrap_or_else(|| panic!("not refused: {t}"));
            assert!(
                t[a..b].contains(value) || value.contains(&t[a..b]),
                "{t}: {}",
                &t[a..b]
            );
            let shown = shown_before(t, a);
            assert!(!shown.contains(value), "{t} -> {shown}");
        }
        // through the store's masker as the tools call it
        assert_eq!(secret_in_writing("Signature=adhoc"), None);
        let part = secret_in_writing("Login for UAT: user admin, password: hunter2x").unwrap();
        assert!(
            part.contains("password") && !part.contains("hunter2x"),
            "{part}"
        );
    }

    #[test]
    fn an_aws_secret_key_after_an_equals_sign_is_masked_and_many_key_ids_stay_quick() {
        let id = "AKIAIOSFODNN7EXAMPLE";
        let key = "wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY12";
        assert_eq!(key.len(), 40);
        for t in [format!("aws_key={key} {id}"), format!("{id},{key}")] {
            assert!(!aws_secret_keys(&t).contains(key), "{t}");
        }
        // longer base64 (padding after it) is not one
        let long = format!("{id} blob={key}AAAA==");
        assert_eq!(aws_secret_keys(&long), long);
        // thousands of key ids and runs: found by halving, not by trying each id
        let dump: String = (0..5000)
            .map(|i| format!("AKIA{:016} {key}\n", i))
            .collect();
        let started = std::time::Instant::now();
        let masked = aws_secret_keys(&dump);
        assert!(!masked.contains(key));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_large_text_cut_at_the_megabyte_inside_a_character_does_not_panic() {
        // the megabyte mark falls inside 支 (three bytes)
        let mut t = "a".repeat((1 << 20) - 1);
        t.push_str("支付 {\"password\": \"hunter2x9\"}");
        let mut out = vec![];
        embedded_json_fields(&t, &mut out);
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

        // an AWS secret access key has no prefix: masked beside its key id, under any name or none
        for pair in [
            "AKIAIOSFODNN7EXAMPLE wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "id,secret\nAKIAIOSFODNN7EXAMPLE,wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "keys: wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY (for AKIAIOSFODNN7EXAMPLE)",
        ] {
            let shown = credentials_in_text(pair);
            assert!(!shown.contains("wJalrXUtnFEMI"), "{shown}");
            let shown = credentials_in(pair, true);
            assert!(!shown.contains("wJalrXUtnFEMI"), "{shown}");
        }
        // a commit hash beside a key id, and 40 characters with no key id near, stay
        let shown =
            credentials_in_text("AKIAIOSFODNN7EXAMPLE at 9397311c0ffee9397311c0ffee9397311c0ffee0");
        assert!(
            shown.contains("9397311c0ffee9397311c0ffee9397311c0ffee0"),
            "{shown}"
        );
        let shown = credentials_in_text("trace wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY");
        assert!(
            shown.contains("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY"),
            "{shown}"
        );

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
    fn a_panels_field_names_keep_their_placeholders_as_notes() {
        // flag_fields lists the fields a panel has: a token field's placeholder after its label
        // read as a hash's value and came back as •••; flag_fields answers as notes, so it stays
        assert!(crate::server::ai::mcp::answers_notes_for_test(
            "flag_fields"
        ));
        let names =
            json!({ "available": ["URL", "Token", "eyJhbGciOi…", "Authorization: are dropped"] });
        let shown = mask_with(names.clone(), &Masker::new(&[]), true);
        assert_eq!(shown, names);
        // a real token among them is still masked
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let shown = mask_with(
            json!({ "available": ["Token", jwt] }),
            &Masker::new(&[]),
            true,
        );
        assert!(!shown.to_string().contains("dozjgNryP4J3"), "{shown}");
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

    /// A deploy's ordinary inputs are not credentials, in any form the assistant reads them; a
    /// credential-named one still is (the AI-prepared trigger once showed `environment: •••`,
    /// which turned out to be the confirmation hiding values until the pipeline's kinds came).
    #[test]
    fn ordinary_deploy_inputs_are_kept_and_credential_named_ones_are_masked() {
        let m = Masker::new(&[]);
        for (k, v) in [
            ("environment", "staging"),
            ("env", "production"),
            ("ENV", "staging"),
            ("region", "ap-southeast-1"),
            ("branch", "release/2026-12"),
            ("tag", "v1.4.2"),
            ("version", "1.4.2"),
            ("ref", "main"),
            ("DRY_RUN", "true"),
        ] {
            assert!(!credential_field(k), "{k}");
            assert!(!looks_secret(k, v), "{k}={v}");
            let json = mask_with(serde_json::json!({ k: v }), &m, false);
            assert_eq!(json[k], v, "{k}");
            for t in [format!("{k}: {v}"), format!("{k}={v}"), format!("{k}：{v}")] {
                assert_eq!(mask_string(&t, &m, false), t);
            }
        }
        for (k, v) in [
            ("DEPLOY_PW", "hunter2-deploy"),
            ("password", "staging"),
            ("api_key", "ak-1234567890"),
            ("deploy_token", "abc123def456"),
            ("DB_SECRET", "s3cr3t-value"),
        ] {
            assert!(looks_secret(k, v), "{k}={v}");
            let json = mask_with(serde_json::json!({ k: v }), &m, false);
            assert_eq!(json[k], MASK, "{k}");
            assert!(
                !mask_string(&format!("{k}: {v}"), &m, false).contains(v),
                "{k}: {v}"
            );
        }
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
