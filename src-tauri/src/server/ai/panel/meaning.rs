//! Notes found by what they mean, not only by their words: "did we lose orders in the load test"
//! finds the lesson titled "numbers that differ: first check both sides count the same thing".
//!
//! A small model (EmbeddingGemma 300M, 4-bit) turns each part of a note, and what is searched
//! for, into a list of numbers that lie close when the meanings do. It runs on this Mac: no note
//! leaves it. The user turns it on, which downloads the model once; off, nothing here runs.
//!
//! The numbers are kept in a file of their own, `conduit-meaning.db`: they are made from the
//! notes and can be made again, so they stay out of the store, its backups and its schema.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::notes::{self, Filter, Note};
use super::sources::{self, Leaf};
use super::{changed, rules};

/// Goes into every part's fingerprint: change it when the model or the way a note is cut changes,
/// and every note is read again.
const VERSION: &str = "embeddinggemma-300m-q4/1";
const SETTING: &str = "notes.meaning";
/// The model leaves the memory after this long unused (it takes about 0.5 GB).
const IDLE: Duration = Duration::from_secs(120);
/// A part of a note is about this many characters: small enough that one subject fills it.
const PART: usize = 900;
/// How much finding the words themselves counts beside the meaning, and the least closeness worth
/// showing. Both measured on 84 questions asked of 122 real notes.
const WORDS_WEIGHT: f32 = 6.0;
const LEAST: f32 = 0.30;

/// The model's files, each with its size and SHA-256: what is run is exactly what was tested.
const SOURCE: &str = "https://huggingface.co/onnx-community/embeddinggemma-300m-ONNX/resolve/5090578d9565bb06545b4552f76e6bc2c93e4a66/";
const FILES: &[(&str, &str, u64, &str)] = &[
    ("onnx/model_q4.onnx", "model_q4.onnx", 519_322, "ad1dfee81a70f7944b9b9d1cc6e48075b832881cf33fab2f2b248be78f3f0043"),
    ("onnx/model_q4.onnx_data", "model_q4.onnx_data", 196_725_760, "599962c3143b040de2dd05e5975be3e9091dd067cacc6a8f7186e3203bab9e02"),
    ("tokenizer.json", "tokenizer.json", 20_323_312, "4dda02faaf32bc91031dc8c88457ac272b00c1016cc679757d1c441b248b9c47"),
];

/// Whether this Mac can run the model.
pub const SUPPORTED: bool = cfg!(any(test, all(target_os = "macos", target_arch = "aarch64")));

fn model_dir() -> PathBuf {
    crate::server::settings::data_dir().join("models").join("embeddinggemma-300m-q4")
}

// ---------- the model ----------

#[cfg(all(not(test), target_os = "macos", target_arch = "aarch64"))]
mod model {
    use ort::{environment::Environment, session::Session, value::Tensor};
    use tokenizers::{EncodeOptions, Tokenizer};

    pub struct Model {
        session: Session,
        tokenizer: Tokenizer,
    }

    /// One for the whole process, as ONNX Runtime wants.
    fn environment() -> Result<Environment, String> {
        static ENV: once_cell::sync::OnceCell<Environment> = once_cell::sync::OnceCell::new();
        ENV.get_or_try_init(|| ort::init().with_telemetry(false).build().map_err(|e| e.to_string()))
            .cloned()
    }

    impl Model {
        pub fn open(dir: &std::path::Path) -> Result<Self, String> {
            // half the cores: the Mac stays free for the user while many notes are read
            let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(1));
            let tokenizer = tokenizers::from_file(dir.join("tokenizer.json")).map_err(|e| e.to_string())?;
            let session = Session::builder(&environment()?)
                .map_err(|e| e.to_string())?
                .with_intra_threads(threads)
                .map_err(|e| e.to_string())?
                .commit_from_file(dir.join("model_q4.onnx"))
                .map_err(|e| e.to_string())?;
            Ok(Self { session, tokenizer })
        }

        pub fn read(&mut self, text: &str) -> Result<Vec<f32>, String> {
            let e = self
                .tokenizer
                .encode(vec![text], &EncodeOptions::default())
                .wait()
                .map_err(|e| e.to_string())?;
            // 2,048 tokens is all the model takes; a part is far shorter
            let ids: Vec<i64> = e[0].ids().iter().take(2048).map(|&x| x as i64).collect();
            let shape = [1usize, ids.len()];
            let mask = vec![1i64; ids.len()];
            let out = self
                .session
                .run(ort::inputs![
                    "input_ids" => Tensor::from_array((shape, ids)).map_err(|e| e.to_string())?,
                    "attention_mask" => Tensor::from_array((shape, mask)).map_err(|e| e.to_string())?,
                ])
                .map_err(|e| e.to_string())?;
            let (_, v) = out["sentence_embedding"].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
            Ok(v.to_vec())
        }
    }
}

/// Tests: words that mean the same count as the same, everything else by its words.
#[cfg(test)]
mod model {
    pub struct Model;
    const SAME: &[&[&str]] = &[&["lost", "missing", "vanished"], &["car", "vehicle", "automobile"]];
    impl Model {
        pub fn open(_: &std::path::Path) -> Result<Self, String> {
            Ok(Self)
        }
        pub fn read(&mut self, text: &str) -> Result<Vec<f32>, String> {
            let mut v = vec![0f32; 512];
            for w in text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2) {
                let at = match SAME.iter().position(|s| s.contains(&w)) {
                    Some(i) => i,
                    None => 8 + w.bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % 504,
                };
                v[at] += if at < 8 { 4.0 } else { 0.2 };
            }
            v[511] += 0.01;
            Ok(v)
        }
    }
}

