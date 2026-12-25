//! Pictures and video, made by OpenAI or Google with the user's own key.
//!
//! Each one costs money, so nothing is made but by the user's press on a button that names the
//! price: an assistant only writes a request, which waits. A request is paid for once (its state
//! moves on in the same write that starts it), is never sent a second time by itself, and stops
//! at the month's limit. What the makers ask and answer: developers.openai.com/api/docs and
//! aistudio.google.com/docs, read 2026-12-24.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Path as At};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{routing, Json, Router};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use rusqlite::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::db::{new_id, now};
use super::{changed, clip, db, rules, Actor};
use crate::server::keychain;
use crate::server::answer;

pub const LIMIT: &str = "media.monthLimit";
/// When the prices below were read on the makers' pages.
const PRICES_READ: &str = "2026-12-24";
/// Pictures given with a request, and the size of each.
const GIVEN: usize = 4;
const GIVEN_BYTES: usize = 10 * 1024 * 1024;

/// How good it is, and what it costs in US dollars: a picture (square, else), a second of video.
#[derive(Serialize)]
struct Grade {
    id: &'static str,
    name: &'static str,
    price: [f64; 2],
}
#[derive(Serialize)]
struct Model {
    id: &'static str,
    maker: &'static str,
    kind: &'static str,
    name: &'static str,
    about: &'static str,
    shapes: &'static [&'static str],
    grades: &'static [Grade],
    /// The grade it starts at.
    usual: &'static str,
}

const fn grade(id: &'static str, name: &'static str, square: f64, other: f64) -> Grade {
    Grade { id, name, price: [square, other] }
}
const GPT: &[Grade] = &[
    grade("low", "Draft", 0.02472, 0.01992),
    grade("medium", "Good", 0.04347, 0.03396),
    grade("high", "Fine", 0.05268, 0.04116),
    grade("xhigh", "Finer", 0.09366, 0.07377),
    grade("max", "Finest", 0.21072, 0.16464),
];
const MODELS: &[Model] = &[
    Model { id: "gemini-nano-banana-3", maker: "google", kind: "picture", name: "Nano Banana 3", about: "Google. Quick and cheap, up to 4K", shapes: &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "21:9"], grades: &[grade("1K", "1K", 0.0336, 0.0336), grade("2K", "2K", 0.0504, 0.0504), grade("4K", "4K", 0.113, 0.113)], usual: "1K" },
    Model { id: "gpt-image-2.6-sunburst", maker: "openai", kind: "picture", name: "GPT Image 2.6 Sunburst", about: "OpenAI. For fine detail", shapes: &["1:1", "3:2", "2:3"], grades: GPT, usual: "medium" },
    Model { id: "gpt-image-2.6-flare", maker: "openai", kind: "picture", name: "GPT Image 2.6 Flare", about: "OpenAI. Quicker, to try things out", shapes: &["1:1", "3:2", "2:3"], grades: GPT, usual: "medium" },
    Model { id: "gemini-omni-1.2-flash", maker: "google", kind: "video", name: "Gemini Omni 1.2 Flash", about: "Google. 3 to 15 seconds, with sound", shapes: &["16:9", "9:16"], grades: &[grade("360p", "360p", 0.023, 0.023), grade("720p", "720p", 0.07, 0.07), grade("1080p", "1080p", 0.104, 0.104), grade("4k", "4K", 0.209, 0.209)], usual: "720p" },
];

fn maker_name(maker: &str) -> &'static str {
    if maker == "openai" {
        "OpenAI"
    } else {
        "Google"
    }
}

/// What is asked for.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wish {
    pub prompt: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub shape: String,
    #[serde(default)]
    pub grade: String,
    /// How many pictures, or how many seconds of video. 0: the usual.
    #[serde(default)]
    pub count: u32,
}

