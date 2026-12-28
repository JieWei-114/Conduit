//! Weak spots in the user's own services and code, each with how to mend it.
//!
//! It looks, and never attacks: a site gets the few plain requests a browser would send it; a
//! folder is read on this Mac. Only the dependency check asks someone else (osv.dev, the open
//! list of known vulnerabilities), and tells it the names and versions of public packages alone.
//! What was found is remembered, so that the next check says what is new and what is mended.
//! What it finds is a place to look at, not a verdict; what it does not find is no proof.

mod checklist;
mod compare;
mod danger;
mod history;
mod locks;
mod setup;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::{routing, Json, Router};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    High,
    Medium,
    Low,
}
use checklist::{Check, Looked};
use Level::{High, Low, Medium};
use crate::server::answer;

#[derive(Debug, Clone, Serialize)]
struct Finding {
    level: Level,
    check: Check,
    title: String,
    /// The file and line, the header, the package.
    #[serde(rename = "where")]
    at: String,
    why: String,
    fix: String,
    /// What the line of the file says, as a mark of it: the line may hold the secret.
    #[serde(skip)]
    line: String,
    /// Stays the same from one check to the next (compare.rs).
    id: String,
    /// Not there at the last check.
    new: bool,
}
fn finding(level: Level, check: Check, title: impl Into<String>, at: impl Into<String>, why: impl Into<String>, fix: impl Into<String>) -> Finding {
    Finding { level, check, title: title.into(), at: at.into(), why: why.into(), fix: fix.into(), line: String::new(), id: String::new(), new: false }
}

/// A line told from others without repeating it.
fn mark_of(line: &str) -> String {
    use sha2::Digest;
    hex::encode(&sha2::Sha256::digest(line.trim())[..12])
}

// ---------- a site ----------

/// What a page's headers leave open. `https`: how it was reached.
fn headers(h: &[(String, String)], https: bool, page: bool) -> Vec<Finding> {
    let get = |n: &str| h.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_lowercase());
    let mut out = vec![];
    if https && get("strict-transport-security").is_none() {
        out.push(finding(Medium, Check::Encrypted, "HSTS is not set", "Strict-Transport-Security", "A visitor who types the name without https goes over plain HTTP first, where others on the network can read and change it.", "Send `Strict-Transport-Security: max-age=31536000` on every https answer; add `includeSubDomains` once every subdomain has https."));
    }
    let csp = get("content-security-policy").unwrap_or_default();
    if page {
        // what scripts go by: a directive of their own, else the one for everything
        let rule = |name: &str| csp.split(';').map(str::trim).find(|d| d.split_whitespace().next() == Some(name));
        let scripts = rule("script-src").or_else(|| rule("default-src"));
        if scripts.is_none() {
            out.push(finding(Medium, Check::Scripts, "No Content Security Policy", "Content-Security-Policy", "If someone gets their text into a page, it can run as a script with the visitor's session.", "Start with `Content-Security-Policy-Report-Only: default-src 'self'`, see what it reports, then send it as `Content-Security-Policy`."));
        } else if scripts.is_some_and(|s| s.contains("'unsafe-inline'") && !s.contains("'nonce-") && !s.contains("'sha")) {
            out.push(finding(Low, Check::Scripts, "CSP allows inline scripts", "Content-Security-Policy: 'unsafe-inline'", "That is the way injected scripts run, so the policy stops little.", "Give each inline script a nonce or a hash, and take 'unsafe-inline' out of script-src."));
        }
        if get("x-frame-options").is_none() && !csp.contains("frame-ancestors") {
            out.push(finding(Low, Check::Framed, "No clickjacking protection", "X-Frame-Options, frame-ancestors", "A page under a transparent copy of yours can have visitors press your buttons without knowing.", "Send `Content-Security-Policy: frame-ancestors 'self'` (name the sites that may embed it, if any do)."));
        }
    }
    if get("x-content-type-options").as_deref() != Some("nosniff") {
        out.push(finding(Low, Check::Sniffed, "MIME sniffing is not turned off", "X-Content-Type-Options", "A file a user uploaded as text can be run as a script.", "Send `X-Content-Type-Options: nosniff` on every answer."));
    }
    for name in ["server", "x-powered-by", "x-aspnet-version"] {
        if let Some(v) = get(name).filter(|v| v.chars().any(|c| c.is_ascii_digit()) || name != "server") {
            out.push(finding(Low, Check::Version, "Software version is exposed", format!("{name}: {v}"), "It tells which known weaknesses to try.", if name == "server" { "Turn the version off (nginx: `server_tokens off;`)." } else { "Take the header out (Express: `app.disable('x-powered-by')`)." }));
        }
    }
    for (_, v) in h.iter().filter(|(k, _)| k == "set-cookie") {
        let (name, low) = (v.split('=').next().unwrap_or_default(), v.to_lowercase());
        let has = |a: &str| low.split(';').skip(1).any(|p| p.trim().split('=').next() == Some(a));
        let session = ["sess", "sid", "token", "auth", "jwt", "login"].iter().any(|w| name.to_lowercase().contains(w));
        let mut lacks = vec![];
        if https && !has("secure") {
            lacks.push(("Secure", "it is sent over plain HTTP too"));
        }
        if !has("httponly") && session {
            lacks.push(("HttpOnly", "a script in the page can read it"));
        }
        if !has("samesite") {
            lacks.push(("SameSite=Lax", "other sites' forms can use it"));
        }
        if !lacks.is_empty() {
            let (names, whys): (Vec<_>, Vec<_>) = lacks.into_iter().unzip();
            out.push(finding(if session { Medium } else { Low }, Check::Cookies, format!("Cookie {name} lacks security flags"), format!("Set-Cookie: {name}"), format!("As it is, {}.", whys.join(", and ")), format!("Add {} where it is set.", names.join("; "))));
        }
    }
    out
}

/// What the page itself brings in from elsewhere, as it is sent (what a script adds is not seen).
fn tags(html: &str, own: &str, https: bool) -> Vec<Finding> {
    static TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<(script|iframe|link|img|video|audio|source)\b([^>]*)>").expect("compiles"));
    static FROM: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?is)\b(?:src|href)\s*=\s*["']?((?:https?:)?//[^\s"'>]+)"#).expect("compiles"));
    // `cdn.example.com` and `www.example.com` are taken as one owner
    let owner = |h: &str| h.rsplit('.').take(2).map(str::to_lowercase).collect::<Vec<_>>();
    let (mut loose, mut plain, mut runs) = (BTreeSet::new(), BTreeSet::new(), false);
    for t in TAG.captures_iter(html) {
        let (tag, said) = (t[1].to_lowercase(), &t[2]);
        let Some(from) = FROM.captures(said).map(|c| c[1].to_string()) else { continue };
        let sheet = tag == "link" && said.to_lowercase().contains("stylesheet");
        if tag == "link" && !sheet {
            continue;
        }
        let host = from.split("//").nth(1).and_then(|r| r.split(['/', ':', '?']).next()).unwrap_or_default().to_string();
        if https && from.to_lowercase().starts_with("http://") {
            runs |= sheet || tag == "script" || tag == "iframe";
            plain.insert(host.clone());
        }
        if (tag == "script" || sheet) && owner(&host) != owner(own) && !said.to_lowercase().contains("integrity") {
            loose.insert(host);
        }
    }
    let names = |all: BTreeSet<String>| all.into_iter().take(6).collect::<Vec<_>>().join(", ");
    let mut out = vec![];
    if !plain.is_empty() {
        out.push(finding(if runs { Medium } else { Low }, Check::Mixed, "Parts of the page come over plain HTTP", names(plain), "They can be changed on the way; browsers refuse scripts and frames of this kind.", "Ask for them over https."));
    }
    if !loose.is_empty() {
        out.push(finding(Low, Check::Integrity, "Third-party scripts without an integrity hash", names(loose), "If that site is taken over, its script runs in your page.", "Serve a copy of your own; or add `integrity` and `crossorigin` where the file never changes."));
    }
    out
}

/// Whether it lets any other site read its answers with the visitor's session.
fn cors(h: &[(String, String)], asked_as: &str) -> Option<Finding> {
    let get = |n: &str| h.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let with_session = get("access-control-allow-credentials") == Some("true");
    (get("access-control-allow-origin") == Some(asked_as)).then(|| {
        finding(if with_session { High } else { Low }, Check::Origins, "CORS lets every site read its answers", "Access-Control-Allow-Origin", if with_session { "It repeats whatever origin asks and allows cookies: any page a signed-in user opens can read their data here." } else { "It repeats whatever origin asks. Without cookies only public answers can be read, but one setting more would open everything." }, "Keep a list of the origins that may ask, compare the whole origin with it, and send the header only for those.")
    })
}

