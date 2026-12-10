//! Two real processes changing one task's report at the same time (M2 slice 0, issue #271).
//! The test binary starts itself twice (`child_saver`) so the writers are separate processes.
use igris_core::orchestrate::{Report, load_report, save_report, update_report};
use std::path::{Path, PathBuf};
use std::process::Command;

const CHILD_ENV: &str = "IGRIS_REPORT_LOCK_CHILD";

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

/// Not a test of its own: the body of a writer process. It does nothing unless the parent set the
/// environment variable `home|id|mode|tag|count`.
#[test]
fn child_saver() {
    let Ok(spec) = std::env::var(CHILD_ENV) else {
        return;
    };
    let p: Vec<&str> = spec.split('|').collect();
    let (home, id, mode, tag, count) = (Path::new(p[0]), p[1], p[2], p[3], p[4].parse().unwrap());
    for _ in 0..count {
        match mode {
            // Whole-file saves of a large report: the file is never half of one writer's text.
            "save" => save_report(home, &report(id, &tag.repeat(150_000))).unwrap(),
            // Load, add one letter, save: only `update_report` keeps every writer's letter.
            "update" => update_report(home, id, |r| {
                r.reason.push_str(tag);
                Ok(())
            })
            .unwrap(),
            _ => unreachable!("unknown mode {mode}"),
        }
    }
}

fn spawn(home: &Path, id: &str, mode: &str, tag: &str, count: u32) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_saver", "--nocapture", "--test-threads=1"])
        .env(
            CHILD_ENV,
            format!("{}|{id}|{mode}|{tag}|{count}", home.display()),
        )
        .spawn()
        .unwrap()
}

fn home(label: &str) -> PathBuf {
    igris_core::testdir::make(label)
}

#[test]
fn two_processes_saving_one_task_never_leave_a_torn_or_mixed_report() {
    let home = home("lock-save");
    let id = "t1-1";
    save_report(&home, &report(id, &"s".repeat(150_000))).unwrap();
    let mut a = spawn(&home, id, "save", "a", 150);
    let mut b = spawn(&home, id, "save", "b", 150);
    // The reader runs while both write: every look at the report is one writer's whole text.
    let mut looks = 0;
    while a.try_wait().unwrap().is_none() || b.try_wait().unwrap().is_none() {
        let r = load_report(&home, id)
            .unwrap_or_else(|e| panic!("torn report after {looks} looks: {e}"));
        let c = r.reason.chars().next().unwrap();
        assert!(
            r.reason.chars().all(|x| x == c),
            "a report mixing two writers' text after {looks} looks"
        );
        looks += 1;
    }
    assert!(a.wait().unwrap().success() && b.wait().unwrap().success());
    let last = load_report(&home, id).unwrap();
    assert_eq!(last.reason.len(), 150_000);
    assert!(looks > 0);
}

#[test]
fn two_processes_updating_one_task_lose_no_change() {
    let home = home("lock-update");
    let id = "t1-2";
    save_report(&home, &report(id, "")).unwrap();
    let mut a = spawn(&home, id, "update", "a", 200);
    let mut b = spawn(&home, id, "update", "b", 200);
    assert!(a.wait().unwrap().success() && b.wait().unwrap().success());
    let r = load_report(&home, id).unwrap();
    assert_eq!(r.reason.len(), 400, "a change was lost");
    assert_eq!(r.reason.matches('a').count(), 200);
}

/// A writer killed in the middle of saving (no chance to clean up) leaves a whole report, gives its
/// lock back (the system drops it with the process) and its leftover file is removed by the next save.
#[test]
fn a_writer_killed_mid_save_leaves_a_whole_report_and_a_free_lock() {
    let home = home("lock-kill");
    let id = "t1-3";
    save_report(&home, &report(id, &"s".repeat(150_000))).unwrap();
    for round in 0..5 {
        let mut w = spawn(&home, id, "save", "w", 1_000_000);
        // Wait until the writer is in its loop (its first save landed), then kill it at a different
        // moment each round: before, inside or between its saves.
        let waited = std::time::Instant::now();
        while load_report(&home, id).unwrap().reason.starts_with('s') {
            assert!(
                waited.elapsed() < std::time::Duration::from_secs(30),
                "the writer never saved"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(
            7 * (round + 1) * (round + 2),
        ));
        w.kill().unwrap();
        w.wait().unwrap();
        let r =
            load_report(&home, id).unwrap_or_else(|e| panic!("round {round}: torn report: {e}"));
        assert!(r.reason.chars().all(|c| c == 'w'), "round {round}");
        save_report(&home, &report(id, &"s".repeat(150_000))).unwrap();
    }
    let started = std::time::Instant::now();
    save_report(&home, &report(id, "after")).unwrap();
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "the dead writer still held the lock"
    );
    let leftovers: Vec<_> = std::fs::read_dir(home.join("tasks"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
