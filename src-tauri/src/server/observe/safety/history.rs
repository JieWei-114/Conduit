//! Secrets in what git remembers: a line taken out of the code is still in every copy of the
//! repository.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{code_files, finding, in_tests, looks_generated, mark_of, secrets, test_module, Check, Finding, Looked, Level::High, Level::Low};

const LONGEST: Duration = Duration::from_secs(100);
/// Lines added together that are read at once; more of them are of a generated file.
const BLOCK: usize = 1024 * 1024;

/// git in that folder, where nothing the repository's own settings name is run or fetched.
pub(super) fn git(root: &Path) -> Command {
    let mut git = Command::new("/usr/bin/git");
    for name in crate::server::operate::commands::git_vars() {
        git.env_remove(name);
    }
    git.env("GIT_NO_LAZY_FETCH", "1").env("GIT_TERMINAL_PROMPT", "0").arg("--no-pager");
    git.args(["-c", "core.fsmonitor=false", "-c", "log.showSignature=false", "-c", "core.quotePath=false", "-C"]).arg(root).stdin(Stdio::null());
    git
}

/// The lines added by one place of one commit.
#[derive(Default)]
struct Block {
    commit: String,
    path: String,
    text: String,
}

/// What it says, what it found, how much it read, and whether it came to the end.
pub(super) fn history(root: &Path) -> Result<(String, Vec<Finding>, Looked, bool), String> {
    let mut log = git(root);
    log.args(["log", "--all", "--no-ext-diff", "--no-textconv", "--no-show-signature", "--no-color", "--no-renames", "--relative", "-p", "-U0", "--diff-filter=AM", "--src-prefix=a/", "--dst-prefix=b/", "--format=%x01%h of %cs", "--", "."]);
    let mut child = log.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("git could not be asked ({e})"))?;
    let began = Instant::now();
    // what is in the code now is told by its own check
    let now: HashSet<String> = code_files(root).filter(|(name, _)| !looks_generated(name)).filter_map(|(name, text)| Some((name, text?))).flat_map(|(name, text)| secrets(&name, &text)).map(|f| f.line).collect();
    // by the line itself: the log goes back in time, so the last seen is where it came in
    let mut found: HashMap<String, (Finding, String, String)> = HashMap::new();
    let (mut at, mut commits, mut in_head, mut whole) = (Block::default(), 0usize, true, true);
    let mut look = |b: &mut Block| {
        if !b.text.is_empty() && b.text.len() <= BLOCK && !looks_generated(&b.path) {
            for f in secrets(&b.path, &b.text).into_iter().filter(|f| !f.title.starts_with("A password") && !now.contains(&f.line)) {
                found.insert(f.line.clone(), (f, b.path.clone(), b.commit.clone()));
            }
        }
        b.text.clear();
    };
    let mut lines = BufReader::new(child.stdout.take().ok_or("git said nothing")?);
    let mut raw = vec![];
    loop {
        raw.clear();
        if lines.read_until(b'\n', &mut raw).map_err(|e| e.to_string())? == 0 {
            break;
        }
        match raw[0] {
            1 => {
                look(&mut at);
                at.commit = String::from_utf8_lossy(&raw[1..]).trim().into();
                commits += 1;
                if began.elapsed() > LONGEST {
                    whole = false;
                    let _ = child.kill();
                    break;
                }
            }
            b'd' => {
                look(&mut at);
                in_head = true;
            }
            b'@' => {
                look(&mut at);
                in_head = false;
            }
            b'+' if in_head => at.path = String::from_utf8_lossy(&raw).trim_end().trim_start_matches("+++ ").trim_matches('"').trim_start_matches("b/").into(),
            b'+' if at.text.len() <= BLOCK => at.text.push_str(&String::from_utf8_lossy(&raw[1..])),
            _ => {}
        }
    }
    look(&mut at);
    let ended = child.wait().map_err(|e| e.to_string())?;
    if whole && !ended.success() {
        return Err("git keeps no history of this folder".into());
    }
    let out = found
        .into_values()
        .map(|(f, path, commit)| {
            let id = commit.split(' ').next().unwrap_or_default();
            // a test inside a Rust file is told by what stands above it, which the change alone does not show
            let test = in_tests(&path) || (path.ends_with(".rs") && in_rust_test(root, id, &path, &f.line));
            let mut told = finding(
                if test { Low } else { High },
                Check::Past,
                if test { "What looks like a secret, in a test of an old version" } else { "What looks like a secret, in an old version" },
                format!("{path}, commit {commit}"),
                format!("{} It is no longer in the code, but everyone with a copy of the repository can still read it.", f.why.split(". ").next().map(|s| format!("{s}.")).unwrap_or_default()),
                if test { "If it was a real one: change it where it is used." } else { "Change the secret where it is used: only that ends it. Taking it out of the history as well (git filter-repo) helps against those who have no copy yet, and gives every later commit a new number." },
            );
            told.line = f.line;
            told
        })
        .collect();
    let stopped = if whole { String::new() } else { format!(" It was stopped after {} s: older commits were not read.", LONGEST.as_secs()) };
    let shallow = if git(root).args(["rev-parse", "--is-shallow-repository"]).output().is_ok_and(|o| o.stdout.starts_with(b"true")) { " This copy does not hold the whole history: fetch it with `git fetch --unshallow`." } else { "" };
    let mut looked = Looked::default();
    looked.at(Check::Past, commits);
    looked.not(Check::Past, (!shallow.is_empty()).into());
    Ok((format!("{commits} commits of every branch read, on this Mac only.{stopped}{shallow}"), out, looked, whole))
}

fn in_rust_test(root: &Path, commit: &str, path: &str, line: &str) -> bool {
    let Ok(o) = git(root).args(["show", "--no-ext-diff", "--no-textconv", &format!("{commit}:./{path}")]).output() else { return false };
    let text = String::from_utf8_lossy(&o.stdout);
    text.lines().position(|l| mark_of(l) == line).is_some_and(|i| i + 1 > test_module(&text))
}