#[derive(Deserialize)]
struct Site {
    url: String,
}
type Level2 = Level;
/// Paths that should never be reachable, each with how urgent and what it is.
const EXPOSED: [(&str, Level2, &str); 10] = [
    ("/.env", High, "an .env file"),
    ("/.git/config", High, "the git config of the repository"),
    ("/.git/HEAD", High, "the git data of the repository"),
    ("/.htpasswd", High, "an .htpasswd file"),
    ("/.aws/credentials", High, "AWS credentials"),
    ("/actuator/env", High, "Spring Boot's /actuator/env"),
    ("/actuator/heapdump", High, "Spring Boot's heap dump"),
    ("/.DS_Store", Medium, "a .DS_Store, which lists the folder"),
    ("/server-status", Medium, "the Apache status page"),
    ("/phpinfo.php", Medium, "a phpinfo() page"),
];

/// Whether what came back really is that file, not a page the server gives for anything.
fn is_exposed(path: &str, body: &[u8], ct: &str, len: u64) -> bool {
    let text = String::from_utf8_lossy(body);
    let low = text.to_lowercase();
    let html = ct.contains("html") || low.trim_start().starts_with("<!doctype") || low.contains("<html");
    match path {
        "/.env" => !html && text.lines().take(50).any(|l| {
            let l = l.trim();
            let key = l.split('=').next().unwrap_or("");
            l.contains('=') && !key.is_empty() && key.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        }),
        "/.git/config" => text.contains("[core]"),
        "/.git/HEAD" => text.trim_start().starts_with("ref:"),
        "/.htpasswd" => !html && text.lines().any(|l| { let l = l.trim(); l.len() > 5 && l.matches(':').count() == 1 && !l.contains(' ') }),
        "/.aws/credentials" => text.contains("aws_access_key_id"),
        "/actuator/env" => text.contains("\"propertySources\"") || text.contains("\"activeProfiles\""),
        "/actuator/heapdump" => ct.contains("octet-stream") || body.starts_with(b"JAVA PROFILE") || len > 100_000,
        "/.DS_Store" => body.get(0..4) == Some([0u8, 0, 0, 1].as_slice()) && body.get(4..8) == Some(b"Bud1".as_slice()),
        "/server-status" => text.contains("Apache Server Status"),
        "/phpinfo.php" => text.contains("phpinfo()") || (text.contains("PHP Version") && low.contains("<title>phpinfo")),
        _ => false,
    }
}

async fn site(s: Site) -> Result<Value, String> {
    let written = s.url.trim();
    let written = if written.contains("://") { written.to_string() } else { format!("https://{written}") };
    let u = url::Url::parse(&written).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some()).ok_or("that is no address: write it like https://example.com")?;
    let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).danger_accept_invalid_certs(true).user_agent("Mozilla/5.0 (conduit check)").build().map_err(|e| e.to_string())?;
    let https = u.scheme() == "https";
    let origin = "https://conduit-check.invalid";
    let head = |r: &reqwest::Response| -> Vec<(String, String)> { r.headers().iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect() };
    let said = |e: reqwest::Error| format!("{} {}", u.host_str().unwrap_or_default(), if e.is_timeout() { "did not answer in time".to_string() } else if e.is_connect() { "could not be reached".into() } else { format!("broke off its answer ({})", e.without_url()) });
    let mut r = http.get(u.clone()).send().await.map_err(said)?;
    let (status, h) = (r.status(), head(&r));
    let page = h.iter().any(|(k, v)| k == "content-type" && v.contains("html"));
    let mut found = headers(&h, https, page);
    let mut looked = Looked::default();
    for c in [Check::Encrypted, Check::Sniffed, Check::Version] {
        looked.at(c, 1);
    }
    for c in [Check::Scripts, Check::Framed] {
        looked.at(c, page.into());
    }
    if page {
        let mut body = vec![];
        let mut ended = false;
        while body.len() < FILE_BYTES as usize {
            match r.chunk().await {
                Ok(Some(part)) => body.extend_from_slice(&part),
                Ok(None) => {
                    ended = true;
                    break;
                }
                Err(_) => break,
            }
        }
        found.extend(tags(&String::from_utf8_lossy(&body), u.host_str().unwrap_or_default(), https));
        for c in [Check::Integrity, Check::Mixed].into_iter().filter(|c| https || *c != Check::Mixed) {
            looked.at(c, 1);
            looked.not(c, (!ended).into());
        }
    }
    looked.at(Check::Cookies, h.iter().filter(|(k, _)| k == "set-cookie").count());
    if let Ok(r) = http.get(u.clone()).header("origin", origin).send().await {
        found.extend(cors(&head(&r), origin));
        looked.at(Check::Origins, 1);
    } else {
        looked.not(Check::Origins, 1);
    }
    let own = u.host_str().is_some_and(|h| h == "localhost" || h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|i| i.is_loopback()));
    let mut unsure = String::new();
    if https {
        let t = super::diag::certificate(u.host_str().unwrap_or_default(), u.port_or_known_default().unwrap_or(443)).await;
        if t["ok"] == true {
            let days = t["daysLeft"].as_i64().unwrap_or(999);
            if t["expired"] == true || t["authorized"] != true {
                found.push(finding(High, Check::Certificate, "Its certificate is not trusted", t["subject"].as_str().unwrap_or_default(), format!("{}. Visitors get a warning, and learn to press past it.", if t["expired"] == true { "It has expired" } else { t["authError"].as_str().unwrap_or("It was not accepted") }), "Get a certificate from a public authority for this exact name (Let's Encrypt is free), and serve its whole chain."));
            } else if days < 21 {
                found.push(finding(if days < 7 { High } else { Medium }, Check::Certificate, format!("Its certificate ends in {days} days"), t["validTo"].as_str().unwrap_or_default(), "After that nobody can open it without a warning.", "Renew it now, and find out why it was not renewed by itself."));
            }
        }
        if t["ok"] == true {
            looked.at(Check::Certificate, 1);
        } else {
            looked.not(Check::Certificate, 1);
            unsure = format!(" Its certificate could not be checked ({}).", t["error"].as_str().unwrap_or("no reason given"));
        }
        if u.port().is_none() {
            let mut plain = u.clone();
            let _ = plain.set_scheme("http");
            if let Ok(r) = http.get(plain).send().await {
                let on = r.headers().get("location").and_then(|l| l.to_str().ok()).is_some_and(|l| l.starts_with("https://"));
                if r.status().is_success() || (r.status().is_redirection() && !on) {
                    found.push(finding(Medium, Check::Encrypted, "Plain HTTP is not redirected to HTTPS", "http://, port 80", "What is sent there can be read and changed on the way.", "Answer every http:// request with a 301 to the same address on https://."));
                }
            }
        }
    } else if !own {
        found.push(finding(High, Check::Encrypted, "HTTPS is not used", u.origin().ascii_serialization(), "Everything sent to it, passwords and sessions too, can be read and changed on the way.", "Serve it over https, and redirect http there."));
    }
    // files that should never be served
    looked.at(Check::Exposed, 1);
    let root = u.origin().ascii_serialization();
    let probes = EXPOSED.iter().map(|(path, level, what)| {
        let http = http.clone();
        let url = format!("{root}{path}");
        async move {
            let r = http.get(&url).send().await.ok()?;
            if !r.status().is_success() {
                return None;
            }
            let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
            let len = r.content_length().unwrap_or(0);
            let mut r = r;
            let mut body = vec![];
            while body.len() < 65536 {
                match r.chunk().await {
                    Ok(Some(p)) => body.extend_from_slice(&p),
                    _ => break,
                }
            }
            is_exposed(path, &body, &ct, len).then(|| finding(*level, Check::Exposed, "A sensitive file is served", url, format!("{what} is reachable by anyone here. It was not meant to be served."), "Block this path at the web server or proxy, and take the file out of the served folder."))
        }
    });
    found.extend(futures_util::future::join_all(probes).await.into_iter().flatten());
    let note = format!("It answered {}.{}{unsure}", status.as_u16(), if status.is_redirection() { " It leads on to another address: check that one too." } else { "" });
    compare::report("site", u.as_str(), note, found, looked, unsure.is_empty())
}

// ---------- a folder of code ----------

const FILES: usize = 60_000;
const FILE_BYTES: u64 = 1024 * 1024;
/// Findings of one kind shown; the rest are counted.
const SHOWN: usize = 200;

fn in_tests(path: &str) -> bool {
    static T: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(^|/)(tests?|__tests__|e2e|spec|fixtures?|mocks?|__mocks__|examples?|testdata|fuzz|proptest-regressions)/|[._-](test|spec|e2e-spec|mock|example|sample|template)\.|_test\.|/tests?\.rs$").expect("compiles"));
    T.is_match(path)
}

