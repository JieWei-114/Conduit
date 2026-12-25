//! A map of the user's code: what is defined where, what uses it, and what matters most. Made on
//! this Mac from the folders the user adds and no other, with no AI; kept in memory only, and
//! read again file by file as files change. An assistant asks it instead of reading file after
//! file to find its way.

mod parse;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use once_cell::sync::Lazy;
use serde::Serialize;
use serde_json::{json, Value};

pub use super::panel::clip;
use super::panel::rules;
use parse::{Def, File};

pub const SETTING: &str = "code.folders";
const MOST_FILES: usize = 20_000;
/// Larger ones were written by a program.
const MOST_BYTES: u64 = 1024 * 1024;
/// How long a look at the folder holds before it is looked at again.
const FRESH: std::time::Duration = std::time::Duration::from_secs(2);

struct Known {
    at: SystemTime,
    size: u64,
    file: Arc<File>,
}

/// A folder as it is now.
pub struct Map {
    paths: Vec<String>,
    files: Vec<Arc<File>>,
    /// every definition: its file, and its place there
    defs: Vec<(usize, usize)>,
    /// by definition: what it uses, what uses it, each with how sure and the line of the first
    uses: Vec<Vec<Link>>,
    used_by: Vec<Vec<Link>>,
    rank: Vec<f32>,
    words: Words,
    /// there were more files than are read
    cut: bool,
}
#[derive(Clone, Copy)]
struct Link {
    def: usize,
    weight: f32,
    line: usize,
}

struct Held {
    known: HashMap<String, Known>,
    map: Option<(Instant, Arc<Map>)>,
}
static HELD: Lazy<Mutex<HashMap<PathBuf, Arc<Mutex<Held>>>>> = Lazy::new(Mutex::default);

// ---------- the folders ----------

pub fn folders() -> Vec<PathBuf> {
    rules::value(SETTING).as_array().into_iter().flatten().filter_map(|v| v.as_str().map(PathBuf::from)).collect()
}

fn keep(folders: &[PathBuf]) -> Result<(), String> {
    rules::set(json!({ SETTING: folders }).as_object().expect("an object"))?;
    super::panel::changed("rules");
    // the two tools come with the first folder and go with the last
    super::mcp::tools_changed();
    Ok(())
}

pub fn add(path: &str) -> Result<PathBuf, String> {
    let path = path.trim();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let typed = path.strip_prefix("~/").map_or_else(|| PathBuf::from(path), |p| home.join(p));
    let real = typed.canonicalize().map_err(|_| format!("there is no folder {path}"))?;
    if !real.is_dir() {
        return Err(format!("{path} is a file: add its folder"));
    }
    if home.starts_with(&real) {
        return Err("this holds everything of yours: add one project's folder".into());
    }
    let mut all = folders();
    if let Some(over) = all.iter().find(|f| real.starts_with(f)) {
        return Err(format!("{} is there already", over.display()));
    }
    all.retain(|f| !f.starts_with(&real));
    all.push(real.clone());
    keep(&all)?;
    Ok(real)
}

pub fn remove(path: &str) -> Result<(), String> {
    let mut all = folders();
    all.retain(|f| f != Path::new(path));
    HELD.lock().unwrap_or_else(|e| e.into_inner()).remove(Path::new(path));
    keep(&all)
}

/// A folder the user added, by its name or path, or a path inside it; the only one when none is
/// named.
fn folder(named: &str) -> Result<PathBuf, String> {
    let all = folders();
    if all.is_empty() {
        return Err("the user has added no folder of code yet (Conduit, AI, Code)".into());
    }
    let named = named.trim().trim_end_matches('/');
    let mut found = all.iter().filter(|f| named.is_empty() || Path::new(named).starts_with(f) || f.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(named)));
    match (found.next(), found.next()) {
        (Some(f), None) => Ok(f.clone()),
        _ => Err(format!("say which `folder`: {}", all.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", "))),
    }
}

// ---------- the map ----------

