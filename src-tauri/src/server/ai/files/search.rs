//! Searching the web for an assistant, and reading what it found: several searches in several
//! places at once, put together by how well each place ranks a page; then a page's own words, those
//! that bear on the question; then whether words said to be on a page really are there. No key is
//! needed. What goes out is the search words, to the places named here, and the addresses opened.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use url::Url;

use super::super::panel::rules;
use super::{engines, web, Page};

/// Searches of one call, and what comes back of them.
pub const QUERIES: usize = 4;
const RESULTS: usize = 14;
/// How long a page that was read is held, to read on in it and to check quotes.
const HOLD: Duration = Duration::from_secs(60 * 60);
const HELD: usize = 80;
/// What is given of a page at one time.
pub const GIVEN: usize = 8_000;
/// Between two searches at one place.
const PAUSE: Duration = Duration::from_millis(1200);
/// The same search asked again soon is not sent again.
const FRESH: Duration = Duration::from_secs(15 * 60);
const PATIENCE: Duration = Duration::from_secs(20);

/// Where to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Web,
    News,
    Wikipedia,
    Papers,
    Code,
    Questions,
    Talk,
}
pub const PLACES: &[(&str, Place, &str)] = &[
    ("web", Place::Web, "The web"),
    ("news", Place::News, "News"),
    ("wikipedia", Place::Wikipedia, "Wikipedia"),
    ("papers", Place::Papers, "arXiv"),
    ("code", Place::Code, "GitHub"),
    ("questions", Place::Questions, "Stack Overflow"),
    ("talk", Place::Talk, "Hacker News"),
];

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub about: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub date: String,
    /// The places that named it.
    pub from: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Results {
    pub hits: Vec<Hit>,
    /// Places that did not answer, and why: nothing found is not the same as not looked.
    pub problems: Vec<String>,
    /// Who was asked, and how it went.
    pub steps: Vec<Step>,
}

/// One who was asked, or was not.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Step {
    pub name: &'static str,
    /// `answered`, `failed`, `resting` (it said no a while ago) or `spare` (not needed).
    pub state: &'static str,
    pub found: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// How the engines are asked, as the user set it.
struct Choice {
    engines: Vec<Engine>,
    /// How many are to find something.
    want: usize,
}

fn choice() -> Choice {
    let set = rules::get_all().unwrap_or_default();
    let named: Vec<&str> = set[rules::ENGINES].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let engines: Vec<Engine> = named.iter().filter_map(|n| ENGINES.iter().find(|e| e.name().eq_ignore_ascii_case(n)).copied()).filter(|e| engines::ready(&e.name().to_lowercase())).collect();
    let want = match set[rules::HOW].as_str() {
        Some("one") => 1,
        Some("all") => engines.len(),
        _ => 2,
    };
    Choice { engines, want }
}

