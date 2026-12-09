//! `igris events`: the events of every task under the IGris home on one stream, one JSON object per
//! line, for something that tells you when a task needs you (a script, a push-notification tool).
//!
//! Each line is a known event of one task in an envelope: `v` (the format version, 1), `id`
//! (`<run>:<seq>`), `seq` (the line number in that task's event file, from 1), `run` (the task's
//! folder name), `repo` (the repository's folder name) and `text` (one sentence of at most 120
//! characters). The event file is read as untrusted data: an event is kept only if its name is
//! known, and only fields of the type and shape that event is written with are passed on (a commit
//! as hex, a count, a word from a short list). `text` is fixed wording: no free-form text of the
//! event file is passed on, so what a reason or a tool said never reaches a notifier. A reason
//! is only recognised as one of IGris's own kinds (a risky word, risky files, a model's doubt).
//!
//! `id` is stable for an event file that is only ever appended to. A replaced file is noticed by
//! its identity where the system gives one (Unix) and otherwise only when it is shorter than what
//! was read; a file cut and grown past the read position between two reads is not noticed. When it
//! is noticed the stream says so on stderr and starts the file again, and ids can repeat. Within
//! one task the order is the file's. Across tasks it follows the clock inside one read of up to
//! 256 KiB per task; a larger backlog arrives chunk by chunk. A reader that wants to catch up
//! after a restart reads everything again and drops the ids it has seen.
use crate::clean::strip_escapes;
use igris_core::events;
use igris_core::orchestrate::{load_report, valid_id};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::error::Error;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

const TEXT_CHARS: usize = 120;
/// The largest task report that is read to find the repository's name.
const REPORT_BYTES: u64 = 4 * 1024 * 1024;
/// What one read takes from one file: memory stays bounded however large the file is.
const READ_BYTES: u64 = 256 * 1024;
/// A line longer than this is not an event IGris wrote: it is skipped, and counted as a line.
const LINE_BYTES: usize = 64 * 1024;

/// What the stream has read of one task.
#[derive(Default)]
struct Seen {
    /// Whole lines passed, including skipped ones: the `seq` of the next is `lines + 1`.
    lines: usize,
    /// Bytes passed: everything up to the end of the last whole line, and a skipped long line.
    offset: u64,
    /// The rest of a line longer than `LINE_BYTES` is being skipped.
    discarding: bool,
    /// Which file this was (device and inode on Unix), to notice a replacement.
    file: Option<(u64, u64)>,
    repo: Option<String>,
}

