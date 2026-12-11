//! What goes to the assistant: masking text and JSON never panics, and a password written as
//! `password=<value>` at the start of a line is never left in the masked text.
#![no_main]
use conduit_tauri::server::{ai::mask, keychain, observe::logs};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = logs::fuzz::split_lines(data);
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = mask::fuzz::credentials_in_text(text);
    mask::fuzz::userinfo_password(text);
    let _ = mask::mask_text_for_ai(text);
    keychain::fuzz::string_spans(text);
    let _ = keychain::marker_ids(text);
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        let _ = mask::mask_for_ai(v.clone());
        let _ = keychain::take_out(v, true);
    }
    // a value shaped like a password, after a line that may say anything
    let secret = "Zq7Xw9Pv3Lk2";
    let masked = mask::fuzz::credentials_in_text(&format!("{text}\npassword={secret}\n"));
    assert!(!masked.contains(secret), "password left in: {masked:?}");
});
