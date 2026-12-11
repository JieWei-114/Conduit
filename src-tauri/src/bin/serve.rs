//! The development server: Conduit's backend without the window, for tests and scripts.
//!
//! `serve [--port N] [--data DIR] [--print-session]`: the port and the data folder default to
//! the saved settings, which live in the data folder (the current one when not given).
//! `--print-session` prints the session key, without which the API refuses every call.

use std::path::PathBuf;

use conduit_tauri::server::settings;

fn fail(why: &str) -> ! {
    eprintln!("serve: {why}\nusage: serve [--port N] [--data DIR] [--print-session]");
    std::process::exit(2)
}

/// The value of `--name V` or `--name=V`; an error when the flag is there without one.
fn arg(args: &[String], name: &str) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        if a == name {
            return Some(
                args.get(i + 1)
                    .filter(|v| !v.starts_with("--"))
                    .cloned()
                    .unwrap_or_else(|| fail(&format!("{name} needs a value"))),
            );
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let port = arg(&args, "--port").map(|p| match p.parse::<u16>() {
        Ok(n) if n > 0 => n,
        _ => fail(&format!("--port takes a port number, not {p}")),
    });
    let cwd = std::env::current_dir().unwrap_or_default();
    // a relative folder is taken from where the server starts, and kept as a full path
    let data = arg(&args, "--data").map(|d| cwd.join(PathBuf::from(d)));
    let home = data.clone().unwrap_or(cwd);
    let _ = std::fs::create_dir_all(&home);
    let run = settings::start(
        home.join("conduit-settings.json"),
        home,
        settings::Overrides {
            port,
            data_dir: data,
        },
    );
    // The development server has no window to hand the session key to. With `--print-session`
    // it prints it, to set as the `conduit_session` cookie on localhost from a browser or a
    // test; without, nothing that captures this output learns it.
    if args.iter().any(|a| a == "--print-session") {
        println!("session key: {}", conduit_tauri::server::session_key());
    }
    if let Err(e) = conduit_tauri::server::serve(run.port).await {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}
