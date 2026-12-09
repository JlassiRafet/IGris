//! `igris events`: the events of every task under the IGris home on one stream, one JSON object per
//! line, for something that tells you when a task needs you (a script, a push-notification tool).
//!
//! Each line is the task's own event (see `igris_core::events`) in an envelope: `v` (the format
//! version, 1), `id` (`<run>:<seq>`, stable, the key to dedupe on), `seq` (the line number in that
//! task's event file, from 1), `repo` (the repository's folder name) and `text` (one sentence of at
//! most 120 characters). `text` is built by IGris from fixed templates around the event's reason,
//! cut and cleaned. It holds no task text and no agent screen text, but a reason can name a file.
//! Only the fields each event is known to have are passed on. Events are recorded best effort (one
//! that could not be written is not replayed), and a run of this command can print a task's event
//! after a newer one from another task, so after a restart read with a `--since` a minute early
//! and drop the ids you already have.
use crate::clean::strip_escapes;
use igris_core::events;
use igris_core::orchestrate::{load_report, valid_id};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::error::Error;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

const REASON_CHARS: usize = 80;
const TEXT_CHARS: usize = 120;

/// What the stream has read of one task: whole lines seen, the bytes they take, and the file size
/// at that read.
#[derive(Default)]
struct Seen {
    lines: usize,
    offset: u64,
    len: u64,
    repo: Option<String>,
}

