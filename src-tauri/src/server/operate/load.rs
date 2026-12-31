//! Load tests of the user's own services: how many requests they take, and how slow they get.
//!
//! Only an address shown to be the user's is tested. This Mac: yes. A private network: once the
//! user said it is theirs. The internet: only while the site itself serves a word Conduit made up
//! for it, which nobody but its owner can put there. A name that says production is refused until
//! the user allows that. The numbers have ceilings, one test runs at a time, and it stops by
//! itself when the service starts to fail or slow down past what the user set.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::{routing, Json, Router};
use once_cell::sync::Lazy;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::server::answer;

const LONGEST: u64 = 600;
const REQUESTS: usize = 20;
const KEPT_RUNS: usize = 30;
/// The page a site on the internet shows to say it may be tested.
const PROOF: &str = "/.well-known/conduit-load-test.txt";
/// The seconds the stop rules look back over, and the fewest answers they judge by.
const LOOK_BACK: usize = 5;
const FEWEST: usize = 20;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OneRequest {
    method: String,
    url: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    body: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    name: String,
    requests: Vec<OneRequest>,
    /// How many at the same time: each sends its next when the last is answered.
    users: usize,
    /// So many a second whatever the answers take; 0: as fast as the users go.
    rate: u64,
    seconds: u64,
    /// Seconds to work up to it.
    ramp: u64,
    timeout_ms: u64,
    /// Stop when more than this many in a hundred fail (0: never).
    stop_errors: f64,
    /// Stop when one in twenty takes longer (0: never).
    stop_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Place {
    /// This Mac.
    Here,
    /// A private network: the user says it is theirs.
    Private,
    /// The internet: the site itself says so.
    Public,
}

/// The most users and requests a second for each.
fn ceiling(p: Place) -> (usize, u64) {
    match p {
        Place::Here | Place::Private => (500, 5000),
        Place::Public => (100, 500),
    }
}

/// Where an address is, or None for one never to be tested (a cloud's metadata, broadcast).
fn place(ip: IpAddr) -> Option<Place> {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    match ip {
        _ if ip.is_loopback() => Some(Place::Here),
        _ if ip.is_unspecified() || ip.is_multicast() => None,
        IpAddr::V4(a) if a.is_link_local() || a.is_broadcast() => None,
        IpAddr::V4(a) if a.is_private() || (a.octets()[0] == 100 && (64..128).contains(&a.octets()[1])) => Some(Place::Private),
        IpAddr::V6(a) if a.segments()[0] & 0xffc0 == 0xfe80 => None,
        IpAddr::V6(a) if a.segments()[0] & 0xfe00 == 0xfc00 => Some(Place::Private),
        _ => Some(Place::Public),
    }
}

/// `prod`, `production`, `prd` or `live` as a word of the name.
fn looks_prod(host: &str) -> bool {
    host.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|w| matches!(w.trim_end_matches(|c: char| c.is_ascii_digit()), "prod" | "production" | "prd" | "live"))
}

// ---------- what is kept: whose addresses, and the last tests ----------

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// Private addresses the user said are theirs (host:port).
    #[serde(default)]
    mine: Vec<String>,
    /// The word each site on the internet is to show.
    #[serde(default)]
    words: BTreeMap<String, String>,
    #[serde(default)]
    prod: bool,
    #[serde(default)]
    runs: Vec<Value>,
}
static KEPT: Lazy<Mutex<()>> = Lazy::new(Default::default);