impl Wish {
    fn model(&self) -> Result<&'static Model, String> {
        MODELS.iter().find(|m| m.id == self.model).ok_or_else(|| format!("there is no model {}: {}", self.model, MODELS.iter().map(|m| m.id).collect::<Vec<_>>().join(", ")))
    }

    /// The wish with what was left out filled in, or what is wrong with it.
    fn checked(mut self, kind: &str) -> Result<Self, String> {
        self.prompt = self.prompt.trim().to_string();
        if self.prompt.is_empty() {
            return Err("say what to make first".into());
        }
        if self.prompt.chars().count() > 8000 {
            return Err("the description is at most 8,000 characters".into());
        }
        if self.model.is_empty() {
            self.model = MODELS.iter().find(|m| m.kind == kind).ok_or("it is a picture or a video")?.id.into();
        }
        let m = self.model()?;
        if self.shape.is_empty() {
            self.shape = m.shapes[0].into();
        }
        if self.grade.is_empty() {
            self.grade = m.usual.into();
        }
        if !m.shapes.contains(&self.shape.as_str()) {
            return Err(format!("{} makes {}", m.name, m.shapes.join(", ")));
        }
        if !m.grades.iter().any(|g| g.id == self.grade) {
            return Err(format!("{} has {}", m.name, m.grades.iter().map(|g| g.id).collect::<Vec<_>>().join(", ")));
        }
        let (usual, least, most, what) = if m.kind == "video" { (8, 3, 15, "a video is 3 to 15 seconds") } else { (1, 1, 4, "1 to 4 pictures at a time") };
        if self.count == 0 {
            self.count = usual;
        }
        if !(least..=most).contains(&self.count) {
            return Err(what.into());
        }
        Ok(self)
    }

    /// In US dollars, by the maker's list; the words and pictures sent cost a little more.
    fn price(&self) -> Result<f64, String> {
        let grade = self.model()?.grades.iter().find(|g| g.id == self.grade).ok_or("there is no such quality")?;
        Ok(grade.price[usize::from(self.shape != "1:1")] * f64::from(self.count))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Made {
    pub id: String,
    pub wish: Wish,
    /// waiting (for the user's yes), making, done, failed
    pub state: String,
    pub error: String,
    pub by: String,
    pub price: f64,
    /// What it came to by the maker's own count, when it says.
    pub cost: Option<f64>,
    /// The pictures given with it, and what was made: names in its folder.
    pub given: Vec<String>,
    pub files: Vec<String>,
    pub at: String,
}

fn row(r: &Row) -> rusqlite::Result<Made> {
    let list = |k: &str| -> rusqlite::Result<Vec<String>> { Ok(serde_json::from_str(&r.get::<_, String>(k)?).unwrap_or_default()) };
    let wish: Wish = serde_json::from_str(&r.get::<_, String>("wish")?).unwrap_or_default();
    Ok(Made { id: r.get("id")?, price: wish.price().unwrap_or_default(), wish, state: r.get("state")?, error: r.get("error")?, by: r.get("by")?, cost: r.get("cost")?, given: list("given")?, files: list("files")?, at: r.get("created_at")? })
}

pub fn get(id: &str) -> Result<Made, String> {
    db::with(|c| c.query_row("SELECT * FROM media WHERE id = ?1", [id], row).optional())?.ok_or_else(|| "there is no such picture or video".into())
}

pub(super) fn folder(id: &str) -> PathBuf {
    db::beside("conduit-media").join(id)
}

pub fn paths(m: &Made) -> Vec<String> {
    m.files.iter().map(|f| folder(&m.id).join(f).to_string_lossy().into_owned()).collect()
}

fn spent() -> Result<f64, String> {
    let month = chrono::Local::now().format("%Y-%m").to_string();
    db::with(|c| c.query_row("SELECT coalesce(sum(usd), 0) FROM media_spent WHERE month = ?1", [month], |r| r.get(0)))
}

fn limit() -> f64 {
    rules::value(LIMIT).as_f64().unwrap_or(10.0)
}

/// What a file is, by its first bytes.
fn ending(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(("png", "image/png")),
        [0xff, 0xd8, 0xff, ..] => Some(("jpg", "image/jpeg")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(("webp", "image/webp")),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(("mp4", "video/mp4")),
        _ => None,
    }
}

fn keep(id: &str, name: &str, bytes: &[u8]) -> Result<String, String> {
    let (ext, _) = ending(bytes).ok_or("it is no PNG, JPEG, WebP or MP4")?;
    let name = format!("{name}.{ext}");
    std::fs::create_dir_all(folder(id)).and_then(|_| std::fs::write(folder(id).join(&name), bytes)).map_err(|e| format!("it could not be kept ({e})"))?;
    Ok(name)
}

/// Write a request. It costs nothing, and nothing is sent, until the user says so.
pub fn ask(wish: Wish, kind: &str, given: &[Vec<u8>], by: &Actor) -> Result<Made, String> {
    let wish = wish.checked(kind)?;
    super::refuse_secret([wish.prompt.as_str()], by)?;
    if given.len() > GIVEN {
        return Err(format!("at most {GIVEN} pictures can be given with it"));
    }
    if given.iter().any(|g| g.len() > GIVEN_BYTES) {
        return Err("a picture given with it is at most 10 MB".into());
    }
    if given.iter().any(|g| !ending(g).is_some_and(|(_, t)| t.starts_with("image/"))) {
        return Err("a picture given with it is a PNG, JPEG or WebP".into());
    }
    let waiting: i64 = db::with(|c| c.query_row("SELECT count(*) FROM media WHERE state = 'waiting'", [], |r| r.get(0)))?;
    if !by.is_you() && waiting >= 20 {
        return Err("20 requests wait for the user already".into());
    }
    let id = new_id();
    let names = given.iter().enumerate().map(|(i, g)| keep(&id, &format!("given-{}", i + 1), g)).collect::<Result<Vec<_>, _>>()?;
    db::with(|c| {
        c.execute(
            "INSERT INTO media (id, wish, given, state, by, created_at) VALUES (?1, ?2, ?3, 'waiting', ?4, ?5)",
            params![id, json!(wish).to_string(), json!(names).to_string(), by.word(), now()],
        )
    })?;
    changed("media");
    get(&id)
}

/// The user said yes to `price`. Sent once: a second press finds it no longer waiting.
fn pay(id: &str, price: f64) -> Result<(), String> {
    let m = get(id)?;
    // what the window showed is what is agreed to
    if (m.price - price).abs() > 0.000_5 {
        return Err("the price is another now: look again".into());
    }
    let model = m.wish.model()?;
    let key = key(model.maker)?;
    let most = limit();
    let month = chrono::Local::now().format("%Y-%m").to_string();
    let took = db::with(|c| {
        let tx = c.unchecked_transaction()?;
        let had: f64 = tx.query_row("SELECT coalesce(sum(usd), 0) FROM media_spent WHERE month = ?1", [&month], |r| r.get(0))?;
        if had + m.price > most {
            return Ok(Err(had));
        }
        let n = tx.execute("UPDATE media SET state = 'making', error = '' WHERE id = ?1 AND state = 'waiting'", [id])?;
        if n == 1 {
            tx.execute("INSERT INTO media_spent (media_id, month, usd) VALUES (?1, ?2, ?3)", params![id, month, m.price])?;
        }
        tx.commit()?;
        Ok(Ok(n))
    })?
    .map_err(|had| format!("this month's limit is ${most:.2}, and ${had:.2} of it is used: raise it below, if you want this one"))?;
    if took == 0 {
        return Err("it was started already".into());
    }
    changed("media");
    tokio::spawn(async move {
        let began = Instant::now();
        let r = make(&m, model, &key).await;
        let kept = match &r {
            Ok(Came { files, cost, missing }) => db::with(|c| {
                c.execute("UPDATE media SET state = 'done', files = ?1, cost = ?2, error = ?3 WHERE id = ?4", params![json!(files).to_string(), cost, missing, m.id])?;
                if let Some(cost) = cost {
                    c.execute("UPDATE media_spent SET usd = ?1 WHERE media_id = ?2", params![cost, m.id])?;
                }
                Ok(())
            }),
            Err(f) => db::with(|c| {
                c.execute("UPDATE media SET state = 'failed', error = ?1 WHERE id = ?2", params![f.why, m.id])?;
                if f.refused {
                    c.execute("DELETE FROM media_spent WHERE media_id = ?1", [&m.id])?;
                }
                Ok(())
            }),
        };
        let how = r.as_ref().map_or_else(|f| f.why.clone(), |c| format!("{} made. {}", c.files.len(), c.missing));
        eprintln!("media: {} {} for ${:.3}, {} s: {how}", m.id, m.wish.model, m.price, began.elapsed().as_secs());
        if let Err(e) = kept {
            eprintln!("media: {} could not be written down ({e})", m.id);
        }
        changed("media");
    });
    Ok(())
}

/// Those a closed Conduit left half made: whether they were made, only the maker knows.
pub fn cut_short() -> Result<(), String> {
    db::with(|c| c.execute("UPDATE media SET state = 'failed', error = 'Conduit was closed while it was made. It may have been charged: your account with the maker says.' WHERE state = 'making'", []))?;
    Ok(())
}

// ---------- the makers ----------

/// Why nothing came of it; `refused`: turned down before any work, so it is not counted as spent.
#[derive(Debug)]
struct Failed {
    why: String,
    refused: bool,
}
impl From<String> for Failed {
    fn from(why: String) -> Self {
        Failed { why, refused: false }
    }
}

fn base(maker: &str) -> String {
    #[cfg(feature = "devserve")]
    if let Ok(u) = std::env::var("CONDUIT_TEST_MEDIA") {
        assert!(u.starts_with("http://127.0.0.1:"), "a stand-in on this Mac only");
        return u;
    }
    if maker == "openai" { "https://api.openai.com" } else { "https://generativelanguage.googleapis.com" }.into()
}

fn key_id(maker: &str) -> Result<&'static str, String> {
    match maker {
        "openai" => Ok("media-openai"),
        "google" => Ok("media-google"),
        _ => Err("the maker is openai or google".into()),
    }
}

