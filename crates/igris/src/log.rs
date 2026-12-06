//! `igris log <id>`: print the events of a run (see `igris_core::events`), and with `--follow`
//! keep printing until the run ends or waits for the user.
use igris_core::events;
use igris_core::orchestrate::{Status, load_report};
use std::error::Error;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

/// Passes of 300 ms with no new line, once the report is no longer `running`, before following
/// gives up on an event that was never written (an event write can fail; the report is saved).
pub(crate) const GRACE_PASSES: u32 = 10;

pub fn run(home: &Path, id: &str, follow: bool) -> Result<(), Box<dyn Error>> {
    // Checks the id (it becomes a path) and that the task exists.
    load_report(home, id)?;
    let mut printed = 0;
    let mut idle = 0;
    loop {
        let Some(text) = events::read(home, id) else {
            if !follow || load_report(home, id)?.status != Status::Running {
                say!(
                    "igris: {id} has no event file: it was made by a build from before events, or the events could not be written."
                );
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        // A line still being written has no newline yet: leave it for the next pass.
        let lines: Vec<&str> = text
            .split_inclusive('\n')
            .filter(|l| l.ends_with('\n'))
            .collect();
        let new = &lines[printed.min(lines.len())..];
        for line in new {
            // A line that is not JSON is the rest of a failed write: skip it.
            if parse_line(line.as_bytes()).is_some() {
                // Not `print_line`: a closed pipe (`| head -1`) must end the follow, not be ignored.
                match writeln!(std::io::stdout(), "{}", line.trim_end()) {
                    Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                    r => r?,
                }
            }
        }
        printed = lines.len();
        if !follow {
            return Ok(());
        }
        // The report is saved before its event is appended, so an old `blocked` or `done` is not the
        // end: the last event must be the one the report's status calls for.
        let status = load_report(home, id)?.status;
        idle = if status == Status::Running || !new.is_empty() {
            0
        } else {
            idle + 1
        };
        let ended = status != Status::Running
            && lines
                .last()
                .is_some_and(|l| event_of(l) == end_event(status));
        if ended {
            return Ok(());
        }
        if idle >= GRACE_PASSES {
            say!(
                "igris: {id} is {status:?} but its event was not recorded; `igris status {id}` has the outcome."
            );
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn event_of(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    v["event"].as_str().map(str::to_string)
}

/// The event that records a run reaching `status`.
pub(crate) fn end_event(status: Status) -> Option<String> {
    let name = match status {
        Status::Done => "done",
        Status::Failed => "failed",
        Status::Merged => "merged",
        Status::Blocked => "blocked",
        Status::NeedsApproval => "needs_approval",
        Status::Running => return None,
    };
    Some(name.to_string())
}

/// Parse only complete event records.
pub(crate) fn parse_line(line: &[u8]) -> Option<serde_json::Value> {
    if !line.ends_with(b"\n") {
        return None;
    }
    serde_json::from_slice(line).ok()
}