#[cfg(all(not(test), not(all(target_os = "macos", target_arch = "aarch64"))))]
mod model {
    pub struct Model;
    impl Model {
        pub fn open(_: &std::path::Path) -> Result<Self, String> {
            Err("search by meaning needs a Mac with Apple Silicon".into())
        }
        pub fn read(&mut self, _: &str) -> Result<Vec<f32>, String> {
            Err("search by meaning needs a Mac with Apple Silicon".into())
        }
    }
}

struct Loaded {
    model: model::Model,
    used: Instant,
}
static MODEL: Lazy<Mutex<Option<Loaded>>> = Lazy::new(|| Mutex::new(None));

/// `text` as numbers, of length 1. Loads the model when it is not in memory (some seconds).
fn read(text: &str) -> Result<Vec<f32>, String> {
    let mut m = MODEL.lock().unwrap_or_else(|e| e.into_inner());
    if m.is_none() {
        *m = Some(Loaded { model: model::Model::open(&model_dir())?, used: Instant::now() });
        std::thread::spawn(let_go_when_idle);
    }
    let l = m.as_mut().expect("loaded above");
    let v = l.model.read(text);
    l.used = Instant::now();
    let mut v = v?;
    let len = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !len.is_finite() || len == 0.0 {
        return Err("the model gave no answer for a text".into());
    }
    v.iter_mut().for_each(|x| *x /= len);
    Ok(v)
}

fn let_go_when_idle() {
    loop {
        std::thread::sleep(Duration::from_secs(10));
        let mut m = MODEL.lock().unwrap_or_else(|e| e.into_inner());
        match m.as_ref() {
            Some(l) if l.used.elapsed() < IDLE => {}
            Some(_) => {
                *m = None;
                return;
            }
            None => return,
        }
    }
}

// ---------- the notes, in parts ----------

/// A note in parts, each read on its own: its title with how it begins (what most questions are
/// about), then its text cut at headings and paragraphs, each part under the title.
fn parts(n: &Note) -> Vec<String> {
    cut(&whole(n))
}

/// A note's text: a question's answer first.
fn whole(n: &Note) -> String {
    [n.answer.trim(), n.body.trim()].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n")
}

fn cut(whole: &str) -> Vec<String> {
    let mut out = vec![super::clip(whole, 300)];
    if whole.chars().count() > 300 {
        let mut part = String::new();
        let mut size = 0;
        for line in whole.lines() {
            let n = line.chars().count();
            let heading = line.starts_with('#');
            if size > 0 && (size + n > PART || (heading && size > PART / 3)) {
                out.push(std::mem::take(&mut part));
                size = 0;
            }
            // one line longer than a part (a table's row, text with no breaks): cut it
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(PART).filter(|p| !p.is_empty()) {
                if size > 0 && size + piece.len() > PART {
                    out.push(std::mem::take(&mut part));
                    size = 0;
                }
                part.extend(piece);
                part.push('\n');
                size += piece.len();
            }
        }
        if !part.trim().is_empty() {
            out.push(part);
        }
    }
    out
}

fn fingerprint(n: &Note) -> String {
    made_of(&[&n.title, &n.body, &n.answer])
}

fn made_of(texts: &[&str]) -> String {
    let mut h = Sha256::new();
    for t in [VERSION].iter().chain(texts) {
        h.update((t.len() as u64).to_le_bytes());
        h.update(t.as_bytes());
    }
    hex::encode(h.finalize())
}

// ---------- what is kept ----------

struct Kept {
    path: PathBuf,
    conn: Connection,
    /// by note: the fingerprint it was made from, and each part's numbers
    notes: HashMap<String, (String, Vec<Vec<f32>>)>,
}
static KEPT: Lazy<Mutex<Option<Kept>>> = Lazy::new(|| Mutex::new(None));

fn with_kept<T>(f: impl FnOnce(&mut Kept) -> rusqlite::Result<T>) -> Result<T, String> {
    let path = kept_path();
    let mut k = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if k.as_ref().is_none_or(|k| k.path != path) {
        *k = Some(open_kept(&path).or_else(|_| {
            // damaged: it holds nothing that cannot be made again
            for s in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{s}", path.display()));
            }
            open_kept(&path)
        }).map_err(|e| format!("{} could not be opened ({e})", path.display()))?);
    }
    f(k.as_mut().expect("opened above")).map_err(|e| e.to_string())
}

fn kept_path() -> PathBuf {
    super::db::beside("conduit-meaning.db")
}

fn open_kept(path: &std::path::Path) -> rusqlite::Result<Kept> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS parts (note TEXT NOT NULL, part INTEGER NOT NULL, made_from TEXT NOT NULL, numbers BLOB NOT NULL, PRIMARY KEY (note, part)) WITHOUT ROWID;",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::set_permissions(format!("{}{s}", path.display()), std::fs::Permissions::from_mode(0o600));
        }
    }
    let mut notes: HashMap<String, (String, Vec<Vec<f32>>)> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT note, made_from, numbers FROM parts ORDER BY note, part")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let b: Vec<u8> = r.get(2)?;
            let v = b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            notes.entry(r.get(0)?).or_insert_with(|| (String::new(), vec![])).1.push(v);
            let id: String = r.get(0)?;
            notes.get_mut(&id).expect("added above").0 = r.get(1)?;
        }
    }
    Ok(Kept { path: path.to_path_buf(), conn, notes })
}

