//! Try, then take back: an INSERT, UPDATE or DELETE runs inside a transaction that is always
//! rolled back, and the rows it changed come back as they were and as they would be.
//!
//! Only what a rollback undoes is run: one statement, starting with one of those words. On MySQL
//! every table, view, trigger and function it names is looked at first, since a table whose engine
//! has no transactions (MyISAM, MEMORY) would keep the change. What a rollback never undoes is
//! said with the result: the numbers a sequence or AUTO_INCREMENT gave out.

use super::*;

/// The changed rows sent to the window; the rest are counted.
const SHOWN: usize = 200;
/// How long it waits for a row somebody else holds: a try must not queue behind the application.
const LOCK_WAIT_S: u32 = 5;
const VERBS: [&str; 5] = ["insert", "update", "delete", "merge", "replace"];

pub(super) struct Tried {
    verb: String,
    table: String,
    affected: u64,
    key: Vec<String>,
    columns: Vec<String>,
    /// `{before, after}`, either null when the row is not there on that side; `alone` when only
    /// one side could be read
    rows: Vec<Value>,
    notes: Vec<String>,
    /// rows matched, but they hold these values already
    same: bool,
}

impl Tried {
    pub(super) fn json(&self) -> Value {
        json!({
            "verb": self.verb, "table": self.table, "affected": self.affected, "key": self.key,
            "columns": self.columns, "rows": self.rows, "notes": self.notes, "same": self.same,
        })
    }
}

/// The statement's first word, or why it is not one to try.
pub(super) fn verb_of(driver: &str, query: &str) -> Result<String, DbErr> {
    let lower = query.to_lowercase();
    let squeezed: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
    if squeezed.contains("/*!") || squeezed.contains("/*m!") {
        return Err(DbErr::input("a try takes no executable comments (/*! … */)"));
    }
    let mut verb: Option<String> = None;
    // every way the server's settings could read the quotes must agree
    for d in dialects(driver) {
        let scan = calls_in(&lower, d).map_err(DbErr::input)?;
        let first = scan.words.first().cloned().unwrap_or_default();
        if let Some(at) = scan.words.iter().position(|w| w == ";") {
            if scan.words[at..].iter().any(|w| w != ";") {
                return Err(DbErr::input("a try takes one statement: this has more after a `;`"));
            }
        }
        // what acts outside the transaction stays done
        if let Some(f) = scan.calls.iter().find(|n| matches_call("setval", n) || SQL_REFUSED_CALLS.iter().any(|f| matches_call(f, n))) {
            return Err(DbErr::input(format!("{f}() is not tried: a rollback would not undo what it does")));
        }
        if verb.as_ref().is_some_and(|v| *v != first) {
            return Err(DbErr::input("the quotes of this statement can be read in two ways, so it is not tried"));
        }
        verb = Some(first);
    }
    let verb = verb.unwrap_or_default();
    let with = verb == "with" && driver == "postgres";
    if !with && !VERBS.contains(&verb.as_str()) {
        return Err(DbErr::input(format!(
            "only INSERT, UPDATE, DELETE, MERGE and REPLACE can be tried and taken back; this starts with \"{verb}\""
        )));
    }
    Ok(verb)
}

/// `query` without the `;` that ends it.
fn unended(query: &str) -> &str {
    query.trim_end().trim_end_matches(';').trim_end()
}

/// The key of a row, to find its other side by.
fn key_of(row: &Value, key: &[String]) -> String {
    key.iter().map(|k| row[k].to_string()).collect::<Vec<_>>().join("\u{1}")
}

/// Rows paired by their key: each `one` with the row of `others` that has its key.
fn paired(one: Vec<Value>, others: Vec<Value>, key: &[String], one_is_before: bool) -> Vec<Value> {
    let mut by: HashMap<String, Value> = others.into_iter().map(|r| (key_of(&r, key), r)).collect();
    one.into_iter()
        .map(|r| {
            let other = by.remove(&key_of(&r, key)).unwrap_or(Value::Null);
            if one_is_before { json!({ "before": r, "after": other }) } else { json!({ "before": other, "after": r }) }
        })
        .collect()
}

// ---------- Postgres ----------

/// The table a result's first columns come from: its oid, and how many columns are its own (an
/// `UPDATE … FROM` returns the other tables' after them).
fn pg_own(columns: &[tokio_postgres::Column]) -> Option<(u32, usize)> {
    let oid = columns.first()?.table_oid()?;
    let mut seen = std::collections::HashSet::new();
    let n = columns.iter().take_while(|c| c.table_oid() == Some(oid) && c.column_id().is_some_and(|id| seen.insert(id))).count();
    Some((oid, n))
}

