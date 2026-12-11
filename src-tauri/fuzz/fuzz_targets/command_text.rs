//! A registered command's text: the lexer and the "runs its arguments" rule never panic.
#![no_main]
use conduit_tauri::server::operate::commands::fuzz;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = fuzz::evaluates(text);
        let _ = fuzz::placeholders(text);
    }
});