/// What a sheet's rows are about: their words, each once, without the numbers.
fn names(rows: &str) -> String {
    let mut out: Vec<&str> = vec![];
    for w in rows.split([' ', '\n', '|', ',', ':']).filter(|w| w.chars().any(char::is_alphabetic)) {
        if !out.contains(&w) {
            out.push(w);
        }
    }
    super::clip(&out.join(" "), 400)
}

/// A note, or a file's page, as it is read: what it is kept under, what it was made from, its
/// title and its parts.
struct Due {
    id: String,
    print: String,
    title: String,
    parts: Vec<String>,
}

/// Read the notes and pages that are new or changed since they were last read, and forget those deleted.
/// One at a time, so a search in between waits for one part, not for them all.
fn refresh() -> Result<(), String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut all: Vec<Due> = every_note(&Filter::default())?.iter().map(|n| Due { id: n.id.clone(), print: fingerprint(n), title: n.title.clone(), parts: parts(n) }).collect();
    all.extend(sources::leaves(false)?.iter().map(|l| Due { id: l.short(), print: made_of(&[&l.name, &l.label, &l.text]), title: format!("{}, {}", l.name, l.label), parts: if l.rows { vec![names(&l.text)] } else { cut(&l.text) } }));
    let ids: std::collections::HashSet<&str> = all.iter().map(|n| n.id.as_str()).collect();
    let made: HashMap<String, String> = with_kept(|k| {
        let gone: Vec<String> = k.notes.keys().filter(|i| !ids.contains(i.as_str())).cloned().collect();
        for g in gone {
            k.conn.execute("DELETE FROM parts WHERE note = ?1", [&g])?;
            k.notes.remove(&g);
        }
        Ok(k.notes.iter().map(|(i, (f, _))| (i.clone(), f.clone())).collect())
    })?;
    let due: Vec<&Due> = all.iter().filter(|n| made.get(&n.id) != Some(&n.print)).collect();
    TO_READ.store(due.len() as u64, Ordering::Relaxed);
    READ.store(0, Ordering::Relaxed);
    let mut told = Instant::now();
    if due.len() > 1 {
        changed("meaning");
    }
    for n in &due {
        if !on() {
            break;
        }
        let v = n
            .parts
            .iter()
            .map(|p| read(&format!("title: none | text: {}\n{p}", n.title)))
            .collect::<Result<Vec<_>, _>>()?;
        let made_from = n.print.clone();
        with_kept(|k| {
            let tx = k.conn.transaction()?;
            tx.execute("DELETE FROM parts WHERE note = ?1", [&n.id])?;
            for (i, x) in v.iter().enumerate() {
                let b: Vec<u8> = x.iter().flat_map(|f| f.to_le_bytes()).collect();
                tx.execute("INSERT INTO parts (note, part, made_from, numbers) VALUES (?1, ?2, ?3, ?4)", params![n.id, i as i64, made_from, b])?;
            }
            tx.commit()?;
            k.notes.insert(n.id.clone(), (made_from, v));
            Ok(())
        })?;
        READ.fetch_add(1, Ordering::Relaxed);
        if told.elapsed() > Duration::from_millis(500) {
            told = Instant::now();
            changed("meaning");
        }
    }
    TO_READ.store(0, Ordering::Relaxed);
    if !due.is_empty() {
        changed("meaning");
    }
    Ok(())
}

fn every_note(f: &Filter) -> Result<Vec<Note>, String> {
    notes::list(&Filter { q: String::new(), sort: String::new(), limit: Some(5000), kind: f.kind.clone(), status: f.status.clone(), topic: f.topic.clone(), for_assistant: f.for_assistant })
}

// ---------- the search ----------

/// A note close in meaning to what was searched for.
#[derive(Debug, Clone, Serialize)]
pub struct Near {
    #[serde(flatten)]
    pub note: Note,
    /// the part of it that is closest, in a line or two
    pub passage: String,
    /// how close, 0 to 1
    pub closeness: f32,
    /// its closest parts, by their place in [`parts`], the closest first
    #[serde(skip)]
    best: Vec<usize>,
}
/// How many of a long note's parts one search brings.
const BEST: usize = 3;
/// A note up to this many characters is given whole.
const WHOLE: usize = 3000;

/// The words of a text for counting: Latin words and numbers, and each pair of neighbouring CJK
/// characters (Chinese has no spaces, and a single character says little).
fn terms(s: &str) -> Vec<String> {
    let mut out = vec![];
    let (mut word, mut cjk) = (String::new(), Vec::<char>::new());
    let mut flush = |word: &mut String, cjk: &mut Vec<char>| {
        if !word.is_empty() {
            out.push(std::mem::take(word));
        }
        match cjk.len() {
            0 => {}
            1 => out.push(cjk[0].to_string()),
            _ => out.extend(cjk.windows(2).map(|w| w.iter().collect())),
        }
        cjk.clear();
    };
    for c in s.chars().flat_map(char::to_lowercase) {
        if super::alike::is_cjk(c) {
            if !word.is_empty() {
                flush(&mut word, &mut cjk);
            }
            cjk.push(c);
        } else if c.is_alphanumeric() || c == '_' {
            if !cjk.is_empty() {
                flush(&mut word, &mut cjk);
            }
            word.push(c);
        } else {
            flush(&mut word, &mut cjk);
        }
    }
    flush(&mut word, &mut cjk);
    out
}