fn key(maker: &str) -> Result<String, String> {
    keychain::get(key_id(maker)?).map_err(|e| if e.contains(keychain::NOT_FOUND) { format!("add your {} key first", maker_name(maker)) } else { format!("the key could not be read from the Keychain ({e})") })
}

/// Whether anything can be made at all.
pub fn has_key() -> bool {
    key("google").is_ok() || key("openai").is_ok()
}

fn http(most: Duration) -> Result<reqwest::Client, String> {
    // no redirects: the key is in a header a redirect would carry on to wherever it points
    reqwest::Client::builder().timeout(most).connect_timeout(Duration::from_secs(20)).redirect(reqwest::redirect::Policy::none()).build().map_err(|e| e.to_string())
}

fn with_key(r: reqwest::RequestBuilder, maker: &str, key: &str) -> reqwest::RequestBuilder {
    if maker == "openai" {
        r.bearer_auth(key)
    } else {
        r.header("x-goog-api-key", key)
    }
}

/// An answer's JSON, or why there is none, in the maker's own words (never the key).
async fn sent(r: reqwest::RequestBuilder, maker: &str, key: &str) -> Result<Value, Failed> {
    let name = maker_name(maker);
    let r = match r.send().await {
        Ok(r) => r,
        Err(e) if e.is_connect() => return Err(Failed { why: format!("{name} could not be reached. Nothing was charged."), refused: true }),
        Err(e) if e.is_timeout() => return Err(format!("{name} did not answer in time. It may have been charged: your account there says.").into()),
        Err(e) => return Err(format!("the connection to {name} broke ({}). It may have been charged: your account there says.", e.without_url()).into()),
    };
    let status = r.status();
    let body = r.bytes().await.map_err(|e| format!("{name}'s answer was cut short ({}). It may have been charged: your account there says.", e.without_url()))?;
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(v);
    }
    let e = &v["error"];
    let said = clip(&e["message"].as_str().unwrap_or("no reason given").replace(key, "…"), 300);
    let why = match (status.as_u16(), e["code"].as_str()) {
        (_, Some("moderation_blocked")) => format!("{name} will not make this: its safety rules stopped it. Say it another way."),
        (401, _) => format!("{name} does not take the key: add it again below. ({said})"),
        (429, _) => format!("{name}: too many requests, or no credit left there. ({said})"),
        (n, _) => format!("{name} answered {n}: {said}"),
    };
    Err(Failed { why, refused: status.is_client_error() })
}

