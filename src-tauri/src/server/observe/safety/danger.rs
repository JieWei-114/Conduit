//! Ways of writing code that let a caller do more than was meant. Told by the line alone: where
//! the value came from is for the reader to see.

use once_cell::sync::Lazy;
use regex::Regex;

use super::{finding, in_tests, mark_of, test_module, Check, Finding, Level, Level::{High, Low, Medium}};

const WEB: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "vue"];
const PYTHON: &[&str] = &["py"];
const RUST: &[&str] = &["rs"];
const GO: &[&str] = &["go"];
const JAVA: &[&str] = &["java", "kt"];
const PHP: &[&str] = &["php"];
const RUBY: &[&str] = &["rb", "erb"];
const CSHARP: &[&str] = &["cs", "cshtml"];
const VUE: &[&str] = &["vue"];

struct Way {
    check: Check,
    of: &'static [&'static str],
    is: Regex,
    /// On the same line: it was thought of.
    unless: Option<Regex>,
    /// `unless` may stand anywhere in the file.
    whole_file: bool,
    level: Level,
    title: &'static str,
    why: &'static str,
    fix: &'static str,
}

const SQL: &str = "Possible SQL injection";
const SQL_WHY: &str = "If a caller has a say in that text, they can change what the statement does: read other people's rows, or delete them.";
const SQL_FIX: &str = "Give values as parameters (`$1`, `?`). A table or column name cannot be one: take it from a list of your own.";
const TLS: &str = "TLS verification is turned off";
const TLS_WHY: &str = "Someone between here and there can pretend to be the other side, and read and change everything.";
const TLS_FIX: &str = "Take it out. For an authority of your own, name its certificate (`ca`) instead.";
const SHELL: &str = "Possible command injection";
const SHELL_WHY: &str = "If a caller has a say in it, `;` or `$(…)` in the text runs a command of theirs on the server.";

const DATA: &str = "Unsafe deserialization or code injection";
const DATA_WHY: &str = "Whoever has a say in that data can have code of their choice run, with all the program may do.";
const XSS: &str = "Possible cross-site scripting (XSS)";
const XSS_WHY: &str = "If a user wrote any of it, a script in it runs as whoever looks at the page.";
const PATH: &str = "Possible path traversal";
const PATH_WHY: &str = "`../../` in the name leads out of the folder, to settings and keys.";
const PATH_FIX: &str = "Look the file up by an id; or resolve the whole path and check that it is still inside the folder.";
const SSRF: &str = "Possible server-side request forgery (SSRF)";
const SSRF_WHY: &str = "They can have it ask what only the server reaches: the cloud's metadata, databases, other services.";
const SSRF_FIX: &str = "Keep a list of the hosts it may ask, and refuse private addresses after the name is looked up.";
const MOVED: &str = "Possible open redirect";
const MOVED_WHY: &str = "A link to your site can end on a copy of it that asks for the password.";
const MOVED_FIX: &str = "Take only paths that begin with one `/`, or a list of your own.";
const GUESS: &str = "Weak random numbers for a secret";
const GUESS_WHY: &str = "They are not made for it: from a few of them the next can be worked out.";
const FAST: &str = "Weak password hashing";
const FAST_WHY: &str = "Whoever gets the table tries billions of guesses a second.";
const FAST_FIX: &str = "Use argon2id, scrypt or bcrypt.";
const MASS: &str = "Possible mass assignment";
const MASS_WHY: &str = "Every field a caller sends is kept: `role` or `balance` too, if the table has them.";
const MASS_FIX: &str = "Take the fields you expect, one by one, or check them against a schema that refuses others.";
const CRYPTO: &str = "Weak encryption";
const CRYPTO_WHY: &str = "The cipher is broken, or shows where the same text comes twice.";
const CRYPTO_FIX: &str = "Use AES-256-GCM or ChaCha20-Poly1305, with a new nonce each time.";
const XML: &str = "XML external entities (XXE) are allowed";
const XML_WHY: &str = "An XML file can then name files of the server, which are read into it.";
const SSTI: &str = "Possible server-side template injection (SSTI)";
const SSTI_WHY: &str = "A template is code: whoever writes it runs what they like on the server.";
const SSTI_FIX: &str = "Keep the template fixed, and give what the user wrote as a value.";
const CSRF: &str = "CSRF protection is turned off";
const CSRF_WHY: &str = "If it is signed in to with a cookie, another site can send its forms as the visitor.";
const CSRF_FIX: &str = "Leave it on for what uses cookies. An API that takes a token in a header does not need it.";
const FLAGS: &str = "A cookie is set without its flags";
const FLAGS_WHY: &str = "A script can read it, or it goes over plain HTTP.";
const FLAGS_FIX: &str = "Set HttpOnly, Secure and SameSite, unless a script must read it.";
const LOGS: &str = "A secret is written to the log";
const LOGS_WHY: &str = "Logs are kept long and read by many, and go to other systems.";
const LOGS_FIX: &str = "Leave it out, or log an id instead.";
const ERRORS: &str = "Error details are sent to the user";
const ERRORS_WHY: &str = "They show paths, versions and parts of the code.";
const ERRORS_FIX: &str = "Log them with an id, and send the id alone.";

