#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use conduit_tauri::server::{settings, store};
use tauri::{
    AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};

const FLUSH_TIMEOUT: Duration = Duration::from_millis(1500);
const QUIT_ID: &str = "conduit-quit";

static FLUSH_SEQ: AtomicU64 = AtomicU64::new(0);
static EXITING: AtomicBool = AtomicBool::new(false);
static CLOSING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn flush_webview(w: &WebviewWindow) {
    let id = FLUSH_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let script = format!("window.__conduitFlush && window.__conduitFlush({id})");
    if w.eval(&script).is_err() {
        return;
    }
    let deadline = Instant::now() + FLUSH_TIMEOUT;
    while store::last_flush() < id && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn close_after_flush(app: &AppHandle, label: &str) {
    {
        let mut closing = CLOSING.lock().unwrap_or_else(|e| e.into_inner());
        if !closing
            .get_or_insert_with(HashSet::new)
            .insert(label.to_string())
        {
            return;
        }
    }
    let app = app.clone();
    let label = label.to_string();
    std::thread::spawn(move || {
        if let Some(w) = app.get_webview_window(&label) {
            flush_webview(&w);
            let _ = w.destroy();
        }
        if let Some(set) = CLOSING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            set.remove(&label);
        }
    });
}

fn exit_after_flush(app: &AppHandle) {
    if EXITING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        for w in app.webview_windows().values() {
            flush_webview(w);
        }
        app.exit(0);
    });
}

/// A quit that macOS asks for (the Dock's Quit, an AppleEvent, logout) goes straight to
/// `applicationWillTerminate`, after which the webview can no longer save. The app delegate gets
/// `applicationShouldTerminate:` so that quit waits for the page to save first, then goes on
/// (`NSTerminateLater`, so a logout is delayed rather than cancelled).
#[cfg(target_os = "macos")]
mod quit_from_macos {
    use std::sync::OnceLock;

    use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
    use objc2::{msg_send, sel};
    use tauri::{AppHandle, Manager};

    const TERMINATE_NOW: usize = 1;
    const TERMINATE_LATER: usize = 2;

    static APP: OnceLock<AppHandle> = OnceLock::new();

    extern "C-unwind" fn should_terminate(
        _this: &AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
    ) -> usize {
        let Some(app) = APP.get() else {
            return TERMINATE_NOW;
        };
        if super::EXITING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return TERMINATE_NOW;
        }
        let app = app.clone();
        std::thread::spawn(move || {
            for w in app.webview_windows().values() {
                super::flush_webview(w);
            }
            let _ = app.run_on_main_thread(|| unsafe {
                if let Some(ns_app) = AnyClass::get(c"NSApplication") {
                    let shared: *mut AnyObject = msg_send![ns_app, sharedApplication];
                    let _: () = msg_send![shared, replyToApplicationShouldTerminate: Bool::YES];
                }
            });
        });
        TERMINATE_LATER
    }

    pub fn install(app: &AppHandle) {
        let _ = APP.set(app.clone());
        let Some(class) = AnyClass::get(c"TaoAppDelegateParent") else {
            eprintln!(
                "quit: the app delegate was not found; a quit from the Dock will not save first"
            );
            return;
        };
        let imp: Imp = unsafe {
            std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize, Imp>(
                should_terminate,
            )
        };
        // NSApplicationTerminateReply (NSUInteger) applicationShouldTerminate:(NSApplication *)
        let added = unsafe {
            objc2::ffi::class_addMethod(
                class as *const AnyClass as *mut AnyClass,
                sel!(applicationShouldTerminate:),
                imp,
                c"Q@:@".as_ptr(),
            )
        };
        if !added.as_bool() {
            eprintln!("quit: the app delegate already answers applicationShouldTerminate:");
        }
    }
}

#[cfg(target_os = "macos")]
fn install_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind};

    let handle = app.handle();
    let menu = Menu::default(handle)?;
    if let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
        if let Some(quit) = app_menu.items()?.into_iter().last() {
            app_menu.remove(&quit)?;
        }
        let label = format!("Quit {}", handle.package_info().name);
        app_menu.append(&MenuItem::with_id(
            handle,
            QUIT_ID,
            label,
            true,
            Some("CmdOrCtrl+Q"),
        )?)?;
    }
    app.set_menu(menu)?;
    Ok(())
}

/// How long a taken port is tried again at start: long enough for the process being replaced
/// by a restart to let go of it.
const RETAKE_PORT: Duration = Duration::from_millis(2500);

