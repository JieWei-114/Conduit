//! Why a query is slow: the database's own plan, read into plain findings: which table was read
//! whole, which index was used, how much was read for what was returned.
//!
//! A read is run to measure it on Postgres and MongoDB (inside a read-only transaction there); a
//! write is only planned, never run. MySQL and ClickHouse give their estimate without running it.

use super::*;

/// Fewer rows than this read for nothing is no reason to be slow.
const MANY: f64 = 1000.0;

#[derive(Default)]
pub(super) struct Plan {
    /// The query was run to measure it.
    ran: bool,
    /// `(slow, what)`: worst first
    findings: Vec<(bool, String)>,
    steps: Vec<(usize, String, String)>,
    raw: Value,
}

impl Plan {
    pub(super) fn json(self) -> Value {
        let mut findings = self.findings;
        findings.sort_by_key(|f| !f.0);
        findings.dedup();
        json!({
            "ran": self.ran,
            "findings": findings.iter().map(|(slow, text)| json!({ "slow": slow, "text": text })).collect::<Vec<_>>(),
            "steps": self.steps.iter().map(|(depth, what, how)| json!({ "depth": depth, "what": what, "how": how })).collect::<Vec<_>>(),
            "raw": self.raw,
        })
    }
    fn slow(&mut self, text: String) {
        self.findings.push((true, text));
    }
    fn fine(&mut self, text: String) {
        self.findings.push((false, text));
    }
}

