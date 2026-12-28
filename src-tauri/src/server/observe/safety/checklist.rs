//! Every check there is, so that a report can say what passed, and what nobody looked at.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Check {
    Encrypted,
    Certificate,
    Scripts,
    Framed,
    Sniffed,
    Version,
    Cookies,
    Origins,
    Mixed,
    Integrity,
    Exposed,
    Scan,
    Secrets,
    Settings,
    Guards,
    Query,
    Shell,
    Eval,
    Html,
    File,
    Address,
    Redirect,
    Tls,
    Random,
    Hash,
    Token,
    Cors,
    Mass,
    Crypto,
    Xml,
    Template,
    Debug,
    Csrf,
    Flags,
    Logs,
    Errors,
    Storage,
    Upload,
    Message,
    Docker,
    Compose,
    Kubernetes,
    Actions,
    Terraform,
    Past,
    Known,
    Unkept,
}
use Check::*;

/// Each check, the button that runs it, and what it is called.
const ALL: [(Check, &str, &str); 47] = [
    (Encrypted, "site", "HTTPS only"),
    (Certificate, "site", "TLS certificate"),
    (Scripts, "site", "Content Security Policy (CSP)"),
    (Framed, "site", "Clickjacking protection"),
    (Sniffed, "site", "MIME sniffing protection"),
    (Version, "site", "Software version not exposed"),
    (Cookies, "site", "Cookie flags (Secure, HttpOnly, SameSite)"),
    (Origins, "site", "CORS policy"),
    (Mixed, "site", "Mixed content (HTTP on an HTTPS page)"),
    (Integrity, "site", "Third-party scripts with integrity (SRI)"),
    (Exposed, "site", "No sensitive files served (.env, .git, …)"),
    (Secrets, "folder", "Hardcoded secrets"),
    (Settings, "folder", ".env files in git"),
    (Guards, "folder", "Endpoints without an access check (NestJS)"),
    (Query, "folder", "SQL and NoSQL injection"),
    (Shell, "folder", "Command injection"),
    (Eval, "folder", "Code injection and unsafe deserialization"),
    (Html, "folder", "Cross-site scripting (XSS)"),
    (File, "folder", "Path traversal"),
    (Address, "folder", "Server-side request forgery (SSRF)"),
    (Redirect, "folder", "Open redirect"),
    (Tls, "folder", "TLS verification turned off"),
    (Random, "folder", "Weak random numbers for secrets"),
    (Hash, "folder", "Weak password hashing"),
    (Token, "folder", "JWT verification"),
    (Cors, "folder", "CORS settings in the code"),
    (Mass, "folder", "Mass assignment"),
    (Crypto, "folder", "Weak encryption"),
    (Xml, "folder", "XML external entities (XXE)"),
    (Template, "folder", "Server-side template injection (SSTI)"),
    (Debug, "folder", "Debug mode"),
    (Csrf, "folder", "CSRF protection turned off"),
    (Flags, "folder", "Cookie flags in the code"),
    (Logs, "folder", "Secrets written to logs"),
    (Errors, "folder", "Error details sent to users"),
    (Storage, "folder", "Tokens in browser storage"),
    (Upload, "folder", "Upload size limit"),
    (Message, "folder", "postMessage to any site"),
    (Docker, "folder", "Dockerfile settings"),
    (Compose, "folder", "Docker Compose settings"),
    (Kubernetes, "folder", "Kubernetes settings"),
    (Actions, "folder", "GitHub Actions settings"),
    (Terraform, "folder", "Terraform settings"),
    (Past, "history", "Secrets in git history"),
    (Known, "packages", "Known vulnerabilities (CVE)"),
    (Unkept, "packages", "Unmaintained packages (Rust)"),
    (Scan, "scan", "Active scan (OWASP ZAP)"),
];

/// What no check here looks at, and what to do about it.
const BEYOND: [(&str, &str); 16] = [
    ("Broken access control (IDOR)", "Can one user open another user's data? Check every endpoint that takes an id, and test it with two accounts."),
    ("Attacks on the running service", "The code is only read, line by line; nothing is sent to the running service. Run OWASP ZAP against your own service and bring its report into the Active scan section: `docker run --rm -v \"$PWD:/zap/wrk\" zaproxy/zap-stable zap-baseline.py -t http://host.docker.internal:PORT -J report.json`."),
    ("Login protection and password reset", "See that wrong passwords are counted and slowed down, and that a reset link works once and ends soon."),
    ("Session management", "See that a token ends, and stops working after signing out or a new password."),
    ("Rate limiting", "See that costly calls are limited for each user. The Load panel shows how much the service can take."),
    ("Business logic", "Prices, amounts, discounts, skipped steps: no tool knows your rules. Write tests for them."),
    ("Race conditions", "Two requests at the same moment can both succeed where only one should. Test with parallel requests."),
    ("File upload", "The code check knows a missing size limit of multer alone. See that the kind is checked too, that files are kept outside the site's own folder, and served as downloads."),
    ("Personal data in logs", "Passwords and tokens given to a log are looked for, names, phones and addresses are not. Read a day of your own logs."),
    ("Security logging and alerts", "See that failed sign-ins and changed permissions are logged, and that an alarm reaches a person."),
    ("Cloud configuration", "Storage open to everyone, roles that may do too much, firewall rules: look with the provider's own advisor."),
    ("Container image vulnerabilities", "Weaknesses of the system in the image are not looked up. Trivy does that."),
    ("Helm templates", "They cannot be read before they are filled in. Run `helm template` into a folder and check that, or use Trivy."),
    ("Other programming languages", "Read are TypeScript, JavaScript, Python, Go, Java, Kotlin, PHP, Ruby, C# and Rust, the first two most closely. Endpoints without an access check are known for NestJS alone. Semgrep knows more."),
    ("Other package managers", "Read are npm, pnpm, yarn, Cargo, Poetry, uv, requirements.txt, go.mod, Composer and Bundler. For Maven, Gradle and NuGet use osv-scanner."),
    ("Prompt injection (AI features)", "Text the AI reads can hold instructions. See that it can do only what the person using it may do."),
];

/// How much each check had to look at, and how much of that it could not read.
#[derive(Default)]
pub(super) struct Looked(BTreeMap<Check, (usize, usize)>);

impl Looked {
    pub fn at(&mut self, check: Check, how_many: usize) {
        self.0.entry(check).or_default().0 += how_many;
    }
    pub fn not(&mut self, check: Check, how_many: usize) {
        self.0.entry(check).or_default().1 += how_many;
    }
    /// The checks of one kind for its report. `hidden`: found, and too many to be shown.
    pub fn report(&self, kind: &str, whole: bool, hidden: &BTreeMap<Check, usize>) -> Vec<Value> {
        let of = ALL.iter().filter(|(_, k, _)| *k == kind);
        of.map(|(c, ..)| {
            let (looked, unread) = self.0.get(c).copied().unwrap_or_default();
            json!({ "id": c, "looked": looked, "unread": if whole { unread } else { unread.max(1) }, "hidden": hidden.get(c).copied().unwrap_or(0) })
        })
        .collect()
    }
}

pub(super) fn list() -> Value {
    json!({
        "checks": ALL.iter().map(|(id, kind, name)| json!({ "id": id, "kind": kind, "name": name })).collect::<Vec<_>>(),
        "beyond": BEYOND.iter().map(|(name, how)| json!({ "name": name, "how": how })).collect::<Vec<_>>(),
    })
}