/// The map of a folder as its files are now.
fn map(root: &Path) -> Result<Arc<Map>, String> {
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner()).entry(root.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(Held { known: HashMap::new(), map: None }))).clone();
    let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, m)) = &held.map {
        if at.elapsed() < FRESH {
            return Ok(m.clone());
        }
    }
    let began = Instant::now();
    if !root.is_dir() {
        return Err(format!("{} is not there any more", root.display()));
    }
    let (found, cut) = look(root);
    let old: Vec<&(String, SystemTime, u64)> = found.iter().filter(|(p, at, size)| held.known.get(p).is_none_or(|k| k.at != *at || k.size != *size)).collect();
    let gone = held.known.len() + old.iter().filter(|x| !held.known.contains_key(&x.0)).count() != found.len();
    if old.is_empty() && !gone {
        if let Some((at, m)) = &mut held.map {
            *at = Instant::now();
            return Ok(m.clone());
        }
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().min(6));
    let read: Vec<(String, Known)> = std::thread::scope(|s| {
        let work: Vec<_> = (0..threads)
            .map(|t| {
                let old = &old;
                s.spawn(move || old.iter().skip(t).step_by(threads).filter_map(|(p, at, size)| Some((p.clone(), Known { at: *at, size: *size, file: Arc::new(one(root, p)?) }))).collect::<Vec<_>>())
            })
            .collect();
        work.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    });
    let n = read.len();
    let there: HashSet<&String> = found.iter().map(|f| &f.0).collect();
    held.known.retain(|p, _| there.contains(p));
    held.known.extend(read);
    let m = Arc::new(build(&held.known, cut));
    held.map = Some((Instant::now(), m.clone()));
    eprintln!("code: {} read, {n} of {} files, {} definitions, {} ms", root.file_name().unwrap_or_default().to_string_lossy(), m.files.len(), m.defs.len(), began.elapsed().as_millis());
    Ok(m)
}