fn file() -> PathBuf {
    crate::server::settings::data_dir().join("conduit-load.json")
}
/// Read, changed and written with nobody between.
fn kept<T>(change: bool, f: impl FnOnce(&mut Kept) -> T) -> Result<T, String> {
    let _turn = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let mut k: Kept = match std::fs::read(file()) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{} could not be read ({e})", file().display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::default(),
        Err(e) => return Err(e.to_string()),
    };
    let out = f(&mut k);
    if change {
        let text = serde_json::to_vec_pretty(&k).map_err(|e| e.to_string())?;
        crate::server::store::write_atomic(&file(), &text).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

// ---------- may it be tested ----------

struct Host {
    /// host:port
    name: String,
    host: String,
    place: Place,
    addrs: Vec<SocketAddr>,
}

async fn look_up(url: &str) -> Result<(url::Url, Host), String> {
    let u = url::Url::parse(url.trim()).map_err(|_| format!("{url} is not an address: it starts with http:// or https://"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("{url} is not an address: it starts with http:// or https://"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("leave the name and password out of the address: use an Authorization header".into());
    }
    let host = u.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
    let port = u.port_or_known_default().unwrap_or(80);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port)).await.map_err(|e| format!("{host} was not found ({e})"))?.collect();
    let places: Vec<Option<Place>> = addrs.iter().map(|a| place(a.ip())).collect();
    if places.is_empty() || places.contains(&None) {
        return Err(format!("{host} is not an address to test"));
    }
    // one of its addresses on the internet: it is on the internet
    let place = [Place::Public, Place::Private].into_iter().find(|p| places.contains(&Some(*p))).unwrap_or(Place::Here);
    let name = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    Ok((u, Host { name, host, place, addrs }))
}

/// Whether the site shows its word, asked of the site itself at each start.
async fn proven(u: &url::Url, h: &Host, word: &str) -> bool {
    // straight to it, as the test itself goes: a proxy could answer for another host
    let Ok(http) = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).resolve_to_addrs(&h.host, &h.addrs).build() else { return false };
    let mut at = u.clone();
    at.set_path(PROOF);
    at.set_query(None);
    match http.get(at).send().await {
        Ok(r) if r.status().is_success() && r.content_length().is_none_or(|n| n < 1000) => r.text().await.is_ok_and(|t| t.trim() == word),
        _ => false,
    }
}

/// What stands in the way of testing `h`, as the window shows it; none: it may be tested.
async fn blocked(u: &url::Url, h: &Host) -> Result<Option<Value>, String> {
    let (mine, prod, word) = kept(false, |k| (k.mine.contains(&h.name), k.prod, k.words.get(&h.name).cloned()))?;
    if looks_prod(&h.host) && !prod {
        return Ok(Some(json!({ "need": "prod", "host": h.name })));
    }
    match h.place {
        Place::Here => Ok(None),
        Place::Private => Ok((!mine).then(|| json!({ "need": "mine", "host": h.name }))),
        Place::Public => {
            let word = match word {
                Some(w) => w,
                None => {
                    let w = format!("conduit-{}", hex::encode(rand::thread_rng().gen::<[u8; 12]>()));
                    kept(true, |k| k.words.insert(h.name.clone(), w.clone()))?;
                    w
                }
            };
            Ok((!proven(u, h, &word).await).then(|| json!({ "need": "proof", "host": h.name, "path": PROOF, "word": word })))
        }
    }
}

/// What stands in the way of sending `url` many requests at once, as the window shows it.
pub(super) async fn needs(url: &str) -> Result<Option<Value>, String> {
    let (u, h) = look_up(url).await?;
    blocked(&u, &h).await
}

// ---------- the test ----------

/// Times in microseconds, each kept to a hundredth of itself: millions fit in a few KB.
#[derive(Default)]
struct Times {
    slots: BTreeMap<u16, u64>,
    n: u64,
    most: u64,
}
impl Times {
    fn add(&mut self, us: u64) {
        *self.slots.entry(((us.max(1) as f64).ln() / 1.01f64.ln()).round() as u16).or_default() += 1;
        self.n += 1;
        self.most = self.most.max(us);
    }
    /// The time `p` in a hundred stay under, in ms.
    fn at(&self, p: f64) -> f64 {
        let want = (self.n as f64 * p / 100.0).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (slot, n) in &self.slots {
            seen += n;
            if seen >= want {
                return (1.01f64.powi(i32::from(*slot)) as u64).min(self.most) as f64 / 1000.0;
            }
        }
        0.0
    }
}

