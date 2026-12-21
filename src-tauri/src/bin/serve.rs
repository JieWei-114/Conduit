//! The development server: Conduit's backend without the window, for tests and scripts.
//!
//! `serve [--port N] [--data DIR] [--print-session]`: the port and the data folder default to
//! the saved settings, which live in the data folder (the current one when not given).
//! `--print-session` prints the session key, without which the API refuses every call.
//! `--help` says so. Every argument is checked before anything is written: an unknown one, or
//! one without its value, stops it with nothing created (no data folder, no store).

use std::path::PathBuf;

use conduit_tauri::server::settings;

const USAGE: &str = "usage: serve [--port N] [--data DIR] [--print-session]
       serve hook [--client claude-code|codex|cursor|antigravity] | serve headers | serve stdio

  --port N          the port to listen on, 1024 to 65535 (default: the saved settings', else 7788)
  --data DIR        the data folder (default: the current folder)
  --print-session   print the session key the API needs (the conduit_session cookie)
  -h, --help        show this and exit";

/// The lowest port `--port` takes, as Settings (`settingsForm.ts`): the ones below need
/// administrator rights.
const MIN_PORT: u16 = 1024;

fn fail(why: &str) -> ! {
    eprintln!("serve: {why}\n{USAGE}");
    std::process::exit(2)
}

/// What the command line asked for.
#[derive(Debug, Default, PartialEq)]
struct Args {
    port: Option<u16>,
    data: Option<String>,
    print_session: bool,
    help: bool,
}

/// The command line read whole, or what is wrong with it: an unknown flag, a stray word, a flag
/// without its value or a port that is not one.
fn parse(args: &[String]) -> Result<Args, String> {
    let mut out = Args::default();
    // asked for help anywhere, even where a value was due (`--data -h`): help it is
    if args.iter().any(|a| a == "-h" || a == "--help") {
        out.help = true;
        return Ok(out);
    }
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        // `--name=V` or `--name V`
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |flag: &str| -> Result<String, String> {
            match inline.clone() {
                Some(v) if !v.is_empty() => Ok(v),
                Some(_) => Err(format!("{flag} needs a value")),
                // the next word, unless it is one of the flags (`--data --print-session` left the
                // folder out); a value may start with `-` (`--data -dir`, `--port -1`), so what
                // is wrong with it is said as it is
                // a flag after it is left to be read as one
                None => it
                    .next_if(|v| !v.starts_with("--"))
                    .cloned()
                    .ok_or_else(|| format!("{flag} needs a value")),
            }
        };
        match name {
            "--help" | "--print-session" if inline.is_some() => {
                return Err(format!("{name} takes no value"))
            }
            "--print-session" => out.print_session = true,
            "--port" => {
                let p = value("--port")?;
                // as Settings takes it: the ports below 1024 need administrator rights
                out.port = Some(
                    p.parse::<u16>()
                        .ok()
                        .filter(|n| *n >= MIN_PORT)
                        .ok_or_else(|| {
                            format!("--port takes a port from {MIN_PORT} to 65535, not {p}")
                        })?,
                );
            }
            "--data" => out.data = Some(value("--data")?),
            other if other.starts_with('-') => return Err(format!("unknown option {a}")),
            _ => return Err(format!("unexpected argument {a}")),
        }
    }
    Ok(out)
}

#[tokio::main]
async fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    // Conduit's hook helper, as the app runs it (`serve hook --client cursor`): for tests
    if let Some(code) = conduit_tauri::hook_cli::dispatch(&raw) {
        std::process::exit(code);
    }
    let args = parse(&raw).unwrap_or_else(|e| fail(&e));
    if args.help {
        println!("{USAGE}");
        return;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    // a relative folder is taken from where the server starts, and kept as a full path
    let data = args.data.map(|d| cwd.join(PathBuf::from(d)));
    let home = data.clone().unwrap_or(cwd);
    let _ = std::fs::create_dir_all(&home);
    let run = settings::start(
        home.join("conduit-settings.json"),
        home,
        settings::Overrides {
            port: args.port,
            data_dir: data,
        },
    );
    // The development server has no window to hand the session key to. With `--print-session`
    // it prints it, to set as the `conduit_session` cookie on localhost from a browser or a
    // test; without, nothing that captures this output learns it.
    if args.print_session {
        println!("session key: {}", conduit_tauri::server::session_key());
    }
    if let Err(e) = conduit_tauri::server::serve(run.port).await {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, Args};

    fn of(s: &str) -> Result<Args, String> {
        parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    // `serve --help` once fell through as no argument at all: it took the current folder as its
    // data folder, failed to bind and left a store behind there
    #[test]
    fn help_and_bad_arguments_stop_before_anything_is_written() {
        assert!(of("--help").unwrap().help);
        assert!(of("-h").unwrap().help);
        assert_eq!(of("--verbose").unwrap_err(), "unknown option --verbose");
        assert_eq!(of("data").unwrap_err(), "unexpected argument data");
        assert_eq!(of("--port").unwrap_err(), "--port needs a value");
        assert_eq!(
            of("--data --print-session").unwrap_err(),
            "--data needs a value"
        );
        assert!(of("--port 0").is_err());
        // a value starting with `-` is a value, and what is wrong with it is said as it is
        assert_eq!(
            of("--port -1").unwrap_err(),
            "--port takes a port from 1024 to 65535, not -1"
        );
        assert_eq!(of("--data -dir").unwrap().data.as_deref(), Some("-dir"));
        // help asked for where a value was due is help, and help takes no value
        assert!(of("--data -h").unwrap().help);
        assert!(of("--port 7790 --help").unwrap().help);
        assert_eq!(of("--help=x").unwrap_err(), "--help takes no value");
        // the ports Settings refuses, the command line refuses too
        assert_eq!(
            of("--port 80").unwrap_err(),
            "--port takes a port from 1024 to 65535, not 80"
        );
        assert_eq!(of("--port 1024").unwrap().port, Some(1024));
        assert!(of("--print-session=yes").is_err());
        assert_eq!(
            of("--port=7790 --data /tmp/x --print-session").unwrap(),
            Args {
                port: Some(7790),
                data: Some("/tmp/x".into()),
                print_session: true,
                help: false
            }
        );
    }
}