/// What to tell the user when the server could not listen on `port` for a reason other than
/// another program holding it.
fn start_error(port: u16, e: &std::io::Error) -> String {
    format!("Conduit cannot listen on port {port} on this machine ({e}), so it cannot start.")
}

/// `port` is held by another program (or another Conduit, such as a development build). The
/// app cannot open to reach its Settings, so the dialog offers a free port itself: saved, then
/// Conduit restarts on it.
fn port_taken_dialog(app: &AppHandle, port: u16) {
    use tauri_plugin_dialog::{
        DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
    };
    let text = format!(
        "Port {port} is already in use, so Conduit cannot start. Another program holds it, or another Conduit, such as a development build."
    );
    let error = |handle: &AppHandle, message: String| {
        let h = handle.clone();
        handle
            .dialog()
            .message(message)
            .title("Conduit could not start")
            .kind(MessageDialogKind::Error)
            .show(move |_| h.exit(1));
    };
    // A development run keeps its port: its page is served through a proxy fixed to it, so a
    // port saved here would leave every later `pnpm dev` talking to the wrong one.
    let offer = if tauri::is_dev() {
        None
    } else {
        settings::free_port_after(port)
    };
    let Some(free) = offer else {
        return error(app, format!("{text}\n\nQuit it, then open Conduit again."));
    };
    let use_it = format!("Use port {free}");
    let handle = app.clone();
    app.dialog()
        .message(format!(
            "{text}\n\nConduit can use port {free} instead; you can change it later in Settings."
        ))
        .title("Conduit could not start")
        .kind(MessageDialogKind::Error)
        .buttons(MessageDialogButtons::OkCancelCustom(
            use_it.clone(),
            "Quit".into(),
        ))
        .show_with_result(move |choice| {
            let chosen = matches!(&choice, MessageDialogResult::Ok)
                || matches!(&choice, MessageDialogResult::Custom(s) if *s == use_it);
            if !chosen {
                return handle.exit(1);
            }
            match settings::save_port(free) {
                Ok(()) => handle.request_restart(),
                Err(e) => error(&handle, format!("The new port could not be saved ({e}).")),
            }
        });
}