/// How much of `q`'s words each text holds, rare words counting more (BM25), 0 to 1.
fn by_words<T: AsRef<str>>(q: &str, texts: &[T]) -> Vec<f32> {
    let want: std::collections::BTreeSet<String> = terms(q).into_iter().collect();
    let docs: Vec<(HashMap<String, f32>, f32)> = texts
        .iter()
        .map(|t| {
            let all = terms(t.as_ref());
            let mut n = HashMap::new();
            for w in &all {
                if want.contains(w) {
                    *n.entry(w.clone()).or_insert(0.0) += 1.0;
                }
            }
            (n, all.len() as f32)
        })
        .collect();
    let count = docs.len() as f32;
    let average = (docs.iter().map(|d| d.1).sum::<f32>() / count.max(1.0)).max(1.0);
    let worth: HashMap<&String, f32> = want
        .iter()
        .map(|w| {
            let with = docs.iter().filter(|d| d.0.contains_key(w)).count() as f32;
            (w, (1.0 + (count - with + 0.5) / (with + 0.5)).ln())
        })
        .collect();
    let most = worth.values().sum::<f32>() * 2.2;
    docs.iter()
        .map(|(n, len)| {
            let s: f32 = n.iter().map(|(w, f)| worth[w] * f * 2.2 / (f + 1.2 * (0.25 + 0.75 * len / average))).sum();
            if most > 0.0 { s / most } else { 0.0 }
        })
        .collect()
}

