//! Saving a task's report (`<home>/tasks/<id>.json`).
//!
//! What this guarantees, and what it does not:
//! - One lock per task (`<id>.lock`, an advisory lock the operating system drops when the process
//!   ends, even if it crashes) is held for every change, so two processes never write the same task
//!   at once. A holder that never lets go makes the next writer fail after `LOCK_WAIT`, not hang.
//! - A write goes to a temporary file of its own (`<id>.json.<pid>-<n>.tmp`), is flushed to disk
//!   (`sync_all`), and then renamed over the report; on Unix the folder is flushed too. A reader
//!   sees the old report or the new one, never half of either, and a crash at any step leaves the
//!   old report whole. A leftover temporary file (a writer that died) is removed by the next writer
//!   of that task, which can only be done while holding the lock. An error from flushing the folder
//!   is returned, except where the system cannot flush a folder at all.
//! - `update_report` makes load, change and save one locked step: two processes adding to the same
//!   report both land. `save_report` alone does not: whoever saves last wins.
//! - Not guaranteed: on a file system that has no locks (some network shares) `save_report` still
//!   saves (the rename keeps the report whole for a reader) but takes no lock and removes no
//!   leftover file, and `update_report` refuses, because it cannot keep its promise there. On
//!   Windows the lock is `LockFileEx` and the rename replaces the report; both are exercised by the
//!   Windows CI tests only, and a rename over a report another process has open can fail there with
//!   a sharing error, which is returned as an error. File modes are owner-only on Unix only (see
//!   `private`).
use crate::orchestrate::{OrchError, Report, load_report, task_path, valid_id};
use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How long a writer waits for another process to finish its change before it gives up.
const LOCK_WAIT: Duration = Duration::from_secs(10);

static SEQ: AtomicU64 = AtomicU64::new(0);

/// The lock of one task's report; released when dropped.
struct ReportLock {
    _file: File,
    /// False when the file system has no locks, so nothing is held.
    held: bool,
}

fn lock_report(home: &Path, id: &str, wait: Duration) -> Result<ReportLock, OrchError> {
    if !valid_id(id) {
        return Err(OrchError::NoTask(id.into()));
    }
    let report = task_path(home, id);
    crate::private::create_dir_all(report.parent().expect("task path has a parent"))?;
    let file = crate::private::file_options()
        .read(true)
        .write(true)
        .open(report.with_extension("lock"))?;
    acquire(file, id, wait, File::try_lock)
}

fn acquire(
    file: File,
    id: &str,
    wait: Duration,
    try_lock: impl Fn(&File) -> Result<(), TryLockError>,
) -> Result<ReportLock, OrchError> {
    let start = Instant::now();
    loop {
        match try_lock(&file) {
            Ok(()) => {
                return Ok(ReportLock {
                    _file: file,
                    held: true,
                });
            }
            // No locks on this file system: the caller decides whether it can go on without one.
            Err(TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                return Ok(ReportLock {
                    _file: file,
                    held: false,
                });
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
            Err(TryLockError::WouldBlock) if start.elapsed() >= wait => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!(
                        "another igris process has been changing task {id} for {}s",
                        wait.as_secs()
                    ),
                )
                .into());
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Where a write stops, for the tests of an interrupted write.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    /// Never: the whole write.
    Never,
    /// After the temporary file is created and half written.
    HalfWritten,
    /// After the temporary file is complete and flushed, before the rename.
    BeforeRename,
}

fn temp_path(report: &Path) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    report.with_extension(format!("json.{}-{n}.tmp", std::process::id()))
}