/// What was made, what it came to where that is known, and what is missing of it.
struct Came {
    files: Vec<String>,
    cost: Option<f64>,
    missing: String,
}

async fn make(m: &Made, model: &Model, key: &str) -> Result<Came, Failed> {
    let mut given = vec![];
    for g in &m.given {
        let bytes = std::fs::read(folder(&m.id).join(g)).map_err(|e| Failed { why: format!("a picture given with it could not be read ({e})"), refused: true })?;
        let mime = ending(&bytes).map_or("image/png", |e| e.1);
        given.push((mime, STANDARD.encode(bytes)));
    }
    match (model.maker, model.kind) {
        ("openai", _) => openai(m, key, &given).await,
        (_, "video") => google_video(m, key, &given).await,
        _ => google_pictures(m, key, &given).await,
    }
}

fn keep_base64(id: &str, n: usize, data: &str) -> Result<String, String> {
    let bytes = STANDARD.decode(data).map_err(|_| "what came back could not be read")?;
    keep(id, &format!("made-{n}"), &bytes)
}

async fn openai(m: &Made, key: &str, given: &[(&str, String)]) -> Result<Came, Failed> {
    let size = match m.wish.shape.as_str() {
        "3:2" => "1536x1024",
        "2:3" => "1024x1536",
        _ => "1024x1024",
    };
    let mut body = json!({ "model": m.wish.model, "prompt": m.wish.prompt, "size": size, "quality": m.wish.grade, "n": m.wish.count, "output_format": "png" });
    let path = if given.is_empty() {
        "generations"
    } else {
        body["images"] = given.iter().map(|(mime, data)| json!({ "image_url": format!("data:{mime};base64,{data}") })).collect();
        "edits"
    };
    let r = http(Duration::from_secs(600))?.post(format!("{}/v1/images/{path}", base("openai"))).header("content-type", "application/json").body(body.to_string());
    let v = sent(with_key(r, "openai", key), "openai", key).await?;
    let mut files = vec![];
    for (i, d) in v["data"].as_array().into_iter().flatten().enumerate() {
        files.push(keep_base64(&m.id, i + 1, d["b64_json"].as_str().unwrap_or_default())?);
    }
    if files.is_empty() {
        return Err(String::from("OpenAI answered without a picture. It may have been charged: your account there says.").into());
    }
    // its own count, at its list: text in $5, pictures in $8, pictures out $30 for a million
    let u = &v["usage"];
    let n = |v: &Value| v.as_f64().unwrap_or_default();
    let cost = u["output_tokens"].as_f64().map(|out| (n(&u["input_tokens_details"]["text_tokens"]) * 5.0 + n(&u["input_tokens_details"]["image_tokens"]) * 8.0 + out * 30.0) / 1e6);
    let missing = if files.len() < m.wish.count as usize { format!("{} of {} came.", files.len(), m.wish.count) } else { String::new() };
    Ok(Came { files, cost, missing })
}

