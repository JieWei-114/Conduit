//! A /metrics body or a command's table, as a hostile service could send it.
#![no_main]
use conduit_tauri::server::observe::metrics;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = metrics::parse_exposition(text);
        let _ = metrics::parse_table(text);
    }
});
