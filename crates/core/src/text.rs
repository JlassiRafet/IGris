//! Text from agents and repos, made safe to print in a terminal.

/// Shows every control character (C0, DEL, C1) and every bidirectional-control character as
/// a visible escape such as `\u{1b}`, so a terminal interprets nothing and nothing is hidden.
/// Everything else is kept as it is. The one sanitizer for every client (the CLI now, the TUI
/// later).
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let bidi = matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        );
        if c.is_control() || bidi {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn escapes_and_controls_show_but_never_act() {
        assert_eq!(clean("\x1b[31mred\x1b[0m"), "\\u{1b}[31mred\\u{1b}[0m");
        assert_eq!(clean("\x1b]0;title\x07"), "\\u{1b}]0;title\\u{7}");
        assert_eq!(clean("a\u{9b}31mb"), "a\\u{9b}31mb", "C1 CSI");
        assert_eq!(clean("tab\there\nline\r"), "tab\\u{9}here\\u{a}line\\u{d}");
        assert_eq!(clean("\u{7f}"), "\\u{7f}");
        assert_eq!(
            clean("abc\u{202e}fed"),
            "abc\\u{202e}fed",
            "right-to-left override"
        );
        assert_eq!(clean("\u{2066}x\u{2069}"), "\\u{2066}x\\u{2069}");
    }

    #[test]
    fn ordinary_text_is_kept_whole() {
        for s in [
            "cargo test --release",
            "naïve café 日本語 ✓",
            "path/with spaces/€.txt",
            "",
        ] {
            assert_eq!(clean(s), s);
        }
    }
}