/// Key types whose text names the same value back exactly.
const PG_KEYS: [&str; 8] = ["int2", "int4", "int8", "text", "varchar", "bpchar", "uuid", "date"];

pub(super) async fn postgres(url: &str, query: &str) -> Result<Tried, DbErr> {
    let verb = verb_of("postgres", query)?;
    let mut pg = pg_connect(url).await?;
    let cancel = PgCancel(Some((pg.client.cancel_token(), pg.tls.clone())));
    let res = pg_inside(&pg.client, url, unended(query), verb).await;
    // whatever happened: nothing is kept. Were this to fail, the connection closes, which does it too.
    let back = pg.client.batch_execute("ROLLBACK").await;
    cancel.disarm();
    match (res, back) {
        (Ok(t), Ok(())) => Ok(t),
        (Ok(_), Err(e)) | (Err(Stop::Pg(e)), _) => Err(pg.err("query", &e).await),
        (Err(Stop::Said(e)), _) => Err(e),
    }
}

enum Stop {
    Pg(tokio_postgres::Error),
    Said(DbErr),
}
impl From<tokio_postgres::Error> for Stop {
    fn from(e: tokio_postgres::Error) -> Self {
        Stop::Pg(e)
    }
}

async fn pg_inside(client: &tokio_postgres::Client, url: &str, query: &str, verb: String) -> Result<Tried, Stop> {
    client.batch_execute(&format!("BEGIN; SET LOCAL lock_timeout = '{LOCK_WAIT_S}s'; SAVEPOINT asked")).await?;
    if let Some(why) = pg_keeps(client, query).await? {
        return Err(Stop::Said(DbErr::input(format!("not tried: {why}"))));
    }
    // prepared, it is one statement: nothing after a `;` can end the transaction
    let mut stmt = client.prepare(query).await?;
    let mut returning = !stmt.columns().is_empty();
    if !returning {
        // on a line of its own: the statement may end in a comment
        match client.prepare(&format!("{query}\nRETURNING *")).await {
            Ok(s) => {
                stmt = s;
                returning = true;
            }
            Err(_) => client.batch_execute("ROLLBACK TO SAVEPOINT asked").await?,
        }
    }
    let mut out = Tried { verb: verb.clone(), table: String::new(), affected: 0, key: vec![], columns: vec![], rows: vec![], notes: vec![], same: false };
    let mut rows: Vec<Value> = vec![];
    let mut own = None;
    if returning {
        own = pg_own(stmt.columns()).filter(|_| matches!(verb.as_str(), "insert" | "update" | "delete"));
        let names = unique_names(stmt.columns().iter().map(|c| c.name().to_string()));
        let keep = own.map_or(names.len(), |(_, n)| n);
        out.columns = names[..keep].to_vec();
        let stream = client.query_raw(&stmt, std::iter::empty::<&dyn tokio_postgres::types::ToSql>()).await?;
        futures_util::pin_mut!(stream);
        while let Some(r) = stream.try_next().await? {
            out.affected += 1;
            if rows.len() < SHOWN {
                let mut v = pg_row_to_json(&r, &names);
                if let Some(o) = v.as_object_mut() {
                    o.retain(|k, _| out.columns.contains(k));
                }
                rows.push(v);
            }
        }
    } else {
        out.affected = client.execute(&stmt, &[]).await?;
        out.notes.push("This statement can only be counted: its rows cannot be shown.".into());
    }
    // checks put off to the commit are made now, or a statement the commit would refuse looks fine
    if let Err(e) = client.batch_execute("SET CONSTRAINTS ALL IMMEDIATE").await {
        let mut said = pg_err("query", &e);
        said.hints.push("The statement ran, but its commit would be refused by this check.".into());
        return Err(Stop::Said(said));
    }
    if let Some((oid, _)) = own {
        let found = client
            .query(
                "SELECT format('%I.%I', n.nspname, c.relname), a.attname::text, t.typname::text \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_index i ON i.indrelid = c.oid AND i.indisprimary \
                 LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = ANY(i.indkey) \
                 LEFT JOIN pg_type t ON t.oid = a.atttypid WHERE c.oid = $1",
                &[&oid],
            )
            .await?;
        out.table = found.first().map(|r| r.get(0)).unwrap_or_default();
        let key: Vec<(String, String)> = found.iter().filter_map(|r| Some((r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?))).collect();
        let usable = !key.is_empty() && key.iter().all(|(k, t)| out.columns.contains(k) && PG_KEYS.contains(&t.as_str()));
        out.key = key.into_iter().map(|(k, _)| k).collect();
        if verb == "delete" {
            out.rows = rows.into_iter().map(|r| json!({ "before": r, "after": null })).collect();
        } else if usable && !rows.is_empty() && !(verb == "update" && sets_key(query, &out.key)) {
            // what the others still see: the rows as they were, read over a second connection
            let before = pg_before(url, &out, &rows).await.map_err(Stop::Said)?;
            out.rows = paired(rows, before, &out.key.clone(), false);
        } else {
            if verb == "update" {
                out.notes.push("Only the rows after the change are shown: without a key that stays the same, they cannot be matched to what they were.".into());
            }
            out.rows = rows.into_iter().map(|r| json!({ "before": null, "after": r, "alone": verb == "update" })).collect();
        }
    } else if returning {
        // what it returns, which need not be a row as it was or as it becomes
        out.rows = rows.into_iter().map(|r| json!({ "before": null, "after": r, "alone": true, "returned": true })).collect();
    }
    if my_names(query).iter().any(|w| w == "insert" || w == "merge") {
        out.notes.push("Numbers a sequence gave out are not given back: the next id may skip a few.".into());
    }
    Ok(out)
}