/// Forms only a real credential has, by their makers' own marks.
static KNOWN: Lazy<Vec<(&str, Regex)>> = Lazy::new(|| {
    [
        ("an AWS access key", r"\b(?:AKIA|ASIA)[A-Z2-7]{16}\b"),
        ("a GitHub token", r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{50,})"),
        ("a GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}"),
        ("a Slack token", r"\bxox[abprs]-[0-9A-Za-z-]{20,}"),
        ("an AI provider's key", r"\bsk-(?:ant-|proj-)[A-Za-z0-9_-]{30,}"),
        ("a Stripe key", r"\b[rs]k_live_[A-Za-z0-9]{20,}"),
        ("a Google key", r"\bAIza[A-Za-z0-9_-]{35}"),
        ("an npm token", r"\bnpm_[A-Za-z0-9]{36}\b"),
        ("a signed token (JWT)", r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{20,}"),
        // with what is in it: the first line alone is how a key's place is explained
        ("a private key", r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----(?:\\n|\s)*[A-Za-z0-9+/]{40,}"),
    ]
    .into_iter()
    .map(|(n, r)| (n, Regex::new(r).expect("compiles")))
    .collect()
});

/// The example every page about JWTs shows (jwt.io), by its signature.
const JWT_EXAMPLE: &str = "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

/// Whether `v`, given to something named a password or a key, looks like one: not a word, a
/// name, a place for one, or a reference to where it is.
fn looks_real(v: &str) -> bool {
    static STAND_IN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)example|sample|change.?me|placeholder|your|dummy|xxx|\*\*\*|<|\{|\$|%[A-Z(]|process\.|env\.|secretref|redacted|todo").expect("compiles"));
    let word = |w: &str| w.chars().all(char::is_alphabetic) || w.trim_start_matches('v').len() <= 2;
    v.len() >= 8
        && !v.contains(char::is_whitespace)
        && !v.contains("://")
        && !STAND_IN.is_match(v)
        && v.chars().any(|c| c.is_ascii_digit())
        && v.chars().any(|c| c.is_ascii_alphabetic())
        // `auth.token.v2`: a name, not a value
        && !v.split(['.', '-', '_', ':', '/']).all(word)
}

/// The secrets written in a file, by line; the value itself is never repeated. Code speaks of
/// tokens and passwords all day: only a value written out counts, in quotes, or bare in a
/// settings file.
fn secrets(path: &str, text: &str) -> Vec<Finding> {
    static NAMED: Lazy<Regex> = Lazy::new(|| Regex::new(r#"(?i)([\w.-]*(?:password|passwd|pwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credential)s?)["'`]?\s*(?::\s*&?(?:'static\s+)?(?:str|string|String)\s*=|[:=]>?)\s*(?:"([^"]*)"|'([^']*)'|`([^`]*)`|([^\s"'`,;#]+))"#).expect("compiles"));
    static URL: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b[a-z][a-z0-9+]{2,15}://[^\s/:@'\x22`]+:([^\s/@'\x22`]+)@([A-Za-z0-9.-]+)").expect("compiles"));
    static SETTINGS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(^|/)\.env[^/]*$|\.(ya?ml|properties|ini|conf|cfg|env|tfvars)$|(^|/)\.npmrc$").expect("compiles"));
    static GUESSED: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)^(?:password|passwd|admin|root|test|demo|dev|user|hunter|secret)[\W_]?\d{1,4}\W{0,2}$").expect("compiles"));
    let settings = SETTINGS.is_match(path);
    // a demo's password, by its line
    let mut guessed = BTreeSet::new();
    let mut hits: BTreeMap<usize, String> = BTreeMap::new();
    let line_of = |at: usize| text[..at].matches('\n').count() + 1;
    for (what, re) in KNOWN.iter() {
        for m in re.find_iter(text).filter(|m| !m.as_str().ends_with(JWT_EXAMPLE) && !m.as_str().contains("EXAMPLE")) {
            hits.entry(line_of(m.start())).or_insert_with(|| (*what).into());
        }
    }
    for (i, line) in text.lines().enumerate().filter(|(_, l)| l.len() < 4000) {
        for c in NAMED.captures_iter(line) {
            let bare = c.get(5).filter(|_| settings);
            if let Some(v) = (2..=4).find_map(|n| c.get(n)).or(bare).filter(|v| looks_real(v.as_str())) {
                if GUESSED.is_match(v.as_str()) {
                    guessed.insert(i + 1);
                    continue;
                }
                hits.entry(i + 1).or_insert_with(|| format!("the value of {}", &c[1]));
            }
        }
        for c in URL.captures_iter(line) {
            if !matches!(&c[2], "localhost" | "127.0.0.1") && looks_real(&c[1]) {
                hits.entry(i + 1).or_insert_with(|| format!("the password for {}", &c[2]));
            }
        }
    }
    // a test's code after its marker, in Rust, is a test wherever the file is
    let tests_from = if path.ends_with(".rs") { test_module(text) } else { usize::MAX };
    let lines: Vec<&str> = text.lines().collect();
    let marked = |mut f: Finding, line: usize| {
        f.line = lines.get(line - 1).map(|l| mark_of(l)).unwrap_or_default();
        f
    };
    guessed.retain(|line| !hits.contains_key(line) && !in_tests(path) && *line <= tests_from);
    let easy = guessed.into_iter().map(|line| marked(finding(Low, Check::Secrets, "A password that is easy to guess", format!("{path}:{line}"), "It is one of those tried first. For a demo on one machine that is all right; for anything others can reach it is an open door.", "See that nothing but the demo takes it."), line));
    hits.into_iter()
        .map(|(line, what)| {
            let test = in_tests(path) || line > tests_from;
            let f = finding(
                if test { Low } else { High },
                Check::Secrets,
                if test { "What looks like a secret, in a test" } else { "What looks like a secret, written in the code" },
                format!("{path}:{line}"),
                format!("It looks like {what}. Everyone who can read the code can use it, and it stays in git's history after it is taken out."),
                if test { "If it is a real one: change it where it is used, and make one up here." } else { "Change the secret where it is used first (taking it out of the code does not undo that it was seen), then read it from the environment or a vault." },
            );
            marked(f, line)
        })
        .chain(easy)
        .collect()
}

/// The line a Rust file's test module begins at. `#[cfg(test)]` on anything else is that thing's alone.
fn test_module(text: &str) -> usize {
    static MODULE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^(?:pub(?:\([^)]*\))?\s+)?mod\s").expect("compiles"));
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    (1..lines.len()).find(|i| lines[i - 1] == "#[cfg(test)]" && MODULE.is_match(lines[*i])).unwrap_or(usize::MAX)
}

/// TypeScript without its comments and without what its strings say.
fn code_only(text: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(text.len()), text);
    while let Some(c) = rest.chars().next() {
        let skip = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if let Some(said) = rest.strip_prefix("/*") {
            said.find("*/").map_or(rest.len(), |i| i + 4)
        } else if "'\"`".contains(c) {
            let mut escaped = false;
            let end = rest[1..].find(|x| {
                let ends = !escaped && (x == c || (x == '\n' && c != '`'));
                escaped = x == '\\' && !escaped;
                ends
            });
            out.push_str("''");
            end.map_or(rest.len(), |i| i + 2)
        } else {
            out.push(c);
            c.len_utf8()
        };
        rest = &rest[skip..];
    }
    out
}

/// Whether a file sets a guard for its whole app. One that only counts calls is none.
fn guards_all(text: &str) -> bool {
    static USES: Lazy<Regex> = Lazy::new(|| Regex::new(r"\buse(Class|Existing|Value|Factory)\s*:\s*").expect("compiles"));
    // `new X(…)`, `app.get(X)`, or a variable
    static NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[\s.\[]*(?:await\s+)?(?:new\s+|.*\.(?:get|resolve)(?:<[^>]*>)?\(\s*)?([\w.]+)").expect("compiles"));
    static COUNTS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)thrott|rate_?limit").expect("compiles"));
    static NAMES: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\bnew\s+(\w+)|\b(\w*guard\w*)").expect("compiles"));
    let counts = |name: &str| COUNTS.is_match(name);
    let one = |said: &str| NAME.captures(said).is_some_and(|c| !counts(&c[1]));
    // where what is open at the start of `s` closes
    let closes = |s: &str| {
        let mut depth = 0;
        s.find(|c| {
            depth += i32::from("({[".contains(c)) - i32::from(")}]".contains(c));
            depth < 0
        })
        .unwrap_or(s.len())
    };
    let code = code_only(text);
    // `{ provide: APP_GUARD, useClass: … }`, in either order
    let provided = code.match_indices("APP_GUARD").any(|(i, _)| {
        let mut depth = 0;
        let from = code[..i].rfind(|c| {
            depth += i32::from(c == '}') - i32::from(c == '{');
            depth < 0
        });
        let Some(from) = from.map(|a| a + 1) else { return false };
        let object = &code[from..from + closes(&code[from..])];
        let Some(uses) = USES.captures(object).filter(|_| object.contains("provide")) else { return false };
        let made = &object[uses.get(0).map_or(0, |m| m.end())..];
        if &uses[1] != "Factory" {
            return one(made);
        }
        // a factory names what it makes, and maybe what that needs
        let names: Vec<&str> = NAMES.captures_iter(made).filter_map(|c| c.get(1).or(c.get(2))).map(|m| m.as_str()).filter(|n| *n != "APP_GUARD").collect();
        let guards: Vec<&&str> = names.iter().filter(|n| n.to_lowercase().contains("guard")).collect();
        if guards.is_empty() { !names.iter().any(|n| counts(n)) } else { guards.iter().any(|n| !counts(n)) }
    });
    provided
        || code.split("useGlobalGuards(").skip(1).any(|rest| {
            let mut depth = 0;
            rest[..closes(rest)]
                .split(|c| {
                    // each in `...[a, b]` is one too
                    depth += i32::from("({".contains(c)) - i32::from(")}".contains(c));
                    c == ',' && depth == 0
                })
                .any(one)
        })
}

fn has_handlers(path: &str, text: &str) -> bool {
    path.ends_with(".ts") && !in_tests(path) && text.contains("@Controller")
}

/// NestJS handlers that nothing in the code stops a stranger from calling, as far as it shows.
fn unguarded(path: &str, text: &str) -> Vec<(usize, String)> {
    static CALL: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*@(Get|Post|Put|Patch|Delete|All|GrpcMethod|GrpcStreamMethod|MessagePattern)\s*\(").expect("compiles"));
    static NAME: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*(?:public\s+|private\s+|protected\s+)?(?:async\s+)?([A-Za-z_$][\w$]*)\s*\(").expect("compiles"));
    // a guard, or a decorator whose name says the question was thought of
    static THOUGHT_OF: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)@\w*(guard|auth|permission|role|public|internal|anonymous|acl|access|apikey|signature)\w*").expect("compiles"));
    // Swagger's only describe: `@ApiBearerAuth()` lets everybody in
    static ONLY_SAYS: Lazy<Regex> = Lazy::new(|| Regex::new(r"@Api(?:\w*Response|BearerAuth|BasicAuth|CookieAuth|OAuth2|Security)\b").expect("compiles"));
    // counting calls lets everybody in
    static LIMITS: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)@UseGuards\(\s*\w*(?:thrott|rate_?limit)\w*\s*\)").expect("compiles"));
    let thought_of = |block: &str| THOUGHT_OF.is_match(&LIMITS.replace_all(&ONLY_SAYS.replace_all(block, ""), ""));
    if !has_handlers(path, text) {
        return vec![];
    }
    let mut out = vec![];
    // the decorators seen since the last thing they could belong to, and the class's own
    let (mut block, mut class_ok, mut depth) = (String::new(), false, 0i32);
    let mut call: Option<usize> = None;
    for (i, line) in text.lines().enumerate() {
        let l = line.trim();
        if depth == 0 && (l.is_empty() || l.starts_with("//") || l.starts_with('*') || l.starts_with("/*")) {
            continue;
        }
        if depth > 0 || l.starts_with('@') {
            if CALL.is_match(line) && depth == 0 {
                call = Some(i + 1);
            }
            block.push_str(l);
            block.push('\n');
            depth += l.matches(['(', '{', '[']).count() as i32 - l.matches([')', '}', ']']).count() as i32;
            depth = depth.max(0);
            continue;
        }
        if l.contains("class ") {
            class_ok = thought_of(&block);
        } else if let (Some(at), Some(name)) = (call, NAME.captures(line)) {
            if !class_ok && !thought_of(&block) {
                out.push((at, name[1].to_string()));
            }
        }
        block.clear();
        call = None;
    }
    out
}

/// The app a file is part of: what is before its `src/`.
fn app_of(path: &str) -> &str {
    path.find("src/").map_or("", |i| &path[..i])
}

fn walk(root: &Path) -> impl Iterator<Item = (String, PathBuf)> + '_ {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | "node_modules" | "target" | "dist" | "build" | "vendor" | ".venv")))
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(move |e| (e.path().strip_prefix(root).unwrap_or(e.path()).to_string_lossy().into_owned(), e.path().to_path_buf()))
        .take(FILES)
}

/// Written by a tool, or by others: what is in it is not the user's to mend there.
fn looks_generated(name: &str) -> bool {
    let base = name.rsplit('/').next().unwrap_or(name);
    matches!(base, "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "Cargo.lock" | "go.sum") || base.ends_with(".min.js") || base.ends_with(".map") || name.split('/').any(|d| matches!(d, "node_modules" | "target" | "dist" | "build" | "vendor" | ".venv"))
}

/// The files of a folder with what they say; none for one that is too large or no text.
fn code_files(root: &Path) -> impl Iterator<Item = (String, Option<String>)> + '_ {
    walk(root).map(|(name, file)| {
        let small = file.metadata().is_ok_and(|m| m.len() <= FILE_BYTES);
        (name, small.then(|| std::fs::read_to_string(&file).ok()).flatten())
    })
}

fn root(path: &str) -> Result<PathBuf, String> {
    let path = if path.trim() == "~" { "~/" } else { path.trim() };
    let p = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    };
    let p = p.canonicalize().map_err(|_| format!("there is no folder {}", p.display()))?;
    let home = std::env::var_os("HOME").map(PathBuf::from).and_then(|h| h.canonicalize().ok());
    if !p.is_dir() || p.components().count() < 3 || Some(&p) == home.as_ref() {
        return Err("give the folder of one project".into());
    }
    Ok(p)
}

fn folder(path: &str) -> Result<Value, String> {
    let root = root(path)?;
    let mut looked = Looked::default();
    let (mut found, mut handlers, mut guarded_apps, mut files, mut passed, mut seen) = (vec![], vec![], BTreeSet::new(), 0, 0, 0);
    for (name, text) in code_files(&root) {
        seen += 1;
        if looks_generated(&name) {
            continue;
        }
        let Some(text) = text else {
            passed += 1;
            // a picture is no loss, a file of code is
            let of = danger::reads(&name);
            of.iter().for_each(|c| looked.not(*c, 1));
            looked.not(Check::Secrets, (!of.is_empty()).into());
            continue;
        };
        files += 1;
        looked.at(Check::Secrets, 1);
        danger::reads(&name).into_iter().for_each(|c| looked.at(c, 1));
        found.extend(secrets(&name, &text));
        found.extend(danger::danger(&name, &text));
        match setup::setup(&name, &text) {
            Some((c, Some(f))) => {
                looked.at(c, 1);
                found.extend(f);
            }
            Some((c, None)) => looked.not(c, 1),
            None => {}
        }
        looked.at(Check::Guards, has_handlers(&name, &text).into());
        if name.ends_with(".ts") && !in_tests(&name) && guards_all(&text) {
            guarded_apps.insert(app_of(&name).to_string());
        }
        handlers.extend(unguarded(&name, &text).into_iter().map(|h| (name.clone(), h)));
    }
    // .env files git keeps
    if let Ok(o) = history::git(&root).args(["ls-files", "-z"]).output() {
        looked.at(Check::Settings, o.status.success().into());
        for f in String::from_utf8_lossy(&o.stdout).split('\0') {
            let base = f.rsplit('/').next().unwrap_or(f);
            if (base == ".env" || base.starts_with(".env.")) && !["example", "sample", "template", "dist", "test", "mock"].iter().any(|w| base.contains(w)) {
                found.push(finding(Medium, Check::Settings, "A settings file is kept in git", f, "Files like this fill up with secrets, and git keeps every version.", "`git rm --cached` it, name it in .gitignore, and keep a .env.example without values."));
            }
        }
    }
    for (file, (line, name)) in handlers {
        if !guarded_apps.contains(app_of(&file)) {
            found.push(finding(Medium, Check::Guards, format!("{name} has no access check"), format!("{file}:{line}"), "No guard on it, on its class, or for the whole app was found in the code: anyone who reaches the service may be able to call it. A gateway in front may check instead; the code does not say.", "Put the guard your other handlers use on it (`@UseGuards(…)`), or mark it public on purpose (`@Public()`)."));
        }
    }
    let note = format!("{files} files read, on this Mac only.{}{}", if passed > 0 { format!(" {passed} were not: over 1 MB, or not text.") } else { String::new() }, if seen == FILES { format!(" It has more than {FILES}: the rest were not looked at.") } else { String::new() });
    compare::report("folder", &root.to_string_lossy(), note, found, looked, seen < FILES)
}

fn past(path: &str) -> Result<Value, String> {
    let root = root(path)?;
    let (note, found, looked, whole) = history::history(&root)?;
    compare::report("history", &root.to_string_lossy(), note, found, looked, whole)
}

// ---------- a ZAP report ----------

/// Plain text out of the HTML ZAP writes in a description or a fix.
fn plain(html: &str) -> String {
    static TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]*>").expect("compiles"));
    let t = TAG.replace_all(html, " ");
    let t = t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#x27;", "'").replace("&amp;", "&");
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A local path, ~ for home, without asking it to be a folder.
fn a_file(path: &str) -> PathBuf {
    let path = path.trim();
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// The findings of a ZAP JSON report (what `zap-baseline.py -J` writes), and what it scanned.
fn zap(v: &Value) -> (String, Vec<Finding>) {
    let mut out = vec![];
    let mut target = String::new();
    for site in v["site"].as_array().into_iter().flatten() {
        let name = site["@name"].as_str().unwrap_or("");
        if target.is_empty() {
            target = name.to_string();
        }
        for a in site["alerts"].as_array().into_iter().flatten() {
            let level = match a["riskcode"].as_str().and_then(|s| s.parse::<u8>().ok()).unwrap_or(0) {
                3 => High,
                2 => Medium,
                1 => Low,
                _ => continue,
            };
            let instances = a["instances"].as_array().map(Vec::as_slice).unwrap_or_default();
            let first = instances.first().and_then(|i| i["uri"].as_str()).filter(|u| !u.is_empty()).unwrap_or(name);
            let at = if instances.len() > 1 { format!("{first} (+{} more)", instances.len() - 1) } else { first.to_string() };
            let title = a["name"].as_str().or_else(|| a["alert"].as_str()).unwrap_or("Alert");
            out.push(finding(level, Check::Scan, title, at, plain(a["desc"].as_str().unwrap_or("")), plain(a["solution"].as_str().unwrap_or(""))));
        }
    }
    (target, out)
}

fn imported(path: &str) -> Result<Value, String> {
    let file = a_file(path);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("could not read {}: {e}", file.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| "that is not a ZAP JSON report (zap-baseline.py -J report.json)".to_string())?;
    if !v["site"].is_array() {
        return Err("that is not a ZAP JSON report (zap-baseline.py -J report.json)".into());
    }
    let (target, found) = zap(&v);
    let target = if target.is_empty() { file.to_string_lossy().into_owned() } else { target };
    let note = format!("{} alerts ZAP reported, informational ones left out.", found.len());
    let mut looked = Looked::default();
    looked.at(Check::Scan, 1);
    compare::report("scan", &target, note, found, looked, true)
}

// ---------- dependencies ----------

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Package {
    ecosystem: &'static str,
    name: String,
    version: String,
}

/// The scopes a `.npmrc` sends to a registry of the company's own; `*`: everything goes there.
fn private_scopes(npmrc: &str) -> Vec<String> {
    let all = npmrc.lines().filter_map(|l| l.trim().strip_prefix("registry")).any(|l| l.trim_start().starts_with('=') && !l.contains("registry.npmjs.org"));
    let scopes = npmrc.lines().filter_map(|l| l.trim().split_once(":registry")).filter(|(s, at)| s.starts_with('@') && !at.contains("registry.npmjs.org")).map(|(s, _)| s.to_string());
    scopes.chain(all.then(|| "*".to_string())).collect()
}

/// The same, of yarn 2 and later.
fn yarn_private(text: &str) -> Vec<String> {
    let docs = super::config::yaml(text, "YAML").unwrap_or_default();
    let Some(d) = docs.first() else { return vec![] };
    let public = |r: &str| r.contains("registry.yarnpkg.com") || r.contains("registry.npmjs.org");
    let all = d["npmRegistryServer"].as_str().is_some_and(|r| !public(r));
    let scopes = d["npmScopes"].as_hash().into_iter().flatten().filter_map(|(k, _)| k.as_str()).map(|s| format!("@{s}"));
    scopes.chain(all.then(|| "*".to_string())).collect()
}

/// The packages of a lock file: public ones, and the names left out because they are not known to be.
fn packages(name: &str, text: &str, private: &[String]) -> (Vec<Package>, BTreeSet<String>) {
    let (mut out, mut left) = (vec![], BTreeSet::new());
    // `from`: whether the lock file says it came from the public registry; none: it does not say
    let mut npm = |full: &str, version: &str, from: Option<bool>| {
        if version.is_empty() || !version.starts_with(|c: char| c.is_ascii_digit()) {
            return;
        }
        let ours = private.iter().any(|s| full.starts_with(&format!("{s}/")));
        if from.unwrap_or(!private.iter().any(|s| s == "*")) && !ours {
            out.push(Package { ecosystem: "npm", name: full.into(), version: version.into() });
        } else {
            left.insert(full.split('/').next().unwrap_or(full).to_string());
        }
    };
    match name {
        "package-lock.json" => {
            let v: Value = serde_json::from_str(text).unwrap_or_default();
            for (at, p) in v["packages"].as_object().into_iter().flatten() {
                let Some((_, full)) = at.rsplit_once("node_modules/") else { continue };
                if p["link"] != true {
                    npm(full, p["version"].as_str().unwrap_or_default(), Some(p["resolved"].as_str().is_some_and(|r| r.starts_with("https://registry.npmjs.org/"))));
                }
            }
        }
        "pnpm-lock.yaml" => {
            // the keys under `packages:`: `/a@1.0.0(peer)`, `'@s/a@1.0.0'`; what follows one says where it came from
            static KEY: Lazy<Regex> = Lazy::new(|| Regex::new(r"^  '?/?((?:@[^/@\s]+/)?[^/@\s]+)[@/]([0-9][^('\s:]*)[^:]*:\s*$").expect("compiles"));
            let mut inside = false;
            let mut last: Option<(String, String, Option<bool>)> = None;
            for l in text.lines().chain(["end:"]) {
                if !l.starts_with(' ') && !l.is_empty() {
                    if let Some((n, v, p)) = last.take() {
                        npm(&n, &v, p);
                    }
                    inside = l.starts_with("packages:");
                    continue;
                }
                if !inside {
                    continue;
                }
                if let Some(c) = KEY.captures(l) {
                    if let Some((n, v, p)) = last.replace((c[1].into(), c[2].into(), None)) {
                        npm(&n, &v, p);
                    }
                } else if let (Some(at), Some(last)) = (l.find("tarball: "), last.as_mut()) {
                    last.2 = Some(l[at + 9..].trim_start_matches(['\'', '"']).starts_with("https://registry.npmjs.org/"));
                }
            }
        }
        "yarn.lock" => {
            // `"a@^1", "a@^1.2":`, and below it its version and where it came from
            for part in text.split("\n\n") {
                let line = |k: &str| part.lines().find_map(|l| l.trim().strip_prefix(k)).map(|v| v.trim().trim_matches('"'));
                if let Some(told) = line("resolution:") {
                    // yarn 2 and later say the registry only in their settings
                    if let Some((full, version)) = told.split_once("@npm:") {
                        npm(full, version, None);
                    }
                    continue;
                }
                let head = part.lines().find(|l| !l.starts_with([' ', '#']) && l.ends_with(':')).unwrap_or_default().trim_start_matches('"');
                let asked = head.split([',', '"']).next().unwrap_or_default().trim_end_matches(':');
                let asked = asked.split_once("@npm:").map_or(asked, |(_, real)| real);
                if let (Some((full, _)), Some(version)) = (asked.rsplit_once('@').filter(|(n, _)| !n.is_empty()), line("version ")) {
                    npm(full, version, Some(line("resolved ").is_some_and(|r| ["https://registry.yarnpkg.com/", "https://registry.npmjs.org/"].iter().any(|p| r.starts_with(p)))));
                }
            }
        }
        "Cargo.lock" => {
            let v: toml::Value = toml::from_str(text).unwrap_or(toml::Value::Boolean(false));
            for p in v.get("package").and_then(|p| p.as_array()).into_iter().flatten() {
                let get = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                match get("source").as_str() {
                    "" => {}
                    "registry+https://github.com/rust-lang/crates.io-index" => out.push(Package { ecosystem: "crates.io", name: get("name"), version: get("version") }),
                    _ => {
                        left.insert(get("name"));
                    }
                }
            }
        }
        _ => {}
    }
    (out, left)
}

#[derive(Default)]
struct Deps {
    /// each public package, and the lock files it is in
    all: BTreeMap<Package, BTreeSet<String>>,
    /// names left out, not known to be public
    left: BTreeSet<String>,
    /// lock files that were not read
    unread: Vec<String>,
}

fn dependencies(root: &Path) -> Deps {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // npm's own settings, and pnpm's, which are the same lines elsewhere
    let mut private: Vec<String> = [".npmrc", "Library/Preferences/pnpm/rc", ".config/pnpm/rc"].iter().filter_map(|f| std::fs::read_to_string(home.join(f)).ok()).flat_map(|t| private_scopes(&t)).collect();
    // an app opened from the Dock does not have what the shell sets, so its files are read too
    let set = ["npm_config_registry", "NPM_CONFIG_REGISTRY"].iter().filter_map(|k| std::env::var(k).ok());
    let shell = [".zshenv", ".zprofile", ".zshrc", ".profile", ".bash_profile", ".bashrc"].iter().filter_map(|f| std::fs::read_to_string(home.join(f)).ok());
    let shell = shell.flat_map(|t| t.lines().filter_map(|l| l.trim().trim_start_matches("export ").to_lowercase().strip_prefix("npm_config_registry=").map(str::to_string)).collect::<Vec<_>>());
    if set.chain(shell).any(|r| !r.contains("registry.npmjs.org")) {
        private.push("*".into());
    }
    let (mut locks, mut own) = (vec![], BTreeSet::new());
    let mut others: Vec<locks::Lock> = vec![];
    for e in ignore::WalkBuilder::new(root).hidden(false).filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | "node_modules" | "target" | "vendor" | ".venv"))).build().filter_map(Result::ok) {
        match e.file_name().to_str() {
            Some(".npmrc") => private.extend(std::fs::read_to_string(e.path()).map(|t| private_scopes(&t)).unwrap_or_default()),
            Some(n @ ("package-lock.json" | "pnpm-lock.yaml" | "Cargo.lock" | "yarn.lock")) => locks.push((n.to_string(), e.path().to_path_buf())),
            Some(n) if locks::is_lock(n) => others.push((n.to_string(), e.path().to_path_buf())),
            Some(".yarnrc.yml") => private.extend(std::fs::read_to_string(e.path()).map(|t| yarn_private(&t)).unwrap_or_default()),
            // the scope of what is written here is the project's own
            Some("package.json") => own.extend(std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v["name"].as_str().and_then(|n| n.split_once('/')).map(|(s, _)| s.to_string()))),
            _ => {}
        }
    }
    private.extend(own);
    // git often ignores a `.npmrc` (it holds a token), and one further up holds here too
    let above: BTreeSet<&Path> = locks.iter().flat_map(|(_, p)| p.ancestors().skip(1)).collect();
    private.extend(above.into_iter().filter_map(|d| std::fs::read_to_string(d.join(".npmrc")).ok()).flat_map(|t| private_scopes(&t)));
    let mut deps = Deps::default();
    for (name, path) in locks {
        let (p, l) = packages(&name, &std::fs::read_to_string(&path).unwrap_or_default(), &private);
        if p.is_empty() && l.is_empty() {
            deps.unread.push(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned());
        }
        deps.left.extend(l);
        let at = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
        for p in p {
            deps.all.entry(p).or_default().insert(at.clone());
        }
    }
    let not = locks::elsewhere(&home);
    for (name, path) in others {
        let at = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned();
        let (p, l, unsure) = locks::packages(&name, &std::fs::read_to_string(&path).unwrap_or_default(), &not);
        // a module of Go's may need nothing
        if unsure || (p.is_empty() && l.is_empty() && name != "go.mod") {
            deps.unread.push(at.clone());
        }
        deps.left.extend(l);
        for p in p {
            deps.all.entry(p).or_default().insert(at.clone());
        }
    }
    deps
}

