//! Its own test binary: it finds the core by its command line, so no other core from these
//! tests may run beside it.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

#[test]
fn killing_the_core_leaves_the_task_interrupted() {
    let e = env(
        "{\"event\": {\"type\": \"text\", \"delta\": \"working\\n\"}}\n{\"sleep_ms\": 30000}\n",
    );
    let run = e
        .igris()
        .args(["run", "A task that never ends", "--repo"])
        .arg(&e.repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Wait for the agent to be working, then kill the core hard (the newest one: ours).
    let core = format!("{} core", env!("CARGO_BIN_EXE_igris"));
    let t = Instant::now();
    let pid = loop {
        let out = Command::new("pgrep")
            .args(["-n", "-f", "-x", &core])
            .output()
            .unwrap();
        let pids = text(&out.stdout);
        let worktrees = e.repo.join(".igris/worktrees");
        if let (Some(p), true) = (
            pids.lines().next(),
            worktrees
                .read_dir()
                .map(|mut d| d.next().is_some())
                .unwrap_or(false),
        ) {
            break p.to_owned();
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "the core or its task never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        Command::new("kill")
            .args(["-9", &pid])
            .status()
            .unwrap()
            .success()
    );

    let out = run.wait_with_output().unwrap();
    let stdout = text(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(130),
        "{stdout}\n{}",
        text(&out.stderr)
    );
    assert!(stdout.trim_end().ends_with("! interrupted"), "{stdout}");
    let id = stdout
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("Task ")
        .trim_end_matches(" started.")
        .to_owned();

    // The next command starts a fresh core, which marks the task interrupted.
    let export = e.igris().args(["export", &id]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&export.stdout).unwrap();
    assert_eq!(v["state"], "interrupted");
    assert_eq!(git(&e.repo, &["rev-parse", "main"]), e.base);
}
