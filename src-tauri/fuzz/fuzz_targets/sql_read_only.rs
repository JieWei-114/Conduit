//! The read-only check of a DB query. Besides not panicking: text with no quotes, comments or
//! brackets followed by `; DELETE FROM t` is always refused (nothing in front of it can hide it).
#![no_main]
use conduit_tauri::server::data::db::fuzz;
use libfuzzer_sys::fuzz_target;

const DRIVERS: [&str; 5] = ["postgres", "mysql", "clickhouse", "mongodb", "redis"];

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else { return };
    let Ok(text) = std::str::from_utf8(rest) else { return };
    let driver = DRIVERS[pick as usize % DRIVERS.len()];
    let _ = fuzz::read_only_refusal(driver, text);
    if matches!(driver, "postgres" | "mysql" | "clickhouse")
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b" _,.;=*<>+".contains(&b))
    {
        let q = format!("{text}; DELETE FROM t");
        assert!(fuzz::read_only_refusal(driver, &q).is_some(), "{driver} let through: {q:?}");
    }
});