fn osv() -> String {
    #[cfg(feature = "devserve")]
    if let Ok(u) = std::env::var("CONDUIT_TEST_OSV") {
        return u;
    }
    "https://api.osv.dev".into()
}

/// The first version after `now` that mends it, for this package.
fn mended(vuln: &Value, p: &Package) -> Option<String> {
    let parts = |v: &str| -> Vec<u64> { v.split(['-', '+']).next().unwrap_or_default().split('.').map(|n| n.parse().unwrap_or(0)).collect() };
    let now = parts(&p.version);
    let events = vuln["affected"].as_array()?.iter().filter(|a| a["package"]["name"] == p.name.as_str() && a["package"]["ecosystem"] == p.ecosystem).flat_map(|a| a["ranges"].as_array().cloned().unwrap_or_default()).flat_map(|r| r["events"].as_array().cloned().unwrap_or_default());
    events.filter_map(|e| e["fixed"].as_str().map(str::to_string)).filter(|v| parts(v) > now).min_by_key(|v| parts(v))
}

/// A notice that nobody looks after it any more: no weakness in itself.
fn unkept(v: &Value, p: &Package) -> bool {
    v["affected"].as_array().into_iter().flatten().any(|a| a["package"]["name"] == p.name.as_str() && a["database_specific"]["informational"] == "unmaintained")
}

