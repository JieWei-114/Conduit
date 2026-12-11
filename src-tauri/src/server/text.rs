//! Small text helpers more than one part of the server writes with.

/// `n` and the word, one or many: "1 step", "3 steps".
pub fn counted(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// `s` quoted for a POSIX shell: single quotes when it has no control characters, otherwise
/// `$'…'` with escapes, so a newline in a value never becomes a line break in the command.
pub fn shell_quote(s: &str) -> String {
    if !s.chars().any(|c| c.is_control()) {
        return format!("'{}'", s.replace('\'', "'\\''"));
    }
    let mut out = String::from("$'");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("\\x{b:02x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_says_one_or_many() {
        assert_eq!(counted(0, "row"), "0 rows");
        assert_eq!(counted(1, "row"), "1 row");
        assert_eq!(counted(2, "row"), "2 rows");
    }

    #[test]
    fn plain_text_is_single_quoted() {
        assert_eq!(shell_quote("/a b/c"), "'/a b/c'");
        assert_eq!(shell_quote("/it's"), "'/it'\\''s'");
        assert_eq!(shell_quote("$(id)`x`"), "'$(id)`x`'");
    }

    #[test]
    fn control_characters_are_escaped_never_written_raw() {
        assert_eq!(shell_quote("a\nb"), "$'a\\nb'");
        assert_eq!(shell_quote("it's\r\t\\"), "$'it\\'s\\r\\t\\\\'");
        assert_eq!(shell_quote("x\u{1b}[0m\u{0}"), "$'x\\x1b[0m\\x00'");
        assert!(!shell_quote("a\nb\rc\u{7f}").chars().any(|c| c.is_control()));
    }
}