/// The files of code in a folder, but what git ignores.
fn look(root: &Path) -> (Vec<(String, SystemTime, u64)>, bool) {
    let mut out = vec![];
    // links are not followed: they may lead out of the folder
    for e in ignore::WalkBuilder::new(root).require_git(false).build().flatten() {
        let Some(path) = e.path().strip_prefix(root).ok().and_then(|p| p.to_str()) else { continue };
        if !e.file_type().is_some_and(|t| t.is_file()) || parse::language(path).is_none() || path.contains("node_modules/") {
            continue;
        }
        let Ok(m) = e.metadata() else { continue };
        if m.len() > MOST_BYTES {
            continue;
        }
        if out.len() >= MOST_FILES {
            return (out, true);
        }
        out.push((path.to_string(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
    }
    (out, false)
}

fn one(root: &Path, path: &str) -> Option<File> {
    let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
    // minified: nobody looks for anything in it
    if text.len() > 20_000 && text.len() / text.lines().count().max(1) > 300 {
        return Some(File::default());
    }
    parse::read(path, &text)
}

fn build(known: &HashMap<String, Known>, cut: bool) -> Map {
    let mut paths: Vec<String> = known.keys().cloned().collect();
    paths.sort_unstable();
    let files: Vec<Arc<File>> = paths.iter().map(|p| known[p].file.clone()).collect();
    let defs: Vec<(usize, usize)> = files.iter().enumerate().flat_map(|(f, x)| (0..x.defs.len()).map(move |d| (f, d))).collect();
    let mut first = vec![0; files.len()];
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (f, d)) in defs.iter().enumerate() {
        if *d == 0 {
            first[*f] = i;
        }
        by_name.entry(&files[*f].defs[*d].name).or_default().push(i);
    }
    let mut links: HashMap<(usize, usize), Link> = HashMap::new();
    let mut from_file: Vec<Vec<usize>> = vec![vec![]; files.len()];
    for (f, file) in files.iter().enumerate() {
        let brought: HashSet<&str> = file.imports.iter().map(String::as_str).collect();
        for u in &file.uses {
            let Some(all) = by_name.get(u.name.as_str()) else { continue };
            let near = nearest(all, f, &paths, &files, &defs, &brought, u);
            for d in &near {
                match u.within {
                    Some(w) if first[f] + w != *d => {
                        let l = links.entry((first[f] + w, *d)).or_insert(Link { def: *d, weight: 0.0, line: u.line });
                        l.weight += if u.call { 1.0 } else { 0.5 } / near.len() as f32;
                    }
                    Some(_) => {}
                    None => from_file[f].push(*d),
                }
            }
        }
    }
    let (mut uses, mut used_by) = (vec![vec![]; defs.len()], vec![vec![]; defs.len()]);
    for ((a, b), l) in links {
        uses[a].push(l);
        used_by[b].push(Link { def: a, ..l });
    }
    for l in uses.iter_mut().chain(used_by.iter_mut()) {
        l.sort_by(|a, b| b.weight.total_cmp(&a.weight).then(a.def.cmp(&b.def)));
    }
    let rank = rank(&uses, &from_file);
    let words = Words::of(&paths, &files, &defs, &uses);
    Map { paths, files, defs, uses, used_by, rank, words, cut }
}

/// Which of the definitions of this name is meant: one in the file itself; else of what it brings
/// in; else the one there is. A common name used without a sign of where it is from (`new`,
/// `len`) says nothing, and is left out.
fn nearest(all: &[usize], f: usize, paths: &[String], files: &[Arc<File>], defs: &[(usize, usize)], brought: &HashSet<&str>, u: &parse::Use) -> Vec<usize> {
    let def = |i: &usize| &files[defs[*i].0].defs[defs[*i].1];
    let here: Vec<usize> = all.iter().filter(|i| defs[**i].0 == f).copied().collect();
    if !here.is_empty() {
        return here;
    }
    let side = |p: &str| p.rsplit_once('.').map(|x| if x.1 == "rs" { 0 } else if x.1 == "py" { 1 } else if x.1 == "java" { 2 } else if x.1 == "go" { 3 } else { 4 });
    let same: Vec<usize> = all.iter().filter(|i| side(&paths[defs[**i].0]) == side(&paths[f]) && !def(i).test).copied().collect();
    let module = |i: &usize| {
        let p = &paths[defs[*i].0];
        let stem = p.rsplit('/').next().unwrap_or(p).split('.').next().unwrap_or_default();
        let parent = p.rsplit('/').nth(1).unwrap_or_default();
        (stem, parent)
    };
    // the name itself is brought in, or its module or its type is
    let known: Vec<usize> = same.iter().filter(|i| { let (stem, parent) = module(i); brought.contains(u.name.as_str()) || brought.contains(stem) || (matches!(stem, "mod" | "index") && brought.contains(parent)) || brought.contains(def(i).of.as_str()) }).copied().collect();
    if !known.is_empty() {
        return if known.len() <= 6 { known } else { vec![] };
    }
    // `ref.current` is no use of a function called `current` somewhere
    if u.member && !u.call {
        return vec![];
    }
    if same.len() == 1 && (u.call || u.name.len() > 5) {
        return same;
    }
    if same.len() <= 3 && u.name.len() > 6 { same } else { vec![] }
}

/// PageRank: what much of the code leans on, by way of what itself is leaned on.
fn rank(uses: &[Vec<Link>], from_file: &[Vec<usize>]) -> Vec<f32> {
    let n = uses.len().max(1);
    let mut start = vec![1.0 / n as f32; uses.len()];
    for d in from_file.iter().flatten() {
        start[*d] += 0.5 / n as f32;
    }
    let mut r = start.clone();
    for _ in 0..30 {
        let mut next: Vec<f32> = start.iter().map(|s| s * 0.15).collect();
        for (i, out) in uses.iter().enumerate() {
            let all: f32 = out.iter().map(|l| l.weight).sum();
            for l in out {
                next[l.def] += 0.85 * r[i] * l.weight / all;
            }
        }
        r = next;
    }
    r
}

// ---------- finding ----------

/// The words of every definition, for a search: of its name, its comment, its place, and what it
/// uses, each worth less.
struct Words {
    /// by word: the definitions that have it, and how much
    by: HashMap<String, Vec<(usize, f32)>>,
    length: Vec<f32>,
    mean: f32,
}

/// `readOneFile`, `read_one_file` and "reading one file" are the same words.
fn words(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut word = String::new();
    let mut before = ' ';
    let mut end = |w: &mut String| {
        if w.chars().count() > 1 {
            out.push(stem(w));
        }
        w.clear();
    };
    for c in s.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && before.is_lowercase()) {
            end(&mut word);
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        before = c;
    }
    end(&mut word);
    out
}
fn stem(w: &str) -> String {
    let cut = |end: &str| w.strip_suffix(end).filter(|s| s.len() >= 3).map(str::to_string);
    if w.ends_with("ss") {
        return w.into();
    }
    let s = cut("ies").map(|s| s + "y").or_else(|| cut("ing")).or_else(|| cut("ed")).or_else(|| cut("es")).or_else(|| cut("s")).or_else(|| cut("e")).unwrap_or_else(|| w.into());
    // "stopping" is "stop", "running" "run"
    let b = s.as_bytes();
    if s.is_ascii() && b.len() > 3 && b[b.len() - 1] == b[b.len() - 2] && s.len() < w.len() && !s.ends_with('l') { s[..s.len() - 1].into() } else { s }
}
const COMMON: [&str; 40] = ["the", "a", "an", "is", "are", "of", "to", "in", "it", "and", "or", "for", "on", "by", "with", "as", "at", "be", "that", "this", "from", "wher", "what", "which", "how", "do", "does", "when", "who", "cod", "function", "fn", "pub", "not", "has", "hav", "its", "into", "we", "if"];

impl Words {
    fn of(paths: &[String], files: &[Arc<File>], defs: &[(usize, usize)], uses: &[Vec<Link>]) -> Self {
        let mut by: HashMap<String, Vec<(usize, f32)>> = HashMap::new();
        let mut length = vec![0.0; defs.len()];
        for (i, (f, d)) in defs.iter().enumerate() {
            let def = &files[*f].defs[*d];
            let mut has: HashMap<String, f32> = HashMap::new();
            let mut put = |s: &str, worth: f32| {
                for w in words(s).into_iter().filter(|w| !COMMON.contains(&w.as_str())) {
                    *has.entry(w).or_default() += worth;
                }
            };
            put(&def.name, 3.0);
            put(&def.of, 1.5);
            put(&def.doc, 1.0);
            put(&paths[*f], 1.0);
            put(&def.head, 0.4);
            for l in uses[i].iter().take(30) {
                let (f, d) = defs[l.def];
                put(&files[f].defs[d].name, 0.3);
            }
            length[i] = has.values().sum();
            for (w, n) in has {
                by.entry(w).or_default().push((i, n));
            }
        }
        let mean = length.iter().sum::<f32>() / length.len().max(1) as f32;
        Words { by, length, mean: mean.max(1.0) }
    }
}

impl Map {
    fn def(&self, i: usize) -> &Def {
        &self.files[self.defs[i].0].defs[self.defs[i].1]
    }
    fn place(&self, i: usize) -> String {
        format!("{}:{}", self.paths[self.defs[i].0], self.def(i).from)
    }

    /// The definitions that answer to `q` (a name, or words), the best first.
    fn find(&self, q: &str, most: usize) -> Vec<usize> {
        let exact = q.trim().trim_end_matches("()").rsplit([':', '.']).next().unwrap_or_default().to_lowercase();
        let mut score: HashMap<usize, f32> = HashMap::new();
        let asked: HashSet<String> = words(q).into_iter().filter(|w| !COMMON.contains(&w.as_str())).collect();
        let n = self.defs.len() as f32;
        let mut hit: HashMap<usize, usize> = HashMap::new();
        for w in &asked {
            let Some(has) = self.words.by.get(w) else { continue };
            let rare = (1.0 + (n - has.len() as f32 + 0.5) / (has.len() as f32 + 0.5)).ln();
            for (i, tf) in has {
                *score.entry(*i).or_default() += rare * tf * 2.2 / (tf + 1.2 * (0.4 + 0.6 * self.words.length[*i] / self.words.mean));
                *hit.entry(*i).or_default() += 1;
            }
        }
        for (i, s) in &mut score {
            let d = self.def(*i);
            // one that has all the words asked for stands before one that has a rare one often
            *s *= 0.5 + 0.5 * hit[i] as f32 / asked.len().max(1) as f32;
            *s *= 1.0 + 0.08 * (1.0 + self.rank[*i] * n).ln();
            if d.test {
                *s *= 0.4;
            }
        }
        for i in 0..self.defs.len() {
            if self.def(i).name.to_lowercase() == exact {
                *score.entry(i).or_default() += 100.0 + self.rank[i] * n;
            }
        }
        let mut by: Vec<(usize, f32)> = score.into_iter().collect();
        by.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        by.into_iter().take(most).map(|x| x.0).collect()
    }

    fn line(&self, i: usize) -> Value {
        let d = self.def(i);
        json!({ "name": if d.of.is_empty() { d.name.clone() } else { format!("{}.{}", d.of, d.name) }, "kind": d.kind, "at": self.place(i), "to": d.to, "head": head(d), "doc": (!d.doc.is_empty()).then_some(&d.doc), "test": d.test.then_some(true) })
    }

    /// One with what uses it and what it uses.
    fn whole(&self, i: usize, most: usize) -> Value {
        let side = |links: &[Link], calls: bool| -> Vec<Value> {
            // the tests after the rest
            let mut l: Vec<&Link> = links.iter().collect();
            l.sort_by_key(|l| self.def(l.def).test);
            l.into_iter().take(most).map(|l| {
                let d = self.def(l.def);
                // where it is used: the line in the one that uses it
                let at = if calls { format!("{}:{}", self.paths[self.defs[l.def].0], l.line) } else { self.place(l.def) };
                json!({ "name": if d.of.is_empty() { d.name.clone() } else { format!("{}.{}", d.of, d.name) }, "at": at, "test": d.test.then_some(true) })
            }).collect()
        };
        let mut v = self.line(i);
        v["usedBy"] = json!(side(&self.used_by[i], true));
        v["uses"] = json!(side(&self.uses[i], false));
        v["usedByAll"] = json!(self.used_by[i].len());
        v
    }

    /// The files that matter most with their main definitions, at most `room` characters; about
    /// `q`, those that bear on it.
    fn overview(&self, q: &str, room: usize) -> String {
        let mut worth: Vec<f32> = self.rank.clone();
        if !q.trim().is_empty() {
            let found = self.find(q, 60);
            worth = vec![0.0; self.defs.len()];
            for (place, i) in found.iter().enumerate() {
                let w = 1.0 / (place as f32 + 3.0);
                worth[*i] += w;
                for l in self.uses[*i].iter().take(8).chain(self.used_by[*i].iter().take(8)) {
                    worth[l.def] += w * 0.15;
                }
            }
        }
        let mut by_file: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, (f, _)) in self.defs.iter().enumerate().filter(|(i, _)| worth[*i] > 0.0 && !self.def(*i).test) {
            by_file.entry(*f).or_default().push(i);
        }
        let mut files: Vec<(usize, Vec<usize>, f32)> = by_file.into_iter().map(|(f, mut d)| {
            d.sort_by(|a, b| worth[*b].total_cmp(&worth[*a]));
            let w = d.iter().take(8).map(|i| worth[*i]).sum();
            (f, d, w)
        }).collect();
        files.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        let mut out = String::new();
        let mut size = 0;
        for (f, defs, _) in files {
            let mut part = format!("{} ({} lines)\n", self.paths[f], self.files[f].lines);
            let mut some: Vec<usize> = defs.into_iter().take(6).collect();
            some.sort_unstable();
            for i in some {
                let d = self.def(i);
                part += &format!("  {}: {}\n", d.from, clip(&head(d), 120));
            }
            size += part.chars().count();
            if size > room {
                break;
            }
            out += &part;
        }
        out
    }
}