/// One turn of Google's Interactions API: the content of what the model gave back, and its id.
async fn google(m: &Made, key: &str, given: &[(&str, String)], form: Value, store: bool, most: Duration) -> Result<(Vec<Value>, String), Failed> {
    let mut input = vec![json!({ "type": "text", "text": m.wish.prompt })];
    input.extend(given.iter().map(|(mime, data)| json!({ "type": "image", "mime_type": mime, "data": data })));
    let body = json!({ "model": m.wish.model, "input": input, "response_format": form, "store": store });
    let r = http(most)?.post(format!("{}/v1beta/interactions", base("google"))).header("content-type", "application/json").body(body.to_string());
    let v = sent(with_key(r, "google", key), "google", key).await?;
    let out = v["steps"].as_array().into_iter().flatten().filter(|s| s["type"] == "model_output").flat_map(|s| s["content"].as_array().cloned().unwrap_or_default()).collect();
    Ok((out, v["id"].as_str().unwrap_or_default().to_string()))
}

/// It answered, but with no picture or video: what it said instead.
fn nothing(out: &[Value]) -> Failed {
    let said: Vec<&str> = out.iter().filter_map(|c| c["text"].as_str()).collect();
    let said = if said.is_empty() { "Its safety rules may have stopped it: say it another way.".into() } else { format!("It said: “{}”.", clip(&said.join(" "), 300)) };
    format!("Google made nothing. {said} It may have been charged: your account there says.").into()
}

async fn google_pictures(m: &Made, key: &str, given: &[(&str, String)]) -> Result<Came, Failed> {
    let form = || json!({ "type": "image", "mime_type": "image/png", "aspect_ratio": m.wish.shape, "image_size": m.wish.grade });
    // one a request, all at the same time
    let all = futures_util::future::join_all((0..m.wish.count).map(|_| google(m, key, given, form(), false, Duration::from_secs(600)))).await;
    let (mut files, mut failed) = (vec![], vec![]);
    for r in all {
        let one = r.and_then(|(out, _)| {
            let c = out.iter().rev().find(|c| c["type"] == "image").ok_or_else(|| nothing(&out))?;
            Ok(keep_base64(&m.id, files.len() + 1, c["data"].as_str().unwrap_or_default())?)
        });
        match one {
            Ok(f) => files.push(f),
            Err(f) => failed.push(f),
        }
    }
    // one that may have been charged is told before one that was turned down
    failed.sort_by_key(|f| f.refused);
    let refused = failed.iter().filter(|f| f.refused).count();
    match failed.into_iter().next() {
        Some(f) if files.is_empty() => Err(f),
        None => Ok(Came { files, cost: None, missing: String::new() }),
        // some of them came: those are kept and shown; only what was turned down costs nothing
        Some(f) => {
            let missing = format!("{} of {} came. {}", files.len(), m.wish.count, f.why);
            Ok(Came { files, cost: Some(m.price / f64::from(m.wish.count) * (m.wish.count as usize - refused) as f64), missing })
        }
    }
}

