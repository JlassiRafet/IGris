//! The event file of a run: `<home>/runs/<id>/events.jsonl`, one JSON object per line, written as
//! the run goes. Readable by its owner only, like the reports.
//!
//! Every line has `ts` (Unix seconds), `run` (the task id) and `event`, plus the fields of that
//! event. IGris writes these events itself and never copies an agent's screen text into them; the
//! raw pane stays in Herdr. An event is a change IGris observed in the saved task, so every
//! path that saves a report (a run, a resume, a merge) records it.
//!
//! | event | extra fields |
//! |---|---|
//! | `decided` | `decisions`: question to answer (risk, needs_approval, agent, tier) |
//! | `build_started` | |
//! | `files_changed` | `files` (cut at 16 KiB), `files_total` (only when cut) |
//! | `review_verdict` | `verdict`, `round` |
//! | `checks_result` | `exit` (`null` when the check timed out) |
//! | `needs_approval` | `reason`, `head` (the commit to approve), `files` (how many changed) |
//! | `blocked` | `waiting` (`builder` or `reviewer`), `reason` |
//! | `done` | `head` (the commit that was reviewed and checked) |
//! | `failed` | `reason` |
//! | `merged` | |
use crate::orchestrate::{Report, Stage, Status};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn path(home: &Path, id: &str) -> PathBuf {
    home.join("runs").join(id).join("events.jsonl")
}

/// What the report holds besides agent screen text: the reasons quote a pane after `; on screen: `,
/// and a reviewer that cannot review quotes it after a colon.
pub fn without_screen(reason: &str) -> &str {
    let cut = reason
        .split_once("; on screen: ")
        .map_or(reason, |(head, _)| head);
    cut.strip_prefix("the reviewer cannot review: ")
        .map_or(cut, |_| "the reviewer cannot review")
}

/// How many bytes of file names one `files_changed` event holds.
const MAX_FILES_BYTES: usize = 16 * 1024;

/// The events between two saved states of a task (`before` is `None` for its first save).
pub fn derive(before: Option<&Report>, after: &Report) -> Vec<(&'static str, Value)> {
    let mut v = Vec::new();
    let Some(b) = before else {
        let decisions: serde_json::Map<String, Value> = after
            .decisions
            .iter()
            .map(|d| (d.question.clone(), Value::from(d.answer.clone())))
            .collect();
        v.push(("decided", json!({ "decisions": decisions })));
        return v.into_iter().chain(status_event(None, after)).collect();
    };
    if after.builder_started && !b.builder_started {
        v.push(("build_started", json!({})));
    }
    if after.files_changed != b.files_changed && !after.files_changed.is_empty() {
        // A long list is cut so that a line stays small; `files_total` says how many there were.
        let mut size = 0;
        let shown: Vec<&String> = after
            .files_changed
            .iter()
            .take_while(|f| {
                size += f.len() + 3;
                size <= MAX_FILES_BYTES
            })
            .collect();
        let mut fields = json!({ "files": shown });
        if shown.len() < after.files_changed.len() {
            fields["files_total"] = json!(after.files_changed.len());
        }
        v.push(("files_changed", fields));
    }
    // The verdict stays `changes` between rounds, so the round counts as a change too.
    if (after.verdict != b.verdict || after.rounds.review != b.rounds.review)
        && let Some(verdict) = &after.verdict
    {
        v.push((
            "review_verdict",
            json!({ "verdict": verdict, "round": after.rounds.review }),
        ));
    }
    let checked = after.checks.exit.is_some()
        && (after.checks.exit != b.checks.exit || after.checks.tail != b.checks.tail);
    // A check that timed out has no exit code and may have printed nothing, so it looks like no
    // change at all: the failure at the checks stage is what tells it happened. Other failures
    // at that stage (work left uncommitted) happen before the check runs.
    let timed_out = after.checks.exit.is_none()
        && after.stage == Stage::Checks
        && after.status == Status::Failed
        && b.status != Status::Failed
        && after.reason.starts_with("the check timed out");
    if checked || timed_out {
        v.push(("checks_result", json!({ "exit": after.checks.exit })));
    }
    v.extend(status_event(Some(b), after));
    v
}