fn how_bad(v: &Value) -> Level {
    match v["database_specific"]["severity"].as_str().unwrap_or_default() {
        "CRITICAL" | "HIGH" => High,
        "LOW" => Low,
        _ => Medium,
    }
}

async fn vulnerable(path: &str) -> Result<Value, String> {
    let root = root(path)?;
    let of = root.clone();
    let Deps { all, left, unread: unread_locks } = tokio::task::spawn_blocking(move || dependencies(&root)).await.map_err(|e| e.to_string())?;
    if all.is_empty() && !left.is_empty() {
        return Err("every package here comes from a registry of your own, as far as the lock files say: which are public cannot be told, so none was asked about".into());
    }
    if all.is_empty() {
        return Err("no lock file was found that names public packages (of npm, pnpm, yarn, Cargo, Poetry, uv, pip, Go, Composer or Bundler)".into());
    }
    let http = reqwest::Client::builder().timeout(Duration::from_secs(40)).build().map_err(|e| e.to_string())?;
    let (base, list) = (osv(), all.keys().cloned().collect::<Vec<_>>());
    let ask = |r: reqwest::RequestBuilder| async move {
        let r = r.send().await.map_err(|e| format!("osv.dev could not be asked ({})", e.without_url()))?;
        if !r.status().is_success() {
            return Err(format!("osv.dev answered {}", r.status().as_u16()));
        }
        serde_json::from_slice::<Value>(&r.bytes().await.map_err(|e| e.without_url().to_string())?).map_err(|e| e.to_string())
    };
    let mut hits: BTreeMap<String, Vec<Package>> = BTreeMap::new();
    for part in list.chunks(1000) {
        // a package with many notices is told in pages: asked again for those until there is no more
        let mut due: Vec<(&Package, String)> = part.iter().map(|p| (p, String::new())).collect();
        while !due.is_empty() {
            let body = json!({ "queries": due.iter().map(|(p, page)| json!({ "package": { "name": p.name, "ecosystem": p.ecosystem }, "version": p.version, "page_token": page })).collect::<Vec<_>>() });
            let v = ask(http.post(format!("{base}/v1/querybatch")).body(body.to_string())).await?;
            let results = v["results"].as_array().filter(|r| r.len() == due.len()).ok_or("osv.dev answered in a form Conduit does not know")?;
            let mut more = vec![];
            for ((p, page), r) in due.iter().zip(results) {
                for x in r["vulns"].as_array().into_iter().flatten() {
                    hits.entry(x["id"].as_str().unwrap_or_default().into()).or_default().push((*p).clone());
                }
                let next = r["next_page_token"].as_str().unwrap_or_default();
                if !next.is_empty() && next != page {
                    more.push((*p, next.to_string()));
                }
            }
            due = more;
        }
    }
    use futures_util::StreamExt;
    let details: Vec<(String, Result<Value, String>)> = futures_util::stream::iter(hits.keys().cloned().map(|id| {
        let r = ask(http.get(format!("{base}/v1/vulns/{id}")));
        async move { (id, r.await) }
    }))
    .buffer_unordered(8)
    .collect()
    .await;
    // several notices of one package are one piece of work: bring it to the version that mends them all
    let mut by_package: BTreeMap<Package, Vec<(String, Value)>> = BTreeMap::new();
    let mut unread = 0;
    for (id, d) in details {
        match d {
            // one notice taken back, or the same one told twice under another number
            Ok(d) if d["withdrawn"].is_string() => {}
            Ok(d) => hits[&id].iter().for_each(|p| by_package.entry(p.clone()).or_default().push((id.clone(), d.clone()))),
            Err(_) => unread += 1,
        }
    }
    let version = |v: &String| v.split('.').map(|n| n.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let found: Vec<Finding> = by_package
        .into_iter()
        .map(|(p, mut notes)| {
            let every: Vec<String> = notes.iter().map(|(id, _)| id.clone()).collect();
            notes.retain(|(id, d)| !d["aliases"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|a| every.iter().any(|o| o == a && o < id)));
            let at = all.get(&p).map(|f| f.iter().cloned().collect::<Vec<_>>().join(", ")).unwrap_or_default();
            if notes.iter().all(|(_, d)| unkept(d, &p)) {
                return finding(Low, Check::Unkept, format!("{} {} is no longer maintained", p.name, p.version), at, "No weakness is known, but one found from now on will not be mended.", "Nothing urgent: replace it, or what brings it in, when you next work there.");
            }
            notes.retain(|(_, d)| !unkept(d, &p));
            notes.sort_by_key(|(_, d)| how_bad(d));
            let level = notes.iter().map(|(_, d)| how_bad(d)).min().unwrap_or(Medium);
            let fixes: Vec<Option<String>> = notes.iter().map(|(_, d)| mended(d, &p)).collect();
            let to = fixes.iter().flatten().max_by_key(|v| version(v));
            let why = notes.iter().take(4).map(|(id, d)| format!("{} ({id})", d["summary"].as_str().unwrap_or("A known weakness").trim_end_matches('.'))).collect::<Vec<_>>().join(". ");
            let more = if notes.len() > 4 { format!(". And {} more", notes.len() - 4) } else { String::new() };
            let none = fixes.iter().filter(|f| f.is_none()).count();
            let fix = match to {
                Some(v) if none == 0 => format!("Bring {} to {v} or later. If another package holds it back, update that one, or set the version {}.", p.name, match p.ecosystem { "npm" => "in overrides", "crates.io" => "in [patch]", _ => "yourself" }),
                Some(v) => format!("Bring {} to {v} or later; {none} of these have no mended version yet.", p.name),
                None => format!("There is no mended version yet: see whether you use that part of {}, or replace it.", p.name),
            };
            finding(level, Check::Known, format!("{} {} has {}", p.name, p.version, if notes.len() == 1 { "a known weakness".into() } else { format!("{} known weaknesses", notes.len()) }), at, format!("{why}{more}."), fix)
        })
        .collect();
    let whole = unread == 0;
    let mut looked = Looked::default();
    looked.at(Check::Known, list.len());
    looked.not(Check::Known, left.len() + unread_locks.len() + unread);
    // only Rust's list says so
    let rust = list.iter().filter(|p| p.ecosystem == "crates.io").count();
    looked.at(Check::Unkept, rust);
    looked.not(Check::Unkept, if rust > 0 { unread } else { 0 });
    let left = if left.is_empty() { String::new() } else { format!(" Not asked about, as they are not public: {}.", left.iter().take(8).cloned().collect::<Vec<_>>().join(", ") + if left.len() > 8 { "…" } else { "" }) };
    let locks = if unread_locks.is_empty() { String::new() } else { format!(" Not read in full, being of another kind or naming no exact version: {}.", unread_locks.join(", ")) };
    let unread = if unread > 0 { format!(" {unread} notices could not be read: check again.") } else { String::new() };
    compare::report("packages", &of.to_string_lossy(), format!("{} public packages asked about at osv.dev.{left}{unread}{locks}", list.len()), found, looked, whole)
}

// ---------- the window ----------

#[derive(Deserialize)]
struct At {
    path: String,
}

pub fn routes() -> Router {
    use routing::post;
    Router::new()
        .route("/checks", routing::get(|| async { answer(Ok(checklist::list())) }))
        .route("/site", post(|Json(s): Json<Site>| async move { answer(site(s).await) }))
        .route("/folder", post(|Json(a): Json<At>| async move { answer(tokio::task::spawn_blocking(move || folder(&a.path)).await.unwrap_or_else(|e| Err(e.to_string()))) }))
        .route("/history", post(|Json(a): Json<At>| async move { answer(tokio::task::spawn_blocking(move || past(&a.path)).await.unwrap_or_else(|e| Err(e.to_string()))) }))
        .route("/aside", post(|Json(a): Json<compare::Aside>| async move { answer(compare::aside(&a)) }))
        .route("/packages", post(|Json(a): Json<At>| async move { answer(vulnerable(&a.path).await) }))
        .route("/scan", post(|Json(a): Json<At>| async move { answer(tokio::task::spawn_blocking(move || imported(&a.path)).await.unwrap_or_else(|e| Err(e.to_string()))) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What it says of a real folder, to judge its false alarms by: `CONDUIT_CODE=<folder>`.
    #[test]
    #[ignore = "reads a folder named by the environment"]
    fn look() {
        let Ok(code) = std::env::var("CONDUIT_CODE") else { return };
        for check in [folder, past] {
            let began = std::time::Instant::now();
            let v = check(&code).unwrap();
            println!("{} in {:?}", v["note"], began.elapsed());
            for f in v["found"].as_array().unwrap() {
                println!("{} | {} | {}", f["level"].as_str().unwrap(), f["title"].as_str().unwrap(), f["where"].as_str().unwrap());
            }
        }
    }

    fn h(all: &[(&str, &str)]) -> Vec<(String, String)> {
        all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_page_closed_off_well_has_nothing_to_mend() {
        let good = h(&[("strict-transport-security", "max-age=31536000"), ("content-security-policy", "default-src 'self'; frame-ancestors 'self'"), ("x-content-type-options", "nosniff"), ("server", "nginx"), ("set-cookie", "sid=1; Secure; HttpOnly; SameSite=Lax")]);
        assert_eq!(headers(&good, true, true).len(), 0, "{:?}", headers(&good, true, true));
        let bad = h(&[("server", "nginx/1.18.0"), ("set-cookie", "sid=1; Path=/"), ("set-cookie", "theme=dark; Secure; SameSite=Lax")]);
        let f = headers(&bad, true, true);
        assert_eq!(f.len(), 6, "{f:#?}");
        assert!(f.iter().any(|f| f.title.contains("sid") && f.level == Medium && f.fix.contains("HttpOnly")));
        assert!(!f.iter().any(|f| f.title.contains("theme")));
        // inline styles are not inline scripts, and what holds for everything holds for scripts
        let says = |csp: &str| headers(&h(&[("content-security-policy", csp)]), false, true).iter().filter(|f| f.at.contains("Content-Security-Policy")).map(|f| f.title.clone()).collect::<Vec<_>>();
        assert!(says("script-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'self'").is_empty());
        assert!(says("default-src 'self' 'unsafe-inline'; frame-ancestors 'self'")[0].contains("inline scripts"));
        assert!(says("frame-ancestors 'self'")[0].contains("No Content Security Policy"));
        // an API's answer is no page: no script policy is asked of it
        assert!(headers(&bad, true, false).iter().all(|f| !f.at.contains("Content-Security")));
    }

    #[test]
    fn what_a_page_brings_in_from_elsewhere_is_named() {
        let titles = |html: &str| tags(html, "www.shop.test", true).into_iter().map(|f| f.at).collect::<Vec<_>>();
        assert_eq!(titles("<script src=\"https://cdn.other.test/a.js\"></script><img src='http://img.shop.test/a.png'>"), ["img.shop.test", "cdn.other.test"]);
        assert!(titles("<script src='//static.shop.test/a.js'></script><script src='/b.js'></script><script src='https://cdn.other.test/a.js' integrity='sha384-x'></script><link rel=canonical href='http://www.shop.test/'><a href='http://x.test'>").is_empty());
    }

    #[test]
    fn a_served_sensitive_file_is_told_from_a_page_for_anything() {
        assert!(is_exposed("/.env", b"NODE_ENV=production", "text/plain", 0));
        assert!(!is_exposed("/.env", b"<!doctype html><html>app</html>", "text/html", 0));
        assert!(is_exposed("/.git/config", b"[core] x", "text/plain", 0));
        assert!(!is_exposed("/.git/config", b"not found", "text/plain", 0));
        assert!(is_exposed("/actuator/heapdump", b"", "application/octet-stream", 0));
        assert!(is_exposed("/.DS_Store", &[0u8, 0, 0, 1, b'B', b'u', b'd', b'1', 9, 9], "application/octet-stream", 0));
        assert!(!is_exposed("/phpinfo.php", b"<html>home</html>", "text/html", 0));
    }

    #[test]
    fn repeating_any_origin_with_cookies_is_the_worst() {
        let o = "https://a.invalid";
        assert_eq!(cors(&h(&[("access-control-allow-origin", o), ("access-control-allow-credentials", "true")]), o).unwrap().level, High);
        assert_eq!(cors(&h(&[("access-control-allow-origin", o)]), o).unwrap().level, Low);
        assert!(cors(&h(&[("access-control-allow-origin", "*")]), o).is_none());
    }

    #[test]
    fn a_handler_nobody_guards_is_named_and_the_others_are_not() {
        let ts = "@Controller('a')\nexport class A {\n  @Get('open')\n  async open(@Query() q: Q) {}\n\n  @UseGuards(JwtGuard)\n  @Get('shut')\n  shut() {}\n\n  @Public()\n  @Post()\n  meant() {}\n\n  @GrpcMethod('S', 'Do')\n  @Log({\n    a: 1,\n  })\n  async do(d: D) {}\n\n  helper() {}\n}\n\n@UseGuards(X)\n@Controller()\nexport class B {\n  @Get()\n  all() {}\n}\n";
        assert_eq!(unguarded("apps/x/src/a.controller.ts", ts), [(3, "open".to_string()), (14, "do".to_string())]);
        assert!(unguarded("apps/x/test/a.controller.ts", ts).is_empty());
        let told = "@Controller('a')\n@ApiBearerAuth()\nexport class A {\n  @Get()\n  @ApiUnauthorizedResponse({ description: 'no' })\n  open() {}\n}\n";
        assert_eq!(unguarded("src/a.controller.ts", told).len(), 1, "what only describes guards nothing");
        let limited = "@UseGuards(ThrottlerGuard)\n@Controller('a')\nexport class A {\n  @Get()\n  open() {}\n}\n";
        assert_eq!(unguarded("src/a.controller.ts", limited).len(), 1, "a limit lets everybody in");
        assert!(!guards_all("import { APP_GUARD } from '@nestjs/core';\n{ provide: APP_GUARD, useClass: ThrottlerGuard }"));
        assert!(guards_all("{ provide: APP_GUARD, useClass: ThrottlerGuard }, {\n  provide: APP_GUARD,\n  useClass: JwtGuard }"));
        assert!(guards_all("app.useGlobalGuards(new JwtGuard(reflector));"));
        assert!(guards_all("app.useGlobalGuards(new ThrottlerGuard(a), new JwtGuard());") && !guards_all("app.useGlobalGuards(new ThrottlerGuard(a))\nawait app.listen(3000)\n"));
        for real in [
            "{ useClass: JwtGuard, provide: APP_GUARD }",
            "{ useFactory: () => { return new JwtGuard(); }, provide: APP_GUARD }",
            "{ provide: APP_GUARD, useFactory: (r: Reflector) => new RolesGuard(r), inject: [Reflector] }",
            "app.useGlobalGuards(app.get(ThrottlerGuard), app.get(JwtGuard))",
            "const url = 'http://x'; app.useGlobalGuards(jwt)",
            "app.useGlobalGuards(...[new ThrottlerGuard(), new JwtGuard()])",
        ] {
            assert!(guards_all(real), "{real}");
        }
        for none in [
            "// app.useGlobalGuards(new JwtGuard());",
            "/* { provide: APP_GUARD, useClass: JwtGuard } */",
            "app.useGlobalGuards(app.get(ThrottlerGuard))",
            "app.useGlobalGuards(new ThrottlerGuard(options, new Reflector()))",
            "{ provide: APP_GUARD, scope: Scope.REQUEST, useClass: ThrottlerGuard }",
            "{ provide: APP_GUARD, useFactory: (r) => new ThrottlerGuard(r), inject: [Reflector] }",
            "{ provide: APP_GUARD, useClass: RateLimitGuard }",
            "app.useGlobalGuards(app.select(AppModule).get(ThrottlerGuard))",
            "import { APP_GUARD } from '@nestjs/core';",
        ] {
            assert!(!guards_all(none), "{none}");
        }
    }

    #[test]
    fn a_secret_is_named_by_its_line_and_never_repeated() {
        let key = format!("AKIA{}", "IOSFODNN7QWERTYU");
        let f = secrets("src/a.ts", &format!("const a = 1;\nconst k = '{key}';\nconst password = process.env.PASSWORD;\n"));
        assert_eq!(f.iter().map(|f| f.at.as_str()).collect::<Vec<_>>(), ["src/a.ts:2"]);
        assert!(!format!("{f:?}").contains(&key));
        assert_eq!(secrets("e2e/a.ts", &format!("'{key}'"))[0].level, Low);
    }

    /// Lines of real code that speak of secrets and hold none: each was once called one.
    #[test]
    fn code_that_only_speaks_of_secrets_is_left_alone() {
        for line in ["let token = token.trim().trim_start_matches(\"Bearer \").trim();", "token: r.get(2)?,", ".placeholder(\"-----BEGIN PRIVATE KEY-----\"),", "static TOKEN: Lazy<RwLock<Option<String>>> =", "let token = uuid::Uuid::new_v4().to_string();", "password: decodeURIComponent(u.password || ''),", "const secret = holdsSecret(set.requests);", "const m = /password=(\\S+)/i.exec(raw);", "pub tokens: Option<u64>,", "const token = location.hash.slice(1);", "const TOKEN_KEY = 'app.auth-token.v2';", "password: '${DB_PASSWORD_1}'", "apiKey: \"your-api-key-1234\"", "const password = process.env.PASSWORD1;", "t === 'token' ? 'Token' : 'OAuth2'"] {
            assert!(secrets("src/a.ts", line).is_empty(), "{line}");
        }
        assert!(secrets("a.ts", &format!("'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.{JWT_EXAMPLE}'")).is_empty());
        for (path, line, n) in [("a.ts", "const dbPassword = 'Tr0ub4dor&3x';", 1), ("a.rs", "const API_KEY: &str = \"9f8e7d6c5b4a39281706\";", 1), ("a.yaml", "  password: Tr0ub4dor3x", 1), ("a.ts", "  password: Tr0ub4dor3x", 0), ("a.ts", "'mongodb://app:Tr0ub4dor3x@db.acme.test/x'", 1), ("a.ts", "'mongodb://app:Tr0ub4dor3x@localhost/x'", 0), ("a.json", "\"client_secret\": \"b7Qk29sLmZ81\"", 1)] {
            assert_eq!(secrets(path, line).len(), n, "{path}: {line}");
        }
        let key = format!("-----BEGIN {}-----\n{}\n", "PRIVATE KEY", "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQ");
        assert_eq!(secrets("deploy/a.pem", &key).len(), 1);
    }

    #[test]
    fn a_private_scope_named_where_git_does_not_look_is_left_out() {
        let dir = crate::server::scratch::Scratch::new("conduit-deps", "");
        let app = dir.join("work/app");
        std::fs::create_dir_all(app.join(".git")).unwrap();
        let lock = "packages:\n\n  '@acme/a@1.0.0':\n    resolution: {integrity: x}\n\n  '@bolt/b@1.0.0':\n    resolution: {integrity: x}\n\n  ms@2.0.0:\n    resolution: {integrity: x}\n";
        for (f, t) in [("work/app/pnpm-lock.yaml", lock), ("work/app/.gitignore", ".npmrc\n"), ("work/app/.npmrc", "@acme:registry=https://npm.acme.test/\n"), ("work/.npmrc", "@bolt:registry=https://npm.acme.test/\n"), ("work/app/old/package-lock.json", "{\"dependencies\":{}}")] {
            std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.join(f), t).unwrap();
        }
        let d = dependencies(&app);
        assert_eq!(d.all.keys().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["ms"]);
        assert_eq!((d.left.len(), d.unread.as_slice()), (2, ["old/package-lock.json".to_string()].as_slice()));
        // everything comes from the company's own registry: nothing is known to be public
        std::fs::write(app.join(".npmrc"), "registry=https://npm.acme.test/\n").unwrap();
        assert!(dependencies(&app).all.is_empty());
    }

    #[test]
    fn only_public_packages_are_asked_about() {
        let names = |p: (Vec<Package>, BTreeSet<String>)| (p.0.iter().map(|p| format!("{}@{}", p.name, p.version)).collect::<Vec<_>>(), p.1.into_iter().collect::<Vec<_>>());
        let ours = private_scopes("@acme:registry=https://npm.acme.test/\n//npm.acme.test/:_authToken=x\n@pub:registry=https://registry.npmjs.org/\n");
        assert_eq!(ours, ["@acme"]);
        let pnpm = "lockfileVersion: '9.0'\npackages:\n\n  '@acme/a@1.0.0':\n    resolution: {integrity: x}\n\n  '@pub/b@2.1.0(react@18.0.0)':\n    resolution: {integrity: x}\n\n  lodash@4.17.15:\n    resolution: {integrity: x}\n\n  inner@1.0.0:\n    resolution: {integrity: x, tarball: https://npm.acme.test/inner.tgz}\n\nsnapshots:\n\n  zod@3.0.0: {}\n";
        assert_eq!(names(packages("pnpm-lock.yaml", pnpm, &ours)), (vec!["@pub/b@2.1.0".into(), "lodash@4.17.15".into()], vec!["@acme".into(), "inner".into()]));
        let old = "packages:\n\n  /@babel/core@7.1.0(x@1):\n    dev: true\n\n  /ms@2.0.0:\n    dev: true\n";
        assert_eq!(names(packages("pnpm-lock.yaml", old, &[])).0, ["@babel/core@7.1.0", "ms@2.0.0"]);
        let lock = r#"{"packages":{"":{"name":"me"},"node_modules/ms":{"version":"2.0.0","resolved":"https://registry.npmjs.org/ms/-/ms-2.0.0.tgz"},"node_modules/a/node_modules/@acme/z":{"version":"1.0.0","resolved":"https://npm.acme.test/z.tgz"}}}"#;
        assert_eq!(names(packages("package-lock.json", lock, &[])), (vec!["ms@2.0.0".into()], vec!["@acme".into()]));
        let cargo = "[[package]]\nname = \"time\"\nversion = \"0.1.42\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"inhouse\"\nversion = \"1.0.0\"\nsource = \"sparse+https://nexus.acme.test/\"\n\n[[package]]\nname = \"me\"\nversion = \"0.1.0\"\n";
        let yarn = "# yarn lockfile v1\n\n\"@acme/plan@^1.0.0\":\n  version \"1.0.0\"\n  resolved \"https://npm.acme.test/x\"\n\nms@2.0.0, ms@^2.0.0:\n  version \"2.0.0\"\n  resolved \"https://registry.yarnpkg.com/ms/-/ms-2.0.0.tgz#1\"\n";
        assert_eq!(names(packages("yarn.lock", yarn, &[])), (vec!["ms@2.0.0".into()], vec!["@acme".into()]));
        let berry = "\"@acme/plan@npm:^1.0.0\":\n  version: 1.0.0\n  resolution: \"@acme/plan@npm:1.0.0\"\n\n\"ms@npm:^2.0.0\":\n  version: 2.0.0\n  resolution: \"ms@npm:2.0.0\"\n\n\"app@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"app@workspace:.\"\n";
        assert_eq!(names(packages("yarn.lock", berry, &yarn_private("npmScopes:\n  acme:\n    npmRegistryServer: https://npm.acme.test\n"))), (vec!["ms@2.0.0".into()], vec!["@acme".into()]));
        assert_eq!(yarn_private("npmRegistryServer: \"https://npm.acme.test\"\n"), ["*"]);
        assert_eq!(names(packages("Cargo.lock", cargo, &[])), (vec!["time@0.1.42".into()], vec!["inhouse".into()]));
    }

    #[test]
    fn the_nearest_version_that_mends_it_is_named() {
        let p = Package { ecosystem: "npm", name: "x".into(), version: "4.17.15".into() };
        let v = json!({ "affected": [{ "package": { "name": "x", "ecosystem": "npm" }, "ranges": [{ "events": [{ "introduced": "0" }, { "fixed": "3.0.1" }, { "introduced": "4.0.0" }, { "fixed": "4.17.20" }] }, { "events": [{ "fixed": "5.0.0" }] }] }] });
        assert_eq!(mended(&v, &p).as_deref(), Some("4.17.20"));
        assert!(!unkept(&v, &p));
        assert!(unkept(&json!({ "affected": [{ "package": { "name": "x" }, "database_specific": { "informational": "unmaintained" } }] }), &p));
    }
}
