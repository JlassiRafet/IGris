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

/// `clean`, but line breaks and tabs stay, for a text of many lines.
pub fn clean_lines(s: &str) -> String {
    let line = |l: &str| l.split('\t').map(clean).collect::<Vec<_>>().join("\t");
    s.lines().map(line).collect::<Vec<_>>().join("\n")
}

/// `clean`, then cut to at most `max` characters, ending in `…` when cut. For one-line
/// display such as a commit subject; the whole text belongs somewhere the user can open.
pub fn clean_clip(s: &str, max: usize) -> String {
    let c = clean(s);
    if c.chars().count() <= max {
        return c;
    }
    let mut cut: String = c.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::{clean, clean_clip};

    #[test]
    fn clip_cleans_then_caps_by_characters() {
        assert_eq!(clean_clip("short", 10), "short");
        assert_eq!(clean_clip("exactly10!", 10), "exactly10!");
        assert_eq!(clean_clip("éééééééééééé", 5), "éééé…");
        assert_eq!(clean_clip("\x1b[2Jabc", 8), "\\u{1b}[…");
    }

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