#[derive(Default)]
struct Tally {
    all: Times,
    /// Of the second under way.
    now: Times,
    now_bad: u64,
    bad: u64,
    bytes: u64,
    /// Answers by status, and failures by what they were.
    how: HashMap<String, u64>,
    each: Vec<Second>,
    /// Those the rate asked for that every user was too busy to send.
    unsent: u64,
    in_flight: usize,
}
#[derive(Clone, Serialize)]
struct Second {
    n: u64,
    bad: u64,
    p50: f64,
    p95: f64,
}

struct Running {
    plan: Plan,
    began: Instant,
    at: String,
    tally: Mutex<Tally>,
    stop: AtomicBool,
    /// Why it ended, once it has.
    ended: Mutex<Option<String>>,
    /// When the next may be sent, in microseconds from the start: the ceiling on the rate.
    next: AtomicU64,
}
/// The one under way, until what came of it is kept.
static NOW: Lazy<Mutex<Option<Arc<Running>>>> = Lazy::new(Default::default);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Running {
    fn over(&self) -> bool {
        self.stop.load(Relaxed) || self.began.elapsed().as_secs() >= self.plan.seconds
    }

    fn end(&self, why: &str) {
        lock(&self.ended).get_or_insert_with(|| why.into());
        self.stop.store(true, Relaxed);
    }

    /// How much of it is asked for at `t` seconds: it works up to the whole.
    fn share(&self, t: f64) -> f64 {
        if self.plan.ramp == 0 { 1.0 } else { ((t + 0.5) / self.plan.ramp as f64).min(1.0) }
    }

    fn count(&self, took: Duration, how: String, bad: bool, bytes: u64) {
        let us = took.as_micros() as u64;
        let mut t = lock(&self.tally);
        t.all.add(us);
        t.now.add(us);
        t.bad += u64::from(bad);
        t.now_bad += u64::from(bad);
        t.bytes += bytes;
        *t.how.entry(how).or_default() += 1;
    }

    /// Close a second, and say whether the last few call for a stop.
    fn second(&self) -> Option<String> {
        let mut t = lock(&self.tally);
        let (now, bad) = (std::mem::take(&mut t.now), std::mem::take(&mut t.now_bad));
        t.each.push(Second { n: now.n, bad, p50: now.at(50.0), p95: now.at(95.0) });
        // the last few seconds; where few answers come, as far back as it takes to judge by
        let (mut n, mut bad, mut back) = (0, 0, 0);
        for s in t.each.iter().rev() {
            if back >= LOOK_BACK && n >= FEWEST as u64 {
                break;
            }
            (n, bad, back) = (n + s.n, bad + s.bad, back + 1);
        }
        let last = &t.each[t.each.len() - back..];
        // a service that answers nothing at all shows sooner
        if n < FEWEST as u64 && !(n >= 5 && bad == n && back >= LOOK_BACK) {
            return None;
        }
        let failed = bad as f64 * 100.0 / n as f64;
        if self.plan.stop_errors > 0.0 && failed > self.plan.stop_errors {
            return Some(format!("Stopped by itself: {failed:.0}% failed in the last {} s (your limit is {}%).", last.len(), self.plan.stop_errors));
        }
        // slow for as long as is looked back over, not in one bad second
        let slow = self.plan.stop_ms > 0.0 && back >= LOOK_BACK && last.iter().all(|s| s.n == 0 || s.p95 > self.plan.stop_ms);
        slow.then(|| format!("Stopped by itself: for {back} s, one in twenty took over {} ms (your limit).", self.plan.stop_ms))
    }

    fn view(&self) -> Value {
        let t = lock(&self.tally);
        let secs = t.each.len().max(1) as f64;
        let ended = lock(&self.ended).clone();
        let mut how: Vec<_> = t.how.iter().collect();
        how.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        json!({
            "name": self.plan.name, "at": self.at, "ended": ended,
            "users": self.plan.users, "rate": self.plan.rate, "seconds": self.plan.seconds,
            "requests": self.plan.requests.iter().map(|r| format!("{} {}", r.method, r.url.split(['?', '#']).next().unwrap_or_default())).collect::<Vec<_>>(),
            "n": t.all.n, "bad": t.bad, "unsent": t.unsent, "perSecond": t.all.n as f64 / secs, "bytes": t.bytes, "inFlight": t.in_flight,
            "p50": t.all.at(50.0), "p90": t.all.at(90.0), "p95": t.all.at(95.0), "p99": t.all.at(99.0), "most": t.all.most as f64 / 1000.0,
            "how": how, "each": t.each,
        })
    }
}

