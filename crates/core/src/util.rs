//! Timestamps and task ids, without extra crates.

use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::text::clean;

/// Now as RFC 3339 UTC with milliseconds, e.g. `2026-12-16T20:00:00.000Z`.
pub fn now() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    rfc3339(d.as_secs() as i64, d.subsec_millis())
}

/// A running program, as `ps` shows it.
pub struct Process {
    pub pid: i32,
    pub group: i32,
    pub args: String,
}

/// Every running program. Blocking.
pub fn processes() -> std::io::Result<Vec<Process>> {
    // By its full path: a `ps` of the repo IGris is in is never run.
    let out = std::process::Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,pgid=,args="])
        .output()?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!(
            "ps ended with {}",
            out.status
        )));
    }
    let process = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (group, args) = rest.trim_start().split_once(' ')?;
        Some(Process {
            pid: pid.parse().ok()?,
            group: group.parse().ok()?,
            args: args.to_owned(),
        })
    };
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text.lines().filter_map(process).collect())
}

pub fn rfc3339(secs: i64, millis: u32) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Task id: the first 4 words of the text as a slug (at most 24 ASCII chars), `-`, 4 hex.
pub fn task_id(text: &str) -> std::io::Result<String> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .take(4)
        .collect();
    let mut slug = words.join("-");
    slug.truncate(24);
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "task" } else { slug };
    let mut r = [0u8; 2];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut r)?;
    Ok(format!("{slug}-{:02x}{:02x}", r[0], r[1]))
}

/// The most characters a task's title has.
const TITLE_MAX: usize = 72;

/// What a task is called on the screen: the first sentence of its text's first line, cleaned
/// for a terminal and cut at a word; the id when the text has nothing to show.
pub fn task_title(text: &str, id: &str) -> String {
    let mut title = String::new();
    let mut lines = text.split(['\n', '\r']);
    let line = lines.find(|l| !l.trim().is_empty()).unwrap_or_default();
    for word in line.split_whitespace() {
        // These end a sentence without a space after them.
        let end = word.find(['。', '！', '？']);
        let end = end.and_then(|i| Some(i + word[i..].chars().next()?.len_utf8()));
        let first = title.is_empty();
        if !first {
            title.push(' ');
        }
        // No more of a word than can show: the text may be one of any length.
        let shown = &word[..end.unwrap_or(word.len())];
        let shown: String = shown.chars().take(TITLE_MAX + 1).collect();
        title.push_str(&clean(&shown));
        if end.is_some() || ends_sentence(word, first) || title.chars().count() > TITLE_MAX {
            break;
        }
    }
    if title.is_empty() {
        return id.to_owned();
    }
    cut_at_word(title)
}

/// Whether a sentence ends with this word. The dot of a list's number ("1."), of an
/// abbreviation ("e.g.") or of a path (".", "..") ends none, nor do three.
fn ends_sentence(word: &str, first: bool) -> bool {
    let word = word.trim_end_matches(['"', '\'', ')', ']', '*', '_', '`', '”', '’', '»']);
    if word.ends_with(['!', '?']) {
        return true;
    }
    let Some(word) = word.strip_suffix('.') else {
        return false;
    };
    let word = word.trim_start_matches(|c: char| !c.is_alphanumeric());
    let numbers_a_list = first && word.chars().all(|c| c.is_ascii_digit());
    let letter = |part: &str| part.chars().count() == 1 && part.chars().all(char::is_alphabetic);
    let abbreviates = word.contains('.') && word.split('.').all(letter);
    !(word.is_empty() || word.ends_with('.') || numbers_a_list || abbreviates)
}

/// At most `TITLE_MAX` characters, ending in `…` after a whole word when cut; a first word too
/// long by itself is cut inside.
fn cut_at_word(title: String) -> String {
    if title.chars().count() <= TITLE_MAX {
        return title;
    }
    let head: String = title.chars().take(TITLE_MAX - 1).collect();
    let whole = title[head.len()..].starts_with(' ');
    let words = head.rsplit_once(' ').filter(|_| !whole);
    format!("{}…", words.map_or(head.as_str(), |(words, _)| words))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_known_dates() {
        assert_eq!(rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(951_782_400, 5), "2000-02-29T00:00:00.005Z");
        assert_eq!(rfc3339(1_797_451_200, 999), "2026-12-16T20:00:00.999Z");
    }

    #[test]
    fn task_ids_are_slugs_plus_hex() {
        let id = task_id("Fix the login bug, please now").unwrap();
        assert!(
            id.starts_with("fix-the-login-bug-") && id.len() == "fix-the-login-bug-".len() + 4,
            "{id}"
        );
        let long = task_id("Supercalifragilistic expialidocious words here").unwrap();
        assert!(long.len() <= 24 + 5 && !long.contains("--"), "{long}");
        assert!(task_id("¿¡ !!").unwrap().starts_with("task-"));
    }

    #[test]
    fn a_title_is_the_first_sentence_or_line_of_the_text() {
        for (text, want) in [
            ("fix the login bug", "fix the login bug"),
            ("Fix the login bug. Then add a test.", "Fix the login bug."),
            ("fix it. then test it", "fix it."),
            ("Why does it fail? Find out.", "Why does it fail?"),
            ("Say \"stop.\" Then go on.", "Say \"stop.\""),
            (
                "\n \r\n  Add CSV\texport \u{a0} now\r\nand more",
                "Add CSV export now",
            ),
            ("first\rsecond", "first"),
            // A dot inside a word, an abbreviation or a list's number ends no sentence.
            (
                "Read AGENTS.md and bump 0.5.1 to 0.6",
                "Read AGENTS.md and bump 0.5.1 to 0.6",
            ),
            (
                "Use a crate, e.g. serde, for it. Now.",
                "Use a crate, e.g. serde, for it.",
            ),
            ("1. Fix the build. 2. Ship", "1. Fix the build."),
            ("Run git add . and commit", "Run git add . and commit"),
            ("Wait... then go", "Wait... then go"),
            ("修复登录。然后测试。", "修复登录。"),
        ] {
            assert_eq!(task_title(text, "t-1a2b"), want, "{text:?}");
        }
    }

    #[test]
    fn a_title_shows_controls_and_is_the_id_when_nothing_is_left() {
        assert_eq!(
            task_title("fix \x1b[2J \u{202e}it\x07", "t-1a2b"),
            "fix \\u{1b}[2J \\u{202e}it\\u{7}"
        );
        for text in ["", "  \n\t\r\n ", "\u{2028}"] {
            assert_eq!(task_title(text, "t-1a2b"), "t-1a2b", "{text:?}");
        }
    }

    #[test]
    fn a_long_title_is_cut_at_a_word_to_72_characters() {
        let whole = format!("{} {}", "a".repeat(35), "é".repeat(36));
        assert_eq!(whole.chars().count(), 72);
        assert_eq!(task_title(&whole, "t"), whole);
        let more = format!("{whole} b");
        assert_eq!(task_title(&more, "t"), format!("{}…", "a".repeat(35)));
        // 71 characters and the ellipsis just fit.
        let fits = format!("{} {} more words", "a".repeat(35), "é".repeat(35));
        let cut = task_title(&fits, "t");
        assert_eq!(cut, format!("{} {}…", "a".repeat(35), "é".repeat(35)));
        assert_eq!(cut.chars().count(), 72);
        // One word too long is cut inside it; cleaning can make it longer.
        for word in ["x".repeat(500_000), "\x07".repeat(100)] {
            let cut = task_title(&word, "t");
            assert_eq!(cut.chars().count(), 72);
            assert!(cut.ends_with('…'), "{cut}");
        }
    }
}