/// `1234567` as `1,234,567`.
fn n(x: f64) -> String {
    let s = format!("{:.0}", x.max(0.0));
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub(super) async fn explain(driver: &str, url: &str, query: &str, limit: Duration) -> Result<Plan, DbErr> {
    let query = query.trim_end().trim_end_matches(';').trim_end();
    let refusal = read_only_refusal(driver, query);
    match driver {
        "postgres" => postgres(url, query, refusal.is_none()).await,
        "mysql" => mysql(url, query).await,
        "mongodb" | "clickhouse" if refusal.is_some() => Err(DbErr::input(format!("only a read is explained here: {}", refusal.unwrap_or_default()))),
        "mongodb" => mongo(url, query, limit).await,
        "clickhouse" => clickhouse(url, query, limit).await,
        other => Err(DbErr::input(format!("unknown driver {other}"))),
    }
}

// ---------- Postgres ----------

async fn postgres(url: &str, query: &str, run: bool) -> Result<Plan, DbErr> {
    let mut pg = pg_connect(url).await?;
    let cancel = PgCancel(Some((pg.client.cancel_token(), pg.tls.clone())));
    let how = if run { "ANALYZE, BUFFERS, FORMAT JSON" } else { "FORMAT JSON" };
    let res = async {
        pg.client.batch_execute("BEGIN TRANSACTION READ ONLY").await?;
        // prepared, it is one statement
        pg.client.query_one(&format!("EXPLAIN ({how}) {query}"), &[]).await
    }
    .await;
    cancel.disarm();
    let row = match res {
        Ok(r) => r,
        Err(e) => return Err(pg.err("query", &e).await),
    };
    let raw: Value = row.try_get(0).map_err(|e| pg_err("query", &e))?;
    Ok(read_pg(raw, run))
}

fn read_pg(raw: Value, ran: bool) -> Plan {
    let mut p = Plan { ran, ..Default::default() };
    // `early`: what is above may stop asking before this step gave all it has
    fn walk(v: &Value, depth: usize, early: bool, p: &mut Plan) {
        let num = |k: &str| v[k].as_f64().unwrap_or(0.0);
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let kind = text("Node Type");
        let table = text("Relation Name");
        let loops = num("Actual Loops").max(1.0);
        let kept = if p.ran { num("Actual Rows") * loops } else { num("Plan Rows") };
        let dropped = (num("Rows Removed by Filter") + num("Rows Removed by Index Recheck")) * loops;
        let mut how = vec![format!("{} rows", n(kept))];
        if !p.ran {
            how[0].insert_str(0, "about ");
        }
        if dropped > 0.0 {
            how.push(format!("{} read and dropped", n(dropped)));
        }
        if p.ran && loops > 1.0 {
            how.push(format!("{} times", n(loops)));
        }
        if p.ran {
            how.push(format!("{:.1} ms", num("Actual Total Time") * loops));
        }
        let index = text("Index Name");
        let cond = [text("Index Cond"), text("Filter"), text("Hash Cond"), text("Merge Cond")].into_iter().find(|s| !s.is_empty());
        let what = [kind.clone(), if index.is_empty() { String::new() } else { format!("using {index}") }, if table.is_empty() { String::new() } else { format!("on {table}") }, cond.unwrap_or_default()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
        p.steps.push((depth, what, how.join(" · ")));

        let filter = text("Filter");
        let early = early || kind == "Limit" || kind == "Merge Join" || matches!(v["Join Type"].as_str(), Some("Semi" | "Anti")) || v["Parent Relationship"] == "SubPlan";
        if p.ran && num("Actual Loops") == 0.0 {
            // never needed: nothing it says was measured
        } else if kind == "Seq Scan" {
            let read = kept + dropped;
            if p.ran && read >= MANY && kept < read / 10.0 {
                p.slow(format!("Read {}{table}, {} rows, to keep {}. An index on what it filters by would help: {filter}", if early { "through " } else { "all of " }, n(read), n(kept)));
            } else if !p.ran && !filter.is_empty() {
                p.slow(format!("Would read all of {table} to filter by {filter}. An index there may help, if the table is large."));
            } else if read >= MANY && !early {
                p.fine(format!("Reads all of {table} ({} rows) because it needs most of them: an index would not help.", n(read)));
            }
        } else if !index.is_empty() {
            if dropped >= MANY && kept < dropped / 10.0 {
                p.slow(format!("Used the index {index}, then dropped {} of the rows it found. Adding what it filters by to that index would help: {filter}", n(dropped)));
            } else {
                p.fine(format!("Uses the index {index}."));
            }
        }
        if text("Sort Space Type") == "Disk" {
            p.slow(format!("The sort by {} did not fit in memory and went to disk ({} kB). Fewer rows, an index in that order, or more work_mem would help.", v["Sort Key"].as_array().map(|k| k.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(), n(num("Sort Space Used"))));
        }
        let (guess, real) = (num("Plan Rows").max(1.0), num("Actual Rows").max(1.0));
        if p.ran && num("Actual Loops") > 0.0 && !(early && real < guess) && !table.is_empty() && (real / guess).max(guess / real) >= 100.0 && real.max(guess) >= MANY {
            p.slow(format!("Postgres expected {} rows of {table} and got {}: its statistics may be old. ANALYZE {table} brings them up to date.", n(guess), n(real)));
        }
        for child in v["Plans"].as_array().into_iter().flatten() {
            walk(child, depth + 1, early, p);
        }
    }
    walk(&raw[0]["Plan"], 0, false, &mut p);
    if let Some(ms) = raw[0]["Execution Time"].as_f64() {
        let plan = raw[0]["Planning Time"].as_f64().unwrap_or(0.0);
        p.fine(format!("Took {ms:.1} ms in the database, and {plan:.1} ms to plan."));
        if plan > ms && plan > 20.0 {
            p.slow(format!("Planning took longer ({plan:.1} ms) than running it: many partitions, joins or indexes do that."));
        }
    }
    p.raw = raw;
    p
}

// ---------- MySQL ----------

async fn mysql(url: &str, query: &str) -> Result<Plan, DbErr> {
    // a word that would make EXPLAIN run it is not the query's to add
    let first = query.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default().to_lowercase();
    if !["select", "with", "update", "delete", "insert", "replace", "table"].contains(&first.as_str()) && !query.trim_start().starts_with('(') {
        return Err(DbErr::input("a SELECT, UPDATE, DELETE, INSERT or REPLACE is explained here"));
    }
    let explain = format!("EXPLAIN FORMAT=TRADITIONAL {query}");
    let out = if ["update", "delete", "insert", "replace"].contains(&first.as_str()) {
        // MySQL refuses to explain a change in a read-only transaction. EXPLAIN does not make
        // the change; the checks of Preview changes and the rollback are there in case a part of it runs.
        use mysql_async::prelude::Queryable;
        super::try_out::verb_of("mysql", query)?;
        let mut conn = my_conn(url).await?;
        let err = |e| my_err("query", &e);
        conn.query_drop("START TRANSACTION").await.map_err(err)?;
        // MySQL prepares one statement and no more: nothing after a `;` is run
        let one = conn.prep(&explain).await.map_err(err)?;
        conn.close(one).await.map_err(err)?;
        let out = super::my_exec(&mut conn, &explain, false, &mut false).await;
        let _ = conn.query_drop("ROLLBACK").await;
        let _ = conn.disconnect().await;
        out?
    } else {
        my_run(url, &explain, true).await?
    };
    Ok(read_my(&out.rows))
}

fn read_my(rows: &[Value]) -> Plan {
    let mut p = Plan { raw: json!(rows), ..Default::default() };
    for r in rows {
        let text = |k: &str| r[k].as_str().unwrap_or_default().to_string();
        let num = |k: &str| r[k].as_f64().or_else(|| r[k].as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
        let (table, kind, key, extra) = (text("table"), text("type"), text("key"), text("Extra"));
        let (read, kept) = (num("rows"), num("filtered"));
        p.steps.push((0, format!("{} {table}{}", if kind.is_empty() { text("select_type") } else { kind.clone() }, if key.is_empty() { String::new() } else { format!(" using {key}") }), [if read > 0.0 { format!("about {} rows, {kept:.0}% kept", n(read)) } else { String::new() }, extra.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")));
        if kind == "ALL" && !table.starts_with('<') {
            if extra.contains("Using where") || extra.contains("join buffer") {
                p.slow(format!("Would read all of {table}, about {} rows. {}", n(read), if text("possible_keys").is_empty() { "No index fits what it filters or joins by: one on those columns would help." } else { "It has an index it could use, but took reading everything to be cheaper." }));
            } else {
                p.fine(format!("Reads all of {table} (about {} rows): nothing narrows it down.", n(read)));
            }
        } else if kind == "index" {
            p.slow(format!("Would read the whole index {key} of {table}, about {} entries.", n(read)));
        } else if !key.is_empty() {
            p.fine(format!("Uses the index {key} of {table}: about {} rows to look at.", n(read)));
        }
        if extra.contains("Using filesort") {
            let text = "Sorts the rows itself, as no index gives them in that order.".to_string();
            if read >= MANY { p.slow(text) } else { p.fine(text) }
        }
        if extra.contains("Using temporary") {
            let text = "Builds a temporary table, for a GROUP BY, DISTINCT or UNION.".to_string();
            if read >= MANY { p.slow(text) } else { p.fine(text) }
        }
    }
    p
}

// ---------- MongoDB ----------

/// The panel's JSON query as the command it is.
fn mongo_command(q: &Value) -> Result<Value, DbErr> {
    if let Some(c) = q.get("command") {
        let name = c.as_object().and_then(|o| o.keys().next()).cloned().unwrap_or_default();
        if !["find", "aggregate", "count", "distinct"].contains(&name.as_str()) {
            return Err(DbErr::input(format!("find, aggregate, count and distinct are explained, not {name}")));
        }
        return Ok(c.clone());
    }
    let coll = q["collection"].as_str().filter(|c| !c.is_empty()).ok_or_else(|| DbErr::input("missing \"collection\""))?;
    if let Some(p) = q.get("pipeline") {
        return Ok(json!({ "aggregate": coll, "pipeline": p, "cursor": {} }));
    }
    let mut c = serde_json::Map::new();
    c.insert("find".into(), json!(coll));
    for k in ["filter", "sort", "projection", "skip", "limit"] {
        if let Some(v) = q.get(k) {
            c.insert(k.into(), v.clone());
        }
    }
    c.entry("limit").or_insert(json!(50));
    Ok(Value::Object(c))
}

async fn mongo(url: &str, query: &str, limit: Duration) -> Result<Plan, DbErr> {
    let q: Value = serde_json::from_str(query).map_err(|e| DbErr::input(format!("the query is not valid JSON ({e}); a mongosh script is not explained")))?;
    let command = json_to_doc(&mongo_command(&q)?)?;
    let (db, _) = mongo_db(url).await?;
    let raw = db
        .run_command(mongodb::bson::doc! { "explain": command, "verbosity": "executionStats", "maxTimeMS": limit.as_millis() as i64 })
        .await
        .map_err(|e| mongo_err("query", &e, url))?;
    Ok(read_mongo(js_safe(mongodb::bson::Bson::Document(raw).into_relaxed_extjson())))
}

/// The first object named `name`, at any depth.
fn find_named<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(name).filter(|x| x.is_object()).or_else(|| o.values().find_map(|x| find_named(x, name))),
        Value::Array(a) => a.iter().find_map(|x| find_named(x, name)),
        _ => None,
    }
}

fn read_mongo(raw: Value) -> Plan {
    let mut p = Plan { ran: true, ..Default::default() };
    fn walk(v: &Value, depth: usize, p: &mut Plan, seen: &mut Vec<(String, String)>) {
        if let Some(stage) = v["stage"].as_str() {
            let index = v["indexName"].as_str().unwrap_or_default().to_string();
            let mut how = vec![];
            for (k, what) in [("nReturned", "returned"), ("docsExamined", "documents read"), ("keysExamined", "index entries read")] {
                if let Some(x) = v[k].as_f64() {
                    how.push(format!("{} {what}", n(x)));
                }
            }
            if let Some(ms) = v["executionTimeMillisEstimate"].as_f64() {
                how.push(format!("{ms:.0} ms"));
            }
            p.steps.push((depth, if index.is_empty() { stage.to_string() } else { format!("{stage} using {index}") }, how.join(" · ")));
            if v["usedDisk"] == true {
                p.slow(format!("{stage} did not fit in memory and went to disk."));
            }
            seen.push((stage.to_string(), index));
        }
        for k in ["inputStage", "outerStage", "innerStage", "thenStage", "elseStage", "queryPlan"] {
            if v[k].is_object() {
                walk(&v[k], depth + 1, p, seen);
            }
        }
        for k in ["inputStages", "shards"] {
            for c in v[k].as_array().into_iter().flatten() {
                walk(if c["executionStages"].is_object() { &c["executionStages"] } else { c }, depth + 1, p, seen);
            }
        }
    }
    let mut seen = vec![];
    if let Some(stats) = find_named(&raw, "executionStats") {
        let num = |k: &str| stats[k].as_f64().unwrap_or(0.0);
        walk(&stats["executionStages"], 0, &mut p, &mut seen);
        let (docs, keys, got) = (num("totalDocsExamined"), num("totalKeysExamined"), num("nReturned"));
        let whole = seen.iter().any(|s| s.0 == "COLLSCAN");
        if whole {
            let text = format!("Read the whole collection until it had what it needs: {} documents for {} returned.", n(docs), n(got));
            if docs >= MANY && got < docs / 10.0 { p.slow(format!("{text} An index on the fields it filters by would help.")) } else { p.fine(text) }
        }
        for (_, index) in seen.iter().filter(|s| !s.1.is_empty()) {
            p.fine(format!("Uses the index {index}."));
        }
        if !whole && docs.max(keys) >= MANY && got < docs.max(keys) / 10.0 {
            p.slow(format!("Looked at {} index entries and {} documents for {} returned: the index does not narrow it down enough. One on all the fields it filters by would.", n(keys), n(docs), n(got)));
        }
        if seen.iter().any(|s| s.0 == "SORT") {
            let text = "Sorts in memory, as no index gives that order.".to_string();
            if docs >= MANY { p.slow(format!("{text} An index on the filter, then the sort, would.")) } else { p.fine(text) }
        }
        p.fine(format!("Took {} ms in the database.", n(num("executionTimeMillis"))));
    }
    // an aggregate's stages after the first, each with its time
    for s in raw["stages"].as_array().into_iter().flatten().skip(1) {
        if let Some(name) = s.as_object().and_then(|o| o.keys().find(|k| k.starts_with('$'))) {
            p.steps.push((0, name.clone(), [("nReturned", "returned"), ("executionTimeMillisEstimate", "ms so far")].iter().filter_map(|(k, what)| s[*k].as_f64().map(|x| format!("{} {what}", n(x)))).collect::<Vec<_>>().join(" · ")));
        }
    }
    p.raw = raw;
    p
}

// ---------- ClickHouse ----------

async fn clickhouse(url: &str, query: &str, limit: Duration) -> Result<Plan, DbErr> {
    let r = ch_query(url, &format!("EXPLAIN indexes = 1 {query}"), ROWS_MAX, true, limit).await?;
    let lines: Vec<String> = r.data.iter().filter_map(|row| row.as_object()?.values().next()?.as_str().map(str::to_string)).collect();
    Ok(read_ch(&lines))
}

fn read_ch(lines: &[String]) -> Plan {
    let mut p = Plan { raw: json!(lines.join("\n")), ..Default::default() };
    // each table read, with the parts it was narrowed to by each index: the last says what is read
    let mut table = String::new();
    let mut read: Vec<(String, f64, f64)> = vec![];
    for l in lines {
        let t = l.trim();
        p.steps.push(((l.len() - l.trim_start().len()) / 2, t.to_string(), String::new()));
        if let Some(rest) = t.strip_prefix("ReadFromMergeTree") {
            table = rest.trim().trim_matches(['(', ')']).to_string();
        } else if let Some((some, all)) = t.strip_prefix("Granules:").and_then(|x| x.split_once('/')) {
            if let (Ok(some), Ok(all)) = (some.trim().parse::<f64>(), all.trim().parse::<f64>()) {
                match read.last_mut().filter(|r| r.0 == table) {
                    Some(r) => r.1 = some,
                    None => read.push((table.clone(), some, all)),
                }
            }
        }
    }
    for (table, some, all) in read {
        if some >= all && all > 100.0 {
            p.slow(format!("Would read all of {table} ({} blocks of about 8,192 rows). Filtering by the columns it is sorted by (its ORDER BY) would skip most of them.", n(all)));
        } else if some >= all {
            p.fine(format!("Reads all of {table}: it is small ({} blocks of about 8,192 rows).", n(all)));
        } else {
            p.fine(format!("Reads {} of {table}’s {} blocks: its index skips the rest.", n(some), n(all)));
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(p: Plan) -> Vec<(bool, String)> {
        let j = p.json();
        j["findings"].as_array().unwrap().iter().map(|f| (f["slow"] == true, f["text"].as_str().unwrap().to_string())).collect()
    }

    #[test]
    fn a_table_read_whole_for_a_few_rows_is_said_first() {
        let raw = json!([{ "Plan": { "Node Type": "Limit", "Actual Rows": 3, "Actual Loops": 1, "Plan Rows": 3, "Plans": [
            { "Node Type": "Seq Scan", "Relation Name": "bets", "Filter": "(player_id = 7)", "Actual Rows": 3, "Actual Loops": 1, "Plan Rows": 5, "Rows Removed by Filter": 1234567 } ] },
            "Execution Time": 85.0, "Planning Time": 0.2 }]);
        let f = said(read_pg(raw, true));
        // under a LIMIT the scan may have stopped early: not called all of it
        assert_eq!(f[0], (true, "Read through bets, 1,234,570 rows, to keep 3. An index on what it filters by would help: (player_id = 7)".into()));
        assert!(f[1].1.starts_with("Took 85.0 ms"));
    }

    #[test]
    fn a_scan_a_limit_stops_does_not_blame_the_statistics() {
        let scan = |rows: u64, loops: u64| json!({ "Node Type": "Seq Scan", "Relation Name": "big", "Plan Rows": 1_000_000, "Actual Rows": rows, "Actual Loops": loops });
        let slow = |plan: Value| said(read_pg(json!([{ "Plan": plan }]), true)).into_iter().any(|(slow, _)| slow);
        assert!(!slow(json!({ "Node Type": "Limit", "Plan Rows": 50, "Actual Rows": 50, "Actual Loops": 1, "Plans": [scan(50, 1)] })));
        assert!(!slow(json!({ "Node Type": "Append", "Plan Rows": 1, "Actual Rows": 1, "Actual Loops": 1, "Plans": [scan(0, 0)] })));
        assert!(slow(scan(50, 1)), "with nothing to stop it, the statistics are off");
    }

    #[test]
    fn a_table_it_needs_whole_is_not_called_slow() {
        let raw = json!([{ "Plan": { "Node Type": "Seq Scan", "Relation Name": "t", "Actual Rows": 5000, "Actual Loops": 1, "Plan Rows": 5000 } }]);
        assert!(said(read_pg(raw, true)).iter().all(|f| !f.0));
    }

    #[test]
    fn mysql_and_mongodb_whole_reads_are_found() {
        let my = read_my(&[json!({ "table": "bets", "type": "ALL", "possible_keys": null, "key": null, "rows": 90000, "filtered": 10.0, "Extra": "Using where; Using filesort" })]);
        let f = said(my);
        assert!(f[0].0 && f[0].1.starts_with("Would read all of bets, about 90,000 rows. No index fits"));
        let mongo = read_mongo(json!({ "stages": [{ "$cursor": { "executionStats": { "nReturned": 1, "totalDocsExamined": 5000, "totalKeysExamined": 0, "executionTimeMillis": 12, "executionStages": { "stage": "COLLSCAN", "nReturned": 1, "docsExamined": 5000 } } } }, { "$group": {}, "nReturned": 1 }] }));
        assert_eq!(mongo.steps.len(), 2);
        assert!(said(mongo)[0].1.contains("5,000 documents for 1 returned"));
    }

    #[test]
    fn clickhouse_blocks_are_counted_after_the_last_index() {
        let lines: Vec<String> = ["ReadFromMergeTree (db.events)", "  Indexes:", "    PrimaryKey", "      Granules: 40/500", "    Skip", "      Granules: 3/40"].map(String::from).to_vec();
        assert_eq!(said(read_ch(&lines)), [(false, "Reads 3 of db.events’s 500 blocks: its index skips the rest.".to_string())]);
    }
}