/// Why a rollback might not undo `query` on Postgres, where all tables have transactions: a
/// trigger, a default, a view or a function on its way that acts outside this one (another
/// connection, a file, a sequence set), or one written in a language that may do anything.
async fn pg_keeps(client: &tokio_postgres::Client, query: &str) -> Result<Option<String>, tokio_postgres::Error> {
    let mut names = my_names(query);
    let mut looked = std::collections::HashSet::new();
    for _ in 0..8 {
        names.retain(|n| looked.insert(n.clone()));
        if names.is_empty() {
            break;
        }
        let found = client
            .query(
                "WITH t AS (SELECT c.oid, c.relkind FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                   WHERE lower(c.relname) = ANY($1) AND n.nspname NOT IN ('pg_catalog', 'information_schema')), \
                 f AS (SELECT p.oid FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                   WHERE lower(p.proname) = ANY($1) AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
                   UNION SELECT g.tgfoid FROM pg_trigger g JOIN t ON t.oid = g.tgrelid WHERE NOT g.tgisinternal AND g.tgenabled <> 'D') \
                 SELECT p.proname::text, CASE WHEN p.prokind = 'f' THEN pg_get_functiondef(p.oid) ELSE p.prosrc END, l.lanname::text, l.lanpltrusted \
                   FROM pg_proc p JOIN f ON f.oid = p.oid JOIN pg_language l ON l.oid = p.prolang \
                 UNION ALL SELECT t.oid::regclass::text, pg_get_viewdef(t.oid), 'sql', true FROM t WHERE t.relkind IN ('v', 'm') \
                 UNION ALL SELECT t.oid::regclass::text, pg_get_ruledef(r.oid), 'sql', true FROM t JOIN pg_rewrite r ON r.ev_class = t.oid WHERE r.ev_type <> '1' \
                 UNION ALL SELECT t.oid::regclass::text, pg_get_expr(d.adbin, d.adrelid), 'sql', true FROM t JOIN pg_attrdef d ON d.adrelid = t.oid \
                 UNION ALL SELECT t.oid::regclass::text, pg_get_constraintdef(k.oid), 'sql', true FROM t JOIN pg_constraint k ON k.conrelid = t.oid AND k.contype = 'c' \
                 UNION ALL SELECT t.oid::regclass::text, c.relname::text, 'sql', true FROM t JOIN pg_constraint k ON k.confrelid = t.oid AND k.contype = 'f' JOIN pg_class c ON c.oid = k.conrelid \
                 UNION ALL SELECT t.oid::regclass::text, c.relname::text, 'sql', true FROM t JOIN pg_inherits i ON i.inhparent = t.oid JOIN pg_class c ON c.oid = i.inhrelid",
                &[&names],
            )
            .await?;
        let mut next = String::new();
        for r in found {
            let (name, body, lang, trusted): (String, Option<String>, String, bool) = (r.get(0), r.get(1), r.get(2), r.get(3));
            let body = body.unwrap_or_default();
            if let Some(f) = std::iter::once(name.to_lowercase()).chain(called(&body)).find(|f| acts_outside(f)) {
                return Ok(Some(format!("{name} is on its way and calls {f}(), which a rollback would not undo")));
            }
            // C code of an extension (uuid, trigram…) is taken as it is: those that act outside are named above
            if !trusted && !matches!(lang.as_str(), "c" | "internal") {
                return Ok(Some(format!("{name} is on its way and is written in {lang}, which can act outside the database")));
            }
            next.push(' ');
            next.push_str(&body);
        }
        names = my_names(&next);
    }
    Ok(None)
}