pub fn chinese(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn with(base: &str, pairs: &[(&str, &str)]) -> Result<Url, String> {
    Url::parse_with_params(base, pairs).map_err(|e| e.to_string())
}

fn address(place: Place, q: &str) -> Result<Url, String> {
    match place {
        Place::Web | Place::News => Err("the web is searched by the engines".into()),
        Place::Wikipedia => {
            let of = if chinese(q) { "https://zh.wikipedia.org/w/api.php" } else { "https://en.wikipedia.org/w/api.php" };
            with(of, &[("action", "query"), ("list", "search"), ("format", "json"), ("srlimit", "5"), ("srsearch", q)])
        }
        // it joins words with OR when they are only put side by side
        Place::Papers => with("https://export.arxiv.org/api/query", &[("search_query", &terms(q).iter().map(|t| format!("all:{t}")).collect::<Vec<_>>().join(" AND ")), ("max_results", "8"), ("sortBy", "relevance")]),
        Place::Code => with("https://api.github.com/search/repositories", &[("q", q), ("per_page", "8")]),
        Place::Questions => with("https://api.stackexchange.com/2.3/search/advanced", &[("q", q), ("site", "stackoverflow"), ("pagesize", "8"), ("order", "desc"), ("sort", "relevance")]),
        Place::Talk => with("https://hn.algolia.com/api/v1/search", &[("query", q), ("hitsPerPage", "8"), ("tags", "story")]),
    }
}

fn plain(html: &str) -> String {
    let text = dom_query::Document::from(format!("<body>{html}</body>")).select("body").text().to_string();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short(s: &str) -> String {
    super::super::panel::clip(s, 320)
}

/// What a place answered, best first.
fn hits(place: Place, said: &str) -> Result<Vec<Hit>, String> {
    let json = || serde_json::from_str::<Value>(said).map_err(|_| "it answered in a form Conduit does not know".to_string());
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Ok(match place {
        Place::Web | Place::News => vec![],
        Place::Wikipedia => list(&json()?["query"]["search"])
            .iter()
            .map(|r| {
                // the language is the caller's to add
                let title = s(&r["title"]);
                Hit { url: title.replace(' ', "_"), title, about: short(&plain(&s(&r["snippet"]))), date: s(&r["timestamp"]).chars().take(10).collect(), ..Hit::default() }
            })
            .collect(),
        Place::Papers => {
            let doc = dom_query::Document::from(said);
            let of = |e: &dom_query::Selection, tag: &str| e.select(tag).first().text().split_whitespace().collect::<Vec<_>>().join(" ");
            doc.select("entry").iter().map(|e| Hit { title: of(&e, "title"), url: of(&e, "id").replacen("http://", "https://", 1), about: short(&of(&e, "summary")), date: of(&e, "published").chars().take(10).collect(), ..Hit::default() }).collect()
        }
        Place::Code => list(&json()?["items"])
            .iter()
            .map(|r| Hit { title: s(&r["full_name"]), url: s(&r["html_url"]), about: short(&format!("{} ({} stars)", s(&r["description"]), r["stargazers_count"])), date: s(&r["pushed_at"]).chars().take(10).collect(), ..Hit::default() })
            .collect(),
        Place::Questions => list(&json()?["items"])
            .iter()
            .map(|r| Hit { title: plain(&s(&r["title"])), url: s(&r["link"]), about: format!("{} answers, score {}", r["answer_count"], r["score"]), date: day(r["last_activity_date"].as_i64()), ..Hit::default() })
            .collect(),
        Place::Talk => list(&json()?["hits"])
            .iter()
            .map(|r| {
                let own = format!("https://news.ycombinator.com/item?id={}", s(&r["objectID"]));
                Hit { title: s(&r["title"]), url: r["url"].as_str().map_or(own.clone(), str::to_string), about: format!("{} points; talked about at {own}", r["points"]), date: s(&r["created_at"]).chars().take(10).collect(), ..Hit::default() }
            })
            .collect(),
    })
}

fn day(seconds: Option<i64>) -> String {
    seconds.and_then(|s| chrono::DateTime::from_timestamp(s, 0)).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// One page has one address here, however it was linked to.
fn same(url: &str) -> String {
    let Ok(mut u) = Url::parse(url) else { return url.to_string() };
    u.set_fragment(None);
    let kept: Vec<(String, String)> = u.query_pairs().filter(|(k, _)| !k.starts_with("utm_") && !matches!(&**k, "gclid" | "fbclid" | "ref")).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    u.set_query(None);
    if !kept.is_empty() {
        u.query_pairs_mut().extend_pairs(kept);
    }
    let s = u.as_str().trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
    s.trim_end_matches('/').to_string()
}

/// The lists as one: a page that several name, or that stands high, comes first.
fn together(lists: Vec<(&'static str, Vec<Hit>)>) -> Vec<Hit> {
    let mut all: Vec<(f64, Hit)> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for (name, list) in lists {
        for (n, hit) in list.into_iter().enumerate().filter(|(_, h)| web::address(&h.url).is_ok()) {
            let worth = 1.0 / (60.0 + n as f64);
            let i = *at.entry(same(&hit.url)).or_insert_with(|| {
                all.push((0.0, hit));
                all.len() - 1
            });
            all[i].0 += worth;
            if !all[i].1.from.contains(&name) {
                all[i].1.from.push(name);
            }
        }
    }
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.into_iter().map(|x| x.1).take(RESULTS).collect()
}

/// Whether a result speaks of what was looked for. The places for one kind of thing give their
/// nearest page when they have none that fits.
fn fits(hit: &Hit, q: &str) -> bool {
    let asked = terms(q);
    let said = format!("{} {}", hit.title, hit.about).to_lowercase();
    let there = asked.iter().filter(|t| said.contains(t.as_str())).count();
    asked.is_empty() || there * 2 > asked.len()
}

/// The search engines of the whole web: the first two may be asked without a key, by
/// their own word; the user brings the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Engine {
    Exa,
    Firecrawl,
    Tavily,
    Serper,
    SearXNG,
}
use Engine::{Exa, Firecrawl, SearXNG, Serper, Tavily};
const ENGINES: [Engine; 5] = [Exa, Firecrawl, Tavily, Serper, SearXNG];

impl Engine {
    fn name(self) -> &'static str {
        match self {
            Exa => "Exa",
            Firecrawl => "Firecrawl",
            Tavily => "Tavily",
            Serper => "Serper",
            SearXNG => "SearXNG",
        }
    }

    /// How long it is left alone when it said no: Exa counts by the minute, the others longer.
    fn rest(self) -> Duration {
        Duration::from_secs(if self == Exa { 60 } else { 600 })
    }

    async fn ask(self, q: &str, recent: &str, news: bool) -> Result<Vec<Hit>, String> {
        let recent = if news && recent.is_empty() { "week" } else { recent };
        // each is asked one thing at a time, whoever asks
        static LAST: LazyLock<[tokio::sync::Mutex<Option<Instant>>; 5]> = LazyLock::new(Default::default);
        let mut last = LAST[self as usize].lock().await;
        if let Some(wait) = last.and_then(|at| PAUSE.checked_sub(at.elapsed())) {
            tokio::time::sleep(wait).await;
        }
        *last = Some(Instant::now());
        match self {
            Exa => {
                let ask = json!({ "query": q, "objective": q, "numResults": 8 });
                let ask = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "web_search_exa", "arguments": ask } });
                exa(&post("https://mcp.exa.ai/mcp", &ask).await?, q, since(recent))
            }
            Firecrawl => {
                let mut ask = json!({ "query": q, "limit": 8, "sources": [if news { "news" } else { "web" }] });
                if let Some(first) = recent.chars().next() {
                    ask["tbs"] = json!(format!("qdr:{first}"));
                }
                firecrawl(&post("https://api.firecrawl.dev/v2/search", &ask).await?, q)
            }
            _ => {
                let found = engines::ask(&self.name().to_lowercase(), q, recent, news).await?;
                Ok(found.into_iter().map(|h| Hit { about: gist(&h.about, q), ..h }).collect())
            }
        }
    }
}