async fn google_video(m: &Made, key: &str, given: &[(&str, String)]) -> Result<Came, Failed> {
    // over 4 MB (above 720p) it comes through Google's storage, else in the answer itself
    let stored = matches!(m.wish.grade.as_str(), "1080p" | "4k");
    let mut form = json!({ "type": "video", "aspect_ratio": m.wish.shape, "resolution": m.wish.grade, "duration": format!("{}s", m.wish.count) });
    if stored {
        form["delivery"] = json!("uri");
    }
    let (out, turn) = google(m, key, given, form, stored, Duration::from_secs(1200)).await?;
    let c = out.iter().rev().find(|c| c["type"] == "video").ok_or_else(|| nothing(&out))?;
    let file = match c["data"].as_str() {
        Some(data) => keep_base64(&m.id, 1, data)?,
        None => {
            let bytes = stored_video(c["uri"].as_str().unwrap_or_default(), key).await.map_err(|e| format!("the video was made and charged, but could not be fetched ({e}). It is in your Google AI Studio logs."))?;
            keep(&m.id, "made-1", &bytes)?
        }
    };
    // Google keeps it for weeks otherwise
    if stored && !turn.is_empty() && turn.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)) {
        let gone = with_key(http(Duration::from_secs(20))?.delete(format!("{}/v1beta/interactions/{turn}", base("google"))), "google", key).send().await;
        if !gone.is_ok_and(|r| r.status().is_success()) {
            eprintln!("media: {}: Google was not told to delete its copy", m.id);
        }
    }
    Ok(Came { files: vec![file], cost: None, missing: String::new() })
}

/// The video kept at Google, once it is ready there. The key goes to Google's own address only,
/// made here from the file's id, never to one an answer names.
async fn stored_video(uri: &str, key: &str) -> Result<Vec<u8>, String> {
    let id: String = uri.rsplit("files/").next().unwrap_or_default().chars().take_while(|c| c.is_ascii_alphanumeric() || "_-".contains(*c)).collect();
    if id.is_empty() || !uri.contains("files/") {
        return Err("its address was not understood".into());
    }
    let at = format!("{}/v1beta/files/{id}", base("google"));
    let http = http(Duration::from_secs(600))?;
    let until = Instant::now() + Duration::from_secs(900);
    let mut slips = 0;
    loop {
        match sent(with_key(http.get(&at), "google", key), "google", key).await {
            Ok(v) if v["state"] == "ACTIVE" => break,
            Ok(v) if v["state"] == "FAILED" => return Err("Google says it failed".into()),
            Ok(_) => {}
            // asking again costs nothing
            Err(e) if slips >= 5 => return Err(e.why),
            Err(_) => slips += 1,
        }
        if Instant::now() > until {
            return Err("it was not ready after 15 minutes".into());
        }
        tokio::time::sleep(Duration::from_secs(if cfg!(feature = "devserve") { 1 } else { 5 })).await;
    }
    let mut r = with_key(http.get(format!("{at}:download?alt=media")), "google", key).send().await.map_err(|e| e.without_url().to_string())?;
    if let (true, Some(to)) = (r.status().is_redirection(), r.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()).map(str::to_string)) {
        if !to.starts_with("https://") {
            return Err("it was sent on to an address that is not https".into());
        }
        r = http.get(to).send().await.map_err(|e| e.without_url().to_string())?;
    }
    if !r.status().is_success() {
        return Err(format!("Google answered {}", r.status().as_u16()));
    }
    r.bytes().await.map(|b| b.to_vec()).map_err(|e| e.without_url().to_string())
}