/// The names followed by a `(` in some code.
fn called(code: &str) -> Vec<String> {
    let code = code.to_lowercase();
    code.match_indices('(').filter_map(|(at, _)| code[..at].trim_end().rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().filter(|w| !w.is_empty()).map(str::to_string)).collect()
}

/// Whether what a function does stays after a rollback. A lock or a wait ends with the connection.
fn acts_outside(name: &str) -> bool {
    let ends = ["pg_advisory_*", "pg_try_advisory_*", "pg_sleep*"];
    matches_call("setval", name) || SQL_REFUSED_CALLS.iter().any(|f| !ends.contains(f) && matches_call(f, name))
}

/// Whether an UPDATE may change the key itself: then a row's new key can be another row's old one.
fn sets_key(query: &str, key: &[String]) -> bool {
    let lower = query.to_lowercase();
    let set = lower.split_once("set").map_or(lower.as_str(), |(_, s)| s);
    // up to the last WHERE outside a string (an earlier one may be inside a sub-query of the SET);
    // where strings and comments are not plain to read, all of it is looked at
    let odd = set.contains(['\\', '$']) || set.contains("--") || set.contains("/*");
    let set = set.rmatch_indices("where").find(|(at, _)| !odd && set[..*at].matches('\'').count().is_multiple_of(2)).map_or(set, |(at, _)| &set[..at]);
    key.iter().any(|k| {
        let k = k.to_lowercase();
        // `id = …` or `(id, …) = …`, not `… = x.id`
        set.match_indices(&k).any(|(at, _)| {
            let whole = !set[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.');
            let after = set[at + k.len()..].trim_start_matches(['"', '`']).trim_start();
            whole && after.starts_with(['=', ',', ')'])
        })
    })
}

async fn pg_before(url: &str, t: &Tried, rows: &[Value]) -> Result<Vec<Value>, DbErr> {
    let quote = |v: &Value| match v {
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        v => format!("'{v}'"),
    };
    let ident = |k: &String| format!("\"{}\"", k.replace('"', "\"\""));
    let keys = t.key.iter().map(ident).collect::<Vec<_>>().join(", ");
    let each = rows.iter().map(|r| format!("({})", t.key.iter().map(|k| quote(&r[k])).collect::<Vec<_>>().join(", "))).collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT * FROM {} WHERE ({keys}) IN ({each})", t.table);
    let mut pg = pg_connect(url).await?;
    if let Err(e) = pg.client.batch_execute("SET standard_conforming_strings = on; BEGIN TRANSACTION READ ONLY").await {
        return Err(pg.err("query", &e).await);
    }
    match pg_rows(&pg.client, &sql).await {
        Ok(o) => Ok(o.rows),
        Err(e) => Err(pg.err("query", &e).await),
    }
}

// ---------- MySQL ----------

/// An UPDATE or DELETE of one table, taken apart: `(table, what is set, WHERE … to the end)`.
/// `None` for anything it could read wrong (a comment, a backslash, a join, a sub-query's keyword
/// at the top): such a statement is counted, not shown.
fn my_parts(query: &str, verb: &str) -> Option<(String, String, String)> {
    if query.contains('\\') || query.contains("--") || query.contains('#') || query.contains("/*") {
        return None;
    }
    // the top-level words with where they stand
    let c: Vec<(usize, char)> = query.char_indices().collect();
    let (mut i, mut depth, mut words) = (0, 0i32, vec![]);
    while i < c.len() {
        let ch = c[i].1;
        if matches!(ch, '\'' | '"' | '`') {
            i += 1;
            while i < c.len() && c[i].1 != ch {
                i += 1;
            }
            i += 1;
        } else if ch.is_alphanumeric() || ch == '_' || ch == '$' {
            let from = c[i].0;
            while i < c.len() && (c[i].1.is_alphanumeric() || matches!(c[i].1, '_' | '$')) {
                i += 1;
            }
            let to = c.get(i).map_or(query.len(), |x| x.0);
            if depth == 0 {
                words.push((query[from..to].to_lowercase(), from, to));
            }
        } else {
            depth += i32::from(ch == '(') - i32::from(ch == ')');
            i += 1;
        }
    }
    let at = |w: &str| words.iter().find(|x| x.0 == w).map(|x| (x.1, x.2));
    let tail_at = ["where", "order", "limit"].iter().filter_map(|w| at(w)).map(|x| x.0).min().unwrap_or(query.len());
    let (start, _, first_end) = words.first().map(|w| (w.1, &w.0, w.2))?;
    if !query[..start].trim().is_empty() {
        return None;
    }
    let (table, set) = if verb == "update" {
        let (set_from, set_to) = at("set")?;
        (query.get(first_end..set_from)?, query.get(set_to..tail_at)?)
    } else {
        let (_, from_to) = at("from")?;
        if !query.get(first_end..from_to)?.trim().eq_ignore_ascii_case("from") {
            return None;
        }
        (query.get(from_to..tail_at)?, "")
    };
    // one name, perhaps with its database: no join, no alias, no LOW_PRIORITY
    let table = table.trim();
    let plain = |p: &str| match p.strip_prefix('`') {
        Some(q) => q.strip_suffix('`').is_some_and(|n| !n.is_empty() && !n.contains('`')),
        None => !p.is_empty() && p.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$')),
    };
    let parts: Vec<&str> = table.split('.').collect();
    if parts.len() > 2 || !parts.iter().all(|p| plain(p)) {
        return None;
    }
    let tail = &query[tail_at..];
    // which rows a LIMIT takes is not said without an order
    if at("limit").is_some() && at("order").is_none() {
        return None;
    }
    Some((table.to_string(), set.to_string(), tail.to_string()))
}

/// Every name in `text`: its words, and what stands between backticks.
fn my_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$'))).chain(text.split('`').skip(1).step_by(2)).chain(text.split('"').skip(1).step_by(2)).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    out.sort();
    out.dedup();
    out
}

/// Why a rollback might not undo `query`: a table without transactions, by its own name or behind
/// a view, a trigger or a function it calls.
async fn my_keeps(conn: &mut mysql_async::Conn, query: &str) -> Result<Option<String>, mysql_async::Error> {
    use mysql_async::prelude::Queryable;
    let mut names = my_names(query);
    let mut tables = 0;
    let grants = my_grants(conn).await?;
    let mut looked = std::collections::HashSet::new();
    // a trigger may write a table with a trigger of its own, and so on
    for _ in 0..8 {
        names.retain(|n| looked.insert(n.clone()));
        if names.is_empty() {
            break;
        }
        let mut next = String::new();
        for some in names.chunks(500) {
            let marks = vec!["?"; some.len()].join(",");
            let params: Vec<mysql_async::Value> = some.iter().map(|n| n.as_str().into()).collect();
            let found: Vec<(String, String, Option<String>, Option<String>)> = conn
                .exec(
                    format!("SELECT t.table_schema, t.table_name, t.engine, e.transactions FROM information_schema.tables t LEFT JOIN information_schema.engines e ON e.engine = t.engine WHERE t.table_type = 'BASE TABLE' AND t.table_schema NOT IN ('information_schema','performance_schema') AND LOWER(t.table_name) IN ({marks})"),
                    params.clone(),
                )
                .await?;
            let here: Option<String> = conn.query_first("SELECT DATABASE()").await?.flatten();
            for (db, table, engine, tx) in found {
                // one of that name in a database the statement does not mention is another table
                if here.as_deref() != Some(db.as_str()) && !looked.contains(&db.to_lowercase()) {
                    continue;
                }
                tables += 1;
                if tx.as_deref() != Some("YES") {
                    return Ok(Some(format!("{db}.{table} is a {} table, which has no transactions: the change would stay", engine.unwrap_or_default())));
                }
                // its triggers are listed only to who may have them: without that, none seen is not none there
                if !may_see_triggers(&grants, &db, &table) {
                    return Ok(Some(format!("this user cannot see whether {db}.{table} has triggers (that takes the TRIGGER privilege), and one may write what a rollback does not undo")));
                }
            }
            let bodies: Vec<(String, Option<String>)> = conn
                .exec(
                    format!("SELECT table_name, view_definition FROM information_schema.views WHERE LOWER(table_name) IN ({marks}) UNION ALL SELECT trigger_name, action_statement FROM information_schema.triggers WHERE LOWER(event_object_table) IN ({marks}) UNION ALL SELECT routine_name, routine_definition FROM information_schema.routines WHERE LOWER(routine_name) IN ({marks})"),
                    params.iter().chain(&params).chain(&params).cloned().collect::<Vec<_>>(),
                )
                .await?;
            for (name, body) in bodies {
                match body.filter(|b| !b.is_empty()) {
                    Some(b) => next.push_str(&format!(" {b}")),
                    None => return Ok(Some(format!("this user may not read what {name} does, so it cannot be told whether a rollback would undo it"))),
                }
            }
        }
        names = my_names(&next);
    }
    Ok((tables == 0).then(|| "the table it changes was not found among those this user can see".to_string()))
}

/// What this user was granted, its active roles' share included.
async fn my_grants(conn: &mut mysql_async::Conn) -> Result<Vec<String>, mysql_async::Error> {
    use mysql_async::prelude::Queryable;
    // MySQL 8 lists what comes from a role only when asked with it; older ones have no roles
    let roles: Option<String> = conn.query_first("SELECT CURRENT_ROLE()").await.ok().flatten().flatten();
    if let Some(r) = roles.filter(|r| r != "NONE" && !r.is_empty()) {
        if let Ok(g) = conn.query(format!("SHOW GRANTS FOR CURRENT_USER() USING {r}")).await {
            return Ok(g);
        }
    }
    conn.query("SHOW GRANTS").await
}

/// Whether these grants give the TRIGGER privilege on a table.
fn may_see_triggers(grants: &[String], db: &str, table: &str) -> bool {
    // a database's name in a grant is a pattern: `_` and `%`, `\\` before one that is meant
    fn like(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some('%'), _) => like(&p[1..], s) || (!s.is_empty() && like(p, &s[1..])),
            (Some('\\'), _) if p.len() > 1 => s.first() == Some(&p[1]) && like(&p[2..], &s[1..]),
            (Some('_'), Some(_)) => like(&p[1..], &s[1..]),
            (Some(a), Some(b)) => a.to_lowercase().eq(b.to_lowercase()) && like(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let covers = |line: &str, verb: &str| {
        let Some((what, rest)) = line.strip_prefix(verb).and_then(|l| l.split_once(" ON ")) else { return false };
        if !what.contains("ALL PRIVILEGES") && !what.split(',').any(|p| p.trim() == "TRIGGER") {
            return false;
        }
        let on = rest.split(" TO ").next().unwrap_or_default().split(" FROM ").next().unwrap_or_default().trim();
        if on == "*.*" {
            return true;
        }
        let Some((d, t)) = on.split_once("`.") else { return false };
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        let t = t.trim_matches('`');
        like(&chars(d.trim_start_matches('`')), &chars(db)) && (t == "*" || t.eq_ignore_ascii_case(table))
    };
    grants.iter().any(|g| covers(g, "GRANT ")) && !grants.iter().any(|g| covers(g, "REVOKE "))
}

