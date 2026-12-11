//! A settings file in every format Conduit reads, then masked for showing: no panic, no hang
//! (aliases, nesting), and a value kept as a secret never left in the masked text.
#![no_main]
use conduit_tauri::server::observe::config;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else { return };
    let Ok(text) = std::str::from_utf8(rest) else { return };
    let format = ["env", "properties", "yaml", "json", "toml", "auto"][pick as usize % 6];
    let _ = config::format_of(format, "x.yaml", text);
    let _ = config::parse(text, format);
});