/// Remove the temporary files of writers that died. The caller holds the task's lock, so no live
/// writer of this task has one.
fn remove_stale_temps(report: &Path) {
    let (Some(dir), Some(stem)) = (report.parent(), report.file_stem().and_then(|s| s.to_str()))
    else {
        return;
    };
    let prefix = format!("{stem}.json.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        if name
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix) && n.ends_with(".tmp"))
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Write `r` over `report`. `held`: the task's lock is held, so a temporary file found is a dead
/// writer's.
fn write_locked(report: &Path, r: &Report, stop: Stop, held: bool) -> Result<(), OrchError> {
    if held {
        remove_stale_temps(report);
    }
    let tmp = temp_path(report);
    let text = serde_json::to_string_pretty(r)?;
    // `Ok(true)`: stopped here on purpose, as a crash would, with nothing cleaned up (tests only).
    let written = (|| -> Result<bool, OrchError> {
        let mut f = crate::private::file_options()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        if stop == Stop::HalfWritten {
            f.write_all(&text.as_bytes()[..text.len() / 2])?;
            return Ok(true);
        }
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(stop == Stop::BeforeRename)
    })();
    match written {
        Ok(false) => {}
        Ok(true) => return Err(OrchError::Invalid(format!("write stopped at {stop:?}"))),
        // A write that fails removes its own temporary file; only a crash leaves one behind.
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    }
    std::fs::rename(&tmp, report).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    // Make the rename itself survive a power cut. A system that cannot flush a folder at all is not
    // an error; any other failure is, because the report may not be on disk.
    #[cfg(unix)]
    if let Some(dir) = report.parent() {
        let cannot = |e: &std::io::Error| {
            matches!(
                e.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidInput
            )
        };
        match File::open(dir).and_then(|d| d.sync_all()) {
            Err(e) if !cannot(&e) => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

fn save_locked(
    home: &Path,
    r: &Report,
    before: Option<&Report>,
    stop: Stop,
    held: bool,
) -> Result<(), OrchError> {
    write_locked(&task_path(home, &r.id), r, stop, held)?;
    crate::events::record(home, before, r);
    Ok(())
}

/// Save the report: locked across processes, written to a file of its own, flushed, then renamed
/// over the report. See the module notes for what that does and does not promise.
pub fn save_report(home: &Path, r: &Report) -> Result<(), OrchError> {
    let lock = lock_report(home, &r.id, LOCK_WAIT)?;
    let before = load_report(home, &r.id).ok();
    // The records are only added to, by whoever holds the lock. A snapshot taken before a record was
    // added (an orchestrator holds a whole report) keeps the stored records; a list that is neither
    // the stored one nor an extension of it is not merged, it is refused.
    let mut keep;
    let to_write = match &before {
        Some(b) if b.approvals != r.approvals => {
            if r.approvals.starts_with(&b.approvals) {
                r
            } else if b.approvals.starts_with(&r.approvals) {
                keep = r.clone();
                keep.approvals = b.approvals.clone();
                &keep
            } else {
                return Err(OrchError::Invalid(format!(
                    "the approval records of task {} on disk and in this copy differ: refusing to overwrite them",
                    r.id
                )));
            }
        }
        _ => r,
    };
    save_locked(home, to_write, before.as_ref(), Stop::Never, lock.held)
}

/// Load the report, let `change` edit it, and save it, all under the task's lock, so that another
/// process's change between the load and the save cannot be lost. `change` must not call
/// `save_report` or `update_report` for the same task (it would wait for its own lock). If `change`
/// returns an error nothing is saved.
pub fn update_report<T>(
    home: &Path,
    id: &str,
    change: impl FnOnce(&mut Report) -> Result<T, OrchError>,
) -> Result<T, OrchError> {
    let lock = lock_report(home, id, LOCK_WAIT)?;
    if !lock.held {
        return Err(OrchError::Invalid(format!(
            "cannot change task {id} safely: this file system does not support locks"
        )));
    }
    let before = load_report(home, id)?;
    // The lock is for `id`: what is written must be the report for `id`, whatever the file or the
    // change says.
    if before.id != id {
        return Err(OrchError::Invalid(format!(
            "the report in {id}.json is for task {}",
            before.id
        )));
    }
    let mut after = before.clone();
    let out = change(&mut after)?;
    if after.id != id {
        return Err(OrchError::Invalid(format!(
            "a change may not rename task {id} to {}",
            after.id
        )));
    }
    save_locked(home, &after, Some(&before), Stop::Never, true)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrate::list_reports;

    fn report(id: &str, reason: &str) -> Report {
        serde_json::from_value(serde_json::json!({
            "id": id, "task": "t", "status": "running", "stage": "build", "repo": ".",
            "base": "main", "branch": "b", "workspace": "", "worktree": "", "panes": {},
            "files_changed": [], "checks": {"exit": null, "tail": ""}, "verdict": null,
            "findings": "", "rounds": {"review": 0, "fix": 0}, "decisions": [],
            "reason": reason, "next": "", "builder_started": false, "reviewer_started": false,
            "pending": null, "review_tag": null
        }))
        .unwrap()
    }

    fn files(home: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(home.join("tasks"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// A write that stops at any step leaves the old report whole and readable, and the next save
    /// works and leaves no temporary file behind.
    #[test]
    fn an_interrupted_write_at_each_step_leaves_the_old_report_whole() {
        for stop in [Stop::HalfWritten, Stop::BeforeRename] {
            let home = crate::testdir::make("store-interrupt");
            save_report(&home, &report("t1-1", "old")).unwrap();
            let _lock = lock_report(&home, "t1-1", LOCK_WAIT).unwrap();
            let new = report("t1-1", "new");
            assert!(
                save_locked(&home, &new, None, stop, true).is_err(),
                "{stop:?}"
            );
            assert_eq!(
                load_report(&home, "t1-1").unwrap().reason,
                "old",
                "{stop:?}"
            );
            assert_eq!(
                list_reports(&home).unwrap().len(),
                1,
                "{stop:?}: a leftover file is not a task"
            );
            drop(_lock);
            save_report(&home, &new).unwrap();
            assert_eq!(
                load_report(&home, "t1-1").unwrap().reason,
                "new",
                "{stop:?}"
            );
            assert_eq!(
                files(&home),
                ["t1-1.json", "t1-1.lock"],
                "{stop:?}: the dead writer's file is removed"
            );
        }
    }

    /// A write that completes is the new report, flushed, with nothing left over.
    #[test]
    fn a_completed_write_is_the_new_report_and_leaves_only_the_report_and_its_lock() {
        let home = crate::testdir::make("store-complete");
        save_report(&home, &report("t1-2", "a")).unwrap();
        save_report(&home, &report("t1-2", "b")).unwrap();
        assert_eq!(load_report(&home, "t1-2").unwrap().reason, "b");
        assert_eq!(files(&home), ["t1-2.json", "t1-2.lock"]);
    }

    /// A rename that fails (the report's place is a folder) returns the error and removes the temp.
    #[test]
    fn a_failed_rename_is_an_error_and_leaves_no_temporary_file() {
        let home = crate::testdir::make("store-rename-fails");
        std::fs::create_dir_all(home.join("tasks").join("t1-3.json")).unwrap();
        assert!(save_report(&home, &report("t1-3", "x")).is_err());
        assert_eq!(files(&home), ["t1-3.json", "t1-3.lock"]);
    }

    /// The lock is per task, is waited for, and a holder that does not let go is an error, not a hang.
    #[test]
    fn the_lock_is_per_task_and_a_stuck_holder_is_an_error_not_a_hang() {
        let home = crate::testdir::make("store-lock");
        let held = lock_report(&home, "t1-4", LOCK_WAIT).unwrap();
        // Another task is not blocked.
        save_report(&home, &report("t1-5", "free")).unwrap();
        // The same task waits, then fails with a clear message.
        let start = Instant::now();
        let e = lock_report(&home, "t1-4", Duration::from_millis(150))
            .err()
            .expect("must not get the lock");
        assert!(start.elapsed() >= Duration::from_millis(150));
        assert!(e.to_string().contains("t1-4"), "{e}");
        // Once released, the next writer gets it.
        drop(held);
        lock_report(&home, "t1-4", Duration::from_millis(150)).unwrap();
    }

    /// Load, change and save are one step: two threads (each takes its own lock handle, as two
    /// processes do) adding to one report both land.
    #[test]
    fn update_report_loses_no_change() {
        let home = crate::testdir::make("store-update");
        save_report(&home, &report("t1-6", "")).unwrap();
        std::thread::scope(|s| {
            for c in ['a', 'b'] {
                let home = &home;
                s.spawn(move || {
                    for _ in 0..100 {
                        update_report(home, "t1-6", |r| {
                            r.reason.push(c);
                            Ok(())
                        })
                        .unwrap();
                    }
                });
            }
        });
        let r = load_report(&home, "t1-6").unwrap();
        assert_eq!(r.reason.len(), 200, "a change was lost");
        assert_eq!(r.reason.matches('a').count(), 100);
    }

    #[test]
    fn update_report_saves_nothing_when_the_change_fails_and_refuses_a_missing_or_bad_id() {
        let home = crate::testdir::make("store-update-fails");
        save_report(&home, &report("t1-7", "keep")).unwrap();
        let e = update_report(&home, "t1-7", |r| -> Result<(), OrchError> {
            r.reason = "lost".into();
            Err(OrchError::Invalid("no".into()))
        });
        assert!(e.is_err());
        assert_eq!(load_report(&home, "t1-7").unwrap().reason, "keep");
        assert!(matches!(
            update_report(&home, "t1-8", |_| Ok(())),
            Err(OrchError::NoTask(_))
        ));
        assert!(matches!(
            update_report(&home, "../x", |_| Ok(())),
            Err(OrchError::NoTask(_))
        ));
    }

    /// The lock is for the task named; a change that renames it, or a file for another task, is refused.
    #[test]
    fn update_report_writes_only_the_task_it_locked() {
        let home = crate::testdir::make("store-update-id");
        save_report(&home, &report("t1-9", "nine")).unwrap();
        save_report(&home, &report("t1-10", "ten")).unwrap();
        let e = update_report(&home, "t1-9", |r| {
            r.id = "t1-10".into();
            Ok(())
        });
        assert!(e.is_err());
        assert_eq!(load_report(&home, "t1-10").unwrap().reason, "ten");
        assert_eq!(load_report(&home, "t1-9").unwrap().reason, "nine");
        let e = update_report(&home, "t1-9", |r| {
            r.id = "../escape".into();
            Ok(())
        });
        assert!(e.is_err());
        assert!(!home.join("escape.json").exists());
        // A file whose report is for another task is refused too.
        std::fs::copy(home.join("tasks/t1-10.json"), home.join("tasks/t1-11.json")).unwrap();
        assert!(update_report(&home, "t1-11", |_| Ok(())).is_err());
        assert_eq!(load_report(&home, "t1-10").unwrap().reason, "ten");
    }

    /// With no locks on the file system, a save still goes through and removes nobody's temporary
    /// file (it may be a live writer's); with the lock held, a dead writer's file is removed.
    #[test]
    fn without_locks_a_save_goes_on_and_keeps_other_writers_files() {
        let home = crate::testdir::make("store-no-locks");
        let file = File::create(home.join("probe")).unwrap();
        let unsupported =
            |_: &File| Err(TryLockError::Error(std::io::ErrorKind::Unsupported.into()));
        let lock = acquire(file, "t1-12", LOCK_WAIT, unsupported).unwrap();
        assert!(!lock.held);
        let report_path = task_path(&home, "t1-12");
        crate::private::create_dir_all(report_path.parent().unwrap()).unwrap();
        let other = report_path.with_extension("json.999-0.tmp");
        std::fs::write(&other, "another writer, mid-write").unwrap();
        write_locked(&report_path, &report("t1-12", "x"), Stop::Never, lock.held).unwrap();
        assert!(
            other.exists(),
            "a file that may be a live writer's was removed"
        );
        write_locked(&report_path, &report("t1-12", "y"), Stop::Never, true).unwrap();
        assert!(
            !other.exists(),
            "with the lock held a dead writer's file is removed"
        );
    }

    /// A snapshot taken before an approval was recorded must not erase it when saved afterwards (an
    /// orchestrator holds a whole report and does not know about records others add).
    #[test]
    fn a_stale_snapshot_keeps_the_approval_records_written_since() {
        use crate::approval::{Approval, Binding, Kind, Method, Record};
        let home = crate::testdir::make("store-stale-approvals");
        let stale = report("t1-20", "old");
        save_report(&home, &stale).unwrap();
        update_report(&home, "t1-20", |r| {
            r.approvals.push(Record::Approval(Approval {
                id: "start-1".into(),
                kind: Kind::Start,
                task: "t1-20".into(),
                repo: "x".into(),
                target_ref: None,
                base: None,
                commit: None,
                subject: "s".into(),
                method: Method::Flag,
                binding: Binding::Checked,
                issued_at: 1,
                expires_at: 2,
            }));
            Ok(())
        })
        .unwrap();
        let mut newer = stale.clone();
        newer.reason = "newer".into();
        save_report(&home, &newer).unwrap();
        let on_disk = load_report(&home, "t1-20").unwrap();
        assert_eq!(
            on_disk.reason, "newer",
            "the snapshot's other fields are saved"
        );
        assert_eq!(on_disk.approvals.len(), 1, "the record was erased");
        // A list that is neither the stored one nor an extension of it is refused, not merged.
        let mut divergent = stale.clone();
        divergent.approvals.push(Record::Approval(Approval {
            id: "other".into(),
            kind: Kind::Start,
            task: "t1-20".into(),
            repo: "x".into(),
            target_ref: None,
            base: None,
            commit: None,
            subject: "s".into(),
            method: Method::Flag,
            binding: Binding::Checked,
            issued_at: 1,
            expires_at: 2,
        }));
        assert!(save_report(&home, &divergent).is_err());
        assert_eq!(load_report(&home, "t1-20").unwrap().approvals.len(), 1);
    }
}