// ---------- what is asked ----------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    path: String,
    name: String,
    files: usize,
    lines: usize,
    definitions: usize,
    cut: bool,
    error: Option<String>,
}

pub fn list() -> Vec<Folder> {
    let of = |f: PathBuf| {
        let (m, error) = match map(&f) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        };
        Folder {
            name: f.file_name().unwrap_or_default().to_string_lossy().into(),
            path: f.display().to_string(),
            files: m.as_ref().map_or(0, |m| m.files.len()),
            lines: m.as_ref().map_or(0, |m| m.files.iter().map(|f| f.lines).sum()),
            definitions: m.as_ref().map_or(0, |m| m.defs.len()),
            cut: m.is_some_and(|m| m.cut),
            error,
        }
    };
    folders().into_iter().map(of).collect()
}

/// `code_find`: what answers to `q`. One named exactly comes with what uses it and what it uses.
pub fn find(named: &str, q: &str, most: usize) -> Result<Value, String> {
    let root = folder(named)?;
    let m = map(&root)?;
    // `src/a.rs:12`: the definition there
    let there = q.trim().rsplit_once(':').and_then(|(p, l)| Some((p, l.parse::<usize>().ok()?)));
    if let Some((p, l)) = there {
        let inside = (0..m.defs.len()).filter(|i| m.paths[m.defs[*i].0] == p && m.def(*i).from <= l && l <= m.def(*i).to).min_by_key(|i| m.def(*i).to - m.def(*i).from);
        let i = inside.ok_or_else(|| format!("nothing is defined at {q}"))?;
        return Ok(json!({ "folder": root, "found": [m.whole(i, 30)] }));
    }
    let name = q.trim().trim_end_matches("()").rsplit([':', '.']).next().unwrap_or_default().to_lowercase();
    let by = m.find(q, most);
    let exact = by.iter().filter(|i| m.def(**i).name.to_lowercase() == name).count();
    let found: Vec<Value> = by.iter().enumerate().map(|(n, i)| if n < exact.min(3) { m.whole(*i, 12) } else { m.line(*i) }).collect();
    Ok(json!({ "folder": root, "found": found, "notRead": m.cut.then_some("the folder has more files than are read") }))
}