/// Keep a key once its maker takes it (asking for the list of models is free).
async fn set_key(maker: &str, key: &str) -> Result<(), String> {
    let (id, key) = (key_id(maker)?, key.trim());
    if key.len() < 10 || key.len() > 400 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("that is not a key: it is one long word of letters and digits".into());
    }
    let path = if maker == "openai" { "/v1/models" } else { "/v1beta/models" };
    let r = with_key(http(Duration::from_secs(20))?.get(format!("{}{path}", base(maker))), maker, key).send().await;
    let status = r.map_err(|_| format!("{} could not be reached to check the key: try again", maker_name(maker)))?.status().as_u16();
    // a key limited to pictures may not read the list (403), and is good all the same
    if matches!((maker, status), (_, 401) | ("google", 400)) {
        return Err(format!("{} does not take this key", maker_name(maker)));
    }
    if !(200..300).contains(&status) && status != 403 {
        return Err(format!("{} could not check the key now (it answered {status}): try again", maker_name(maker)));
    }
    keychain::set(id, key)?;
    changed("media");
    crate::server::ai::mcp::tools_changed();
    Ok(())
}

// ---------- the window ----------

fn all() -> Result<Value, String> {
    let made: Vec<Made> = db::with(|c| c.prepare("SELECT * FROM media ORDER BY created_at DESC, rowid DESC LIMIT 200")?.query_map([], row)?.collect())?;
    let has = |maker: &str| key(maker).is_ok();
    Ok(json!({ "models": MODELS, "made": made, "keys": { "openai": has("openai"), "google": has("google") }, "spent": spent()?, "limit": limit(), "pricesRead": PRICES_READ }))
}

pub fn routes() -> Router {
    use routing::{delete, get, post};
    Router::new()
        .route("/", get(|| async { answer(all()) }).post(ask_route).layer(DefaultBodyLimit::max(60 * 1024 * 1024)))
        .route("/key", post(key_route))
        .route("/key/:maker", delete(|At(maker): At<String>| async move { answer(forget_key(&maker)) }))
        .route("/:id", delete(|At(id): At<String>| async move { answer(remove(&id)) }))
        .route("/:id/pay", post(pay_route))
        .route("/:id/show", post(show_route))
        .route("/:id/:file", get(file_route))
}

#[derive(Deserialize)]
struct Asked {
    wish: Wish,
    /// Pictures, in base64.
    #[serde(default)]
    given: Vec<String>,
    /// One made before, to change: its id and file.
    from: Option<(String, String)>,
}
async fn ask_route(Json(a): Json<Asked>) -> Json<Value> {
    let r = tokio::task::spawn_blocking(move || {
        let mut given = a.given.iter().map(|g| STANDARD.decode(g).map_err(|_| "a picture given with it could not be read".to_string())).collect::<Result<Vec<_>, _>>()?;
        if let Some((id, file)) = &a.from {
            let made = std::fs::read(path_of(id, file)?).map_err(|e| e.to_string())?;
            // a large one goes as a JPEG: the makers take no more
            given.insert(0, if made.len() > GIVEN_BYTES { crate::server::ai::files::picture(file, &made, 0)? } else { made });
        }
        ask(a.wish, "picture", &given, &Actor::You)
    });
    answer(r.await.unwrap_or_else(|e| Err(e.to_string())))
}

#[derive(Deserialize)]
struct Yes {
    price: f64,
}
async fn pay_route(At(id): At<String>, Json(y): Json<Yes>) -> Json<Value> {
    answer(pay(&id, y.price))
}

#[derive(Deserialize)]
struct KeyOf {
    maker: String,
    key: String,
}
async fn key_route(Json(k): Json<KeyOf>) -> Json<Value> {
    answer(set_key(&k.maker, &k.key).await)
}
fn forget_key(maker: &str) -> Result<(), String> {
    keychain::forget(&[key_id(maker)?.to_string()]);
    changed("media");
    crate::server::ai::mcp::tools_changed();
    Ok(())
}

/// Gone with its files. What it cost stays counted.
fn remove(id: &str) -> Result<(), String> {
    let m = get(id)?;
    if m.state == "making" {
        return Err("it is being made: wait for it".into());
    }
    db::with(|c| c.execute("DELETE FROM media WHERE id = ?1", [&m.id]))?;
    changed("media");
    match std::fs::remove_dir_all(folder(&m.id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("it is off the list, but its files could not be deleted ({e})")),
        _ => Ok(()),
    }
}

/// A file of one, and only one it names: no other path can be asked for.
fn path_of(id: &str, file: &str) -> Result<PathBuf, String> {
    let m = get(id)?;
    m.files.iter().chain(&m.given).any(|f| f == file).then(|| folder(&m.id).join(file)).ok_or_else(|| "there is no such file".into())
}

