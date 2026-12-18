mod common;

use common::*;

const RECORDING: &str = r#"{"event": {"type": "text", "delta": "working\n"}}
{"sleep_ms": 500}
{"write": {"path": "out.txt", "content": "done\n"}}
"#;

#[test]
fn two_parallel_runs_reach_ready_with_a_commit_each_and_the_base_unchanged() {
    let e = env(RECORDING);
    let spawn = |t: &str| {
        e.igris()
            .args(["run", t, "--repo"])
            .arg(&e.repo)
            .env("NO_COLOR", "1")
            // Closed stdin: the land card gets no answer and the task stays Ready.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (a, b) = (spawn("First parallel task"), spawn("Second parallel task"));
    for out in [a.wait_with_output().unwrap(), b.wait_with_output().unwrap()] {
        let stdout = text(&out.stdout);
        assert_eq!(
            out.status.code(),
            Some(0),
            "stdout:\n{stdout}\nstderr:\n{}",
            text(&out.stderr)
        );
        assert!(stdout.trim_end().ends_with("✓ worked"), "{stdout}");
        assert!(stdout.contains("[3/3] Agent working… done ("), "{stdout}");
        assert!(
            !stdout.contains('\x1b') && !text(&out.stderr).contains('\x1b'),
            "escape codes with NO_COLOR"
        );
        let (branch, commit) = ready_line(&stdout);
        assert_eq!(
            git(&e.repo, &["rev-parse", &branch]),
            git(&e.repo, &["rev-parse", &commit])
        );
        assert_eq!(
            git(&e.repo, &["show", &format!("{commit}:out.txt")]),
            "done"
        );
    }
    assert_eq!(
        git(&e.repo, &["rev-parse", "main"]),
        e.base,
        "the base branch moved"
    );
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
}

#[test]
fn piped_output_has_no_escape_codes_even_without_no_color() {
    let e = env(RECORDING);
    let out = e.run("Plain output please");
    assert_eq!(out.status.code(), Some(0));
    assert!(!text(&out.stdout).contains('\x1b'));
}

#[test]
fn a_missing_repo_prints_what_why_and_fix_and_exits_1() {
    let e = env(RECORDING);
    let out = e
        .igris()
        .args(["run", "x", "--repo"])
        .arg(e.dir.path().join("nope"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1));
    assert!(err.contains("nope isn't a folder."), "{err}");
    assert!(err.contains("  Why: ") && err.contains("  Fix: "), "{err}");
    assert!(text(&out.stdout).trim_end().ends_with("✗ failed"));
    assert!(!err.contains('\x1b'));
}

#[test]
fn export_prints_the_record_as_json() {
    let e = env(RECORDING);
    let out = e.run("Export me later");
    let id = text(&out.stdout)
        .lines()
        .next()
        .unwrap()
        .trim_start_matches("Task ")
        .trim_end_matches(" started.")
        .to_owned();
    let out = e.igris().args(["export", &id]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["state"], "ready");
    assert!(!v["events"].as_array().unwrap().is_empty());
    let missing = e.igris().args(["export", "no-such-task"]).output().unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(text(&missing.stderr).contains("There is no task no-such-task."));
}
