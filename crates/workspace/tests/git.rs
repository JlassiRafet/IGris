use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use igris_contracts::BaseChoice;
use igris_workspace::*;

/// Test-only git in a throwaway repo, with a local identity so commits work on CI.
fn sh_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

/// A repo with one commit holding `a.txt` and `run.sh`, plus a marker file path that every
/// hook would create if it ran.
fn repo() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let r = t.path().join("repo");
    fs::create_dir(&r).unwrap();
    sh_git(&r, &["init", "-q", "-b", "main"]);
    sh_git(&r, &["config", "user.name", "Test"]);
    sh_git(&r, &["config", "user.email", "test@example.invalid"]);
    sh_git(&r, &["config", "commit.gpgsign", "false"]);
    fs::write(r.join("a.txt"), "a\n").unwrap();
    fs::write(r.join("run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(r.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(r.join(".gitignore"), "*.log\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &["commit", "-q", "-m", "init"]);
    let marker = t.path().join("hook-ran");
    for hook in [
        "pre-commit",
        "post-checkout",
        "pre-merge-commit",
        "commit-msg",
        "post-commit",
    ] {
        let p = r.join(".git/hooks").join(hook);
        fs::write(
            &p,
            format!("#!/bin/sh\necho {hook} >> '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    (t, r, marker)
}

#[test]
fn hooks_never_run_and_commits_succeed() {
    let (_t, r, marker) = repo();
    let wt = create(&r, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    assert_eq!(sh_git(&wt.path, &["rev-parse", "HEAD"]), c);
    assert_eq!(
        sh_git(&r, &["rev-parse", "main"]),
        wt.base,
        "base branch moved"
    );
    assert_eq!(commit(&wt.path, "nothing").unwrap(), None);
    merge(&r, &wt.branch).unwrap();
    assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "changed\n");
    assert!(
        !marker.exists(),
        "a hook ran: {}",
        fs::read_to_string(&marker).unwrap()
    );
}

#[test]
fn igris_folder_is_excluded_once() {
    let (_t, r, _) = repo();
    create(&r, "one-0001", BaseChoice::LastCommit).unwrap();
    create(&r, "two-0002", BaseChoice::LastCommit).unwrap();
    assert_eq!(sh_git(&r, &["status", "--porcelain"]), "");
    let exclude = fs::read_to_string(r.join(".git/info/exclude")).unwrap();
    assert_eq!(exclude.lines().filter(|l| *l == ".igris/").count(), 1);
}

#[test]
fn remove_leaves_nothing_and_stays_beneath_worktrees() {
    let (t, r, _) = repo();
    let wt = create(&r, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("new.txt"), "x").unwrap();
    let outside = t.path().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, wt.path.join("link")).unwrap();
    remove(&r, "fix-1a2b").unwrap();
    assert!(!wt.path.exists());
    assert!(!sh_git(&r, &["worktree", "list", "--porcelain"]).contains("fix-1a2b"));
    assert_eq!(
        sh_git(&r, &["branch", "--list", "igris/fix-1a2b"]),
        "  igris/fix-1a2b"
    );
    assert!(outside.exists(), "followed a symlink out of the worktree");
    for bad in ["../repo", "..", "/tmp", "a/b", "", "-rf"] {
        assert!(remove(&r, bad).is_err(), "{bad:?} accepted");
    }
    assert!(r.join("a.txt").exists());
}

#[test]
fn commit_only_leaves_other_staged_files_alone() {
    let (_t, r, _) = repo();
    fs::write(r.join("a.txt"), "staged by the user\n").unwrap();
    sh_git(&r, &["add", "a.txt"]);
    fs::write(r.join("igris.toml"), "[checks]\n").unwrap();
    commit_only(&r, "igris.toml", "chore: add igris.toml").unwrap();
    assert_eq!(
        sh_git(&r, &["show", "--name-only", "--format=", "HEAD"]),
        "igris.toml"
    );
    assert_eq!(sh_git(&r, &["diff", "--cached", "--name-only"]), "a.txt");
    assert_eq!(
        fs::read_to_string(r.join("a.txt")).unwrap(),
        "staged by the user\n"
    );
}

#[test]
fn include_changes_copies_dirty_and_untracked_files_only() {
    let (_t, r, _) = repo();
    fs::write(r.join("a.txt"), "dirty\n").unwrap();
    fs::remove_file(r.join("run.sh")).unwrap();
    fs::create_dir(r.join("new")).unwrap();
    fs::write(r.join("new/tool.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(r.join("new/tool.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(r.join("debug.log"), "ignored").unwrap();
    let wt = create(&r, "inc-0001", BaseChoice::IncludeChanges).unwrap();
    assert_eq!(
        fs::read_to_string(wt.path.join("a.txt")).unwrap(),
        "dirty\n"
    );
    assert!(!wt.path.join("run.sh").exists());
    assert_eq!(
        fs::metadata(wt.path.join("new/tool.sh")).unwrap().mode() & 0o777,
        0o755
    );
    assert!(
        !wt.path.join("debug.log").exists(),
        "copied an ignored file"
    );
    // The user's checkout is untouched.
    assert_eq!(
        sh_git(&r, &["status", "--porcelain", "--untracked-files=no"]),
        " M a.txt\n D run.sh"
    );
}

#[test]
fn every_file_has_one_link_and_a_planted_hard_link_is_recreated() {
    let (t, r, _) = repo();
    fs::write(r.join("a.txt"), "dirty\n").unwrap();
    let wt = create(&r, "lnk-0001", BaseChoice::IncludeChanges).unwrap();
    assert!(single_links(&wt.path).unwrap().is_empty());
    let outside = t.path().join("bashrc");
    fs::write(&outside, "safe\n").unwrap();
    fs::hard_link(&outside, wt.path.join("planted")).unwrap();
    assert_eq!(single_links(&wt.path).unwrap(), [PathBuf::from("planted")]);
    assert_eq!(fs::metadata(wt.path.join("planted")).unwrap().nlink(), 1);
    fs::write(wt.path.join("planted"), "agent wrote this\n").unwrap();
    assert_eq!(fs::read_to_string(&outside).unwrap(), "safe\n");
    assert_eq!(fs::metadata(&outside).unwrap().nlink(), 1);
}

#[test]
fn a_symlink_in_the_changes_stops_the_import() {
    let (_t, r, _) = repo();
    std::os::unix::fs::symlink("/etc/passwd", r.join("pw")).unwrap();
    assert!(matches!(
        create(&r, "sym-0001", BaseChoice::IncludeChanges),
        Err(WorkspaceError::NotAFile {
            kind: "symlink",
            ..
        })
    ));
}

#[test]
fn a_conflicting_merge_changes_nothing() {
    let (_t, r, _) = repo();
    let wt = create(&r, "mrg-0001", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    commit(&wt.path, "task").unwrap();
    fs::write(r.join("a.txt"), "main\n").unwrap();
    sh_git(
        &r,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-am",
            "main",
        ],
    );
    let head = sh_git(&r, &["rev-parse", "HEAD"]);
    assert!(merge(&r, &wt.branch).is_err());
    assert_eq!(sh_git(&r, &["rev-parse", "HEAD"]), head);
    assert_eq!(sh_git(&r, &["status", "--porcelain"]), "");
}

#[test]
fn parallel_creates_and_removes_in_one_repo_all_succeed() {
    // Two `git worktree add`s at once can read each other's half-written metadata and fail
    // ("failed to read .git/worktrees/<other>/commondir"); seen on CI with two parallel tasks.
    for round in 0..5 {
        let (_t, r, _) = repo();
        fs::write(r.join(".git/info/exclude"), "user-line\n").unwrap();
        let tasks: Vec<String> = (0..16).map(|i| format!("task-{round}-{i:02}")).collect();
        std::thread::scope(|s| {
            for t in &tasks {
                let r = &r;
                s.spawn(move || create(r, t, BaseChoice::LastCommit).unwrap());
            }
        });
        let exclude = fs::read_to_string(r.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude, "user-line\n.igris/\n");
        assert_eq!(sh_git(&r, &["worktree", "list"]).lines().count(), 17);
        std::thread::scope(|s| {
            for t in &tasks {
                let r = &r;
                s.spawn(move || remove(r, t).unwrap());
            }
        });
        assert_eq!(sh_git(&r, &["worktree", "list"]).lines().count(), 1);
    }
}
