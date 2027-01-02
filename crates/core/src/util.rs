//! Timestamps and task ids, without extra crates.

use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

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
}