fn status_event(before: Option<&Report>, after: &Report) -> Option<(&'static str, Value)> {
    if before.is_some_and(|b| b.status == after.status) {
        return None;
    }
    let reason = without_screen(&after.reason);
    match after.status {
        Status::NeedsApproval => Some((
            "needs_approval",
            json!({ "reason": reason, "head": after.head_sha, "files": after.files_changed.len() }),
        )),
        Status::Blocked => Some((
            "blocked",
            json!({ "waiting": after.waiting, "reason": reason }),
        )),
        Status::Done => Some(("done", json!({ "head": after.head_sha }))),
        Status::Failed => Some(("failed", json!({ "reason": reason }))),
        Status::Merged => Some(("merged", json!({}))),
        Status::Running => None,
    }
}

/// The file is not empty and its last byte is not a newline. Reads that one byte, not the file.
fn ends_mid_line(f: &mut std::fs::File) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut b = [0u8; 1];
    f.seek(SeekFrom::End(-1))?;
    f.read_exact(&mut b)?;
    Ok(b[0] != b'\n')
}

/// Append the events between two saved states. An event that cannot be written never stops the
/// task: the report is the record that matters, and the caller already has it.
pub fn record(home: &Path, before: Option<&Report>, after: &Report) {
    let events = derive(before, after);
    if events.is_empty() {
        return;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let file = path(home, &after.id);
    let write = || -> std::io::Result<()> {
        let dir = file.parent().expect("event path has a parent");
        crate::private::create_dir_all(dir)?;
        // A link in the place of the task's folder would send its events elsewhere.
        reject_link(dir)?;
        let mut options = crate::private::file_options();
        options.read(true).append(true);
        no_block_no_follow(&mut options);
        let mut f = options.open(&file)?;
        // Checked on the opened handle: a FIFO or a link put in the file's place must not stall the
        // task or send its events elsewhere.
        if !f.metadata()?.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        // Looking at the end of the file and appending are one step: with another writer in
        // between, a repaired newline could land after the other writer's half-written line, or the
        // other writer's whole batch could glue onto this one's. A lock that cannot be taken is not
        // fatal (a network share, say): the write is still one append.
        let _ = f.lock();
        // An earlier append that failed half-way leaves a line without its newline: end it, so the
        // first new record does not glue onto it. A tail that cannot be read is an error, not "clean".
        let mut out = String::new();
        if ends_mid_line(&mut f)? {
            out.push('\n');
        }
        for (name, mut fields) in events {
            fields["ts"] = json!(ts);
            fields["run"] = json!(after.id);
            fields["event"] = json!(name);
            out.push_str(&format!("{fields}\n"));
        }
        f.write_all(out.as_bytes())
        // The lock goes when `f` is closed.
    };
    let _ = write();
}

/// Open without waiting on a FIFO and without following a link in the last path component.
fn no_block_no_follow(options: &mut std::fs::OpenOptions) {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NONBLOCK | libc::O_NOFOLLOW);
    #[cfg(not(unix))]
    let _ = options;
}

/// How long a run took, from its first valid event to its last. Skip torn lines and leave timing
/// unavailable for event files over 1 MiB.
pub fn seconds(home: &Path, id: &str) -> Option<u64> {
    use std::io::Read;

    const MAX_TIMING_BYTES: u64 = 1024 * 1024;
    // Check the opened handle, not the path: a file swapped in after a path check would escape it.
    let file = open_regular(&path(home, id)).ok()?;
    if file.metadata().ok()?.len() > MAX_TIMING_BYTES {
        return None;
    }
    // The file can grow after the size check. Read at most one extra byte to detect that.
    let mut bytes = Vec::new();
    file.take(MAX_TIMING_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_TIMING_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut times = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok()?["ts"].as_u64());
    let first = times.next()?;
    let last = times.next_back().unwrap_or(first);
    Some(last.saturating_sub(first))
}

/// An error for a link (a symbolic link, or a Windows reparse point) at `path` itself.
fn reject_link(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a link where a plain file or folder belongs",
        ));
    }
    Ok(())
}

/// The event file of a run, opened for reading: neither the run's folder nor the file may be a
/// link, and the file must be a regular one (see `open_regular`).
pub fn open_events(home: &Path, id: &str) -> std::io::Result<std::fs::File> {
    let file = path(home, id);
    reject_link(file.parent().expect("event path has a parent"))?;
    reject_link(&file)?;
    open_regular(&file)
}