pub fn run(home: &Path, follow: bool, since: u64, all: bool) -> Result<(), Box<dyn Error>> {
    let mut seen: HashMap<String, Seen> = HashMap::new();
    loop {
        let mut batch: Vec<(u64, String, usize, String)> = Vec::new();
        for run in runs(home) {
            let st = seen.entry(run.clone()).or_default();
            for (seq, ts, line) in fresh(home, &run, st, since, all) {
                batch.push((ts, run.clone(), seq, line));
            }
        }
        batch.sort();
        for (.., line) in &batch {
            // Not `print_line`: a closed pipe (`| head -1`) must end the stream, not be ignored.
            match writeln!(std::io::stdout(), "{line}") {
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                r => r?,
            }
        }
        if !follow {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// The task ids that have a folder under `runs/`.
fn runs(home: &Path) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(home.join("runs")) else {
        return Vec::new();
    };
    // `file_type` does not follow links: a link in the place of a task folder is not a task.
    dir.filter_map(|e| {
        let e = e.ok()?;
        e.file_type()
            .ok()?
            .is_dir()
            .then_some(e.file_name().into_string().ok()?)
    })
    .filter(|id| valid_id(id))
    .collect()
}

/// The new complete lines of one task's event file as `(seq, ts, envelope)`, filtered.
fn fresh(
    home: &Path,
    run: &str,
    st: &mut Seen,
    since: u64,
    all: bool,
) -> Vec<(usize, u64, String)> {
    // The handle is checked, not the path: a FIFO put in the file's place must not stall the stream.
    let Ok(mut file) = events::open_regular(&events::path(home, run)) else {
        return Vec::new();
    };
    let len = file.metadata().map_or(0, |m| m.len());
    if len == st.len {
        return Vec::new();
    }
    // A file shorter than what was read was replaced: start it over.
    if len < st.offset {
        st.lines = 0;
        st.offset = 0;
    }
    // Read only what is new. A line still being written has no newline yet: it is read again on
    // the next pass, from where the last whole line ended.
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(st.offset)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    st.len = len;
    let lines: Vec<&[u8]> = bytes
        .split_inclusive(|b| *b == b'\n')
        .filter(|l| l.ends_with(b"\n"))
        .collect();
    let first = st.lines;
    st.lines += lines.len();
    st.offset += lines.iter().map(|l| l.len() as u64).sum::<u64>();
    let mut out = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let seq = first + i + 1;
        let Some(Value::Object(fields)) = crate::log::parse_line(raw) else {
            continue;
        };
        let Some(ts) = fields
            .get("ts")
            .and_then(Value::as_u64)
            .filter(|t| *t >= since)
        else {
            continue;
        };
        if !all && !is_default(&fields) {
            continue;
        }
        let repo = st.repo.get_or_insert_with(|| repo_of(home, run)).clone();
        out.push((seq, ts, envelope(run, seq, &repo, fields).to_string()));
    }
    out
}

/// The events that need you or end a task: the ones worth a notification.
fn is_default(fields: &Map<String, Value>) -> bool {
    match fields.get("event").and_then(Value::as_str) {
        Some("needs_approval" | "blocked" | "done" | "failed" | "merged") => true,
        Some("checks_result") => fields.get("exit").and_then(Value::as_i64) != Some(0),
        _ => false,
    }
}

/// The folder name of the task's repository: its path says too much about the machine.
fn repo_of(home: &Path, run: &str) -> String {
    load_report(home, run)
        .ok()
        .and_then(|r| r.repo.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map_or_else(|| "unknown".into(), |n| clean(&n, 40))
}

/// The fields each event is written with (see `igris_core::events`); the reason is in `text`.
fn keep(event: &str) -> &'static [&'static str] {
    match event {
        "decided" => &["decisions"],
        "files_changed" => &["files"],
        "review_verdict" => &["verdict", "round"],
        "checks_result" => &["exit"],
        "needs_approval" => &["head", "files"],
        "blocked" => &["waiting"],
        "done" => &["head"],
        _ => &[],
    }
}

fn envelope(run: &str, seq: usize, repo: &str, source: Map<String, Value>) -> Value {
    let text = text(run, repo, &source);
    let event = source.get("event").and_then(Value::as_str).unwrap_or("");
    let mut fields = Map::new();
    for key in ["ts", "run", "event"].iter().chain(keep(event)) {
        if let Some(v) = source.get(*key) {
            fields.insert((*key).into(), v.clone());
        }
    }
    fields.insert("v".into(), json!(1));
    fields.insert("id".into(), json!(format!("{run}:{seq}")));
    fields.insert("seq".into(), json!(seq));
    fields.insert("repo".into(), json!(repo));
    fields.insert("text".into(), json!(text));
    Value::Object(fields)
}

fn text(run: &str, repo: &str, f: &Map<String, Value>) -> String {
    let reason = clean(
        f.get("reason").and_then(Value::as_str).unwrap_or(""),
        REASON_CHARS,
    );
    let commit = f
        .get("head")
        .and_then(Value::as_str)
        .map(|h| format!(" (commit {})", h.chars().take(7).collect::<String>()))
        .unwrap_or_default();
    let who = format!("{repo} {run}");
    let sentence = match f.get("event").and_then(Value::as_str).unwrap_or("") {
        "needs_approval" => format!("{who} needs your yes: {reason}{commit}"),
        "blocked" => format!("{who} is blocked: {reason}"),
        "failed" => format!("{who} failed: {reason}"),
        "done" => format!("{who} is done and checked{commit}"),
        "merged" => format!("{who} merged"),
        "checks_result" => match f.get("exit").and_then(Value::as_i64) {
            Some(0) => format!("{who}: the checks passed"),
            Some(n) => format!("{who}: the checks failed (exit {n})"),
            None => format!("{who}: the checks timed out"),
        },
        other => format!("{who}: {}", clean(other, 40)),
    };
    clean(&sentence, TEXT_CHARS)
}

/// One line of printable text, at most `max` characters: escape sequences are dropped, other
/// control characters become spaces, runs of spaces become one, and a cut ends with `...`.
fn clean(s: &str, max: usize) -> String {
    let flat: String = strip_escapes(s)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let cut: String = flat.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn text_follows_the_templates_and_never_carries_escapes_or_more_than_120_characters() {
        let f = obj(json!({
            "event": "needs_approval",
            "reason": "it touches \u{1b}[31mauth/\u{1b}[0m\nand more",
            "head": "1a2b3c4d5e6f7a8b",
        }));
        let t = text("t1-ab", "igris", &f);
        assert_eq!(
            t,
            "igris t1-ab needs your yes: it touches auth/ and more (commit 1a2b3c4)"
        );
        assert!(!t.chars().any(char::is_control));
        let long = obj(json!({ "event": "failed", "reason": "x".repeat(500) }));
        let t = text("t1-ab", &"r".repeat(40), &long);
        assert!(t.chars().count() <= TEXT_CHARS, "{t}");
        assert!(t.ends_with("..."));
    }

    #[test]
    fn only_the_events_worth_a_notification_are_default() {
        let d = |v: Value| is_default(&obj(v));
        assert!(d(json!({"event": "needs_approval"})));
        assert!(d(json!({"event": "merged"})));
        assert!(d(json!({"event": "checks_result", "exit": 1})));
        assert!(d(json!({"event": "checks_result", "exit": null})));
        assert!(!d(json!({"event": "checks_result", "exit": 0})));
        assert!(!d(json!({"event": "review_verdict"})));
        assert!(!d(json!({"event": "decided"})));
    }
}
