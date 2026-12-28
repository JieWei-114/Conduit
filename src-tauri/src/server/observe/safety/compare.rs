//! What changed since the last check, and what the user set aside.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;

use super::{Check, Finding, Looked, Level, SHOWN};

/// The checks remembered; past them the one longest ago is forgotten.
const CHECKS: usize = 200;

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// By the check and what it was of.
    #[serde(default)]
    checks: BTreeMap<String, Last>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Last {
    at: String,
    /// What was found, by its mark, and what to call it.
    seen: BTreeMap<String, String>,
    /// The marks of those the user set aside.
    #[serde(default)]
    aside: Vec<String>,
}

static TURN: Lazy<Mutex<()>> = Lazy::new(Default::default);

fn file() -> PathBuf {
    crate::server::settings::data_dir().join("conduit-safety.json")
}
/// Read, changed and written with nobody between.
fn kept<T>(f: impl FnOnce(&mut Kept) -> T) -> Result<T, String> {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let mut k: Kept = match std::fs::read(file()) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{} could not be read ({e})", file().display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Kept::default(),
        Err(e) => return Err(e.to_string()),
    };
    let out = f(&mut k);
    while k.checks.len() > CHECKS {
        let Some(oldest) = k.checks.iter().min_by_key(|(_, l)| l.at.clone()).map(|(key, _)| key.clone()) else { break };
        k.checks.remove(&oldest);
    }
    let text = serde_json::to_vec_pretty(&k).map_err(|e| e.to_string())?;
    crate::server::store::write_atomic(&file(), &text).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A mark for each that stays when lines above it come and go: by what it is, its file and what
/// its line says. The same line twice in a file: the second has a mark of its own.
fn mark(found: &mut [Finding]) {
    let mut had: HashMap<String, usize> = HashMap::new();
    for f in found {
        let place = f.at.rsplit_once(':').filter(|(_, n)| n.parse::<u32>().is_ok()).map_or(f.at.as_str(), |(p, _)| p);
        // the days a certificate has left change each day
        let title = if f.title.starts_with("Its certificate ends in") { "Its certificate ends" } else { &f.title };
        let what = format!("{title}\n{place}\n{}", f.line);
        let n = had.entry(what.clone()).or_default();
        *n += 1;
        f.id = hex::encode(&sha2::Sha256::digest(format!("{what}\n{n}"))[..12]);
    }
}

/// The report as the window shows it. `whole`: it looked at everything, so what is gone is mended.
pub(super) fn report(kind: &str, of: &str, note: String, mut found: Vec<Finding>, looked: Looked, whole: bool) -> Result<Value, String> {
    found.sort_by(|a, b| a.level.cmp(&b.level).then_with(|| a.title.cmp(&b.title)).then_with(|| a.at.cmp(&b.at)));
    mark(&mut found);
    let was = kept(|k| {
        let last = k.checks.entry(format!("{kind} {of}")).or_default();
        let was = last.clone();
        let now = found.iter().map(|f| (f.id.clone(), format!("{} ({})", f.title, f.at)));
        if whole {
            last.seen = now.collect();
        } else {
            last.seen.extend(now);
        }
        last.at = chrono::Utc::now().to_rfc3339();
        was
    })?;
    let first = was.at.is_empty();
    let mended: Vec<&String> = was.seen.iter().filter(|(id, _)| whole && !was.aside.contains(id) && !found.iter().any(|f| f.id == **id)).map(|(_, t)| t).collect();
    let (aside, mut found): (Vec<_>, Vec<_>) = found.into_iter().partition(|f| was.aside.contains(&f.id));
    for f in &mut found {
        f.new = !first && !was.seen.contains_key(&f.id);
    }
    // of many of a kind, the first ones, new ones before all: the count says how many there are
    let all = found.len();
    found.sort_by_key(|f| (f.level, !f.new));
    let mut hidden: BTreeMap<Check, usize> = BTreeMap::new();
    let mut counts: HashMap<Level, usize> = HashMap::new();
    found.retain(|f| {
        let n = counts.entry(f.level).or_default();
        *n += 1;
        if *n > SHOWN {
            *hidden.entry(f.check).or_default() += 1;
        }
        *n <= SHOWN
    });
    let more = if all > found.len() { format!(" The first {} of {all} are shown.", found.len()) } else { String::new() };
    Ok(json!({ "of": of, "note": format!("{note}{more}"), "checks": looked.report(kind, whole, &hidden), "found": found, "aside": aside, "mended": mended, "since": (!first).then_some(was.at) }))
}

#[derive(Deserialize)]
pub(super) struct Aside {
    kind: String,
    of: String,
    id: String,
    on: bool,
}
/// The user looked at one and it is all right; or wants it back.
pub(super) fn aside(a: &Aside) -> Result<(), String> {
    kept(|k| {
        let last = k.checks.get_mut(&format!("{} {}", a.kind, a.of)).filter(|l| l.seen.contains_key(&a.id)).ok_or("check again first: this one is not known any more")?;
        last.aside.retain(|x| *x != a.id);
        if a.on {
            last.aside.push(a.id.clone());
        }
        Ok(())
    })?
}

#[cfg(test)]
mod tests {
    use super::super::{finding, Level::High};
    use super::*;

    #[test]
    fn a_mark_stays_when_lines_move_and_another_line_has_its_own() {
        let ids = |all: &[(&str, &str)]| {
            let mut f: Vec<Finding> = all.iter().map(|(at, line)| { let mut f = finding(High, Check::Secrets, "t", *at, "", ""); f.line = (*line).into(); f }).collect();
            mark(&mut f);
            f.into_iter().map(|f| f.id).collect::<Vec<_>>()
        };
        let was = ids(&[("a.ts:3", "x = 1")]);
        let now = ids(&[("a.ts:2", "y = 2"), ("a.ts:9", "x = 1"), ("a.ts:12", "x = 1")]);
        assert_eq!(was[0], now[1]);
        assert!(now[0] != now[1] && now[1] != now[2]);
    }
}