/// Send one, and count it. `due`: when it was meant to go; a late start is part of its wait.
async fn one(run: &Running, http: &reqwest::Client, r: &OneRequest, due: Instant) {
    lock(&run.tally).in_flight += 1;
    let method = reqwest::Method::from_bytes(r.method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut q = http.request(method, &r.url);
    for (k, v) in &r.headers {
        q = q.header(k, v);
    }
    if !r.body.is_empty() {
        q = q.body(r.body.clone());
    }
    let (how, bad, bytes) = match q.send().await {
        Ok(mut a) => {
            let status = a.status();
            let mut bytes = 0;
            let whole = loop {
                match a.chunk().await {
                    Ok(Some(c)) => bytes += c.len() as u64,
                    Ok(None) => break true,
                    Err(_) => break false,
                }
            };
            let bad = !whole || status.is_client_error() || status.is_server_error();
            (if whole { status.as_u16().to_string() } else { "answer cut short".into() }, bad, bytes)
        }
        Err(e) if e.is_timeout() => ("no answer in time".into(), true, 0),
        Err(e) if e.is_connect() => ("could not connect".into(), true, 0),
        Err(e) if e.is_builder() => ("the request is not valid".into(), true, 0),
        Err(_) => ("connection broken".into(), true, 0),
    };
    lock(&run.tally).in_flight -= 1;
    run.count(due.elapsed(), how, bad, bytes);
}

async fn wait_until(run: &Running, at: Instant) -> bool {
    while !run.over() {
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        // in short steps, so a stop is at once
        tokio::time::sleep(left.min(Duration::from_millis(100))).await;
    }
    false
}

/// Each user sends, waits for the answer, and sends again, never past the ceiling together.
async fn users(run: Arc<Running>, http: reqwest::Client, most: u64) {
    let mut all = tokio::task::JoinSet::new();
    for i in 0..run.plan.users {
        let (run, http) = (run.clone(), http.clone());
        all.spawn(async move {
            let start = run.began + Duration::from_secs_f64(run.plan.ramp as f64 * i as f64 / run.plan.users as f64);
            if !wait_until(&run, start).await {
                return;
            }
            let mut k = i;
            loop {
                // the next free place in time, one after the other for all of them
                let gap = 1_000_000 / most;
                let now = run.began.elapsed().as_micros() as u64;
                let mine = run.next.try_update(Relaxed, Relaxed, |n| Some(n.max(now) + gap)).map_or(now, |n| n.max(now));
                // under a millisecond ahead is on time: a timer cannot wait less than one
                if run.over() || (mine > now + 1000 && !wait_until(&run, run.began + Duration::from_micros(mine)).await) {
                    return;
                }
                one(&run, &http, &run.plan.requests[k % run.plan.requests.len()], Instant::now()).await;
                k += 1;
            }
        });
    }
    while all.join_next().await.is_some() {}
}

/// So many a second, whatever the answers take: a slow service does not slow the asking, as real
/// visitors would not wait for each other. One that finds every user busy is counted, not sent.
async fn rate(run: Arc<Running>, http: reqwest::Client) {
    let free = Arc::new(tokio::sync::Semaphore::new(run.plan.users));
    let mut all = tokio::task::JoinSet::new();
    let (mut due, mut k) = (run.began, 0usize);
    loop {
        if !wait_until(&run, due).await {
            break;
        }
        match free.clone().try_acquire_owned() {
            Ok(turn) => {
                let (run, http, at) = (run.clone(), http.clone(), due);
                all.spawn(async move {
                    one(&run, &http, &run.plan.requests[k % run.plan.requests.len()], at).await;
                    drop(turn);
                });
            }
            Err(_) => lock(&run.tally).unsent += 1,
        }
        k += 1;
        let share = run.share(due.duration_since(run.began).as_secs_f64());
        due += Duration::from_secs_f64(1.0 / (run.plan.rate as f64 * share));
        while all.try_join_next().is_some() {}
    }
    while all.join_next().await.is_some() {}
}

fn check(p: &Plan, place: Place) -> Result<(), String> {
    let (users, most) = ceiling(place);
    let place = if place == Place::Public { "a site on the internet" } else { "your own network" };
    if p.requests.is_empty() || p.requests.len() > REQUESTS {
        return Err(format!("1 to {REQUESTS} requests"));
    }
    if p.users == 0 || p.users > users {
        return Err(format!("1 to {users} at the same time, for {place}"));
    }
    if p.rate > most {
        return Err(format!("at most {most} a second, for {place}"));
    }
    if p.seconds == 0 || p.seconds > LONGEST || p.ramp >= p.seconds.max(1) {
        return Err(format!("1 to {LONGEST} seconds, the working up shorter than the test"));
    }
    if !(100..=60_000).contains(&p.timeout_ms) {
        return Err("the time limit for an answer is 100 ms to 60 s".into());
    }
    if !(0.0..=100.0).contains(&p.stop_errors) || !(0.0..=600_000.0).contains(&p.stop_ms) {
        return Err("the limits to stop at are not valid".into());
    }
    Ok(())
}

async fn start(plan: Plan) -> Result<Value, String> {
    if lock(&NOW).is_some() {
        return Err("a test is running: stop it first".into());
    }
    let mut hosts: Vec<(url::Url, Host)> = vec![];
    for r in &plan.requests {
        let (u, h) = look_up(&r.url).await?;
        if !hosts.iter().any(|(_, had)| had.name == h.name) {
            hosts.push((u, h));
        }
    }
    for (u, h) in &hosts {
        check(&plan, h.place)?;
        if let Some(need) = blocked(u, h).await? {
            return Ok(need);
        }
    }
    check(&plan, Place::Here)?;
    let most = hosts.iter().map(|(_, h)| ceiling(h.place).1).min().unwrap_or(1);
    // no redirects: they could lead to somebody else's site. The addresses looked at above are
    // the ones used, whatever the name says by then.
    let mut http = reqwest::Client::builder().timeout(Duration::from_millis(plan.timeout_ms)).redirect(reqwest::redirect::Policy::none()).no_proxy().pool_max_idle_per_host(500).user_agent("conduit-load-test");
    let mut by_name: HashMap<&str, &Vec<SocketAddr>> = HashMap::new();
    for (_, h) in &hosts {
        by_name.insert(&h.host, &h.addrs);
    }
    for (name, addrs) in by_name {
        // the port is the URL's own
        http = http.resolve_to_addrs(name, &addrs.iter().map(|a| SocketAddr::new(a.ip(), 0)).collect::<Vec<_>>());
    }
    let http = http.build().map_err(|e| e.to_string())?;
    let run = Arc::new(Running { began: Instant::now(), at: chrono::Utc::now().to_rfc3339(), tally: Default::default(), stop: AtomicBool::new(false), ended: Mutex::new(None), next: AtomicU64::new(0), plan });
    {
        let mut now = lock(&NOW);
        // looked at again: another may have started while the names were looked up
        if now.is_some() {
            return Err("a test is running: stop it first".into());
        }
        *now = Some(run.clone());
    }
    eprintln!("load: {} s, {} users, {}/s at {}", run.plan.seconds, run.plan.users, run.plan.rate, hosts.iter().map(|(_, h)| h.name.as_str()).collect::<Vec<_>>().join(", "));
    tokio::spawn(async move {
        let work = {
            let (run, http) = (run.clone(), http);
            tokio::spawn(async move { if run.plan.rate > 0 { rate(run, http).await } else { users(run, http, most).await } })
        };
        let mut why = None;
        for s in 1..=run.plan.seconds {
            let end = run.began + Duration::from_secs(s);
            while Instant::now() < end && !run.stop.load(Relaxed) {
                tokio::time::sleep(end.saturating_duration_since(Instant::now()).min(Duration::from_millis(50))).await;
            }
            why = run.second();
            if why.is_some() || run.stop.load(Relaxed) {
                break;
            }
        }
        run.stop.store(true, Relaxed);
        // those still waiting for an answer have their time limit; after a stop they are let go
        while why.is_none() && lock(&run.ended).is_none() && !work.is_finished() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        work.abort();
        {
            // the answers that came after the last second closed
            let mut t = lock(&run.tally);
            let (n, bad) = (std::mem::take(&mut t.now).n, std::mem::take(&mut t.now_bad));
            if let Some(last) = t.each.last_mut() {
                last.n += n;
                last.bad += bad;
            }
        }
        lock(&run.tally).in_flight = 0;
        run.end(why.as_deref().unwrap_or("Finished."));
        let mut v = run.view();
        v["id"] = json!(uuid::Uuid::new_v4().to_string());
        eprintln!("load: {} sent, {} failed. {}", v["n"], v["bad"], v["ended"].as_str().unwrap_or_default());
        if let Err(e) = kept(true, |k| {
            k.runs.insert(0, v);
            k.runs.truncate(KEPT_RUNS);
        }) {
            eprintln!("load: the test could not be kept ({e})");
        }
        *lock(&NOW) = None;
    });
    Ok(json!({ "started": true }))
}

// ---------- the window ----------

pub fn routes() -> Router {
    use routing::{delete, get, post};
    Router::new()
        .route("/", get(|| async { answer(whole()) }).post(|Json(p): Json<Plan>| async move { answer(start(p).await) }))
        .route("/stop", post(stop_route))
        .route("/mine", post(mine_route))
        .route("/prod", post(|Json(p): Json<Allowed>| async move { answer(kept(true, |k| k.prod = p.on)) }))
        .route("/runs/:id", delete(|axum::extract::Path(id): axum::extract::Path<String>| async move { answer(kept(true, |k| k.runs.retain(|r| r["id"] != id.as_str()))) }))
}

fn whole() -> Result<Value, String> {
    let running = lock(&NOW).clone().map(|r| r.view());
    kept(false, |k| json!({ "running": running, "runs": k.runs, "mine": k.mine, "prod": k.prod }))
}

async fn stop_route() -> Json<Value> {
    if let Some(r) = lock(&NOW).as_ref() {
        r.end("Stopped by you.");
    }
    answer(Ok(()))
}

#[derive(Deserialize)]
struct Allowed {
    on: bool,
}
#[derive(Deserialize)]
struct Mine {
    host: String,
    on: bool,
}
/// The user says a private address is theirs. One on the internet is never taken at a word.
async fn mine_route(Json(m): Json<Mine>) -> Json<Value> {
    let r = async {
        let (_, h) = look_up(&format!("http://{}", m.host)).await?;
        if m.on && h.place != Place::Private {
            return Err("only an address of a private network is confirmed this way".to_string());
        }
        kept(true, |k| {
            k.mine.retain(|x| *x != h.name);
            if m.on {
                k.mine.push(h.name.clone());
            }
        })
    };
    answer(r.await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_an_address_is_decides_what_it_takes() {
        let at = |s: &str| place(s.parse().unwrap());
        for (ip, want) in [("127.0.0.1", Some(Place::Here)), ("::1", Some(Place::Here)), ("::ffff:10.1.2.3", Some(Place::Private)), ("192.168.1.9", Some(Place::Private)), ("100.64.0.1", Some(Place::Private)), ("fd00::1", Some(Place::Private)), ("8.8.8.8", Some(Place::Public)), ("172.32.0.1", Some(Place::Public)), ("::ffff:8.8.8.8", Some(Place::Public)), ("169.254.169.254", None), ("fe80::1", None), ("0.0.0.0", None)] {
            assert_eq!(at(ip), want, "{ip}");
        }
    }

    #[test]
    fn a_name_that_says_production_is_known() {
        assert!(["api.prod.example.com", "PROD-api", "live.example.com", "api-prd2.local", "production.x"].iter().all(|h| looks_prod(h)));
        assert!(!["product.example.com", "api.uat.example.com", "delivery.x", "reproduce.local", "livechat.x"].iter().any(|h| looks_prod(h)));
    }

    // asked through the proxy the environment names, the word came from wherever that sent it
    #[tokio::test]
    async fn the_proof_is_asked_of_the_site_itself_not_a_proxy() {
        const INSIDE: &str = "CONDUIT_TEST_BEHIND_PROXY";
        if std::env::var_os(INSIDE).is_none() {
            // in a process of its own: the variable would send other tests' requests there too
            let me = std::env::current_exe().unwrap();
            let name = "server::operate::load::tests::the_proof_is_asked_of_the_site_itself_not_a_proxy";
            let out = std::process::Command::new(me).args([name, "--exact"]).env(INSIDE, "1").env("http_proxy", "http://127.0.0.1:9").env_remove("no_proxy").env_remove("NO_PROXY").output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(PROOF, axum::routing::get(|| async { "conduit-word" }));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let u = url::Url::parse(&format!("http://site.example:{}/", addr.port())).unwrap();
        let h = Host { name: "site.example".into(), host: "site.example".into(), place: Place::Public, addrs: vec![addr] };
        assert!(proven(&u, &h, "conduit-word").await);
    }

    #[test]
    fn times_are_right_to_a_hundredth() {
        let mut t = Times::default();
        (1..=10_000u64).for_each(|i| t.add(i * 100));
        for (p, want) in [(50.0, 500.0), (95.0, 950.0), (99.0, 990.0), (100.0, 1000.0)] {
            let got = t.at(p);
            assert!((got - want).abs() / want < 0.011, "p{p}: {got}");
        }
        assert_eq!(Times::default().at(50.0), 0.0);
    }

    fn running(stop_errors: f64, stop_ms: f64) -> Running {
        let plan = Plan { name: String::new(), requests: vec![], users: 1, rate: 0, seconds: 10, ramp: 0, timeout_ms: 1000, stop_errors, stop_ms };
        Running { began: Instant::now(), at: String::new(), tally: Default::default(), stop: AtomicBool::new(false), ended: Mutex::new(None), next: AtomicU64::new(0), plan }
    }

    #[test]
    fn it_stops_when_many_fail_or_all_grow_slow_and_not_for_one_bad_second() {
        let r = running(10.0, 500.0);
        let second = |bad: usize, ms: u64| {
            (0..100).for_each(|i| r.count(Duration::from_millis(ms), "x".into(), i < bad, 0));
            r.second()
        };
        assert_eq!([second(5, 10), second(5, 900), second(5, 10)], [None, None, None]);
        assert!(second(60, 10).unwrap().contains("failed"));
        let r = running(0.0, 500.0);
        let all: Vec<_> = (0..5).map(|_| ((0..30).for_each(|_| r.count(Duration::from_millis(900), "x".into(), true, 0)), r.second().is_some()).1).collect();
        assert_eq!(all, [false, false, false, false, true]);
        // a service that hangs: a few answers now and then, all of them failures
        let r = running(20.0, 0.0);
        let hung: Vec<_> = (0..12).map(|i| { if i % 10 == 0 { (0..3).for_each(|_| r.count(Duration::from_secs(10), "x".into(), true, 0)); } r.second().is_some() }).collect();
        assert_eq!(hung.iter().position(|s| *s), Some(10));
    }
}