static WAYS: Lazy<Vec<Way>> = Lazy::new(|| {
    // small letters are English as well: `select one from the list`
    const VERB: &str = r"(?:SELECT\s[^`]*?\sFROM\s|INSERT\s+INTO\s|UPDATE\s+\S+\s+SET\s|DELETE\s+FROM\s|select\s[^`]*?\sfrom\s+\S+\s+where\s|insert\s+into\s|update\s+\S+\s+set\s|delete\s+from\s)";
    let way = |check, of, is: &str, unless: &str, level, title, why, fix| Way { check, of, is: Regex::new(is).expect("compiles"), unless: (!unless.is_empty()).then(|| Regex::new(unless).expect("compiles")), whole_file: false, level, title, why, fix };
    // what a caller sent, as Express, Nest and Koa hand it over
    const SENT: &str = r"(?:ctx\.)?(?:req|request)\.(?:body|query|params)\b";
    // where a value goes: a name of a table put in there is most often the code's own
    const VALUE: &str = r"(?:=|<|>|(?i:\blike|\bin\s*\(|\bvalues\s*\())\s*'?%?";
    const PART: &str = r"(?:WHERE|AND|OR)\s";
    const PY_SENT: &str = r"(?:flask\.)?request\.(?:args|form|values|json|GET|POST|query_params)\b";
    const GO_SENT: &str = r"\w+\.(?:URL\.Query\(\)\.Get|FormValue|PostFormValue|PathValue)\(";
    const PHP_SENT: &str = r"\$_(?:GET|POST|REQUEST|COOKIE)\b";
    const NAMED: &str = r"(?i:\b\w*(?:token|secret|password|passcode|otp|nonce|salt|api_?key|session_?id)\w*)";
    const PRIVATE: &str = r"(?:password|passwd|secret|apiKey|api_key|privateKey|private_key|accessToken|access_token|refreshToken|refresh_token)";
    vec![
        // a tag before the backtick (sql`…`) makes parameters of them
        way(Check::Query, WEB, &format!(r"(?s)(?:^|[^\w`)\]>])`\s*(?:{VERB}|{PART})[^`]*{VALUE}\$\{{[^`]*`"), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(Check::Query, WEB, &format!(r#"["']\s*(?:{VERB}|{PART})[^"`\n]*{VALUE}["']\s*\+\s*[\w(]"#), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(Check::Query, PYTHON, &format!(r#"\bf(?:\x22{{3}}[^\x22]*?{VALUE}\{{[^\x22]*\x22|["']\s*(?:{VERB}|{PART})[^"\n]*{VALUE}\{{[^"\n]*["'])"#), "", Medium, SQL, SQL_WHY, "Give values as parameters: `execute(\"… WHERE id = %s\", (id,))`."),
        way(Check::Query, RUST, &format!(r##"\bformat!\(\s*r?#*"\s*(?:{VERB}|{PART})[^"\n]*{VALUE}\{{[^"\n]*""##), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(Check::Query, WEB, &format!(r"\.(?:find|findOne|findOneAnd\w+|updateOne|updateMany|deleteOne|deleteMany|countDocuments)\(\s*{SENT}(?:\.\w+)?\s*[,)]"), "", High, "Possible NoSQL injection", "The whole condition is what the caller sent: `{\"password\": {\"$ne\": null}}` matches everyone.", "Take the fields you expect, one by one, each made a string or checked against a schema."),
        way(Check::Shell, WEB, r"(?:^|[^.\w]|\b(?:child_process|cp)\.)(?:exec|execSync)\(\s*(?:`[^`\n]*\$\{|\x22[^\x22\n]*\x22\s*\+|'[^'\n]*'\s*\+)", "", Medium, SHELL, SHELL_WHY, "Use `execFile(program, [arguments])`: there is no shell to read them."),
        way(Check::Shell, PYTHON, r#"\b(?:os\.system|subprocess\.\w+)\(\s*(?:f["']|["'][^"'\n]*["']\s*(?:%|\+|\.format))"#, r"shell\s*=\s*False", Medium, SHELL, SHELL_WHY, "Use `subprocess.run([program, argument])` without `shell=True`."),
        way(Check::Eval, WEB, r"(?:^|[^.\w$])(?:eval\(\s*[^)\s'\x22`]|new\s+Function\()", "", Medium, "Possible code injection", "Whoever has a say in that text runs what they like, with all the program may do.", "Read data with `JSON.parse`; for formulas use a parser that knows only those."),
        way(Check::Eval, PYTHON, r"(?:^|[^.\w])(?:eval|exec)\(\s*[^)\s'\x22]|\bpickle\.loads?\(|\byaml\.load\((?:[^)]*\))", r"(?i)safe_?loader|def ", Medium, "Unsafe deserialization or code injection", "Whoever has a say in that data runs what they like, with all the program may do.", "Use `json.loads`, `ast.literal_eval` or `yaml.safe_load`."),
        way(Check::Tls, WEB, r"\brejectUnauthorized\s*:\s*false|NODE_TLS_REJECT_UNAUTHORIZED['\x22\]]*\s*[=:]\s*['\x22]?0", "", Medium, TLS, TLS_WHY, TLS_FIX),
        way(Check::Tls, PYTHON, r"\bverify\s*=\s*False\b|_create_unverified_context", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `verify=\"ca.pem\"`."),
        way(Check::Tls, RUST, r"\bdanger_accept_invalid_(?:certs|hostnames)\(\s*true", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `add_root_certificate`."),
        way(Check::Html, WEB, r"__html\s*:\s*[^'\x22\s]|\.(?:inner|outer)HTML\s*\+?=\s*(?:[^'\x22`\s=]|`[^`\n]*\$\{)", r"(?i)sanitiz|purify|escape|JSON\.stringify", Medium, "Possible cross-site scripting (XSS)", "If a user wrote any of it, a script in it runs as whoever looks at the page.", "Show it as text (`{value}`, `textContent`), or clean it first with DOMPurify."),
        way(Check::Random, WEB, r"(?i)\b\w*(?:token|secret|password|passcode|otp|nonce|salt|api_?key|session_?id)\w*\s*[:=][^=;\n]*\bMath\.random\(", "", Medium, "Weak random numbers for a secret", "`Math.random` is not made for it: from a few of its numbers the next can be worked out.", "Use `crypto.randomBytes(32)` or `crypto.randomUUID()`."),
        way(Check::Hash, WEB, r"(?i)createHash\(\s*['\x22](?:md5|sha-?1|sha-?256)['\x22]\s*\)[^;\n]*(?:password|passwd|pwd)", "", Medium, "Weak password hashing", "Whoever gets the table tries billions of guesses a second.", "Use argon2id, scrypt or bcrypt."),
        way(Check::Hash, PYTHON, r"(?i)hashlib\.(?:md5|sha1|sha256)\([^)\n]*(?:password|passwd|pwd)", "", Medium, "Weak password hashing", "Whoever gets the table tries billions of guesses a second.", "Use argon2id, scrypt or bcrypt."),
        way(Check::Token, WEB, r"(?i)\balgorithms?\s*:\s*\[?\s*['\x22]none['\x22]|\bignoreExpiration\s*:\s*true", "", High, "JWT verification is weakened", "With the algorithm `none` anyone writes their own token; without an end, a stolen one works for ever.", "Name the one algorithm you sign with, and let the end be checked."),
        way(Check::File, WEB, &format!(r"(?:readFile|readFileSync|createReadStream|sendFile|download)\([^)\n]*{SENT}"), r"(?i)basename\(", High, "Possible path traversal", "`../../` in the name leads out of the folder, to settings and keys.", "Look the file up by an id; or resolve the whole path and check that it is still inside the folder."),
        way(Check::Address, WEB, &format!(r"\b(?:fetch|axios(?:\.\w+)?|got(?:\.\w+)?)\(\s*{SENT}"), "", High, "Possible server-side request forgery (SSRF)", "They can have it ask what only the server reaches: the cloud's metadata, databases, other services.", "Keep a list of the hosts it may ask, and refuse private addresses after the name is looked up."),
        way(Check::Redirect, WEB, &format!(r"\.redirect\(\s*(?:\d+\s*,\s*)?{SENT}"), "", Medium, "Possible open redirect", "A link to your site can end on a copy of it that asks for the password.", "Take only paths that begin with one `/`, or a list of your own."),
        way(Check::Cors, WEB, r"(?s)\borigin\s*:\s*(?:true|['\x22]\*['\x22])[^}]{0,200}?\bcredentials\s*:\s*true|\bcredentials\s*:\s*true[^}]{0,200}?\borigin\s*:\s*true", "", High, "CORS lets every site read answers as the visitor", "Any page a signed-in user opens can read their data here.", "Name the origins that may ask."),
        way(Check::Query, WEB, r"['\x22]?\$where['\x22]?\s*:", "", Low, "`$where` runs a script in the database", "It is slow, and if a caller has a say in the text it runs what they like.", "Write it with the ordinary operators, or `$expr`."),
        // ---- more of the same, in the words of other languages
        way(Check::Query, GO, &format!(r"Sprintf\(\s*[\x22`]\s*(?:{VERB}|{PART})[^\x22`]*{VALUE}%[sdvq]|\x22\s*(?:{VERB}|{PART})[^\x22\n]*{VALUE}\x22\s*\+\s*\w"), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(Check::Query, JAVA, &format!(r"\x22\s*(?:{VERB}|{PART})[^\x22\n]*{VALUE}(?:\x22\s*\+\s*\w|\$\{{?\w)"), "", Medium, SQL, SQL_WHY, "Use a PreparedStatement with `?`, or named parameters."),
        way(Check::Query, CSHARP, &format!(r"\x22\s*(?:{VERB}|{PART})[^\x22\n]*{VALUE}(?:\x22\s*\+\s*\w|\{{\w)"), r"FromSqlInterpolated|FromSql\(\$", Medium, SQL, SQL_WHY, "Use parameters (`@id`)."),
        way(Check::Query, PHP, &format!(r"[\x22']\s*(?:{VERB}|{PART})[^\x22\n]*{VALUE}(?:[\x22']\s*\.\s*\$|\{{?\$\w)"), "", Medium, SQL, SQL_WHY, "Use a prepared statement (`?` with `execute`)."),
        way(Check::Query, RUBY, r"\.(?:where|find_by_sql|having|order|joins)\(\s*\x22[^\x22\n]*#\{", "", Medium, SQL, SQL_WHY, "Use `where(name: value)`, or `where(\"name = ?\", value)`."),
        way(Check::Shell, GO, r"exec\.Command(?:Context)?\((?:\w+,\s*)?\x22(?:/bin/)?(?:ba|z)?sh\x22,\s*\x22-c\x22,\s*(?:fmt\.Sprintf|\x22[^\x22\n]*\x22\s*\+|[A-Za-z_]\w*\s*[,)+])", "", Medium, SHELL, SHELL_WHY, "Give the program and its arguments to `exec.Command`, without `sh -c`."),
        way(Check::Shell, JAVA, r"\.exec\(\s*(?:\x22[^\x22\n]*\x22\s*\+|\x22[^\x22\n]*\$\{?\w)", "", Medium, SHELL, SHELL_WHY, "Use `ProcessBuilder` with a list of arguments."),
        way(Check::Shell, PHP, r"(?:^|[^>\w:$])(?:exec|shell_exec|system|passthru|popen|proc_open)\([^)\n]*\$", r"escapeshellarg", Medium, SHELL, SHELL_WHY, "Put each value through `escapeshellarg`, or do without the command."),
        way(Check::Shell, RUBY, r"(?:^|[^.\w])(?:system|exec|spawn)\(?\s*\x22[^\x22\n]*#\{", "", Medium, SHELL, SHELL_WHY, "Give the arguments one by one: `system(\"tar\", \"xf\", name)`."),
        way(Check::Eval, JAVA, r"new\s+ObjectInputStream\(", "", Medium, DATA, DATA_WHY, "Use JSON; or set an ObjectInputFilter that names the classes allowed."),
        way(Check::Eval, CSHARP, r"new\s+(?:BinaryFormatter|NetDataContractSerializer|LosFormatter)\(|TypeNameHandling\.(?:All|Auto|Objects)", "", Medium, DATA, DATA_WHY, "Use `System.Text.Json`."),
        way(Check::Eval, PHP, r"(?:^|[^>\w:$])(?:eval|unserialize|assert)\(\s*\$", r"allowed_classes", Medium, DATA, DATA_WHY, "Use `json_decode`."),
        way(Check::Eval, RUBY, r"\b(?:Marshal\.load|YAML\.unsafe_load)\(|(?:^|[^.\w])(?:instance_|class_)?eval\(?\s*(?:params|\x22[^\x22\n]*#\{)", "", Medium, DATA, DATA_WHY, "Use `JSON.parse` or `YAML.safe_load`."),
        way(Check::Tls, GO, r"\bInsecureSkipVerify\s*:\s*true", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `RootCAs`."),
        way(Check::Tls, JAVA, r"ALLOW_ALL_HOSTNAME_VERIFIER|NoopHostnameVerifier|[hH]ostnameVerifier\s*[({]\s*(?:\([^)]*\)|[\w, ]+)\s*->\s*true", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own, use a trust store."),
        way(Check::Tls, CSHARP, r"DangerousAcceptAnyServerCertificateValidator|CertificateValidationCallback\s*\+?=[^;\n]*=>\s*true", "", Medium, TLS, TLS_WHY, "Take it out."),
        way(Check::Tls, PHP, r"CURLOPT_SSL_VERIFY(?:PEER|HOST)\s*(?:,|=>)\s*(?:false|0)", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `CURLOPT_CAINFO`."),
        way(Check::Tls, RUBY, r"\bVERIFY_NONE\b", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `ca_file`."),
        way(Check::Html, VUE, r"\bv-html\s*=", r"(?i)sanitiz|purify", Medium, XSS, XSS_WHY, "Show it as text (`{{ value }}`), or clean it first with DOMPurify."),
        way(Check::Html, PYTHON, r"\bmark_safe\(\s*[^'\x22)\s]|\bMarkup\(\s*[^'\x22)\s]", r"(?i)escape|bleach|sanitiz", Medium, XSS, XSS_WHY, "Leave the escaping of the template on, or use `format_html`."),
        way(Check::Html, GO, r"\btemplate\.(?:HTML|JS)\(\s*[^\x22`)\s]", r"(?i)sanitiz|escape", Medium, XSS, XSS_WHY, "Leave it to html/template to escape it."),
        way(Check::Html, PHP, &format!(r"(?:\becho\b|\bprint\b|<\?=)[^;\n]*{PHP_SENT}"), r"htmlspecialchars|htmlentities|intval|\(int\)", High, XSS, XSS_WHY, "Put it through `htmlspecialchars`."),
        way(Check::Html, RUBY, r"\bparams\[[^\]]*\][^\n]*\.html_safe|\braw\(?\s*params", "", High, XSS, XSS_WHY, "Leave the escaping of the template on, or use `sanitize`."),
        way(Check::Html, CSHARP, r"\bHtml\.Raw\(", r"(?i)sanitiz|encode|serialize", Medium, XSS, XSS_WHY, "Show it with `@value`, which escapes it."),
        way(Check::File, PYTHON, &format!(r"\b(?:open|send_file|FileResponse)\([^)\n]*{PY_SENT}"), r"secure_filename|basename", High, PATH, PATH_WHY, PATH_FIX),
        way(Check::File, GO, &format!(r"\b(?:os\.(?:Open|ReadFile)|http\.ServeFile)\([^\n]*{GO_SENT}"), r"filepath\.Base|path\.Base", High, PATH, PATH_WHY, PATH_FIX),
        way(Check::File, PHP, &format!(r"\b(?:include|require)(?:_once)?\b[^;\n]*{PHP_SENT}|\b(?:file_get_contents|readfile|fopen|unlink)\([^;\n]*{PHP_SENT}"), r"basename\(", High, PATH, PATH_WHY, PATH_FIX),
        way(Check::File, RUBY, r"\b(?:File\.(?:read|open)|send_file)\(?[^\n]*\bparams\[", r"File\.basename", High, PATH, PATH_WHY, PATH_FIX),
        way(Check::Address, PYTHON, &format!(r"\b(?:requests|httpx)\.\w+\(\s*{PY_SENT}|\burlopen\(\s*{PY_SENT}"), "", High, SSRF, SSRF_WHY, SSRF_FIX),
        way(Check::Address, GO, &format!(r"\bhttp\.(?:Get|Post|Head)\(\s*{GO_SENT}"), "", High, SSRF, SSRF_WHY, SSRF_FIX),
        way(Check::Address, PHP, &format!(r"\bcurl_init\(\s*{PHP_SENT}"), "", High, SSRF, SSRF_WHY, SSRF_FIX),
        way(Check::Redirect, PYTHON, &format!(r"\b(?:redirect|HttpResponseRedirect|RedirectResponse)\(\s*{PY_SENT}"), "", Medium, MOVED, MOVED_WHY, MOVED_FIX),
        way(Check::Redirect, GO, &format!(r"\bhttp\.Redirect\([^\n]*{GO_SENT}"), "", Medium, MOVED, MOVED_WHY, MOVED_FIX),
        way(Check::Redirect, PHP, &format!(r"\bheader\(\s*[\x22']Location:[^;\n]*{PHP_SENT}"), "", Medium, MOVED, MOVED_WHY, MOVED_FIX),
        way(Check::Redirect, RUBY, r"\bredirect_to\s*\(?\s*params\[", "", Medium, MOVED, MOVED_WHY, MOVED_FIX),
        way(Check::Random, PYTHON, &format!(r"{NAMED}\s*(?::\s*\w+\s*)?=[^=;\n]*\brandom\.(?:random|randint|randrange|choices?|getrandbits)\("), "", Medium, GUESS, GUESS_WHY, "Use `secrets.token_urlsafe(32)`."),
        way(Check::Random, GO, &format!(r"{NAMED}(?:,\s*\w+)?\s*(?::\s*\w+\s*)?:?=[^;\n]*\brand\.(?:Intn?|Int31n?|Int63n?)\("), r"rand\.Reader", Medium, GUESS, GUESS_WHY, "Use `crypto/rand`."),
        way(Check::Random, JAVA, &format!(r"{NAMED}(?:,\s*\w+)?\s*(?::\s*\w+\s*)?:?=[^;\n]*(?:new\s+Random\(|\bMath\.random\()"), "", Medium, GUESS, GUESS_WHY, "Use `SecureRandom`."),
        way(Check::Random, PHP, &format!(r"{NAMED}(?:,\s*\w+)?\s*(?::\s*\w+\s*)?:?=[^;\n]*\b(?:rand|mt_rand|uniqid)\("), "", Medium, GUESS, GUESS_WHY, "Use `random_bytes(32)`."),
        way(Check::Hash, GO, r"\b(?:md5|sha1|sha256)\.Sum\w*\([^\n]*(?i:passw|pwd)", "", Medium, FAST, FAST_WHY, FAST_FIX),
        way(Check::Hash, JAVA, r"\bDigestUtils\.(?:md5|sha1|sha256)\w*\([^\n]*(?i:passw|pwd)", "", Medium, FAST, FAST_WHY, FAST_FIX),
        way(Check::Hash, PHP, r"\b(?:md5|sha1)\([^)\n]*(?i:passw|pwd)", "", Medium, FAST, FAST_WHY, "Use `password_hash` and `password_verify`."),
        way(Check::Hash, RUBY, r"\bDigest::(?:MD5|SHA1|SHA256)\.\w+\([^\n]*(?i:passw|pwd)", "", Medium, FAST, FAST_WHY, "Use bcrypt (`has_secure_password`)."),
        way(Check::Token, PYTHON, r"[\x22']verify_signature[\x22']\s*:\s*False|\balgorithms\s*=\s*\[\s*[\x22']none", "", High, "JWT verification is weakened", "Without the signature being checked, anyone writes their own token.", "Name the one algorithm you sign with, and let the signature be checked."),
        way(Check::Cors, PYTHON, r"(?s)\ballow_origins\s*=\s*\[\s*[\x22']\*[\x22']\s*\].{0,200}?\ballow_credentials\s*=\s*True", "", High, "CORS lets every site read answers as the visitor", "Any page a signed-in user opens can read their data here.", "Name the origins that may ask."),
        // ---- other kinds of weak spots
        way(Check::Mass, WEB, &format!(r"\bObject\.assign\(\s*[\w.]+\s*,\s*{SENT}\s*\)|\.(?:create|build|insertOne|insertMany)\(\s*(?:\{{\s*\.\.\.)?{SENT}\s*[,)}}]"), "", Medium, MASS, MASS_WHY, MASS_FIX),
        way(Check::Mass, PYTHON, r"\*\*\s*request\.(?:json|form|data|POST|get_json\(\))", "", Medium, MASS, MASS_WHY, MASS_FIX),
        way(Check::Mass, RUBY, r"\.permit!", "", Medium, MASS, MASS_WHY, "Name the fields: `params.require(:user).permit(:name)`."),
        way(Check::Crypto, WEB, r"\bcreateCipher\(|\bcreateCipheriv\(\s*['\x22](?i:des|rc4|[\w-]*-ecb)", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Crypto, PYTHON, r"\bMODE_ECB\b|\bmodes\.ECB\(|\b(?:DES|DES3|ARC4)\.new\(", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Crypto, GO, r"\b(?:des|rc4)\.New\w*Cipher\(", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Crypto, JAVA, r"\bCipher\.getInstance\(\s*\x22(?:DES|DESede|RC4|AES\x22|[\w]+/ECB)", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Crypto, CSHARP, r"\bCipherMode\.ECB\b|\b(?:DES|RC2|TripleDES)(?:CryptoServiceProvider\(|\.Create\()", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Crypto, PHP, r"openssl_(?:en|de)crypt\([^\n]*['\x22](?i:des|rc4|[\w-]*-ecb)", "", Medium, CRYPTO, CRYPTO_WHY, CRYPTO_FIX),
        way(Check::Xml, WEB, r"\bnoent\s*:\s*true", "", Medium, XML, XML_WHY, "Take `noent` out."),
        way(Check::Xml, PYTHON, r"\bresolve_entities\s*=\s*True", "", Medium, XML, XML_WHY, "Use defusedxml."),
        way(Check::Xml, PHP, r"\bLIBXML_NOENT\b", "", Medium, XML, XML_WHY, "Take `LIBXML_NOENT` out."),
        Way { whole_file: true, ..way(Check::Xml, JAVA, r"\b(?:DocumentBuilderFactory|SAXParserFactory|XMLInputFactory)\.newInstance\(", r"disallow-doctype-decl|SUPPORT_DTD|ACCESS_EXTERNAL_DTD|FEATURE_SECURE_PROCESSING", Medium, XML, XML_WHY, "Set the feature `http://apache.org/xml/features/disallow-doctype-decl` to true.") },
        way(Check::Template, WEB, &format!(r"\b(?:ejs\.render|[hH]andlebars\.compile|pug\.(?:compile|render)|nunjucks\.renderString)\(\s*{SENT}"), "", High, SSTI, SSTI_WHY, SSTI_FIX),
        way(Check::Template, PYTHON, r"\brender_template_string\(\s*[^'\x22)\s]|\bTemplate\(\s*request\.", r"\bdef ", High, SSTI, SSTI_WHY, SSTI_FIX),
        way(Check::Debug, PYTHON, r"(?m)\.run\([^)\n]*\bdebug\s*=\s*True|^DEBUG\s*=\s*True", "", Low, "Debug mode is on", "Its error page shows code and settings to whoever causes an error, and Flask's lets them run code.", "Take it from the environment, off unless it says so."),
        way(Check::Debug, PHP, r"ini_set\(\s*['\x22]display_errors['\x22]\s*,\s*['\x22]?(?i:1|on|true)", "", Low, "Debug mode is on", "Errors with paths and queries are shown to visitors.", "Turn `display_errors` off, and log them."),
        way(Check::Csrf, JAVA, r"\bcsrf\(\)\s*\.disable\(|\bcsrf\([^)\n]*(?:\.disable\(|::disable)", "", Low, CSRF, CSRF_WHY, CSRF_FIX),
        way(Check::Csrf, PYTHON, r"@csrf_exempt\b|\bWTF_CSRF_ENABLED\s*=\s*False", "", Low, CSRF, CSRF_WHY, CSRF_FIX),
        way(Check::Csrf, RUBY, r"\bskip_(?:before_action|forgery_protection)\b(?:\s*\(?\s*:verify_authenticity_token)?", r"skip_before_action\s*\(?\s*:(?:[^v]|v[^e])", Low, CSRF, CSRF_WHY, CSRF_FIX),
        way(Check::Flags, WEB, r"\bhttpOnly\s*:\s*false", "", Low, FLAGS, FLAGS_WHY, FLAGS_FIX),
        way(Check::Flags, PYTHON, r"\b(?:SESSION|CSRF)_COOKIE_SECURE\s*=\s*False|\bSESSION_COOKIE_HTTPONLY\s*=\s*False|\bhttponly\s*=\s*False", "", Low, FLAGS, FLAGS_WHY, FLAGS_FIX),
        way(Check::Logs, WEB, &format!(r"\b(?:console|log|logger)\.\w+\((?:[^;\n]*\$\{{(?:\w+\??\.)*{PRIVATE}\}}|[^;\n]*,\s*(?:\w+\??\.)*{PRIVATE}\s*[,)])"), r"(?i)mask|redact|hash", Medium, LOGS, LOGS_WHY, LOGS_FIX),
        way(Check::Logs, PYTHON, &format!(r"\b(?:print|(?:log|logger|logging)\.\w+)\((?:[^\n]*\{{(?:\w+\.)*{PRIVATE}\}}|[^\n]*,\s*(?:\w+\.)*{PRIVATE}\s*[,)])"), r"(?i)mask|redact|hash", Medium, LOGS, LOGS_WHY, LOGS_FIX),
        way(Check::Logs, GO, &format!(r"\blog(?:ger)?\.\w+\([^\n]*,\s*(?:\w+\.)*(?i:{PRIVATE})\s*[,)]"), r"(?i)mask|redact|hash", Medium, LOGS, LOGS_WHY, LOGS_FIX),
        way(Check::Errors, WEB, r"\bres(?:ponse)?\.(?:status\([^)\n]*\)\s*\.)?(?:send|json|end)\([^;\n]*\b(?:err|error|e|ex|exception)\.stack\b", "", Low, ERRORS, ERRORS_WHY, ERRORS_FIX),
        way(Check::Errors, PYTHON, r"\b(?:return|Response\(|jsonify\()[^\n]*\btraceback\.format_exc\(", "", Low, ERRORS, ERRORS_WHY, ERRORS_FIX),
        way(Check::Errors, JAVA, r"\.printStackTrace\(\s*(?:response|resp|res)\b", "", Low, ERRORS, ERRORS_WHY, ERRORS_FIX),
        way(Check::Storage, WEB, r"\b(?:localStorage|sessionStorage)\.setItem\(\s*['\x22`][^'\x22`\n]*(?i:token|jwt|password|secret)", "", Low, "A token is kept in browser storage", "Any script that gets into the page can read it and use it elsewhere.", "Keep the session in a cookie with HttpOnly, Secure and SameSite."),
        way(Check::Upload, WEB, r"(?s)\bmulter\(\s*(?:\)|\{.{0,400}?\}\s*\))", r"\blimits\b", Low, "Uploads have no size limit", "One large file can fill the memory or the disk.", "Give multer `limits: { fileSize: … }`, and check the kind of the file."),
        way(Check::Message, WEB, r"\.postMessage\([^;\n]*,\s*['\x22]\*['\x22]\s*\)", "", Low, "postMessage sends to any site", "If another site is in that window, it gets the message.", "Name the origin it is for."),
    ]
});

/// The values put in are only the code's own constants: `= ${LIMIT}`.
fn only_constants(said: &str, web: bool) -> bool {
    // `{id:String}` is a parameter of ClickHouse's
    static IN_WEB: Lazy<Regex> = Lazy::new(|| Regex::new(r"[=<>(%]\s*'?%?\$\{([^}]*)\}").expect("compiles"));
    static PUT_IN: Lazy<Regex> = Lazy::new(|| Regex::new(r"[=<>(%]\s*'?%?\$?\{([^}]*)\}").expect("compiles"));
    static CONSTANT: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\s*(?:\w+\.)*[A-Z][A-Z0-9_]*(?:\[[^\]]*\])?\s*$").expect("compiles"));
    let mut all = if web { &IN_WEB } else { &PUT_IN }.captures_iter(said).peekable();
    all.peek().is_some() && all.all(|c| CONSTANT.is_match(&c[1]))
}

/// The checks that know the language of this file.
pub(super) fn reads(path: &str) -> std::collections::BTreeSet<Check> {
    let kind = path.rsplit('.').next().unwrap_or_default();
    WAYS.iter().filter(|w| !in_tests(path) && w.of.contains(&kind)).map(|w| w.check).collect()
}

pub(super) fn danger(path: &str, text: &str) -> Vec<Finding> {
    let kind = path.rsplit('.').next().unwrap_or_default();
    if in_tests(path) || !WAYS.iter().any(|w| w.of.contains(&kind)) {
        return vec![];
    }
    let tests_from = if kind == "rs" { test_module(text) } else { usize::MAX };
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<(usize, Finding)> = vec![];
    for w in WAYS.iter().filter(|w| w.of.contains(&kind)) {
        for m in w.is.find_iter(text) {
            // where what was found begins, not the space before it
            let start = m.start() + (m.as_str().len() - m.as_str().trim_start().len());
            let n = text[..start].matches('\n').count();
            let line = lines.get(n).map_or("", |l| l.trim());
            let comment = ["//", "*", "/*", "#"].iter().any(|c| line.starts_with(c));
            if comment || n + 1 > tests_from || w.unless.as_ref().is_some_and(|u| u.is_match(line) || u.is_match(m.as_str()) || (w.whole_file && u.is_match(text))) || only_constants(m.as_str(), w.of == WEB) || out.iter().any(|(had, f)| *had == n && f.title == w.title) {
                continue;
            }
            let mut f = finding(w.level, w.check, w.title, format!("{path}:{}", n + 1), w.why, w.fix);
            f.line = mark_of(line);
            out.push((n, f));
        }
    }
    out.into_iter().map(|(_, f)| f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line that lets a caller in, beside the way it should be written.
    #[test]
    fn each_way_is_told_from_the_sound_one() {
        let mut wrong = vec![];
        for (file, bad, sound) in [
            ("a.ts", "db.query(`SELECT * FROM t WHERE id = ${id}`)", "db.query(sql`SELECT * FROM t WHERE id = ${id}`); db.query(`SELECT * FROM ${table} WHERE id = $1 AND o = {o:String} AND n < ${MOST}`, [id])"),
            ("a.ts", "db.query(`\n  SELECT *\n  FROM t\n  WHERE id = ${id}`)", "log(`select one from ${n}`); const s = 'from';"),
            ("a.js", "db.query('DELETE FROM t WHERE id = ' + id)", "db.query('DELETE FROM t WHERE id = $1', [id])"),
            ("a.py", "db.execute(f\"SELECT a FROM t WHERE id = {id}\")", "db.execute(f\"SELECT a FROM {table} WHERE id = %s AND n > {MOST}\", (id,))"),
            ("a.rs", "let q = format!(\"DELETE FROM t WHERE id = {id}\");", "let q = format!(\"DELETE FROM {table} WHERE {column} = ?1\");"),
            ("a.ts", "users.findOne(req.body)", "users.findOne({ email: String(req.body.email) })"),
            ("a.ts", "exec(`tar xf ${name}`)", "execFile('tar', ['xf', name]); /a/.exec(`x${name}`); exec('ls')"),
            ("a.py", "subprocess.run(f\"tar xf {name}\", shell=True)", "subprocess.run([\"tar\", \"xf\", name])"),
            ("a.ts", "const v = eval(text)", "await redis.eval(script); page.$eval(a, b)"),
            ("a.py", "x = pickle.loads(data)", "x = yaml.load(data, Loader=yaml.SafeLoader); y = json.loads(data)"),
            ("a.ts", "https.request({ rejectUnauthorized: false })", "https.request({ rejectUnauthorized: true })"),
            ("a.rs", "b.danger_accept_invalid_certs(true)", "b.danger_accept_invalid_certs(false)"),
            ("a.tsx", "<p dangerouslySetInnerHTML={{ __html: post.body }} />", "<p dangerouslySetInnerHTML={{ __html: DOMPurify.sanitize(post.body) }} />"),
            ("a.ts", "el.innerHTML = `<b>${name}</b>`", "el.innerHTML = ''; el.textContent = name; if (el.innerHTML === x) {}"),
            ("a.ts", "const resetToken = Math.random().toString(36)", "const jitter = Math.random() * 10; const token = randomUUID()"),
            ("a.ts", "createHash('sha256').update(password)", "createHash('sha256').update(file)"),
            ("a.ts", "jwt.verify(t, k, { algorithms: ['none'] })", "jwt.verify(t, k, { algorithms: ['RS256'] })"),
            ("a.ts", "res.sendFile(join(dir, req.params.name))", "res.sendFile(join(dir, basename(req.params.name)))"),
            ("a.ts", "await fetch(req.query.url)", "await fetch(`${API}/x`)"),
            ("a.ts", "res.redirect(req.query.next)", "res.redirect('/home')"),
            ("a.ts", "app.enableCors({ origin: true, credentials: true })", "app.enableCors({ origin: allowed, credentials: true })"),
            ("a.go", "q := fmt.Sprintf(\"SELECT * FROM t WHERE id = '%s'\", id)", "db.Query(\"SELECT * FROM t WHERE id = $1\", id); fmt.Sprintf(\"SELECT * FROM %s WHERE id = $1\", table)"),
            ("a.java", "s.executeQuery(\"SELECT * FROM t WHERE id = \" + id);", "c.prepareStatement(\"SELECT * FROM t WHERE id = ?\");"),
            ("a.cs", "new SqlCommand($\"SELECT * FROM t WHERE id = {id}\");", "new SqlCommand(\"SELECT * FROM t WHERE id = @id\");"),
            ("a.php", "$db->query(\"SELECT * FROM t WHERE id = $id\");", "$db->prepare('SELECT * FROM t WHERE id = ?');"),
            ("a.rb", "User.where(\"name = '#{name}'\")", "User.where(name: name)"),
            ("a.go", "exec.Command(\"sh\", \"-c\", cmd)", "exec.Command(\"tar\", \"xf\", name)"),
            ("a.java", "Runtime.getRuntime().exec(\"tar xf \" + name);", "new ProcessBuilder(\"tar\", \"xf\", name);"),
            ("a.php", "shell_exec(\"tar xf $name\");", "shell_exec('tar xf ' . escapeshellarg($name)); $pdo->exec($sql);"),
            ("a.rb", "system(\"tar xf #{name}\")", "system(\"tar\", \"xf\", name)"),
            ("a.java", "new ObjectInputStream(in)", "mapper.readValue(in, Order.class)"),
            ("a.cs", "new BinaryFormatter()", "JsonSerializer.Deserialize<Order>(text)"),
            ("a.php", "$x = unserialize($body);", "$x = json_decode($body);"),
            ("a.rb", "x = Marshal.load(data)", "x = JSON.parse(data)"),
            ("a.go", "&tls.Config{InsecureSkipVerify: true}", "&tls.Config{RootCAs: pool}"),
            ("a.java", "b.hostnameVerifier((h, s) -> true)", "b.build()"),
            ("a.php", "curl_setopt($c, CURLOPT_SSL_VERIFYPEER, false);", "curl_setopt($c, CURLOPT_SSL_VERIFYPEER, true);"),
            ("a.vue", "<p v-html=\"post.body\" />", "<p>{{ post.body }}</p>"),
            ("a.php", "echo $_GET['q'];", "echo htmlspecialchars($_GET['q']);"),
            ("a.cshtml", "@Html.Raw(Model.Body)", "@Model.Body"),
            ("a.py", "return send_file(request.args['name'])", "return send_file(secure_filename(request.args['name']))"),
            ("a.go", "os.ReadFile(dir + r.URL.Query().Get(\"f\"))", "os.ReadFile(filepath.Join(dir, filepath.Base(r.FormValue(\"f\"))))"),
            ("a.php", "include $_GET['page'];", "include 'page.php';"),
            ("a.py", "requests.get(request.args['url'])", "requests.get(f'{API}/x', params=request.args)"),
            ("a.go", "http.Redirect(w, r, r.FormValue(\"next\"), 302)", "http.Redirect(w, r, \"/home\", 302)"),
            ("a.py", "token = ''.join(random.choices(letters, k=20))", "token = secrets.token_urlsafe(32); wait = random.random()"),
            ("a.go", "token := rand.Intn(999999)", "n, _ := rand.Int(rand.Reader, max); token := n; i := rand.Intn(5)"),
            ("a.php", "$h = md5($password);", "$h = password_hash($password, PASSWORD_DEFAULT); $e = md5($file);"),
            ("a.py", "jwt.decode(t, options={'verify_signature': False})", "jwt.decode(t, key, algorithms=['RS256'])"),
            ("a.py", "CORSMiddleware, allow_origins=['*'], allow_credentials=True", "CORSMiddleware, allow_origins=['*']"),
            ("a.ts", "await users.create(req.body)", "await users.create({ name: req.body.name })"),
            ("a.py", "User(**request.json)", "User(name=request.json['name'])"),
            ("a.ts", "createCipheriv('aes-256-ecb', key, null)", "createCipheriv('aes-256-gcm', key, iv)"),
            ("a.java", "Cipher.getInstance(\"AES\")", "Cipher.getInstance(\"AES/GCM/NoPadding\")"),
            ("a.py", "AES.new(key, AES.MODE_ECB)", "AES.new(key, AES.MODE_GCM)"),
            ("a.java", "f = DocumentBuilderFactory.newInstance();", "f = DocumentBuilderFactory.newInstance();\nf.setFeature(\"http://apache.org/xml/features/disallow-doctype-decl\", true);"),
            ("a.py", "render_template_string(body)", "render_template_string('<b>{{ x }}</b>', x=body)\ndef render_template_string(source):"),
            ("a.py", "app.run(debug=True)", "app.run(debug=settings.debug)"),
            ("a.java", "http.csrf(c -> c.disable())", "http.csrf(withDefaults())"),
            ("a.rb", "skip_before_action :verify_authenticity_token", "skip_before_action :require_login"),
            ("a.ts", "res.cookie('sid', v, { httpOnly: false })", "res.cookie('sid', v, { httpOnly: true })"),
            ("a.ts", "logger.log(`in ${user.password}`)", "logger.log('password reset', userId); logger.log(`token for ${user.id}`)"),
            ("a.py", "logger.info(\"in %s\", user.password)", "logger.info(\"password changed for %s\", user.id)"),
            ("a.ts", "res.status(500).json({ e: err.stack })", "logger.error(err.stack); res.status(500).json({ id })"),
            ("a.ts", "localStorage.setItem('access_token', t)", "localStorage.setItem('theme', t)"),
            ("a.ts", "const up = multer({\n  dest: '/tmp' })", "const up = multer({\n  dest: '/tmp', limits: { fileSize: 1e6 } })"),
            ("a.ts", "w.postMessage({ a }, '*')", "w.postMessage({ a }, origin)"),
        ] {
            let commented = bad.lines().map(|l| format!("// {l}\n")).collect::<String>();
            for (said, text, want) in [("not found", bad, 1), ("a false alarm", sound, 0), ("a comment", &commented, 0)] {
                let got = danger(file, text);
                if got.len() != want {
                    wrong.push(format!("{said}: {file} {text} {:?}", got.iter().map(|f| &f.title).collect::<Vec<_>>()));
                }
            }
            assert!(danger(&format!("__tests__/{file}"), bad).is_empty());
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