pub(super) async fn mysql(url: &str, query: &str) -> Result<Tried, DbErr> {
    let verb = verb_of("mysql", query)?;
    let mut conn = my_conn(url).await?;
    let kill = {
        let (url, id) = (url.to_string(), conn.id());
        Kill(Some(Box::pin(async move {
            use mysql_async::prelude::Queryable;
            if let Ok(mut c) = my_conn(&url).await {
                // the connection, not only its statement: that rolls it back at once
                let _ = c.query_drop(format!("KILL {id}")).await;
                let _ = c.disconnect().await;
            }
        })))
    };
    let query = unended(query);
    let res = my_inside(&mut conn, query, verb).await;
    use mysql_async::prelude::Queryable;
    let back = conn.query_drop("ROLLBACK").await;
    kill.disarm();
    // MySQL says here when something it wrote has no transactions and stays (1196)
    let warned: Vec<(String, u32, String)> = conn.query("SHOW WARNINGS").await.unwrap_or_default();
    let _ = conn.disconnect().await;
    let stays = |e: &mut DbErr| {
        if warned.iter().any(|(_, code, _)| *code == 1196) {
            e.hints.insert(0, "Part of this was NOT taken back: it wrote to a table without transactions.".into());
        }
    };
    let out = res.map_err(|mut e| {
        stays(&mut e);
        e
    })?;
    back.map_err(|e| my_err("query", &e))?;
    if warned.iter().any(|(_, code, _)| *code == 1196) {
        return Err(DbErr::input("part of this was NOT taken back: it wrote to a table without transactions, through a trigger or a function"));
    }
    Ok(out)
}