async fn post(to: &str, ask: &Value) -> Result<String, String> {
    let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(PATIENCE).build().map_err(|e| e.to_string())?;
    let r = http.post(to).header("accept", "application/json, text/event-stream").header("content-type", "application/json").body(ask.to_string()).send().await.map_err(|e| e.without_url().to_string())?;
    match r.status().as_u16() {
        200..=299 => r.text().await.map_err(|e| e.without_url().to_string()),
        429 => Err("its free searches are used up for now".into()),
        other => Err(format!("it answered {other}")),
    }
}

/// The first day that is recent enough.
fn since(recent: &str) -> Option<String> {
    let days = match recent {
        "day" => 1,
        "week" => 7,
        "month" => 31,
        "year" => 366,
        _ => return None,
    };
    Some((chrono::Utc::now() - chrono::Duration::days(days)).format("%Y-%m-%d").to_string())
}

/// Of a page's text, the stretch that speaks most of what was looked for.
fn gist(text: &str, q: &str) -> String {
    static LINK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"!?\[([^\[\]]*)\]\([^()\s]*\)").expect("a pattern that was tried"));
    let text = LINK.replace_all(text, "$1");
    let terms = terms(q);
    let lines: Vec<&str> = text.lines().map(|l| l.trim_matches(|c: char| c.is_whitespace() || "#*\\>-".contains(c))).filter(|l| !l.is_empty()).collect();
    let worth = |l: &str| {
        let low = l.to_lowercase();
        terms.iter().filter(|t| low.contains(t.as_str())).count()
    };
    // the first of the best
    let best = (0..lines.len()).rev().max_by_key(|n| worth(lines[*n])).unwrap_or(0);
    short(&lines.get(best..).unwrap_or_default().join(" "))
}