fn main() {
    // run by an assistant client as its hook or headers helper: that, and no window
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = conduit_tauri::hook_cli::dispatch(&args) {
        std::process::exit(code);
    }
    let mut builder = tauri::Builder::default();
    // One Conduit at a time: a second launch brings the open window forward and exits, so two
    // windows never overwrite each other's settings. Not in development, so `tauri dev` is not
    // taken for a second launch; it still needs its port, so quit the installed app first, or
    // give the installed app another port in its Settings.
    // Known gap: two launches in the same instant can both start; the second then reports the
    // port in use. Left so because the plugin decides this, and the port check still stops it.
    if !tauri::is_dev() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .setup(move |app| {
            // The settings, and by default the data, live in the per-user app folder. A debug
            // build keeps both in the folder it runs from, away from the installed app's data.
            let home = if cfg!(debug_assertions) {
                std::env::current_dir()?
            } else {
                app.path().app_data_dir()?
            };
            let _ = std::fs::create_dir_all(&home);
            // secrets are kept in the Keychain under this app's identifier, so a test build with
            // another identifier keeps its own
            conduit_tauri::server::keychain::use_system(&app.config().identifier);
            // `tauri dev` serves the page through a Vite proxy fixed to the default port, so a
            // development run keeps it whatever is saved.
            let run = settings::start(
                home.join("conduit-settings.json"),
                home.clone(),
                settings::Overrides {
                    port: tauri::is_dev().then_some(settings::DEFAULT_PORT),
                    data_dir: None,
                },
            );
            let port = run.port;
            // A development run is restarted by whoever started it (`tauri dev`): a copy started
            // from here would be one the dev tooling no longer controls.
            if !tauri::is_dev() {
                let handle = app.handle().clone();
                settings::set_restart(move || handle.request_restart());
            }

            #[cfg(target_os = "macos")]
            install_menu(app)?;
            #[cfg(target_os = "macos")]
            quit_from_macos::install(app.handle());

            // The server reports a failure to listen (the port is taken, say) on `failed`; then
            // there is nothing for a window to show, so say why and stop.
            let (failed_tx, failed) = std::sync::mpsc::channel::<std::io::Error>();
            std::thread::spawn(move || {
                let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
                rt.block_on(async move {
                    // Right after a restart the old process may still hold the port for a moment,
                    // so a taken port is tried again briefly before it counts.
                    let began = Instant::now();
                    loop {
                        match conduit_tauri::server::serve(port).await {
                            Err(e)
                                if e.kind() == std::io::ErrorKind::AddrInUse
                                    && began.elapsed() < RETAKE_PORT =>
                            {
                                tokio::time::sleep(Duration::from_millis(200)).await;
                            }
                            Err(e) => {
                                eprintln!("server error: {e}");
                                let _ = failed_tx.send(e);
                                return;
                            }
                            Ok(()) => return,
                        }
                    }
                });
            });

            // Wait until this server has bound the port before the webview navigates (no
            // connection-refused splash on a cold start). Its own bind is what counts: a check
            // that something accepts on the port would also pass for the program holding it.
            loop {
                let why = match failed.try_recv() {
                    Ok(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        port_taken_dialog(app.handle(), port);
                        return Ok(());
                    }
                    Ok(e) => Some(start_error(port, &e)),
                    // the server thread ended without a word (a panic): nothing will answer
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some("Conduit's server stopped while starting, so Conduit cannot start.".to_string())
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                };
                if let Some(why) = why {
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(why)
                        .title("Conduit could not start")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
                if conduit_tauri::server::listening() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }

            // The window is built here rather than from the config so it can carry this launch's
            // session key: set as a cookie before any page script runs, it goes with every API
            // request the UI makes (fetch, streams and WebSockets alike), and nothing else on the
            // machine can get it. In development the page comes from the Vite dev server, which
            // forwards the cookie; a cookie belongs to the host, not the port.
            // Only Conduit's own page gets the key: the script runs on every page the window
            // loads, so it checks the origin first (the app's port, or the Vite dev server's).
            let dev_port = if tauri::is_dev() { " || location.port === '5188'" } else { "" };
            let script = format!(
                "if (location.hostname === 'localhost' && (location.port === '{port}'{dev_port})) document.cookie = \"{}={}; path=/; SameSite=Strict\";",
                conduit_tauri::server::SESSION_COOKIE,
                conduit_tauri::server::session_key()
            );
            let page: tauri::Url = format!("http://localhost:{port}/")
                .parse()
                .expect("a localhost URL parses");
            // Conduit before 1.2 kept everything, secrets included, in the webview's own storage,
            // one copy per port it ever ran on. The first start of this version clears all of the
            // webview's data, every port's, then opens the page: the clearing is done before the
            // page sets its session cookie. A file marks it done.
            let cleared = home.join(".webview-cleared-v1");
            let clear_first = !tauri::is_dev() && !cleared.exists();
            let url = if tauri::is_dev() {
                WebviewUrl::App("index.html".into())
            } else if clear_first {
                WebviewUrl::External("about:blank".parse().expect("about:blank parses"))
            } else {
                WebviewUrl::External(page.clone())
            };
            let window = WebviewWindowBuilder::new(app, "main", url)
                .title("conduit")
                .inner_size(1280.0, 820.0)
                .initialization_script(&script)
                .build()?;
            if clear_first {
                if let Err(e) = window.clear_all_browsing_data() {
                    eprintln!("webview: its old data could not be cleared ({e})");
                }
                let _ = std::fs::write(&cleared, "");
                let w = window.clone();
                std::thread::spawn(move || {
                    // the store removes the data on its own queue; give it a moment
                    std::thread::sleep(Duration::from_millis(1500));
                    let _ = w.navigate(page);
                });
            }
            // a restart of the installed app launches it in the background; bring it forward
            window.set_focus()?;
            Ok(())
        })
        .on_menu_event(|app, event| {
            if event.id() == QUIT_ID {
                exit_after_flush(app);
            }
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if EXITING.load(Ordering::SeqCst) {
                    return;
                }
                api.prevent_close();
                close_after_flush(window.app_handle(), window.label());
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app, event| {
        // commands run in their own process groups, which nothing else would end
        if let RunEvent::Exit = event {
            conduit_tauri::server::operate::commands::stop_all();
            // the assistants' sessions outlive Conduit for a while: their assistants carry on
            // with them once it is back (they end when none comes back, see `end_idle`)
            conduit_tauri::server::ai::panel::sessions::leave_for_restart();
        }
        if let RunEvent::ExitRequested { api, code, .. } = event {
            // A restart goes straight through: the page saved before asking for it, and a flush
            // here would wait on the webview from the thread it needs.
            if code == Some(tauri::RESTART_EXIT_CODE) {
                return;
            }
            if !EXITING.load(Ordering::SeqCst) && !app.webview_windows().is_empty() {
                api.prevent_exit();
                exit_after_flush(app);
            }
        }
    });
}