async fn my_inside(conn: &mut mysql_async::Conn, query: &str, verb: String) -> Result<Tried, DbErr> {
    use mysql_async::prelude::Queryable;
    let e = |e: mysql_async::Error| my_err("query", &e);
    // MySQL prepares no more than one statement: nothing after a `;` can commit
    let stmt = conn.prep(query).await.map_err(e)?;
    if let Some(why) = my_keeps(conn, query).await.map_err(e)? {
        return Err(DbErr::input(format!("not tried: {why}")));
    }
    conn.query_drop(format!("SET SESSION innodb_lock_wait_timeout = {LOCK_WAIT_S}")).await.map_err(e)?;
    conn.query_drop("START TRANSACTION").await.map_err(e)?;
    let mut out = Tried { verb: verb.clone(), table: String::new(), affected: 0, key: vec![], columns: vec![], rows: vec![], notes: vec![], same: false };

    let parts = matches!(verb.as_str(), "update" | "delete").then(|| my_parts(query, &verb)).flatten();
    let mut before: Vec<mysql_async::Row> = vec![];
    if let Some((table, _, tail)) = &parts {
        out.table = table.clone();
        let all: Vec<mysql_async::Row> = {
            let limit = if my_names(tail).iter().any(|w| w == "limit") { String::new() } else { format!(" LIMIT {SHOWN}") };
            conn.exec(format!("SELECT * FROM {table} {tail}{limit} FOR UPDATE"), ()).await.map_err(e)?
        };
        before = all;
        before.truncate(SHOWN);
        out.key = {
            let bare = |s: &str| s.trim_matches('`').to_string();
            let (db, name) = match table.split_once('.') {
                Some((d, n)) => (Some(bare(d)), bare(n)),
                None => (None, bare(table)),
            };
            conn.exec(
                "SELECT column_name FROM information_schema.columns WHERE table_schema = COALESCE(?, DATABASE()) AND table_name = ? AND column_key = 'PRI' ORDER BY ordinal_position",
                (db, name),
            )
            .await
            .map_err(e)?
        };
    }
    conn.exec_drop(&stmt, ()).await.map_err(e)?;
    out.affected = conn.affected_rows();
    out.same = out.affected == 0 && verb == "update" && !before.is_empty();

    let shown = |rows: &[mysql_async::Row]| -> (Vec<String>, Vec<Value>) {
        let Some(r) = rows.first() else { return (vec![], vec![]) };
        let names = unique_names(r.columns_ref().iter().map(|c| c.name_str().into_owned()));
        let rows = rows.iter().map(|r| my_row_to_json(r, &names)).collect();
        (names, rows)
    };
    let (columns, was) = shown(&before);
    out.columns = columns;
    match &parts {
        None => out.notes.push("Only the count is shown for this statement: the rows are shown for an UPDATE or DELETE of one table, written without comments or a join.".into()),
        Some(_) if verb == "delete" => out.rows = was.into_iter().map(|r| json!({ "before": r, "after": null })).collect(),
        Some((_, set, _)) if out.key.is_empty() || sets_key(&format!("set {set}"), &out.key) => {
            out.notes.push("Only the rows before the change are shown: without a key that stays the same, they cannot be matched to what they become.".into());
            out.rows = was.into_iter().map(|r| json!({ "before": r, "after": null, "alone": true })).collect();
        }
        Some((table, _, _)) if !before.is_empty() => {
            let quoted = |k: &String| format!("`{}`", k.replace('`', "``"));
            let keys = out.key.iter().map(quoted).collect::<Vec<_>>().join(", ");
            let one = format!("({})", vec!["?"; out.key.len()].join(", "));
            // the key's values as the driver read them, so a 64-bit id stays exact
            let params: Vec<mysql_async::Value> = before.iter().flat_map(|r| out.key.iter().map(move |k| r.get::<mysql_async::Value, _>(k.as_str()).unwrap_or(mysql_async::Value::NULL))).collect();
            let after: Vec<mysql_async::Row> = conn.exec(format!("SELECT * FROM {table} WHERE ({keys}) IN ({})", vec![one; before.len()].join(", ")), params).await.map_err(e)?;
            // a row it matched but left as it was is no change (MySQL does not count it either)
            out.rows = paired(was, shown(&after).1, &out.key.clone(), true).into_iter().filter(|p| p["before"] != p["after"]).collect();
        }
        Some(_) => {}
    }
    if matches!(verb.as_str(), "insert" | "replace") {
        out.notes.push("Numbers AUTO_INCREMENT gave out are not given back: the next id may skip a few.".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_statement_a_rollback_undoes_is_tried() {
        for (d, q) in [("postgres", "UPDATE t SET a = 1;"), ("postgres", "/* x */ delete from t"), ("mysql", "REPLACE INTO t VALUES (1)"), ("postgres", "WITH x AS (SELECT 1) DELETE FROM t")] {
            assert!(verb_of(d, q).is_ok(), "{q}");
        }
        for (d, q) in [
            ("postgres", "UPDATE t SET a = 1; COMMIT"),
            ("mysql", "DELETE FROM t; COMMIT"),
            ("mysql", "DROP TABLE t"),
            ("mysql", "TRUNCATE t"),
            ("postgres", "COMMIT"),
            ("mysql", "CALL p()"),
            ("mysql", "WITH x AS (SELECT 1) DELETE FROM t"),
            ("mysql", "/*! COMMIT */ UPDATE t SET a = 1"),
            ("mysql", ""),
        ] {
            assert!(verb_of(d, q).is_err(), "{q}");
        }
    }

    #[test]
    fn a_mysql_change_is_taken_apart_only_when_surely_read() {
        let parts = |q: &str, v: &str| my_parts(q, v).map(|(t, s, w)| (t, s.trim().to_string(), w));
        let is = |t: &str, s: &str, w: &str| Some((t.to_string(), s.to_string(), w.to_string()));
        assert_eq!(parts("UPDATE `a b` SET x = 'where', y = (SELECT 1 WHERE 1) WHERE id = 2", "update"), is("`a b`", "x = 'where', y = (SELECT 1 WHERE 1)", "WHERE id = 2"));
        assert_eq!(parts("delete from db.t order by id limit 2", "delete"), is("db.t", "", "order by id limit 2"));
        assert_eq!(parts("DELETE FROM t", "delete"), is("t", "", ""));
        for (q, v) in [
            ("UPDATE a JOIN b ON a.id = b.id SET a.x = 1", "update"),
            ("UPDATE a, b SET a.x = 1", "update"),
            ("UPDATE t SET x = 1 LIMIT 3", "update"),
            ("UPDATE t SET x = 'a\\'' WHERE 1", "update"),
            ("DELETE a FROM a JOIN b", "delete"),
            ("DELETE FROM t -- WHERE id = 1", "delete"),
        ] {
            assert_eq!(parts(q, v), None, "{q}");
        }
    }

    #[test]
    fn a_key_that_changes_is_told_from_one_that_is_read() {
        let key = ["id".to_string()];
        assert!(sets_key("UPDATE t SET id = id + 1", &key));
        assert!(sets_key("UPDATE t SET (id, a) = (1, 2) WHERE a = 1", &key));
        assert!(sets_key("UPDATE t SET \"id\" = 3", &key));
        assert!(sets_key("UPDATE t SET note = 'where', id = 2", &key));
        assert!(!sets_key("UPDATE t SET player_id = 3 WHERE id = 4", &key));
        assert!(!sets_key("UPDATE t SET a = 1 WHERE id = 4", &key));
    }

    #[test]
    fn the_trigger_privilege_is_read_from_the_grants() {
        let may = |g: &[&str]| may_see_triggers(&g.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "my_app", "orders");
        assert!(may(&["GRANT ALL PRIVILEGES ON *.* TO `root`@`%`"]));
        assert!(may(&["GRANT USAGE ON *.* TO `u`@`%`", "GRANT SELECT, TRIGGER ON `my\\_app`.* TO `u`@`%`"]));
        assert!(may(&["GRANT TRIGGER ON `my_app`.`orders` TO `u`@`%`"]));
        assert!(!may(&["GRANT SELECT, UPDATE ON *.* TO `u`@`%`"]));
        assert!(!may(&["GRANT TRIGGER ON `my_app`.`other` TO `u`@`%`"]));
        assert!(!may(&["GRANT TRIGGER ON `my\\_apps`.* TO `u`@`%`"]));
        assert!(!may(&["GRANT ALL PRIVILEGES ON *.* TO `u`@`%`", "REVOKE TRIGGER ON `my_app`.* FROM `u`@`%`"]));
    }

    #[test]
    fn a_call_that_outlives_a_rollback_is_found_in_code() {
        let outside = |code: &str| called(code).iter().any(|f| acts_outside(f));
        assert!(outside("BEGIN PERFORM public.dblink_exec ('…', 'x'); END"));
        assert!(outside("select setval('s', 1)"));
        assert!(!outside("NEW.lo_price := pg_advisory_xact_lock(1); RETURN NEW;"));
    }

    #[test]
    fn names_are_read_from_words_and_backticks() {
        assert_eq!(my_names("UPDATE `my table` SET a.b=1"), ["1", "a", "b", "my", "my table", "set", "table", "update"]);
    }
}