/// Exa answers in text, a page after the other. It cannot be asked for new pages only.
fn exa(said: &str, q: &str, since: Option<String>) -> Result<Vec<Hit>, String> {
    let data = said.lines().filter_map(|l| l.strip_prefix("data:")).next_back().unwrap_or(said);
    let v: Value = serde_json::from_str(data.trim()).map_err(|_| "it answered in a form Conduit does not know")?;
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or_default();
    if v["error"].is_object() || v["result"]["isError"] == true {
        return Err("its free searches are used up for now".into());
    }
    let mut found: Vec<(Hit, String)> = vec![];
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        match (line.strip_prefix("Title: "), lines.peek().and_then(|l| l.strip_prefix("URL: "))) {
            (Some(title), Some(url)) => found.push((Hit { title: title.into(), url: url.trim().into(), ..Hit::default() }, String::new())),
            _ => {
                let Some((hit, body)) = found.last_mut() else { continue };
                if let Some(day) = line.strip_prefix("Published: ").filter(|_| hit.date.is_empty()) {
                    hit.date = day.chars().take(10).filter(|c| c.is_ascii_digit() || *c == '-').collect();
                } else if !["URL: ", "Author: ", "Highlights:"].iter().any(|of| line.starts_with(of)) {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    let new = |h: &Hit| since.as_ref().is_none_or(|day| h.date >= *day);
    Ok(found.into_iter().filter(|(h, _)| new(h)).map(|(h, body)| Hit { about: gist(&body, q), ..h }).collect())
}

fn firecrawl(said: &str, q: &str) -> Result<Vec<Hit>, String> {
    let v: Value = serde_json::from_str(said).map_err(|_| "it answered in a form Conduit does not know")?;
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let list = ["web", "news"].iter().flat_map(|k| v["data"][k].as_array().cloned().unwrap_or_default());
    Ok(list.map(|r| Hit { title: s(&r["title"]), url: s(&r["url"]), about: gist(r["description"].as_str().or(r["snippet"].as_str()).unwrap_or_default(), q), date: s(&r["date"]), ..Hit::default() }).collect())
}

type Lists = Vec<(&'static str, Vec<Hit>)>;
type Asked = HashMap<String, (Instant, Lists, Vec<Step>)>;
static ASKED: LazyLock<Mutex<Asked>> = LazyLock::new(Mutex::default);
/// Engines that said no, and when: pressing them makes it longer.
static RESTING: LazyLock<Mutex<HashMap<Engine, Instant>>> = LazyLock::new(Mutex::default);

/// Asks an engine again that said no: it was set up anew.
pub fn wake(engine: &str) {
    lock(&RESTING).retain(|e, _| !e.name().eq_ignore_ascii_case(engine));
}

fn lock<T>(of: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Asks the engines, as many at once as are to find something; the next stand in for those that
/// fail or find nothing.
async fn general<F>(choice: Choice, ask: impl Fn(Engine) -> F) -> (Lists, Vec<Step>)
where
    F: std::future::Future<Output = Result<Vec<Hit>, String>>,
{
    let mut steps: Vec<Step> = choice.engines.iter().map(|e| Step { name: e.name(), state: "spare", found: 0, why: String::new() }).collect();
    let mut left = vec![];
    for (n, e) in choice.engines.iter().enumerate() {
        match lock(&RESTING).get(e).filter(|at| at.elapsed() < e.rest()) {
            Some(at) => {
                steps[n].state = "resting";
                let again = chrono::Local::now() + e.rest().saturating_sub(at.elapsed());
                steps[n].why = format!("it said no before; asked again from {}", again.format("%H:%M"));
            }
            None => left.push((n, *e)),
        }
    }
    let mut left = left.into_iter();
    let (mut lists, mut good): (Lists, usize) = (vec![], 0);
    while good < choice.want {
        let now: Vec<(usize, Engine)> = left.by_ref().take(choice.want - good).collect();
        if now.is_empty() {
            break;
        }
        let ask = &ask;
        let asked = now.into_iter().map(|(n, e)| async move { (n, e, tokio::time::timeout(PATIENCE, ask(e)).await.unwrap_or_else(|_| Err("it did not answer in time".into()))) });
        for (n, engine, came) in futures_util::future::join_all(asked).await {
            match came {
                Ok(found) => {
                    steps[n].state = "answered";
                    steps[n].found = found.len();
                    good += usize::from(!found.is_empty());
                    lists.push((engine.name(), found));
                }
                Err(e) => {
                    lock(&RESTING).insert(engine, Instant::now());
                    steps[n].state = "failed";
                    steps[n].why = e;
                }
            }
        }
    }
    (lists, steps)
}

/// What an assistant is told of those that did not answer.
fn problems(steps: &[Step], lists: &Lists) -> Vec<String> {
    let mut out: Vec<String> = steps.iter().filter(|s| s.state == "failed" || (lists.is_empty() && s.state == "resting")).map(|s| format!("{}: {}", s.name, s.why)).collect();
    if steps.is_empty() {
        out.push("every search engine is switched off: the user can choose some in Conduit, under AI, Web".into());
    } else if lists.is_empty() {
        out.push("no search engine answers now: searching the web again within ten minutes will not help. Take another place, or open an address you know".into());
    }
    out
}

async fn ask(place: Place, q: &str, recent: &str) -> Result<(Lists, Vec<String>, Vec<Step>), String> {
    let mut choice = choice();
    let news = place == Place::News;
    if news {
        // it cannot be asked for news only
        choice.engines.sort_by_key(|e| *e == Exa);
    }
    let key = format!("{place:?} {recent} {:?} {} {q}", choice.engines, choice.want);
    if let Some((_, lists, steps)) = lock(&ASKED).get(&key).filter(|(at, ..)| at.elapsed() < FRESH) {
        return Ok((lists.clone(), vec![], steps.clone()));
    }
    let (lists, problems, steps) = if matches!(place, Place::Web | Place::News) {
        let (lists, steps) = general(choice, |e| e.ask(q, recent, news)).await;
        let problems = problems(&steps, &lists);
        (lists, problems, steps)
    } else {
        let from = address(place, q)?;
        let (_, _, bytes) = tokio::time::timeout(PATIENCE, web::get(&from)).await.map_err(|_| "it did not answer in time".to_string())??;
        let mut found = hits(place, &String::from_utf8_lossy(&bytes))?;
        if place == Place::Wikipedia {
            for h in &mut found {
                h.url = from.join(&format!("/wiki/{}", h.url)).map_err(|e| e.to_string())?.to_string();
            }
        }
        found.retain(|h| fits(h, q));
        let step = Step { name: name(place), state: "answered", found: found.len(), why: String::new() };
        (vec![(name(place), found)], vec![], vec![step])
    };
    if !lists.is_empty() {
        let mut asked = lock(&ASKED);
        asked.retain(|_, (at, ..)| at.elapsed() < FRESH);
        asked.insert(key, (Instant::now(), lists.clone(), steps.clone()));
    }
    Ok((lists, problems, steps))
}

fn name(place: Place) -> &'static str {
    PLACES.iter().find(|p| p.1 == place).map_or("", |p| p.2)
}

/// Every search in every place. The places are asked at the same time, each one search after the
/// other: none is pressed.
pub async fn search(queries: &[String], places: &[Place], recent: &str) -> Result<Results, String> {
    let mut asked: Vec<&String> = queries.iter().filter(|q| !q.trim().is_empty()).collect();
    asked.dedup();
    asked.truncate(QUERIES);
    if asked.is_empty() {
        return Err("give at least one search in `queries`".into());
    }
    let each = places.iter().map(|place| {
        let asked = &asked;
        async move {
            let (mut lists, mut problems, mut steps): (Lists, Vec<String>, Vec<Step>) = (vec![], vec![], vec![]);
            for (n, q) in asked.iter().enumerate() {
                if n > 0 {
                    tokio::time::sleep(PAUSE).await;
                }
                match ask(*place, q, recent).await {
                    Ok((found, wrong, went)) => {
                        let none = found.is_empty();
                        lists.extend(found);
                        problems.extend(wrong);
                        steps.extend(went);
                        if none {
                            break;
                        }
                    }
                    // it will not answer the next either
                    Err(e) => {
                        steps.push(Step { name: name(*place), state: "failed", found: 0, why: e.clone() });
                        problems.push(format!("{}: {e}", name(*place)));
                        break;
                    }
                }
            }
            (lists, problems, steps)
        }
    });
    let (mut lists, mut problems) = (vec![], vec![]);
    let mut steps: Vec<Step> = vec![];
    for (l, p, went) in futures_util::future::join_all(each).await {
        lists.extend(l);
        problems.extend(p);
        // one line for each, however many searches it was asked
        for step in went {
            match steps.iter_mut().find(|s| s.name == step.name) {
                Some(s) if step.state == "spare" || (step.state == "resting" && s.state != "spare") => {}
                Some(s) => *s = Step { found: s.found + step.found, ..step },
                None => steps.push(step),
            }
        }
    }
    if lists.is_empty() {
        return Err(problems.join("; "));
    }
    Ok(Results { hits: together(lists), problems, steps })
}

/// A page that was opened.
pub struct Open {
    pub title: String,
    /// Its main text.
    pub text: String,
    /// All its words, where quotes are looked for.
    pub words: String,
    /// A program in the page had to draw it first.
    pub drawn: bool,
}

type Held = HashMap<String, (Instant, Arc<Open>)>;
static HOLDS: LazyLock<Mutex<Held>> = LazyLock::new(Mutex::default);

/// Lines that are nothing but links are menus, unless the page is a list of them.
fn without_menus(text: String) -> String {
    static LINK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"!?\[[^\[\]]*\]\([^()\s]*(?:\s+"[^"]*")?\)"#).expect("a pattern that was tried"));
    let kept: Vec<&str> = text.lines().filter(|l| LINK.replace_all(l, "").chars().any(char::is_alphanumeric)).collect();
    let kept = kept.join("\n");
    if kept.chars().count() < 1500 { text } else { kept }
}

/// The page at an address, a PDF or another file too; one read before is not got again.
pub async fn open(typed: &str) -> Result<Arc<Open>, String> {
    let url = web::address(typed)?.to_string();
    if let Some((_, page)) = lock(&HOLDS).get(&url).filter(|(at, _)| at.elapsed() < HOLD) {
        return Ok(page.clone());
    }
    let came = tokio::time::timeout(Duration::from_secs(25), web::bring(&url, 1)).await.map_err(|_| "it did not answer in time".to_string())??;
    let read = tokio::task::spawn_blocking(move || match came {
        web::Came::Pages(pages, _) => {
            let page = pages.first().ok_or("there was no page")?;
            let (title, text) = web::most(page);
            Ok::<_, String>(Open { title, text: without_menus(text), words: web::everything(page), drawn: page.drawn })
        }
        web::Came::File { name, bytes } => {
            let mut text = String::new();
            super::read(&name, &bytes, &mut |p: Page, _| {
                text.push_str(&p.text);
                text.push('\n');
                true
            })?;
            Ok(Open { title: name, words: text.clone(), text, drawn: false })
        }
    });
    let page = Arc::new(read.await.map_err(|_| "it could not be read".to_string())??);
    if page.text.trim().is_empty() {
        return Err("the page has no text of its own: it may be drawn by a program in the browser. Take another".into());
    }
    let mut holds = lock(&HOLDS);
    holds.retain(|_, (at, _)| at.elapsed() < HOLD);
    if holds.len() >= HELD {
        let oldest = holds.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| k.clone());
        oldest.and_then(|k| holds.remove(&k));
    }
    holds.insert(url, (Instant::now(), page.clone()));
    Ok(page)
}

/// The pieces of a question to look for: words, and in Chinese each two characters that stand together.
fn terms(q: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for word in q.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let letters: Vec<char> = word.chars().collect();
        if chinese(word) {
            out.extend(letters.windows(2).map(|w| w.iter().collect::<String>()));
        } else if letters.len() > 2 || word.chars().all(|c| c.is_ascii_digit()) {
            out.push(word.into());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What of a text bears on the question, in the order it stands there, and whether there is more.
pub fn passages(text: &str, q: &str, most: usize) -> (String, bool) {
    let mut parts: Vec<String> = vec![];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match parts.last_mut() {
            // a heading goes with what follows it, and short lines go together
            Some(last) if last.chars().count() + line.chars().count() < 500 => {
                last.push('\n');
                last.push_str(line);
            }
            _ => parts.push(super::super::panel::clip(line, 3000)),
        }
    }
    let low: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
    let terms: Vec<(String, f64)> = terms(q)
        .into_iter()
        .filter_map(|t| {
            let in_how_many = low.iter().filter(|p| p.contains(&t)).count();
            (in_how_many > 0).then(|| (t, (1.0 + parts.len() as f64 / in_how_many as f64).ln()))
        })
        .collect();
    let worth = |n: usize| -> f64 { terms.iter().map(|(t, w)| w * (low[n].matches(t.as_str()).count() as f64).sqrt()).sum::<f64>() / (low[n].chars().count() as f64).sqrt().max(12.0) };
    let mut order: Vec<usize> = (0..parts.len()).collect();
    if !terms.is_empty() {
        order.sort_by(|a, b| worth(*b).total_cmp(&worth(*a)).then(a.cmp(b)));
    }
    let (mut room, mut kept) = (most, vec![]);
    for n in order {
        let long = parts[n].chars().count();
        if long <= room {
            room -= long;
            kept.push(n);
        }
    }
    let more = kept.len() < parts.len();
    kept.sort_unstable();
    let mut out = String::new();
    for (i, n) in kept.iter().enumerate() {
        if i > 0 {
            out.push_str(if kept[i - 1] + 1 == *n { "\n" } else { "\n[…]\n" });
        }
        out.push_str(&parts[*n]);
    }
    (out, more)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(url: &str) -> Hit {
        Hit { url: url.into(), ..Hit::default() }
    }

    #[test]
    fn what_the_engines_answer_is_read_and_old_pages_are_left_out_when_new_ones_are_asked_for() {
        let text = "Title: Gold in October\nURL: https://a.test/x\nPublished: 2026-12-03T09:00:00.000Z\nAuthor: N/A\nHighlights:\nShare this\n\nBanks bought 40t of gold.\nTitle: not a page\n\nTitle: Old\nURL: https://a.test/old\nPublished: 2024-01-01T00:00:00.000Z\nHighlights:\nx";
        let said = format!("event: message\ndata: {}\n\n", json!({ "result": { "content": [{ "type": "text", "text": text }] } }));
        let all = exa(&said, "gold banks", None).unwrap();
        assert_eq!((all.len(), all[0].date.as_str(), all[0].about.as_str()), (2, "2026-12-03", "Banks bought 40t of gold. Title: not a page"));
        assert_eq!(exa(&said, "gold", Some("2026-11-01".into())).unwrap().len(), 1);
        let said = r##"{"data":{"web":[{"title":"T","url":"https://b.test/","description":"# Menu\n[Share](mailto:x)\nBanks bought [gold](https://b.test/g) again"}]}}"##;
        assert_eq!(firecrawl(said, "gold banks").unwrap()[0].about, "Banks bought gold again");
    }

    /// Asks with these set; each engine answers with so many pages, or not at all.
    async fn asked(want: usize, answers: [Option<usize>; 3]) -> Vec<(&'static str, usize)> {
        lock(&RESTING).clear();
        let (_, steps) = general(Choice { engines: ENGINES[..3].to_vec(), want }, |e| async move {
            answers[e as usize].map(|n| (0..n).map(|i| hit(&format!("https://a.test/{i}"))).collect()).ok_or("used up".to_string())
        })
        .await;
        lock(&RESTING).clear();
        steps.into_iter().map(|s| (s.state, s.found)).collect()
    }

    #[tokio::test]
    async fn engines_are_asked_as_the_user_set_it() {
        // one after the other: the next only when one fails or finds nothing
        assert_eq!(asked(1, [Some(3), Some(4), Some(5)]).await, [("answered", 3), ("spare", 0), ("spare", 0)]);
        assert_eq!(asked(1, [None, Some(0), Some(5)]).await, [("failed", 0), ("answered", 0), ("answered", 5)]);
        // two at once, the third for one that fails
        assert_eq!(asked(2, [Some(3), Some(4), Some(5)]).await, [("answered", 3), ("answered", 4), ("spare", 0)]);
        assert_eq!(asked(2, [None, Some(4), Some(5)]).await, [("failed", 0), ("answered", 4), ("answered", 5)]);
        // all together
        assert_eq!(asked(3, [Some(3), Some(4), Some(5)]).await, [("answered", 3), ("answered", 4), ("answered", 5)]);
        // one that said no is left alone for a while, and that is said
        let refuse = |_| async { Err::<Vec<Hit>, _>("used up".to_string()) };
        general(Choice { engines: vec![Exa], want: 1 }, refuse).await;
        let (_, steps) = general(Choice { engines: vec![Exa], want: 1 }, refuse).await;
        assert!(steps[0].state == "resting" && steps[0].why.contains("asked again from"), "{steps:?}");
        lock(&RESTING).clear();
    }

    #[test]
    fn a_place_s_nearest_page_that_is_about_something_else_is_left_out() {
        let of = |title: &str| Hit { title: title.into(), ..Hit::default() };
        let q = "tokio select cancellation safety";
        assert!(fits(&of("Cancellation safety of tokio::select!"), q));
        assert!(!fits(&of("Fuji Television scandal: safety of Tokio members"), q), "two words of four by chance");
        assert!(fits(&of("中国人民银行黄金储备"), "人民银行 黄金"));
    }

    #[test]
    fn a_page_two_places_name_comes_first_and_once() {
        let lists = vec![("One", vec![hit("https://b.test/"), hit("https://www.a.test/p/?utm_source=x")]), ("Two", vec![hit("https://a.test/p"), hit("file:///etc/passwd")])];
        let all = together(lists);
        assert_eq!(all.iter().map(|h| h.url.as_str()).collect::<Vec<_>>(), ["https://www.a.test/p/?utm_source=x", "https://b.test/"]);
        assert_eq!(all[0].from, ["One", "Two"]);
    }

    #[test]
    fn of_a_long_page_the_part_that_bears_on_the_question_is_given() {
        let filler = |n: usize| format!("Paragraph {n} speaks at length of the weather. {}", "It rained again and nobody minded. ".repeat(20));
        let mut lines: Vec<String> = (0..60).map(filler).collect();
        lines[41] = format!("央行在十二月买进了 21 吨黄金，是今年最多的一个月。{}", "其余的资料在附表。".repeat(40));
        let text = lines.join("\n\n");
        let (given, more) = passages(&text, "十二月 央行 黄金 买进多少吨", 3000);
        assert!(given.contains("21 吨黄金") && more && given.chars().count() < 3400, "{given}");
        let menu = "[ Follow on ](https://a.test/ \"a title\")\n---";
        assert!(!without_menus(format!("{menu}\n{text}")).contains("Follow") && without_menus(menu.into()).contains("Follow"));
        let (start, _) = passages(&text, "", 1500);
        assert!(start.starts_with("Paragraph 0 "), "without a question, its beginning");
    }
}
