//! A macOS notification, for something that ended while the user looked elsewhere (a pipeline
//! run started in the Deploy panel); and a web page opened in the user's browser (a run's page
//! on GitHub), which the app's own window does not do for a link.

use axum::{routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router {
    Router::new().route("/", post(notify))
}

/// `/api/open`: a web page in the user's browser.
pub fn open_routes() -> Router {
    Router::new().route("/", post(open))
}

#[derive(Deserialize)]
struct Page {
    url: String,
}

/// The page to open, when it is a web page: http or https only, so a link cannot open a file, an
/// app's own scheme or a script.
fn web_page(url: &str) -> Result<String, String> {
    let u = url::Url::parse(url.trim()).map_err(|e| format!("not a link ({e})"))?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err("only a web page (http or https) is opened".into());
    }
    Ok(u.to_string())
}

async fn open(Json(p): Json<Page>) -> Json<Value> {
    let url = match web_page(&p.url) {
        Ok(u) => u,
        Err(e) => return Json(json!({ "ok": false, "error": e })),
    };
    if cfg!(test) || std::env::var_os("CONDUIT_NO_OPEN").is_some() {
        return Json(json!({ "ok": true, "url": url }));
    }
    let out = tokio::process::Command::new("/usr/bin/open")
        .arg(&url)
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => Json(json!({ "ok": true, "url": url })),
        Ok(o) => Json(
            json!({ "ok": false, "error": String::from_utf8_lossy(&o.stderr).trim().to_string() }),
        ),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

#[derive(Deserialize)]
struct Note {
    title: String,
    #[serde(default)]
    body: String,
}

/// osascript's arguments: the script, then `--`, then the text. The text is handed to the script
/// as its arguments, never written into it, and `--` ends osascript's options, so a title that
/// starts with `-` (`-e`, a script of its own) is still only text.
fn script_args(title: &str, body: &str) -> Vec<String> {
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    [
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        "--",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([cut(title, 120), cut(body, 240)])
    .collect()
}

/// Show a notification without waiting for it: something the user should see now (the
/// assistant is stuck on a question). Never shown in tests.
pub fn send(title: &str, body: &str) {
    if cfg!(test) {
        return;
    }
    let args = script_args(title, body);
    std::thread::spawn(move || {
        if let Err(e) = std::process::Command::new("/usr/bin/osascript")
            .args(args)
            .output()
        {
            eprintln!("notify: could not show a notification ({e})");
        }
    });
}

async fn notify(Json(n): Json<Note>) -> Json<Value> {
    let out = tokio::process::Command::new("/usr/bin/osascript")
        .args(script_args(&n.title, &n.body))
        .output()
        .await;
    match out {
        Ok(o) if o.status.success() => Json(json!({ "ok": true })),
        Ok(o) => Json(
            json!({ "ok": false, "error": String::from_utf8_lossy(&o.stderr).trim().to_string() }),
        ),
        Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
    }
}

#[cfg(test)]
mod tests {
    use super::{script_args, web_page};

    #[test]
    fn only_a_web_page_is_opened() {
        assert_eq!(
            web_page(" https://github.com/o/r/actions/runs/1 ").unwrap(),
            "https://github.com/o/r/actions/runs/1"
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "vscode://x",
            "-a Calculator",
            "http://",
        ] {
            assert!(web_page(bad).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn text_that_looks_like_an_option_comes_after_the_end_of_options() {
        let a = script_args("-e", "property p : (do shell script \"touch /tmp/x\")");
        let end = a.iter().position(|x| x == "--").expect("no --");
        assert_eq!(
            &a[end + 1..],
            ["-e", "property p : (do shell script \"touch /tmp/x\")"]
        );
        assert!(a[..end]
            .iter()
            .all(|x| x != "property p : (do shell script \"touch /tmp/x\")"));
    }

    /// The real osascript: a title of `-e` and a body that is AppleScript create nothing.
    #[cfg(target_os = "macos")]
    #[test]
    fn osascript_takes_them_as_text() {
        let marker = crate::server::scratch::Scratch::new("conduit-notify", "");
        let body = format!(
            "property p : (do shell script \"touch {}\")",
            marker.display()
        );
        // `display notification` would show one: check what osascript reads instead, by a script
        // that only returns its arguments
        let out = std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "return (item 1 of argv) & \"|\" & (item 2 of argv)",
                "-e",
                "end run",
                "--",
                "-e",
                &body,
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            format!("-e|{body}")
        );
        assert!(!marker.exists(), "the body ran as AppleScript");
    }
}