async fn show_route(At(id): At<String>) -> Json<Value> {
    let r = async {
        let m = get(&id)?;
        let path = path_of(&id, m.files.first().ok_or("nothing was made")?)?;
        let out = tokio::process::Command::new("/usr/bin/open").arg("-R").arg(&path).output().await.map_err(|e| e.to_string())?;
        out.status.success().then_some(()).ok_or_else(|| "the Mac could not show it".to_string())
    };
    answer(r.await)
}

/// `bytes=a-b` of `len`: a video is only played when it can be asked for in parts.
fn part(range: &str, len: usize) -> Option<(usize, usize)> {
    let (a, b) = range.strip_prefix("bytes=")?.split_once('-')?;
    let last = len.checked_sub(1)?;
    let (from, to) = match (a.parse::<usize>(), b.parse::<usize>()) {
        (Ok(a), Ok(b)) => (a, b.min(last)),
        (Ok(a), _) if b.is_empty() => (a, last),
        (_, Ok(n)) if a.is_empty() && n > 0 => (len.saturating_sub(n), last),
        _ => return None,
    };
    (from <= to).then_some((from, to))
}

async fn file_route(At((id, file)): At<(String, String)>, headers: HeaderMap) -> Response {
    let read = tokio::task::spawn_blocking(move || std::fs::read(path_of(&id, &file)?).map_err(|e| e.to_string())).await;
    let bytes = match read.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(b) => b,
        Err(e) => return (StatusCode::NOT_FOUND, e).into_response(),
    };
    let kind = ending(&bytes).map_or("application/octet-stream", |e| e.1);
    let common = [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "private, max-age=3600"), (header::ACCEPT_RANGES, "bytes")];
    match headers.get(header::RANGE).and_then(|r| r.to_str().ok()).and_then(|r| part(r, bytes.len())) {
        Some((a, b)) => (StatusCode::PARTIAL_CONTENT, common, [(header::CONTENT_RANGE, format!("bytes {a}-{b}/{}", bytes.len()))], bytes[a..=b].to_vec()).into_response(),
        None => (common, bytes).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tasks::tests::fresh;
    use super::*;

    fn wish(model: &str, shape: &str, grade: &str, count: u32) -> Wish {
        Wish { prompt: "a cat".into(), model: model.into(), shape: shape.into(), grade: grade.into(), count }
    }

    #[test]
    fn the_price_is_the_makers_for_what_is_asked() {
        let price = |w: Wish| (w.checked("picture").unwrap().price().unwrap() * 1e5).round() / 1e5;
        assert_eq!(price(wish("gpt-image-2.6-flare", "1:1", "high", 2)), 0.10536);
        assert_eq!(price(wish("gpt-image-2.6-flare", "3:2", "high", 1)), 0.04116);
        assert_eq!(price(wish("gemini-omni-1.2-flash", "9:16", "720p", 10)), 0.7);
        assert_eq!(price(wish("", "", "", 0)), 0.0336, "the usual: the cheapest maker, one picture");
        assert!(wish("gemini-omni-1.2-flash", "1:1", "", 0).checked("video").is_err());
        assert!(wish("", "", "", 5).checked("picture").is_err());
    }

    #[test]
    fn nothing_is_sent_over_the_limit_or_at_another_price() {
        let _g = fresh();
        keychain::set("media-google", "a-stand-in-key").unwrap();
        let m = ask(wish("gemini-omni-1.2-flash", "", "4k", 15), "video", &[], &Actor::You).unwrap();
        assert!(pay(&m.id, 0.7).unwrap_err().contains("the price"));
        rules::set(json!({ LIMIT: 3 }).as_object().unwrap()).unwrap();
        assert!(pay(&m.id, m.price).unwrap_err().contains("limit"));
        assert_eq!((get(&m.id).unwrap().state.as_str(), spent().unwrap()), ("waiting", 0.0));
    }

    #[test]
    fn a_part_of_a_file_is_read_as_asked() {
        assert_eq!(part("bytes=0-1", 10), Some((0, 1)));
        assert_eq!(part("bytes=4-", 10), Some((4, 9)));
        assert_eq!(part("bytes=-3", 10), Some((7, 9)));
        assert_eq!(part("bytes=9-99", 10), Some((9, 9)));
        assert_eq!([part("bytes=10-", 10), part("bytes=5-2", 10), part("lines=1-2", 10), part("bytes=0-", 0)], [None; 4]);
    }
}