/// A part as a line to read: its headings' marks and its line breaks left out.
fn plain(part: &str) -> String {
    part.lines().map(|l| l.trim_start_matches('#').trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The notes closest in meaning to `f.q`, of those the filter lets through, best first. Empty
/// when search by meaning is off, or nothing is close: better none than a wrong one.
pub fn near(f: &Filter, most: usize) -> Result<Vec<Near>, String> {
    let q = f.q.trim();
    if q.is_empty() || !on() || !have_model() {
        return Ok(vec![]);
    }
    let all = every_note(f)?;
    let texts: Vec<(&str, String)> = all.iter().map(|n| (n.id.as_str(), format!("{}\n{}\n{}", n.title, n.answer, n.body))).collect();
    Ok(closest(q, &texts, most, 1.1)?
        .into_iter()
        .map(|(i, best, c)| {
            let n = all[i].clone();
            let passage = parts(&n).get(best[0]).map(|p| super::clip(&plain(p), 200)).unwrap_or_default();
            Near { note: n, passage, closeness: (c * 100.0).round() / 100.0, best }
        })
        .collect())
}

/// Of these (each what it is kept under, and its text), the `most` closest in meaning to `q`,
/// best first: its place among them, its closest parts, how close. One that holds at least
/// `enough` of the words asked for (0 to 1) is found whatever its meaning.
fn closest(q: &str, all: &[(&str, String)], most: usize, enough: f32) -> Result<Vec<(usize, Vec<usize>, f32)>, String> {
    // a very long text searched for: its beginning says what it is about
    let asked = read(&format!("task: search result | query: {}", super::clip(q, 2000)))?;
    let words = by_words(q, &all.iter().map(|x| x.1.as_str()).collect::<Vec<_>>());
    let mut found: Vec<(usize, Vec<usize>, f32)> = with_kept(|k| {
        Ok(all
            .iter()
            .enumerate()
            .filter_map(|(i, (id, _))| {
                let (_, v) = k.notes.get(*id)?;
                let mut by: Vec<(usize, f32)> = v
                    .iter()
                    .enumerate()
                    .map(|(p, x)| (p, x.iter().zip(&asked).map(|(a, b)| a * b).sum::<f32>()))
                    .collect();
                by.sort_by(|a, b| b.1.total_cmp(&a.1));
                let c = by.first()?.1;
                Some((i, by.iter().take(BEST).map(|x| x.0).collect(), c))
            })
            .collect())
    })?;
    let n = found.len().max(1) as f32;
    let mean = found.iter().map(|x| x.2).sum::<f32>() / n;
    let spread = (found.iter().map(|x| (x.2 - mean).powi(2)).sum::<f32>() / n).sqrt().max(0.01);
    let score = |x: &(usize, Vec<usize>, f32)| (x.2 - mean) / spread + WORDS_WEIGHT * words[x.0];
    found.retain(|x| x.2 >= LEAST || words[x.0] >= enough);
    found.sort_by(|a, b| score(b).total_cmp(&score(a)));
    found.truncate(most);
    Ok(found)
}

/// The files' pages closest to what several searches ask, at most `most`, the best first; by
/// their words where search by meaning is off or has not read them yet. The first search counts
/// double.
pub fn pages(searches: &[String], most: usize) -> Result<Vec<Leaf>, String> {
    pages_among(sources::leaves(true)?, searches, most)
}

/// [`pages`], of these.
pub fn pages_among(all: Vec<Leaf>, searches: &[String], most: usize) -> Result<Vec<Leaf>, String> {
    if all.is_empty() {
        return Ok(vec![]);
    }
    let ids: Vec<String> = all.iter().map(Leaf::short).collect();
    let texts: Vec<(&str, String)> = all.iter().zip(&ids).map(|(l, id)| (id.as_str(), format!("{}\n{}\n{}", l.name, l.label, l.text))).collect();
    let mut score = vec![0f32; all.len()];
    for (i, q) in searches.iter().enumerate() {
        let near: Vec<usize> = if on() && have_model() { closest(q, &texts, most, 0.4)?.into_iter().map(|x| x.0).collect() } else { vec![] };
        // by their words: those not read by meaning yet, or all when none was close
        let read = if near.is_empty() { vec![false; all.len()] } else { with_kept(|k| Ok(texts.iter().map(|(id, _)| k.notes.contains_key(*id)).collect()))? };
        let words = by_words(q, &texts.iter().map(|x| x.1.as_str()).collect::<Vec<_>>());
        let mut rest: Vec<usize> = (0..all.len()).filter(|i| !read[*i] && words[*i] > 0.0).collect();
        rest.sort_by(|a, b| words[*b].total_cmp(&words[*a]));
        // two lists of equal weight: neither can push the other out
        for (place, x) in near.into_iter().enumerate().chain(rest.into_iter().take(most).enumerate()) {
            score[x] += (if i == 0 { 2.0 } else { 1.0 }) / (place as f32 + 3.0);
        }
    }
    let mut by: Vec<usize> = (0..all.len()).filter(|i| score[*i] > 0.0).collect();
    by.sort_by(|a, b| score[*b].total_cmp(&score[*a]));
    Ok(by.into_iter().take(most).map(|i| all[i].clone()).collect())
}

/// The notes that share words with `q`, the most first: what there is while search by meaning is
/// off or not ready.
fn near_in_words(q: &str, f: &Filter, most: usize) -> Result<Vec<Near>, String> {
    let all = every_note(f)?;
    let score = by_words(q, &all.iter().map(|n| format!("{}\n{}\n{}", n.title, n.answer, n.body)).collect::<Vec<_>>());
    let most_first = |s: &[f32]| {
        let mut by: Vec<usize> = (0..s.len()).filter(|i| s[*i] > 0.0).collect();
        by.sort_by(|a, b| s[*b].total_cmp(&s[*a]));
        by
    };
    Ok(most_first(&score)
        .into_iter()
        .take(most)
        .map(|i| {
            let mut best = most_first(&by_words(q, &parts(&all[i])));
            best.truncate(BEST);
            Near { note: all[i].clone(), passage: String::new(), closeness: 0.0, best }
        })
        .collect())
}

/// What several searches find together, at most `most` notes, each with its text: whole when it
/// is short, else how it begins and the parts closest to what was searched for. The first search
/// (the question as asked) counts double.
pub fn gather(searches: &[String], f: &Filter, most: usize) -> Result<Vec<(Note, String)>, String> {
    let mut found: Vec<(Near, f32)> = vec![];
    for (i, q) in searches.iter().enumerate() {
        let f = Filter { q: q.clone(), kind: f.kind.clone(), status: f.status.clone(), topic: f.topic.clone(), for_assistant: f.for_assistant, ..Default::default() };
        let mut hits = near(&f, most)?;
        if hits.is_empty() {
            hits = near_in_words(q, &f, most)?;
        }
        for (place, n) in hits.into_iter().enumerate() {
            let s = (if i == 0 { 2.0 } else { 1.0 }) / (place as f32 + 3.0);
            match found.iter_mut().find(|(had, _)| had.note.id == n.note.id) {
                Some((had, score)) => {
                    *score += s;
                    had.best.extend(n.best);
                }
                None => found.push((n, s)),
            }
        }
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    Ok(found
        .into_iter()
        .take(most)
        .map(|(n, _)| {
            let whole = whole(&n.note);
            if whole.chars().count() <= WHOLE {
                return (n.note, whole);
            }
            let all = parts(&n.note);
            let mut take = vec![0];
            for b in n.best {
                if !take.contains(&b) && take.len() <= BEST {
                    take.push(b);
                }
            }
            take.sort_unstable();
            let text = take.iter().filter_map(|p| all.get(*p)).map(|p| p.trim()).collect::<Vec<_>>().join("\n[…]\n");
            (n.note, text)
        })
        .collect())
}

// ---------- how the notes lie to each other ----------

/// At least this close, two notes are joined on the map, or named beside each other.
const JOINED: f32 = 0.50;
/// Two notes may say the same thing when each is the other's closest, at least this close, and
/// closer by [`APART`] than any third note is to either. Closeness alone does not tell: a series
/// written to one pattern lies closer together than two notes of the same fact.
const SAME: f32 = 0.65;
const APART: f32 = 0.05;
/// The map's most notes, the newest: each is held against every other.
const MAP: usize = 1000;

/// Each of these notes that was read, with one list of numbers for the whole of it.
fn whole_notes(all: Vec<Note>) -> Result<Vec<(Note, Vec<f32>)>, String> {
    with_kept(|k| {
        Ok(all
            .into_iter()
            .filter_map(|n| {
                let (_, v) = k.notes.get(&n.id)?;
                let mut sum = vec![0f32; v.first()?.len()];
                v.iter().for_each(|p| sum.iter_mut().zip(p).for_each(|(s, x)| *s += x));
                let size = sum.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                sum.iter_mut().for_each(|x| *x /= size);
                Some((n, sum))
            })
            .collect())
    })
}

fn close(a: &[f32], b: &[f32]) -> f32 {
    (a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>() * 100.0).round() / 100.0
}

/// For each note, the others at least [`JOINED`] close, the closest first.
fn neighbours(all: &[(Note, Vec<f32>)]) -> Vec<Vec<(usize, f32)>> {
    let mut out = vec![vec![]; all.len()];
    for i in 0..all.len() {
        for j in i + 1..all.len() {
            let c = close(&all[i].1, &all[j].1);
            if c >= JOINED {
                out[i].push((j, c));
                out[j].push((i, c));
            }
        }
    }
    out.iter_mut().for_each(|by: &mut Vec<(usize, f32)>| by.sort_by(|a, b| b.1.total_cmp(&a.1)));
    out
}

/// The note that may say the same thing as `i` (see [`SAME`]).
fn twin(i: usize, near: &[Vec<(usize, f32)>]) -> Option<usize> {
    let (j, c) = *near[i].first()?;
    let third = |k: usize| near[k].get(1).map_or(0.0, |x| x.1);
    (c >= SAME && near[j].first()?.0 == i && c - third(i).max(third(j)) >= APART - 1e-4).then_some(j)
}

fn mapped() -> Result<Vec<(Note, Vec<f32>)>, String> {
    let mut all = if on() { every_note(&Filter::default())? } else { vec![] };
    all.truncate(MAP);
    whole_notes(all)
}

/// The notes closest to one, the closest first; `same` marks one that may say the same thing.
pub fn related(id: &str) -> Result<Vec<Value>, String> {
    let all = mapped()?;
    let Some(i) = all.iter().position(|(n, _)| n.id == id) else { return Ok(vec![]) };
    let near = neighbours(&all);
    let same = twin(i, &near);
    let line = |j: usize| {
        let n = &all[j].0;
        json!({ "id": n.id, "ref": n.short, "title": n.title, "kind": n.kind, "topic": n.topic, "same": same == Some(j) })
    };
    Ok(near[i].iter().take(5).map(|x| line(x.0)).collect())
}

/// Every note with its closest three, for a map; the pairs that may say the same thing; and the
/// notes whose closest five are nearly all of one other topic.
pub fn map() -> Result<Value, String> {
    let all = mapped()?;
    let near = neighbours(&all);
    let (mut links, mut same, mut elsewhere) = (vec![], vec![], vec![]);
    for (i, (n, _)) in all.iter().enumerate() {
        links.extend(near[i].iter().take(3).map(|(j, _)| (i.min(*j), i.max(*j))));
        same.extend(twin(i, &near).filter(|j| *j > i).map(|j| (i, j)));
        let topics: Vec<&str> = near[i].iter().take(5).filter_map(|(j, _)| all[*j].0.topic.as_deref()).collect();
        let most = topics.iter().find(|t| topics.iter().filter(|x| x == t).count() >= 4);
        elsewhere.extend(most.filter(|t| n.topic.as_deref() != Some(**t)).map(|t| (i, t.to_string())));
    }
    links.sort_unstable();
    links.dedup();
    Ok(json!({
        "notes": all.iter().map(|(n, _)| json!({ "id": n.id, "ref": n.short, "title": n.title, "kind": n.kind, "topic": n.topic })).collect::<Vec<_>>(),
        "links": links, "same": same, "elsewhere": elsewhere,
    }))
}

// ---------- on and off ----------

static BUSY: AtomicBool = AtomicBool::new(false);
static GOT: AtomicU64 = AtomicU64::new(0);
static TO_READ: AtomicU64 = AtomicU64::new(0);
static READ: AtomicU64 = AtomicU64::new(0);
static ERROR: Mutex<String> = Mutex::new(String::new());

pub fn on() -> bool {
    SUPPORTED && rules::value(SETTING) == Value::Bool(true)
}

/// Every file there and of its size (each was checked whole when it was downloaded).
fn have_model() -> bool {
    cfg!(test) || FILES.iter().all(|(_, name, size, _)| std::fs::metadata(model_dir().join(name)).is_ok_and(|m| m.len() == *size))
}

fn model_size() -> u64 {
    FILES.iter().map(|f| f.2).sum()
}

/// How it stands, for the window.
pub fn state() -> Value {
    let error = ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (to_read, read) = (TO_READ.load(Ordering::Relaxed), READ.load(Ordering::Relaxed));
    let state = match () {
        _ if !on() => "off",
        _ if !error.is_empty() => "error",
        _ if !have_model() => "downloading",
        _ if to_read > 0 => "reading",
        _ => "ready",
    };
    json!({
        "supported": SUPPORTED, "state": state, "error": error,
        "size": model_size(), "got": GOT.load(Ordering::Relaxed),
        "toRead": to_read, "read": read,
    })
}

/// Turn it on (downloading the model when it is not there) or off (the model and the numbers go).
pub fn set(want: bool) -> Result<Value, String> {
    if want && !SUPPORTED {
        return Err("search by meaning needs a Mac with Apple Silicon".into());
    }
    rules::set(json!({ SETTING: want }).as_object().expect("an object"))?;
    ERROR.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if want {
        catch_up();
    } else {
        *MODEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        with_kept(|k| {
            k.conn.execute("DELETE FROM parts", [])?;
            k.notes.clear();
            Ok(())
        })?;
        let _ = std::fs::remove_dir_all(model_dir());
    }
    changed("meaning");
    Ok(state())
}

/// Bring everything up to date in the background: the model there, every note read. Called at
/// start, when it is turned on, and after notes change; one run at a time.
pub fn catch_up() {
    if !on() || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let work = async {
        let r = match have_model() {
            true => Ok(()),
            false => download().await,
        };
        let r = match r {
            Ok(()) => tokio::task::spawn_blocking(refresh).await.unwrap_or_else(|e| Err(e.to_string())),
            e => e,
        };
        *ERROR.lock().unwrap_or_else(|e| e.into_inner()) = match r {
            Err(e) if on() => {
                eprintln!("ai panel: search by meaning is not up to date ({e})");
                e
            }
            _ => String::new(),
        };
        BUSY.store(false, Ordering::SeqCst);
        changed("meaning");
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) => {
            h.spawn(work);
        }
        Err(_) => BUSY.store(false, Ordering::SeqCst),
    }
}

/// Follow the notes: read what changed, a moment after the last change.
pub async fn follow() {
    let mut changes = super::changes();
    catch_up();
    loop {
        match changes.recv().await {
            Ok("notes" | "sources" | "all") | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Ok(_) => continue,
            Err(_) => return,
        }
        // several at once (an import, a session writing its notes) are read together
        while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(2), changes.recv()).await {}
        // a run under way may have passed the note that changed: go after it ends
        while BUSY.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        catch_up();
    }
}

async fn download() -> Result<(), String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let dir = model_dir();
    tokio::fs::create_dir_all(&dir).await.map_err(|e| format!("{} could not be made ({e})", dir.display()))?;
    GOT.store(0, Ordering::Relaxed);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())?;
    let mut told = Instant::now();
    for (from, name, size, sum) in FILES {
        let whole = dir.join(name);
        if std::fs::metadata(&whole).is_ok_and(|m| m.len() == *size) {
            GOT.fetch_add(*size, Ordering::Relaxed);
            continue;
        }
        let part = dir.join(format!("{name}.part"));
        let failed = |e: String| format!("the model could not be downloaded ({e})");
        let r = http.get(format!("{SOURCE}{from}")).send().await.and_then(|r| r.error_for_status()).map_err(|e| failed(e.to_string()))?;
        let mut file = tokio::fs::File::create(&part).await.map_err(|e| failed(e.to_string()))?;
        let (mut sha, mut got) = (Sha256::new(), 0u64);
        let mut body = r.bytes_stream();
        while let Some(b) = body.next().await {
            let b = b.map_err(|e| failed(e.to_string()))?;
            got += b.len() as u64;
            if !on() || got > *size {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err(failed(if got > *size { "it is not the file expected" } else { "it was turned off" }.into()));
            }
            sha.update(&b);
            file.write_all(&b).await.map_err(|e| failed(e.to_string()))?;
            GOT.fetch_add(b.len() as u64, Ordering::Relaxed);
            if told.elapsed() > Duration::from_millis(500) {
                told = Instant::now();
                changed("meaning");
            }
        }
        file.sync_all().await.map_err(|e| failed(e.to_string()))?;
        drop(file);
        if got != *size || hex::encode(sha.finalize()) != *sum {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(failed("it did not arrive whole".into()));
        }
        tokio::fs::rename(&part, &whole).await.map_err(|e| failed(e.to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::notes::{create, delete, Change};
    use super::super::tasks::tests::fresh;
    use super::super::Actor;
    use super::*;

    fn note(v: Value) -> Note {
        create(&serde_json::from_value::<Change>(v).unwrap(), &Actor::You).unwrap().done().unwrap()
    }
    fn turn_on() {
        rules::set(json!({ SETTING: true }).as_object().unwrap()).unwrap();
    }
    fn ask(q: &str) -> Vec<String> {
        near(&Filter { q: q.into(), ..Default::default() }, 8).unwrap().into_iter().map(|n| n.note.title).collect()
    }

    #[test]
    fn a_note_is_found_by_what_it_means_without_the_words_searched_for() {
        // Arrange
        let _g = fresh();
        note(json!({ "title": "Orders vanished during the load test", "body": "Both sides counted differently." }));
        note(json!({ "title": "Colour palette", "body": "Blue on white." }));
        turn_on();
        refresh().unwrap();
        // Act
        let found = ask("lost");
        assert_eq!(plain("## What happened\n\nIt broke"), "What happened It broke");
        // Assert: by meaning first; by its words, as the list searches, there is nothing
        assert_eq!(found.first().map(String::as_str), Some("Orders vanished during the load test"));
        assert!(notes::list(&Filter { q: "lost".into(), ..Default::default() }).unwrap().is_empty());
    }

    #[test]
    fn the_rows_of_a_sheet_are_known_by_their_names_not_their_numbers() {
        assert_eq!(names("Country Name: Malawi, 1990: 9,6\nCountry Name: Malaysia, 2020: 33889558"), "Country Name Malawi Malaysia");
    }

    #[test]
    fn a_note_changed_is_read_again_and_one_deleted_is_never_found() {
        let _g = fresh();
        let n = note(json!({ "title": "Garage rules", "body": "Park the vehicle inside." }));
        turn_on();
        refresh().unwrap();
        assert_eq!(ask("automobile"), ["Garage rules"]);
        // changed: its old meaning is gone once it is read again
        notes::update(&n.id, &serde_json::from_value(json!({ "title": "Kitchen", "body": "Wash the cups." })).unwrap(), &Actor::You).unwrap();
        refresh().unwrap();
        assert!(ask("automobile").is_empty());
        // deleted: not found even before the numbers are tidied, and tidied after
        delete(&n.id).unwrap();
        assert!(ask("kitchen cups").is_empty());
        refresh().unwrap();
        assert_eq!(with_kept(|k| k.conn.query_row("SELECT count(*) FROM parts", [], |r| r.get::<_, i64>(0))).unwrap(), 0);
    }

    #[test]
    fn a_note_hidden_from_the_assistant_is_never_near_for_it() {
        let _g = fresh();
        note(json!({ "title": "Where the car is parked", "hidden": true }));
        turn_on();
        refresh().unwrap();
        let of = |for_assistant| near(&Filter { q: "vehicle".into(), for_assistant, ..Default::default() }, 8).unwrap().len();
        assert_eq!((of(false), of(true)), (1, 0));
    }

    #[test]
    fn a_file_just_added_is_found_by_its_words_before_it_is_read_by_meaning() {
        let _g = fresh();
        sources::tests::put("old.txt", b"The vehicle stands in the yard.");
        turn_on();
        refresh().unwrap();
        sources::tests::put("new.txt", b"The car wash opens on Fridays.");
        let found = pages(&["when does the car wash open".into()], 8).unwrap();
        assert_eq!(found.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["old.txt", "new.txt"]);
        // and is not pushed out by as many close ones as fit
        assert_eq!(pages(&["when does the car wash open".into()], 2).unwrap().len(), 2);
    }

    #[test]
    fn off_it_finds_nothing_and_reads_nothing() {
        let _g = fresh();
        note(json!({ "title": "The car is lost" }));
        refresh().unwrap();
        assert!(ask("vehicle").is_empty());
        assert_eq!(with_kept(|k| Ok(k.notes.len())).unwrap(), 0);
    }

    #[test]
    fn two_notes_may_be_the_same_when_they_stand_out_together_not_when_a_whole_series_is_close() {
        // a series written to one pattern: all close, none closer than the next
        let series = [vec![(1, 0.81), (2, 0.80)], vec![(0, 0.81), (2, 0.79)], vec![(0, 0.80), (1, 0.79)]];
        assert_eq!(twin(0, &series), None);
        // less close, but far from any third
        let pair = [vec![(1, 0.77), (2, 0.60)], vec![(0, 0.77)], vec![(0, 0.60)]];
        assert_eq!((twin(0, &pair), twin(1, &pair), twin(2, &pair)), (Some(1), Some(0), None));
        assert_eq!(twin(0, &[vec![]]), None, "a note alone");
    }

    #[test]
    fn the_map_joins_what_is_close_and_names_a_note_among_another_topic() {
        let _g = fresh();
        for i in 0..5 {
            note(json!({ "title": format!("The car {i}"), "topic": "garage" }));
        }
        let stray = note(json!({ "title": "The vehicle", "topic": "kitchen" }));
        let alone = note(json!({ "title": "Soup", "topic": "kitchen" }));
        turn_on();
        refresh().unwrap();
        let m = map().unwrap();
        let at = |id: &str| m["notes"].as_array().unwrap().iter().position(|n| n["id"] == id).unwrap();
        assert_eq!(m["elsewhere"], json!([[at(&stray.id), "garage"]]));
        assert!(!m["links"].as_array().unwrap().iter().any(|l| l[0] == at(&alone.id) || l[1] == at(&alone.id)));
        assert_eq!(related(&stray.id).unwrap().len(), 5);
        assert!(related(&alone.id).unwrap().is_empty());
    }

    #[test]
    fn several_searches_bring_each_note_once_and_a_long_one_by_the_parts_asked_about() {
        // Arrange: off, so by words: what a question has to go on before the model is there
        let _g = fresh();
        let far = |w: &str| format!("## {w}\n{}\n", format!("{w} filler ").repeat(80));
        note(json!({ "title": "Deploys", "body": format!("How we ship.\n{}{}{}{}{}## Rollback\nzebra undo steps\n", far("alpha"), far("beta"), far("gamma"), far("delta"), far("epsilon")) }));
        note(json!({ "title": "Zebra crossing", "body": "short and whole" }));
        note(json!({ "title": "Zebra, mine alone", "hidden": true }));
        // Act
        let found = gather(&["zebra undo".into(), "zebra".into()], &Filter { for_assistant: true, ..Default::default() }, 8).unwrap();
        // Assert
        let mut titles: Vec<_> = found.iter().map(|(n, _)| n.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, ["Deploys", "Zebra crossing"]);
        let long = &found.iter().find(|(n, _)| n.title == "Deploys").unwrap().1;
        assert!(long.contains("How we ship") && long.contains("zebra undo steps"), "{long}");
        assert!(!long.contains("gamma filler") && long.chars().count() <= WHOLE, "{} characters", long.chars().count());
    }

    #[test]
    fn a_damaged_file_of_numbers_is_made_again() {
        let _g = fresh();
        note(json!({ "title": "The car is lost" }));
        turn_on();
        *KEPT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        for s in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", kept_path().display()));
        }
        std::fs::write(kept_path(), b"this is no database, and longer than its header would be ........................................................................").unwrap();
        refresh().unwrap();
        assert_eq!(ask("vehicle"), ["The car is lost"]);
    }

    #[test]
    fn a_long_note_is_cut_into_parts_that_hold_all_of_it() {
        let _g = fresh();
        let body = format!("## One\n{}\n## Two\n{}\nlast words", "字".repeat(2500), "word ".repeat(300));
        let n = note(json!({ "title": "Long", "body": body }));
        let p = parts(&n);
        assert!(p.iter().all(|x| x.chars().count() <= PART + 20), "{:?}", p.iter().map(|x| x.chars().count()).collect::<Vec<_>>());
        let kept: String = p[1..].concat().split_whitespace().collect();
        assert_eq!(kept, n.body.split_whitespace().collect::<String>());
    }

    #[test]
    fn rare_words_count_more_than_common_ones() {
        let t = ["error in the log", "error E11000 on insert", "error in the page"].map(String::from);
        let s = by_words("E11000 是什么 error", &t);
        assert!(s[1] > s[0] * 3.0 && s.iter().all(|x| (0.0..=1.0).contains(x)), "{s:?}");
        assert_eq!(terms("重试 retry一次"), ["重试", "retry", "一次"]);
    }
}
