//! What a hostile database server could send back: Postgres binary values of every type, a
//! ClickHouse body, a connection string. None may panic.
#![no_main]
use conduit_tauri::server::data::{db::fuzz, redis};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.len() < 4 {
        return;
    }
    let oid = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) % 4100;
    fuzz::pg_value(oid, &data[4..]);
    if let Ok(text) = std::str::from_utf8(&data[4..]) {
        fuzz::pg_target(text);
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        fuzz::ch_parse("JSONCompactEachRowWithNamesAndTypes", &lines);
        fuzz::ch_parse("TabSeparated", &lines);
        let args: Vec<String> = text.split(' ').map(str::to_string).collect();
        redis::fuzz::options_and_counts(&args);
    }
});