/// `code_map`: where things are.
pub fn overview(named: &str, q: &str, room: usize) -> Result<Value, String> {
    let root = folder(named)?;
    let m = map(&root)?;
    Ok(json!({ "folder": root, "files": m.files.len(), "map": m.overview(q, room), "notRead": m.cut.then_some("the folder has more files than are read") }))
}

/// How a definition begins; of a constant that is its value too, which may be a password.
fn head(d: &Def) -> String {
    if d.kind == "constant" { crate::server::ai::mask::mask_text_for_ai(&d.head) } else { d.head.clone() }
}

// ---------- the window ----------

pub fn routes() -> axum::Router {
    use axum::routing::{get, post};
    axum::Router::new().route("/", get(list_route).post(add_route).delete(remove_route)).route("/find", post(find_route)).route("/map", post(map_route))
}

async fn off<T: Serialize + Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> axum::Json<Value> {
    axum::Json(match tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(v) => json!({ "ok": true, "value": v }),
        Err(e) => json!({ "ok": false, "error": e }),
    })
}

#[derive(serde::Deserialize)]
struct At {
    path: String,
    #[serde(default)]
    q: String,
}
async fn list_route() -> axum::Json<Value> {
    off(|| Ok(list())).await
}
async fn add_route(axum::Json(a): axum::Json<At>) -> axum::Json<Value> {
    off(move || add(&a.path)).await
}
async fn remove_route(axum::extract::Query(a): axum::extract::Query<At>) -> axum::Json<Value> {
    off(move || remove(&a.path)).await
}
async fn find_route(axum::Json(a): axum::Json<At>) -> axum::Json<Value> {
    off(move || find(&a.path, &a.q, 20)).await
}
async fn map_route(axum::Json(a): axum::Json<At>) -> axum::Json<Value> {
    off(move || overview(&a.path, &a.q, 12_000)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(files: &[(&str, &str)]) -> Map {
        let known = files.iter().map(|(p, t)| (p.to_string(), Known { at: SystemTime::UNIX_EPOCH, size: 0, file: Arc::new(parse::read(p, t).unwrap()) })).collect();
        build(&known, false)
    }
    fn names(m: &Map, l: &[Link]) -> Vec<String> {
        let mut n: Vec<String> = l.iter().map(|l| m.place(l.def)).collect();
        n.sort();
        n
    }

    #[test]
    fn a_use_leads_to_the_definition_its_file_brings_in() {
        let m = made(&[
            ("src/notes.rs", "pub fn list() {}\npub fn all() { list(); }"),
            ("src/tasks.rs", "pub fn list() {}"),
            ("src/main.rs", "use crate::tasks;\nfn main() { tasks::list(); }"),
            ("web/list.ts", "export function list() {}"),
            ("web/a.ts", "export function current() {}"),
            ("web/b.ts", "function f() { return ref.current; }"),
        ]);
        let at = |p: &str| (0..m.defs.len()).find(|i| m.place(*i) == p).unwrap();
        assert_eq!(names(&m, &m.used_by[at("src/tasks.rs:1")]), ["src/main.rs:2"]);
        assert_eq!(names(&m, &m.used_by[at("src/notes.rs:1")]), ["src/notes.rs:2"]);
        assert!(m.used_by[at("web/a.ts:1")].is_empty(), "a property of the same name");
        assert!(m.used_by[at("web/list.ts:1")].is_empty(), "another language's");
    }

    #[test]
    fn a_secret_written_into_a_constant_is_not_given() {
        let m = made(&[("src/db.ts", "export const DB_PASSWORD = \"Zebra-Hunter-42\";\nexport function open() { return DB_PASSWORD; }")]);
        let d = (0..m.defs.len()).map(|i| m.def(i)).find(|d| d.name == "DB_PASSWORD").unwrap();
        assert!(d.head.contains("Zebra"), "what is masked was read");
        assert!(!head(d).contains("Zebra"), "{}", head(d));
    }

    #[test]
    fn it_is_found_by_name_or_by_what_its_comment_says() {
        let m = made(&[
            ("src/keychain.rs", "/// Puts a secret where only the user's session can read it.\npub fn set() {}\npub fn get() {}"),
            ("src/retry.rs", "/// Waits longer after each failure.\npub fn back_off() {}\nfn other() { back_off(); }"),
        ]);
        let first = |q: &str| m.def(m.find(q, 5)[0]).name.clone();
        assert_eq!(first("backOff"), "back_off");
        assert_eq!(first("where are secrets stored for the user"), "set");
        assert_eq!(first("waiting after failures"), "back_off");
        assert!(m.find("zebra", 5).is_empty());
    }

    #[test]
    fn what_much_leans_on_comes_first_on_the_map() {
        let users: String = (0..9).map(|i| format!("pub fn u{i}() {{ crate::core::base(); }}\n")).collect();
        let m = made(&[("src/core.rs", "pub fn base() {}"), ("src/users.rs", &format!("use crate::core;\n{users}")), ("src/alone.rs", "pub fn nobody_calls_this() {}")]);
        assert!(m.overview("", 4000).starts_with("src/core.rs (1 lines)\n  1: pub fn base()"), "{}", m.overview("", 4000));
        assert!(m.overview("", 60).chars().count() <= 60);
    }

    #[test]
    fn words_are_the_same_however_they_are_written() {
        assert_eq!(words("readOneFiles"), words("reading_one_file"));
        assert_eq!(words("stopping"), words("stop"));
        assert_eq!(words("retries"), words("retry"));
    }

    /// How it does on real code: CONDUIT_CODE=<folder> CONDUIT_QUESTIONS=<json of {q, want: [path or name]}>
    #[test]
    #[ignore]
    fn exam() {
        let (Ok(root), Ok(questions)) = (std::env::var("CONDUIT_CODE"), std::env::var("CONDUIT_QUESTIONS")) else { return };
        let root = PathBuf::from(root);
        let m = map(&root).unwrap();
        let qs: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(questions).unwrap()).unwrap();
        let (mut at1, mut at5, mut at10) = (0, 0, 0);
        for q in &qs {
            let text = q["q"].as_str().unwrap();
            let want: Vec<&str> = q["want"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
            let got: Vec<String> = m.find(text, 10).iter().map(|i| format!("{} {}", m.place(*i), m.def(*i).name)).collect();
            let right = |g: &String| want.iter().any(|w| { let (p, n) = w.split_once(' ').unwrap(); g.starts_with(&format!("{p}:")) && g.ends_with(&format!(" {n}")) });
            let place = got.iter().position(right);
            at1 += usize::from(place == Some(0));
            at5 += usize::from(place.is_some_and(|p| p < 5));
            at10 += usize::from(place.is_some());
            if place.is_none_or(|p| p > 4) {
                println!("MISS {text} | want {want:?} | place {place:?} | got {:?}", &got[..got.len().min(4)]);
            }
        }
        println!("{} questions: first {at1}, in 5 {at5}, in 10 {at10}", qs.len());
    }
}