pub fn run(home: &Path, follow: bool, since: u64, all: bool) -> Result<(), Box<dyn Error>> {
    let mut seen: HashMap<String, Seen> = HashMap::new();
    loop {
        let mut batch: Vec<(u64, String, usize, String)> = Vec::new();
        let mut more = false;
        for run in runs(home) {
            let st = seen.entry(run.clone()).or_default();
            let (lines, behind) = fresh(home, &run, st, since, all);
            more |= behind;
            for (seq, ts, line) in lines {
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
        if more {
            continue;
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

/// Which file a handle is, where the system says (device and inode).
fn identity(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

/// The new complete lines of one task's event file as `(seq, ts, envelope)`, filtered, from one
/// bounded read; and whether more of the file is waiting.
fn fresh(
    home: &Path,
    run: &str,
    st: &mut Seen,
    since: u64,
    all: bool,
) -> (Vec<(usize, u64, String)>, bool) {
    // The handle is checked, not the path: a FIFO put in the file's place must not stall the
    // stream, and a link in the place of the file or of its folder is refused.
    let Ok(mut file) = events::open_events(home, run) else {
        return (Vec::new(), false);
    };
    let Ok(meta) = file.metadata() else {
        return (Vec::new(), false);
    };
    let (len, id) = (meta.len(), identity(&meta));
    // A different file, or a shorter one than what was read, is a replacement: start it over.
    if (st.file.is_some() && id != st.file) || len < st.offset {
        if st.lines > 0 || st.offset > 0 {
            eprintln!(
                "igris events: the event file of {run} was replaced or cut short; reading it again from its start, so ids may repeat"
            );
        }
        *st = Seen {
            repo: st.repo.take(),
            ..Seen::default()
        };
    }
    st.file = id;
    if len == st.offset {
        return (Vec::new(), false);
    }
    // Read only what is new, and no more than one chunk. A line still being written has no
    // newline yet: it is read again on the next pass, from where the last whole line ended.
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(st.offset)).is_err()
        || file.take(READ_BYTES).read_to_end(&mut bytes).is_err()
    {
        return (Vec::new(), false);
    }
    // A full chunk may have more behind it. A short one is the end of the file, even when it ends
    // in a line still being written: that must not make the caller read again at once.
    let full = bytes.len() as u64 == READ_BYTES;
    let mut start = 0;
    if st.discarding {
        match bytes.iter().position(|b| *b == b'\n') {
            // The long line ends here; it counts as one line.
            Some(i) => {
                st.discarding = false;
                st.lines += 1;
                st.offset += i as u64 + 1;
                start = i + 1;
            }
            None => {
                st.offset += bytes.len() as u64;
                return (Vec::new(), full && st.offset < len);
            }
        }
    }
    let lines: Vec<&[u8]> = bytes[start..]
        .split_inclusive(|b| *b == b'\n')
        .filter(|l| l.ends_with(b"\n"))
        .collect();
    let first = st.lines;
    st.lines += lines.len();
    let used: usize = lines.iter().map(|l| l.len()).sum();
    st.offset += used as u64;
    // What follows the last newline is a line in progress, unless it is already too long.
    let rest = bytes.len() - start - used;
    if rest >= LINE_BYTES {
        st.discarding = true;
        st.offset += rest as u64;
    }
    let mut out = Vec::new();
    // A clock that went back must not reverse the order of one task's events.
    let mut floor = 0;
    for (i, raw) in lines.iter().enumerate() {
        let seq = first + i + 1;
        if raw.len() > LINE_BYTES {
            continue;
        }
        let Some(Value::Object(fields)) = crate::log::parse_line(raw) else {
            continue;
        };
        let Some(ts) = fields.get("ts").and_then(Value::as_u64) else {
            continue;
        };
        floor = floor.max(ts);
        if ts < since || !is_known(&fields) || (!all && !is_default(&fields)) {
            continue;
        }
        let repo = st.repo.get_or_insert_with(|| repo_of(home, run)).clone();
        if let Some(env) = envelope(run, seq, &repo, ts, &fields) {
            out.push((seq, floor, env.to_string()));
        }
    }
    (out, full && st.offset < len)
}

fn event_name(fields: &Map<String, Value>) -> &str {
    fields.get("event").and_then(Value::as_str).unwrap_or("")
}

/// An event IGris writes.
fn is_known(fields: &Map<String, Value>) -> bool {
    matches!(
        event_name(fields),
        "decided"
            | "build_started"
            | "files_changed"
            | "review_verdict"
            | "checks_result"
            | "needs_approval"
            | "blocked"
            | "done"
            | "failed"
            | "merged"
    )
}

/// The events that need you or end a task: the ones worth a notification.
fn is_default(fields: &Map<String, Value>) -> bool {
    match event_name(fields) {
        "needs_approval" | "blocked" | "done" | "failed" | "merged" => true,
        "checks_result" => fields.get("exit").and_then(Value::as_i64) != Some(0),
        _ => false,
    }
}

/// The folder name of the task's repository: its path says too much about the machine.
fn repo_of(home: &Path, run: &str) -> String {
    // A report is read whole: not one that is far bigger than any IGris writes.
    let small = std::fs::metadata(home.join("tasks").join(format!("{run}.json")))
        .is_ok_and(|m| m.len() <= REPORT_BYTES);
    if !small {
        return "unknown".into();
    }
    load_report(home, run)
        .ok()
        .and_then(|r| r.repo.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map_or_else(|| "unknown".into(), |n| clean(&n, 40))
}

/// A commit id as the hex it is, or nothing.
fn hex(v: Option<&Value>) -> Option<String> {
    let h = v?.as_str()?;
    ((7..=64).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| h.to_ascii_lowercase())
}

fn count(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        // A list of files is passed on as how many there are, never as names.
        Value::Array(a) => Some(a.len() as u64),
        _ => None,
    }
}

fn word<'a>(v: Option<&'a Value>, allowed: &[&str]) -> Option<&'a str> {
    let w = v?.as_str()?;
    allowed.contains(&w).then_some(w)
}

/// The envelope of one event, built field by field from what that event is written with.
fn envelope(run: &str, seq: usize, repo: &str, ts: u64, f: &Map<String, Value>) -> Option<Value> {
    let event = event_name(f);
    let mut out = Map::new();
    match event {
        "decided" => {
            let mut kept = Map::new();
            let none = Map::new();
            let d = f
                .get("decisions")
                .and_then(Value::as_object)
                .unwrap_or(&none);
            // Only the two answers with a closed set of values: `agent` and `tier` are names.
            for q in ["risk", "needs_approval"] {
                if let Some(a) = word(d.get(q), &["low", "high", "yes", "no"]) {
                    kept.insert(q.into(), json!(a));
                }
            }
            out.insert("decisions".into(), Value::Object(kept));
        }
        "files_changed" => {
            // The writer cuts a long list and says how many there were.
            let n = count(f.get("files_total")).or_else(|| count(f.get("files")))?;
            out.insert("files".into(), json!(n));
        }
        "review_verdict" => {
            out.insert(
                "verdict".into(),
                json!(word(f.get("verdict"), &["approve", "changes", "cannot"])?),
            );
            out.insert("round".into(), json!(count(f.get("round"))?));
        }
        "checks_result" => {
            // A number, or null for a check that timed out.
            let exit = match f.get("exit")? {
                Value::Null => Value::Null,
                v => json!(v.as_i64()?),
            };
            out.insert("exit".into(), exit);
        }
        "needs_approval" => {
            if let Some(h) = hex(f.get("head")) {
                out.insert("head".into(), json!(h));
            }
            if let Some(n) = count(f.get("files")) {
                out.insert("files".into(), json!(n));
            }
        }
        "blocked" => {
            if let Some(w) = word(f.get("waiting"), &["builder", "reviewer"]) {
                out.insert("waiting".into(), json!(w));
            }
        }
        "done" => {
            if let Some(h) = hex(f.get("head")) {
                out.insert("head".into(), json!(h));
            }
        }
        _ => {}
    }
    out.insert("ts".into(), json!(ts));
    out.insert("run".into(), json!(run));
    out.insert("event".into(), json!(event));
    out.insert("v".into(), json!(1));
    out.insert("id".into(), json!(format!("{run}:{seq}")));
    out.insert("seq".into(), json!(seq));
    out.insert("repo".into(), json!(repo));
    out.insert("text".into(), json!(text(run, repo, event, f, &out)));
    Some(Value::Object(out))
}

/// One sentence. The facts come from the already checked `kept` fields; only a `needs_approval`
/// reason is passed on as written, cleaned and cut.
fn text(
    run: &str,
    repo: &str,
    event: &str,
    source: &Map<String, Value>,
    kept: &Map<String, Value>,
) -> String {
    let commit = kept
        .get("head")
        .and_then(Value::as_str)
        .map(|h| format!(" (commit {})", &h[..7]))
        .unwrap_or_default();
    let who = format!("{repo} {run}");
    let sentence = match event {
        "needs_approval" => {
            let why = reason_kind(source.get("reason").and_then(Value::as_str).unwrap_or(""));
            format!("{who} needs your yes: {why}{commit}")
        }
        "blocked" => match kept.get("waiting").and_then(Value::as_str) {
            Some(w) => format!("{who} is blocked: its {w} needs you"),
            None => format!("{who} is blocked"),
        },
        "failed" => format!("{who} failed (igris status {run} says why)"),
        "done" => format!("{who} is done and checked{commit}"),
        "merged" => format!("{who} merged"),
        "checks_result" => match kept.get("exit").and_then(Value::as_i64) {
            Some(0) => format!("{who}: the checks passed"),
            Some(n) => format!("{who}: the checks failed (exit {n})"),
            None => format!("{who}: the checks timed out"),
        },
        other => format!("{who}: {}", other.replace('_', " ")),
    };
    clean(&sentence, TEXT_CHARS)
}

/// Which of IGris's own reasons an approval reason is, in fixed words. Anything else (an older
/// build, a hand-written line) is just "see igris status".
fn reason_kind(reason: &str) -> &'static str {
    if reason.contains("not these risky paths") || reason.contains("touches risky paths") {
        "the work touches risky files"
    } else if reason.contains("risky word") {
        "the task mentions a risky word"
    } else if reason.contains("decision model") || reason.contains("rules judged") {
        "the decision layer flagged the task as risky"
    } else {
        "see igris status"
    }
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

    fn env(v: Value) -> Option<Value> {
        envelope("t1-ab", 3, "igris", 10, &obj(v))
    }

    #[test]
    fn text_follows_the_templates_and_never_carries_free_form_text_escapes_or_more_than_120_characters()
     {
        let e = env(json!({
            "event": "needs_approval",
            "reason": "it touches \u{1b}[31mauth/\u{1b}[0m\nand more; the key is abc123",
            "head": "1A2B3C4D5E6F7A8B",
            "files": 2,
        }))
        .unwrap();
        assert_eq!(
            e["text"],
            "igris t1-ab needs your yes: see igris status (commit 1a2b3c4)"
        );
        assert_eq!(e["head"], "1a2b3c4d5e6f7a8b");
        let e =
            env(json!({"event": "needs_approval", "reason": "the work touches risky paths: .env"}))
                .unwrap();
        assert_eq!(
            e["text"],
            "igris t1-ab needs your yes: the work touches risky files"
        );
        assert!(!e.to_string().contains(".env"), "no file name: {e}");
        let long = envelope(
            "t1-ab",
            1,
            &"r".repeat(200),
            1,
            &obj(json!({ "event": "needs_approval", "reason": "risky word" })),
        )
        .unwrap();
        let t = long["text"].as_str().unwrap();
        assert!(t.chars().count() <= TEXT_CHARS, "{t}");
        assert!(!t.chars().any(char::is_control));
    }

    #[test]
    fn the_reason_of_a_failed_or_blocked_event_never_reaches_the_stream() {
        let secret = "herdr said: /home/me/secret-project failed with token abc123";
        for ev in ["failed", "blocked"] {
            let e = env(json!({ "event": ev, "reason": secret, "waiting": "builder" })).unwrap();
            assert!(!e.to_string().contains("secret-project"), "{e}");
            assert!(!e.to_string().contains("abc123"), "{e}");
        }
        let e = env(json!({ "event": "blocked", "waiting": "reviewer", "reason": "x" })).unwrap();
        assert_eq!(e["text"], "igris t1-ab is blocked: its reviewer needs you");
    }

    #[test]
    fn only_fields_of_the_right_shape_are_passed_on() {
        // Nested data, a wrong type, a head that is not hex and an unknown word are all dropped.
        let e = env(json!({
            "event": "needs_approval", "reason": "r",
            "head": {"nested": "\u{1b}[31mx"}, "files": "many", "extra": "x",
        }))
        .unwrap();
        for k in ["head", "files", "extra"] {
            assert!(e.get(k).is_none(), "{k}: {e}");
        }
        assert!(
            env(json!({"event": "done", "head": "not hex!"}))
                .unwrap()
                .get("head")
                .is_none()
        );
        assert!(env(json!({"event": "review_verdict", "verdict": "maybe", "round": 1})).is_none());
        assert!(
            env(json!({"event": "files_changed", "files": ["a\u{1b}b", "c"]})).unwrap()["files"]
                == 2
        );
        assert!(
            env(json!({"event": "files_changed", "files": ["a"], "files_total": 900})).unwrap()["files"]
                == 900
        );
        // `agent` and `tier` are names, and a free-form answer is dropped.
        let d = env(json!({"event": "decided", "decisions":
            {"risk": "high", "needs_approval": "token abc123", "agent": "x", "tier": "y"}}))
        .unwrap();
        assert_eq!(d["decisions"], json!({"risk": "high"}));
        assert!(env(json!({"event": "checks_result", "exit": "1"})).is_none());
        assert!(env(json!({"event": "checks_result", "exit": null})).unwrap()["exit"].is_null());
        // The run is the folder's name, not what the record says it is.
        let e = env(json!({"event": "merged", "run": "t9-other"})).unwrap();
        assert_eq!(e["run"], "t1-ab");
        assert!(!is_known(&obj(json!({"event": "format_c_drive"}))));
    }

    fn home_with(name: &str, text: &[u8]) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("igris-feed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("runs/t1-ab")).unwrap();
        std::fs::write(home.join("runs/t1-ab/events.jsonl"), text).unwrap();
        home
    }

    const MERGED: &str = "{\"ts\":5,\"run\":\"t1-ab\",\"event\":\"merged\"}\n";

    /// Every pass over the file until nothing is left, as `run` does.
    fn drain(home: &Path, st: &mut Seen) -> Vec<usize> {
        let mut seqs = Vec::new();
        loop {
            let (lines, more) = fresh(home, "t1-ab", st, 0, true);
            seqs.extend(lines.into_iter().map(|l| l.0));
            if !more {
                return seqs;
            }
        }
    }

    #[test]
    fn a_file_bigger_than_one_read_is_taken_in_chunks_without_losing_or_repeating_a_line() {
        let n = (3 * READ_BYTES as usize) / MERGED.len() + 7;
        let home = home_with("chunks", MERGED.repeat(n).as_bytes());
        let mut st = Seen::default();
        assert_eq!(drain(&home, &mut st), (1..=n).collect::<Vec<_>>());
        assert!(drain(&home, &mut st).is_empty(), "nothing is read twice");
    }

    #[test]
    fn a_line_longer_than_the_limit_is_skipped_counted_and_does_not_stall_the_lines_after_it() {
        let mut text = MERGED.as_bytes().to_vec();
        text.extend(std::iter::repeat_n(b'x', 3 * READ_BYTES as usize));
        text.push(b'\n');
        text.extend(MERGED.as_bytes());
        let home = home_with("long", &text);
        let mut st = Seen::default();
        assert_eq!(drain(&home, &mut st), [1, 3]);
        // The same when the long line is still being written, then ends.
        let mut text = MERGED.as_bytes().to_vec();
        text.extend(std::iter::repeat_n(b'x', LINE_BYTES + 10));
        let home = home_with("long-open", &text);
        let mut st = Seen::default();
        assert_eq!(drain(&home, &mut st), [1]);
        let mut more = std::fs::read(home.join("runs/t1-ab/events.jsonl")).unwrap();
        more.extend(b"yy\n");
        more.extend(MERGED.as_bytes());
        std::fs::write(home.join("runs/t1-ab/events.jsonl"), more).unwrap();
        assert_eq!(drain(&home, &mut st), [3]);
    }

    #[test]
    fn a_file_that_is_replaced_by_a_shorter_one_is_read_again_from_its_start() {
        let home = home_with("replace", MERGED.repeat(3).as_bytes());
        let mut st = Seen::default();
        assert_eq!(drain(&home, &mut st), [1, 2, 3]);
        std::fs::write(home.join("runs/t1-ab/events.jsonl"), MERGED).unwrap();
        assert_eq!(drain(&home, &mut st), [1]);
    }

    #[test]
    fn a_report_far_bigger_than_any_igris_writes_is_not_read_for_the_repository_name() {
        let home = home_with("bigreport", MERGED.as_bytes());
        std::fs::create_dir_all(home.join("tasks")).unwrap();
        let f = std::fs::File::create(home.join("tasks/t1-ab.json")).unwrap();
        f.set_len(REPORT_BYTES + 1).unwrap();
        assert_eq!(repo_of(&home, "t1-ab"), "unknown");
    }

    #[test]
    fn a_clock_that_went_back_does_not_reverse_the_events_of_one_task() {
        let text = "{\"ts\":900,\"event\":\"merged\"}\n{\"ts\":100,\"event\":\"merged\"}\n";
        let home = home_with("clock", text.as_bytes());
        let (lines, _) = fresh(&home, "t1-ab", &mut Seen::default(), 0, true);
        let mut keyed: Vec<_> = lines.iter().map(|l| (l.1, l.0)).collect();
        keyed.sort();
        assert_eq!(keyed.iter().map(|k| k.1).collect::<Vec<_>>(), [1, 2]);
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