/// Open a regular file for reading, or an error for anything else (a directory, a FIFO, a device,
/// a link). On Unix the open does not block, so a FIFO put in the event file's place cannot stall
/// a caller.
pub fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    no_block_no_follow(&mut options);
    let file = options.open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ))
    }
}

/// The event lines of a run, or `None` when it has none (a run from a build before events).
pub fn read(home: &Path, id: &str) -> Option<String> {
    // Bytes, not `read_to_string`: a write torn inside a multibyte character must not hide the
    // valid lines around it. The damaged line is not JSON and the reader skips it.
    use std::io::Read;
    let mut bytes = Vec::new();
    open_events(home, id).ok()?.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_duration_comes_from_the_first_and_last_valid_event_not_the_last_line() {
        let home = crate::testdir::make("seconds");
        let file = path(&home, "t1-a");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // A torn first line, two events 60 s apart, then a torn tail.
        std::fs::write(
            &file,
            "{\"ev\n{\"ts\":100,\"event\":\"decided\"}\n{\"ts\":160,\"event\":\"done\"}\n{\"ts\":1",
        )
        .unwrap();
        assert_eq!(seconds(&home, "t1-a"), Some(60));
        std::fs::write(&file, "{\"ts\":100,\"event\":\"decided\"}\n").unwrap();
        assert_eq!(seconds(&home, "t1-a"), Some(0), "one valid event: zero");
        std::fs::write(&file, "{\"ev\n").unwrap();
        assert_eq!(seconds(&home, "t1-a"), None, "no valid event: none");
    }

    fn report(status: &str, stage: &str) -> Report {
        serde_json::from_value(json!({
            "id": "t1-ab", "task": "secret task text", "status": status, "stage": stage,
            "repo": "/r", "base": "main", "branch": "igris/t1-ab", "workspace": "w", "worktree": "/w",
            "panes": {}, "files_changed": ["a", "b", "c"], "checks": {"exit": null, "tail": ""},
            "verdict": null, "findings": "", "rounds": {"review": 0, "fix": 0}, "decisions": [],
            "reason": "", "next": "", "builder_started": true, "reviewer_started": true,
            "pending": null, "review_tag": null, "head_sha": "1a2b3c4d5e6f",
        }))
        .unwrap()
    }

    #[test]
    fn a_check_that_timed_out_writes_a_checks_result_with_a_null_exit() {
        let before = report("running", "checks");
        let mut after = report("failed", "checks");
        after.reason = "the check timed out after 600s; its pane is left open".into();
        let events = derive(Some(&before), &after);
        let names: Vec<_> = events.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["checks_result", "failed"]);
        assert_eq!(events[0].1, json!({ "exit": null }));
        // A failure at the checks stage before the check ran (work left uncommitted) is no result.
        let mut early = report("failed", "checks");
        early.reason = "the builder left uncommitted changes".into();
        let early: Vec<_> = derive(Some(&report("running", "checks")), &early)
            .iter()
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(early, ["failed"]);
        // A task that failed for another reason has no check result to report.
        let mut other = report("failed", "build");
        other.reason = "the builder stopped".into();
        let names: Vec<_> = derive(Some(&report("running", "build")), &other)
            .iter()
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(names, ["failed"]);
    }

    #[test]
    fn a_very_long_list_of_changed_files_is_cut_and_counted() {
        let before = report("running", "build");
        let mut after = report("running", "build");
        after.files_changed = (0..5000)
            .map(|i| format!("src/generated/file-{i:05}.rs"))
            .collect();
        let events = derive(Some(&before), &after);
        let (name, fields) = &events[0];
        assert_eq!(*name, "files_changed");
        assert_eq!(fields["files_total"], 5000);
        assert!(fields["files"].as_array().unwrap().len() < 5000);
        assert!(fields.to_string().len() < 20 * 1024, "the line stays small");
        // A short list is written whole, with no total.
        after.files_changed.truncate(3);
        let events = derive(Some(&before), &after);
        assert!(events[0].1.get("files_total").is_none());
        assert_eq!(events[0].1["files"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn needs_approval_names_the_commit_and_counts_the_files() {
        let mut after = report("needs_approval", "report");
        after.reason = "it touches auth/".into();
        let events = derive(Some(&report("running", "report")), &after);
        assert_eq!(events[0].0, "needs_approval");
        assert_eq!(
            events[0].1,
            json!({ "reason": "it touches auth/", "head": "1a2b3c4d5e6f", "files": 3 })
        );
    }

    #[test]
    fn saves_of_one_task_at_the_same_time_never_interleave_their_lines() {
        let home = crate::testdir::make("concurrent");
        let after = report("needs_approval", "report");
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..40 {
                        record(&home, None, &after);
                    }
                });
            }
        });
        let text = read(&home, "t1-ab").unwrap();
        // A save that finds another's line still being written may end it with a newline of its
        // own: the readers skip such an empty line, so only the records are counted.
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        // Each save of a first state writes `decided` and `needs_approval`.
        assert_eq!(lines.len(), 8 * 40 * 2);
        assert!(
            lines
                .iter()
                .all(|l| serde_json::from_str::<Value>(l).is_ok()),
            "a line is torn"
        );
    }

    #[test]
    fn the_events_of_one_save_stay_together_when_many_tasks_save_at_once() {
        // Each save writes two events (`decided`, then `needs_approval`) that name the writer.
        // Written one by one, or torn, they would not sit in adjacent pairs.
        let home = crate::testdir::make("pairs");
        std::thread::scope(|s| {
            for n in 0..8 {
                let home = &home;
                s.spawn(move || {
                    let mut after = report("needs_approval", "report");
                    after.reason = format!("writer {n}");
                    after.decisions = serde_json::from_value(json!([
                        {"question": "agent", "answer": format!("writer {n}"), "kind": "choice", "confidence": 1.0, "source": "rules"}
                    ]))
                    .unwrap();
                    for _ in 0..40 {
                        record(home, None, &after);
                    }
                });
            }
        });
        let text = read(&home, "t1-ab").unwrap();
        let lines: Vec<Value> = text
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str(l).expect("no torn line"))
            .collect();
        assert_eq!(lines.len(), 8 * 40 * 2);
        for pair in lines.chunks(2) {
            assert_eq!(pair[0]["event"], "decided", "{pair:?}");
            assert_eq!(pair[1]["event"], "needs_approval", "{pair:?}");
            assert_eq!(pair[0]["decisions"]["agent"], pair[1]["reason"], "{pair:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_place_of_the_runs_folder_is_neither_written_nor_read() {
        let home = crate::testdir::make("run-link");
        let elsewhere = home.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(home.join("runs")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.join("runs").join("t1-ab")).unwrap();
        record(&home, None, &report("needs_approval", "report"));
        assert!(
            !elsewhere.join("events.jsonl").exists(),
            "the events went through the link"
        );
        std::fs::write(elsewhere.join("events.jsonl"), "{\"ts\":1}\n").unwrap();
        assert!(open_events(&home, "t1-ab").is_err());
        assert_eq!(read(&home, "t1-ab"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_a_link_in_the_place_of_the_event_file_does_not_stall_or_redirect_a_save() {
        let home = crate::testdir::make("record-fifo");
        let file = path(&home, "t1-ab");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        let h = home.clone();
        std::thread::spawn(move || {
            record(&h, None, &report("needs_approval", "report"));
            let _ = tx.send(());
        });
        // Before the fix the open waits for a reader forever.
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(()));
        std::fs::remove_file(&file).unwrap();
        let elsewhere = home.join("elsewhere");
        std::fs::write(&elsewhere, "").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        record(&home, None, &report("needs_approval", "report"));
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "");
        assert!(
            open_regular(&file).is_err(),
            "a link is not opened for reading"
        );
    }

    #[test]
    fn a_pane_quoted_after_the_marker_is_cut_from_a_reason() {
        assert_eq!(
            without_screen("the reviewer gave no verdict; on screen: usage limit"),
            "the reviewer gave no verdict"
        );
        assert_eq!(
            without_screen("the reviewer cannot review: no access"),
            "the reviewer cannot review"
        );
        assert_eq!(without_screen("the checks failed"), "the checks failed");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_the_place_of_an_event_file_is_refused_without_blocking() {
        let home = crate::testdir::make("fifo");
        let fifo = home.join("events.jsonl");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send((open_regular(&fifo).is_err(), open_regular(&home).is_err()));
        });
        // Before the fix this open waits for a writer forever, so the answer never comes.
        let answer = rx.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(
            answer,
            Ok((true, true)),
            "a FIFO or a directory is not a regular file"
        );
    }
}
