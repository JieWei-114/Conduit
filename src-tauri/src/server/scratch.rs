//! Files and folders tests make, kept under one folder per test process
//! (`$TMPDIR/conduit-tests/<pid>`): a [`Scratch`] is removed when its test is done, and what a
//! process that ended left behind (a test cut short, a helper that returns a plain path) is
//! removed the next time tests run, so the temporary folder does not fill up.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// This process's folder, made on first use; the folders of test processes that are gone are
/// removed then.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = std::env::temp_dir().join("conduit-tests");
        if let Ok(entries) = std::fs::read_dir(&base) {
            for e in entries.flatten() {
                let gone = e
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<i32>().ok())
                    .is_some_and(|pid| !alive(pid));
                if gone {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let mine = base.join(std::process::id().to_string());
        std::fs::create_dir_all(&mine).expect("a folder for this test run");
        mine
    })
}

fn alive(pid: i32) -> bool {
    // signal 0 only asks whether the process is there
    unsafe {
        libc::kill(pid, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// A new path under this process's folder: `prefix`, a random part, `suffix`. Removed with the
/// folder once this process has ended; use [`Scratch`] to remove it as soon as the test is done.
pub fn path(prefix: &str, suffix: &str) -> PathBuf {
    root().join(format!("{prefix}-{}{suffix}", uuid::Uuid::new_v4()))
}

/// A file or folder one test makes, removed (with what it holds) when the test is done.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(prefix: &str, suffix: &str) -> Self {
        Scratch(path(prefix, suffix))
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = std::fs::remove_dir_all(&self.0);
        } else {
            // a SQLite store's companions too
            for end in ["", "-wal", "-shm", "-journal"] {
                let _ = std::fs::remove_file(format!("{}{end}", self.0.display()));
            }
        }
    }
}
