//! Ways of writing code that let a caller do more than was meant. Told by the line alone: where
//! the value came from is for the reader to see.

use once_cell::sync::Lazy;
use regex::Regex;

use super::{finding, in_tests, mark_of, test_module, Finding, Level, Level::{High, Low, Medium}};

const WEB: &[&str] = &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs", "vue"];
const PYTHON: &[&str] = &["py"];
const RUST: &[&str] = &["rs"];

struct Way {
    of: &'static [&'static str],
    is: Regex,
    /// On the same line: it was thought of.
    unless: Option<Regex>,
    level: Level,
    title: &'static str,
    why: &'static str,
    fix: &'static str,
}

const SQL: &str = "Text is put into a database statement";
const SQL_WHY: &str = "If a caller has a say in that text, they can change what the statement does: read other people's rows, or delete them.";
const SQL_FIX: &str = "Give values as parameters (`$1`, `?`). A table or column name cannot be one: take it from a list of your own.";
const TLS: &str = "It trusts any certificate";
const TLS_WHY: &str = "Someone between here and there can pretend to be the other side, and read and change everything.";
const TLS_FIX: &str = "Take it out. For an authority of your own, name its certificate (`ca`) instead.";
const SHELL: &str = "Text is put into a shell command";
const SHELL_WHY: &str = "If a caller has a say in it, `;` or `$(…)` in the text runs a command of theirs on the server.";

static WAYS: Lazy<Vec<Way>> = Lazy::new(|| {
    // small letters are English as well: `select one from the list`
    const VERB: &str = r"(?:SELECT\s[^`]*?\sFROM\s|INSERT\s+INTO\s|UPDATE\s+\S+\s+SET\s|DELETE\s+FROM\s|select\s[^`]*?\sfrom\s+\S+\s+where\s|insert\s+into\s|update\s+\S+\s+set\s|delete\s+from\s)";
    let way = |of, is: &str, unless: &str, level, title, why, fix| Way { of, is: Regex::new(is).expect("compiles"), unless: (!unless.is_empty()).then(|| Regex::new(unless).expect("compiles")), level, title, why, fix };
    // what a caller sent, as Express, Nest and Koa hand it over
    const SENT: &str = r"(?:ctx\.)?(?:req|request)\.(?:body|query|params)\b";
    // where a value goes: a name of a table put in there is most often the code's own
    const VALUE: &str = r"(?:=|<|>|(?i:\blike|\bin\s*\(|\bvalues\s*\())\s*'?%?";
    const PART: &str = r"(?:WHERE|AND|OR)\s";
    vec![
        // a tag before the backtick (sql`…`) makes parameters of them
        way(WEB, &format!(r"(?s)(?:^|[^\w`)\]>])`\s*(?:{VERB}|{PART})[^`]*{VALUE}\$\{{[^`]*`"), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(WEB, &format!(r#"["']\s*(?:{VERB}|{PART})[^"`\n]*{VALUE}["']\s*\+\s*[\w(]"#), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(PYTHON, &format!(r#"\bf(?:\x22{{3}}[^\x22]*?{VALUE}\{{[^\x22]*\x22|["']\s*(?:{VERB}|{PART})[^"\n]*{VALUE}\{{[^"\n]*["'])"#), "", Medium, SQL, SQL_WHY, "Give values as parameters: `execute(\"… WHERE id = %s\", (id,))`."),
        way(RUST, &format!(r##"\bformat!\(\s*r?#*"\s*(?:{VERB}|{PART})[^"\n]*{VALUE}\{{[^"\n]*""##), "", Medium, SQL, SQL_WHY, SQL_FIX),
        way(WEB, &format!(r"\.(?:find|findOne|findOneAnd\w+|updateOne|updateMany|deleteOne|deleteMany|countDocuments)\(\s*{SENT}(?:\.\w+)?\s*[,)]"), "", High, "A caller writes the database query", "The whole condition is what the caller sent: `{\"password\": {\"$ne\": null}}` matches everyone.", "Take the fields you expect, one by one, each made a string or checked against a schema."),
        way(WEB, r"(?:^|[^.\w]|\b(?:child_process|cp)\.)(?:exec|execSync)\(\s*(?:`[^`\n]*\$\{|\x22[^\x22\n]*\x22\s*\+|'[^'\n]*'\s*\+)", "", Medium, SHELL, SHELL_WHY, "Use `execFile(program, [arguments])`: there is no shell to read them."),
        way(PYTHON, r#"\b(?:os\.system|subprocess\.\w+)\(\s*(?:f["']|["'][^"'\n]*["']\s*(?:%|\+|\.format))"#, r"shell\s*=\s*False", Medium, SHELL, SHELL_WHY, "Use `subprocess.run([program, argument])` without `shell=True`."),
        way(WEB, r"(?:^|[^.\w$])(?:eval\(\s*[^)\s'\x22`]|new\s+Function\()", "", Medium, "Text is run as code", "Whoever has a say in that text runs what they like, with all the program may do.", "Read data with `JSON.parse`; for formulas use a parser that knows only those."),
        way(PYTHON, r"(?:^|[^.\w])(?:eval|exec)\(\s*[^)\s'\x22]|\bpickle\.loads?\(|\byaml\.load\((?:[^)]*\))", r"(?i)safe_?loader|def ", Medium, "Data is run as code", "Whoever has a say in that data runs what they like, with all the program may do.", "Use `json.loads`, `ast.literal_eval` or `yaml.safe_load`."),
        way(WEB, r"\brejectUnauthorized\s*:\s*false|NODE_TLS_REJECT_UNAUTHORIZED['\x22\]]*\s*[=:]\s*['\x22]?0", "", Medium, TLS, TLS_WHY, TLS_FIX),
        way(PYTHON, r"\bverify\s*=\s*False\b|_create_unverified_context", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `verify=\"ca.pem\"`."),
        way(RUST, r"\bdanger_accept_invalid_(?:certs|hostnames)\(\s*true", "", Medium, TLS, TLS_WHY, "Take it out. For an authority of your own: `add_root_certificate`."),
        way(WEB, r"__html\s*:\s*[^'\x22\s]|\.(?:inner|outer)HTML\s*\+?=\s*(?:[^'\x22`\s=]|`[^`\n]*\$\{)", r"(?i)sanitiz|purify|escape|JSON\.stringify", Medium, "Text becomes part of the page", "If a user wrote any of it, a script in it runs as whoever looks at the page.", "Show it as text (`{value}`, `textContent`), or clean it first with DOMPurify."),
        way(WEB, r"(?i)\b\w*(?:token|secret|password|passcode|otp|nonce|salt|api_?key|session_?id)\w*\s*[:=][^=;\n]*\bMath\.random\(", "", Medium, "A secret made of numbers that can be guessed", "`Math.random` is not made for it: from a few of its numbers the next can be worked out.", "Use `crypto.randomBytes(32)` or `crypto.randomUUID()`."),
        way(WEB, r"(?i)createHash\(\s*['\x22](?:md5|sha-?1|sha-?256)['\x22]\s*\)[^;\n]*(?:password|passwd|pwd)", "", Medium, "Passwords are kept with a hash that is too fast", "Whoever gets the table tries billions of guesses a second.", "Use argon2id, scrypt or bcrypt."),
        way(PYTHON, r"(?i)hashlib\.(?:md5|sha1|sha256)\([^)\n]*(?:password|passwd|pwd)", "", Medium, "Passwords are kept with a hash that is too fast", "Whoever gets the table tries billions of guesses a second.", "Use argon2id, scrypt or bcrypt."),
        way(WEB, r"(?i)\balgorithms?\s*:\s*\[?\s*['\x22]none['\x22]|\bignoreExpiration\s*:\s*true", "", High, "Tokens are taken that should not be", "With the algorithm `none` anyone writes their own token; without an end, a stolen one works for ever.", "Name the one algorithm you sign with, and let the end be checked."),
        way(WEB, &format!(r"(?:readFile|readFileSync|createReadStream|sendFile|download)\([^)\n]*{SENT}"), r"(?i)basename\(", High, "A caller names the file that is read", "`../../` in the name leads out of the folder, to settings and keys.", "Look the file up by an id; or resolve the whole path and check that it is still inside the folder."),
        way(WEB, &format!(r"\b(?:fetch|axios(?:\.\w+)?|got(?:\.\w+)?)\(\s*{SENT}"), "", High, "A caller names the address the server asks", "They can have it ask what only the server reaches: the cloud's metadata, databases, other services.", "Keep a list of the hosts it may ask, and refuse private addresses after the name is looked up."),
        way(WEB, &format!(r"\.redirect\(\s*(?:\d+\s*,\s*)?{SENT}"), "", Medium, "A caller says where a visitor is sent", "A link to your site can end on a copy of it that asks for the password.", "Take only paths that begin with one `/`, or a list of your own."),
        way(WEB, r"(?s)\borigin\s*:\s*(?:true|['\x22]\*['\x22])[^}]{0,200}?\bcredentials\s*:\s*true|\bcredentials\s*:\s*true[^}]{0,200}?\borigin\s*:\s*true", "", High, "Every other site may read answers as the visitor", "Any page a signed-in user opens can read their data here.", "Name the origins that may ask."),
        way(WEB, r"['\x22]?\$where['\x22]?\s*:", "", Low, "The database runs a script as a condition", "It is slow, and if a caller has a say in the text it runs what they like.", "Write it with the ordinary operators, or `$expr`."),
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

pub(super) fn danger(path: &str, text: &str) -> Vec<Finding> {
    let kind = path.rsplit('.').next().unwrap_or_default();
    if in_tests(path) || ![WEB, PYTHON, RUST].iter().any(|k| k.contains(&kind)) {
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
            if comment || n + 1 > tests_from || w.unless.as_ref().is_some_and(|u| u.is_match(line)) || only_constants(m.as_str(), w.of == WEB) || out.iter().any(|(had, f)| *had == n && f.title == w.title) {
                continue;
            }
            let mut f = finding(w.level, w.title, format!("{path}:{}", n + 1), w.why, w.fix);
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
        ] {
            assert_eq!(danger(file, bad).len(), 1, "not found: {bad}");
            assert!(danger(file, sound).is_empty(), "a false alarm: {sound} {:?}", danger(file, sound));
            assert!(danger(file, &format!("// {bad}").replace('\n', " ")).is_empty(), "a comment: {bad}");
            assert!(danger(&format!("__tests__/{file}"), bad).is_empty());
        }
    }
}
