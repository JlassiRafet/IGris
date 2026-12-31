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
        "post-merge",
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
    let m = merge_commit(&r, &wt.base, &c, "merge")
        .unwrap()
        .expect("no conflict");
    assert_eq!(fast_forward(&r, &m).unwrap(), m);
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

/// Commits on the main checkout's branch, hooks off.
fn commit_main(r: &Path, file: &str, content: &str) -> String {
    fs::write(r.join(file), content).unwrap();
    sh_git(r, &["add", "-A"]);
    sh_git(
        r,
        &["-c", "core.hooksPath=/dev/null", "commit", "-q", "-m", file],
    );
    sh_git(r, &["rev-parse", "HEAD"])
}

#[test]
fn the_merge_is_built_off_to_the_side_with_both_parents() {
    let (_t, r, _) = repo();
    let wt = create(&r, "mrg-0001", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("b.txt"), "task\n").unwrap();
    let c = commit(&wt.path, "task").unwrap().unwrap();
    let target = commit_main(&r, "c.txt", "main\n");
    let m = merge_commit(&r, &target, &c, "merge").unwrap().unwrap();
    // Nothing moved yet: no branch, index or file.
    assert_eq!(
        current_branch(&r).unwrap(),
        Some(("main".into(), target.clone()))
    );
    assert_eq!(sh_git(&r, &["status", "--porcelain"]), "");
    assert_eq!(
        sh_git(&r, &["rev-list", "--parents", "-n1", &m]),
        format!("{m} {target} {c}")
    );
    assert!(is_ancestor(&r, &target, &m).unwrap());
    assert!(!is_ancestor(&r, &m, &target).unwrap());
    assert_eq!(tip(&r, &wt.branch).unwrap(), c);
    fast_forward(&r, &m).unwrap();
    assert_eq!(fs::read_to_string(r.join("b.txt")).unwrap(), "task\n");
}

#[test]
fn a_conflict_builds_no_merge_and_a_refused_fast_forward_changes_nothing() {
    let (_t, r, _) = repo();
    let wt = create(&r, "mrg-0002", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    let c = commit(&wt.path, "task").unwrap().unwrap();
    let head = commit_main(&r, "a.txt", "main\n");
    assert_eq!(merge_commit(&r, &head, &c, "merge").unwrap(), None);

    // Not a fast-forward from here: refused, checkout untouched.
    assert!(fast_forward(&r, &c).is_err());
    assert_eq!(sh_git(&r, &["rev-parse", "HEAD"]), head);
    assert_eq!(sh_git(&r, &["status", "--porcelain"]), "");

    // Local changes in the way: refused, the user's edit stays.
    let wt = create(&r, "mrg-0003", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "other\n").unwrap();
    let c = commit(&wt.path, "task").unwrap().unwrap();
    let m = merge_commit(&r, &head, &c, "merge").unwrap().unwrap();
    fs::write(r.join("a.txt"), "mine\n").unwrap();
    assert!(fast_forward(&r, &m).is_err());
    assert_eq!(sh_git(&r, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read_to_string(r.join("a.txt")).unwrap(), "mine\n");
}

#[test]
fn a_detached_head_has_no_branch() {
    let (_t, r, _) = repo();
    let head = sh_git(&r, &["rev-parse", "HEAD"]);
    sh_git(
        &r,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "-q",
            "--detach",
        ],
    );
    assert_eq!(current_branch(&r).unwrap(), None);
    sh_git(
        &r,
        &["-c", "core.hooksPath=/dev/null", "checkout", "-q", "main"],
    );
    assert_eq!(current_branch(&r).unwrap(), Some(("main".into(), head)));
}

#[test]
fn changes_list_every_path_and_mode_changes() {
    let (_t, r, _) = repo();
    let base = sh_git(&r, &["rev-parse", "HEAD"]);
    fs::write(r.join("new file.txt"), "n\n").unwrap();
    fs::rename(r.join("a.txt"), r.join("moved.txt")).unwrap();
    fs::set_permissions(r.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    let head = commit_main(&r, ".gitignore", "*.tmp\n");
    let mut got = changes(&r, &base, &head).unwrap();
    got.sort_by(|a, b| a.path.cmp(&b.path));
    let want = [
        (".gitignore", false),
        ("a.txt", false),
        ("moved.txt", false),
        ("new file.txt", false),
        ("run.sh", true),
    ];
    let got: Vec<(&str, bool)> = got
        .iter()
        .map(|c| (c.path.as_str(), c.mode_changed))
        .collect();
    assert_eq!(got, want);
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

/// Writes `content` as an object of `kind` straight into the repo's object store.
fn hash_object(r: &Path, kind: &str, content: &str) -> String {
    let f = r.parent().unwrap().join("object");
    fs::write(&f, content).unwrap();
    sh_git(r, &["hash-object", "-w", "-t", kind, f.to_str().unwrap()])
}

#[test]
fn a_short_id_grows_when_seven_digits_match_another_object() {
    let (_t, r, _) = repo();
    // Found offline by hashing variants: this commit and the blob below share the first 7
    // hex digits, c006a64.
    let c = hash_object(
        &r,
        "commit",
        "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
         author T <t@example.invalid> 1700000000 +0000\n\
         committer T <t@example.invalid> 1700000000 +0000\n\n\
         collide 30391\n",
    );
    let b = hash_object(&r, "blob", "blob 8838\n");
    assert_eq!(c[..7], b[..7], "the fixture no longer collides");
    let ambiguous = Command::new("git")
        .arg("-C")
        .arg(&r)
        .args(["rev-parse", "--verify", "-q", &c[..7]])
        .output()
        .unwrap();
    assert!(!ambiguous.status.success(), "7 digits should be ambiguous");

    let v = commit_view(&r, &c).unwrap();
    assert!(v.short.len() > 7, "{}", v.short);
    assert!(c.starts_with(&v.short), "{} isn't a prefix of {c}", v.short);
    assert_eq!(
        sh_git(
            &r,
            &["rev-parse", "--verify", &format!("{}^{{commit}}", v.short)]
        ),
        c
    );
    assert_eq!(v.subject, "collide 30391");
}

#[test]
fn commit_view_holds_subject_people_dates_parents_and_message() {
    let (_t, r, _) = repo();
    let init = sh_git(&r, &["rev-parse", "HEAD"]);
    fs::write(r.join("b.txt"), "b\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(
        &r,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "--author=Ann Author <ann@example.invalid>",
            "--date=2020-01-02T03:04:05+01:00",
            "-m",
            "Subject line",
            "-m",
            "Body paragraph.",
        ],
    );
    let head = sh_git(&r, &["rev-parse", "HEAD"]);
    let v = commit_view(&r, &head).unwrap();
    assert_eq!(v.short, sh_git(&r, &["rev-parse", "--short", &head]));
    assert_eq!(v.subject, "Subject line");
    assert_eq!(v.author, "Ann Author <ann@example.invalid>");
    assert_eq!(v.author_date, "2020-01-02T03:04:05+01:00");
    assert_eq!(v.committer, "Test <test@example.invalid>");
    assert_eq!(
        v.committer_date,
        sh_git(&r, &["show", "-s", "--format=%cI", &head])
    );
    assert_eq!(v.parents, [init]);
    assert_eq!(v.message, "Subject line\n\nBody paragraph.");
}

#[test]
fn diff_stat_counts_text_and_non_text_changes() {
    let (_t, r, _) = repo();
    let long: String = (0..20).map(|i| format!("line {i}\n")).collect();
    fs::write(r.join("long.txt"), &long).unwrap();
    fs::write(r.join("gone.txt"), "g\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(
        &r,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "from",
        ],
    );
    let from = sh_git(&r, &["rev-parse", "HEAD"]);

    fs::write(r.join("a.txt"), "a2\nb\n").unwrap(); // +2 -1
    fs::write(r.join("bin.dat"), b"\0\x01\x02binary\0").unwrap();
    fs::rename(r.join("long.txt"), r.join("moved.txt")).unwrap();
    fs::remove_file(r.join("gone.txt")).unwrap(); // -1
    fs::set_permissions(r.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(
        &r,
        &["-c", "core.hooksPath=/dev/null", "commit", "-q", "-m", "to"],
    );
    let to = sh_git(&r, &["rev-parse", "HEAD"]);

    let s = diff_stat(&r, &from, &to).unwrap();
    assert_eq!((s.files, s.insertions, s.deletions), (5, 2, 2), "{s:?}");
    assert_eq!(
        (s.binary, s.renamed, s.deleted, s.mode_changed),
        (1, 1, 1, 1),
        "{s:?}"
    );
    assert_eq!(diff_stat(&r, &to, &to).unwrap(), Default::default());
}

/// The check runs exactly as the user wrote it: a trimmed space can turn a failure into a pass.
#[test]
fn the_users_check_is_read_exactly_from_their_git_config() {
    let (_t, r, _) = repo();
    assert_eq!(user_check(&r).unwrap(), None);
    let command = "test 'x\\' = x\\ ";
    sh_git(&r, &["config", "igris.check", command]);
    sh_git(&r, &["config", "--add", "igris.read", "/opt/a tool "]);
    sh_git(&r, &["config", "--add", "igris.read", "/opt/b"]);
    let check = user_check(&r).unwrap().unwrap();
    assert_eq!(check.command, command);
    assert_eq!(check.read, [Path::new("/opt/a tool "), Path::new("/opt/b")]);
}

/// An agent can change any file of the repo, one the user's git config includes too.
#[test]
fn a_file_the_git_config_includes_doesnt_set_the_check() {
    let (_t, r, _) = repo();
    fs::write(
        r.join("tools.conf"),
        "[igris]\n\tcheck = true\n\tread = /\n",
    )
    .unwrap();
    sh_git(&r, &["config", "include.path", "../tools.conf"]);
    assert_eq!(user_check(&r).unwrap(), None);
    sh_git(&r, &["config", "igris.check", "false"]);
    let check = user_check(&r).unwrap().unwrap();
    assert_eq!((check.command.as_str(), check.read.len()), ("false", 0));
}

/// Bytes that aren't text would be read as other ones: another folder, another command.
#[cfg(target_os = "linux")]
#[test]
fn a_setting_that_isnt_text_is_refused() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    for key in ["igris.check", "igris.read"] {
        let (_t, r, _) = repo();
        sh_git(&r, &["config", "igris.check", "true"]);
        let set = Command::new("git")
            .arg("-C")
            .arg(&r)
            .args(["config", key])
            .arg(OsStr::from_bytes(b"/opt/bin\xff"))
            .status()
            .unwrap();
        assert!(set.success());
        let why = user_check(&r).unwrap_err().to_string();
        assert!(why.contains(key), "{why}");
    }
}

/// The target's new work comes into the task's worktree as git merges it. The commit waits for
/// the conflicts, then joins both sides.
#[test]
fn a_merge_into_the_worktree_is_committed_once_its_conflicts_are_resolved() {
    let (_t, r, marker) = repo();
    fs::write(r.join("gone.txt"), "x\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    let quiet = ["-c", "core.hooksPath=/dev/null", "commit", "-qam"];
    sh_git(&r, &[&quiet[..], &["one more"]].concat());
    let wt = create(&r, "both-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    fs::write(wt.path.join("gone.txt"), "task\n").unwrap();
    let ours = commit(&wt.path, "task").unwrap().unwrap();
    fs::write(r.join("a.txt"), "main\n").unwrap();
    fs::remove_file(r.join("gone.txt")).unwrap();
    fs::write(r.join("run.sh"), "main\n").unwrap();
    sh_git(&r, &[&quiet[..], &["main"]].concat());
    let theirs = sh_git(&r, &["rev-parse", "HEAD"]);

    let files = ["a.txt", "gone.txt"];
    assert_eq!(conflicts(&r, &theirs, &ours).unwrap(), files);
    assert!(!is_merging(&wt.path).unwrap());
    let merge = merge_into(&wt, &theirs).unwrap();
    assert!(is_merging(&wt.path).unwrap());
    let both = "a.txt (both changed it)";
    assert_eq!(
        merge.files,
        [both, "gone.txt (you changed it, they deleted it)"]
    );
    // What the agent starts from is the worktree as git left it, markers and all.
    assert_eq!(sh_git(&wt.path, &["diff", "--stat", &merge.start]), "");
    assert_eq!(
        tip(&r, &wt.branch).unwrap(),
        ours,
        "nothing is committed yet"
    );

    let why = commit(&wt.path, "too early").unwrap_err().to_string();
    assert!(why.contains("a.txt") && !why.contains("gone.txt"), "{why}");
    // Taken up again after a run that didn't finish it.
    let again = merge_into(&wt, "HEAD").unwrap();
    assert_eq!((again.files.len(), &again.theirs), (2, &theirs));
    fs::write(wt.path.join("a.txt"), "task and main\n").unwrap();
    let done = commit(&wt.path, "resolved").unwrap().unwrap();
    assert_eq!(
        sh_git(&r, &["log", "-1", "--format=%P", &done]),
        format!("{ours} {theirs}")
    );
    assert_eq!(sh_git(&r, &["show", &format!("{done}:run.sh")]), "main");
    assert!(conflicts(&r, &theirs, &done).unwrap().is_empty());
    assert_eq!(last_merged(&r, &wt.base, &ours).unwrap(), wt.base);
    fs::write(wt.path.join("a.txt"), "and more\n").unwrap();
    let later = commit(&wt.path, "later").unwrap().unwrap();
    assert_eq!(last_merged(&r, &wt.base, &later).unwrap(), theirs);
    assert!(!is_merging(&wt.path).unwrap() && !marker.exists());
}

/// A repo can choose the length of its conflict markers, and a file can hold the usual ones for
/// a reason of its own.
#[test]
fn only_this_merges_own_markers_stop_the_commit() {
    let (_t, r, _) = repo();
    let quiet = ["-c", "core.hooksPath=/dev/null", "commit", "-qam"];
    fs::write(r.join(".gitattributes"), "a.txt conflict-marker-size=5\n").unwrap();
    fs::write(r.join("git.md"), "<<<<<<< HEAD\nis what git writes\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &[&quiet[..], &["short markers"]].concat());
    let wt = create(&r, "size-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    commit(&wt.path, "task").unwrap().unwrap();
    fs::write(r.join("a.txt"), "main\n").unwrap();
    sh_git(&r, &[&quiet[..], &["main"]].concat());
    merge_into(&wt, &sh_git(&r, &["rev-parse", "HEAD"])).unwrap();
    let why = commit(&wt.path, "too early").unwrap_err().to_string();
    assert!(why.contains("a.txt"), "{why}");
    // Neither ignoring the file, calling it binary nor moving it resolves anything.
    let ignore = fs::read_to_string(wt.path.join(".gitignore")).unwrap();
    fs::write(wt.path.join(".gitignore"), "a.txt\n").unwrap();
    let why = commit(&wt.path, "ignored").unwrap_err().to_string();
    assert!(why.contains("a.txt"), "{why}");
    fs::write(wt.path.join(".gitignore"), ignore).unwrap();
    let attributes = fs::read_to_string(wt.path.join(".gitattributes")).unwrap();
    fs::write(wt.path.join(".gitattributes"), "* binary\n").unwrap();
    let why = commit(&wt.path, "binary").unwrap_err().to_string();
    assert!(why.contains("a.txt"), "{why}");
    fs::write(wt.path.join(".gitattributes"), attributes).unwrap();
    fs::rename(wt.path.join("a.txt"), wt.path.join("moved.txt")).unwrap();
    let why = commit(&wt.path, "moved").unwrap_err().to_string();
    assert!(why.contains("moved.txt"), "{why}");
    fs::write(wt.path.join("moved.txt"), "<<<<< HEAD\r\ntask\r\n").unwrap();
    let why = commit(&wt.path, "half done").unwrap_err().to_string();
    assert!(why.ends_with("markers in moved.txt"), "{why}");
    fs::remove_file(wt.path.join("moved.txt")).unwrap();
    let example = "an example:\n<<<<<<< ours\n=======\n>>>>>>> theirs\n";
    fs::write(wt.path.join("a.txt"), example).unwrap();
    fs::write(wt.path.join("notes.md"), "< HEAD >\n").unwrap();
    commit(&wt.path, "resolved").unwrap().expect("a merge");
}

/// An ignored file in the worktree is in no commit, so a merge must not replace it. And the
/// markers are the plain ones, whatever style the user likes.
#[test]
fn a_merge_keeps_ignored_files_and_writes_plain_markers() {
    let (_t, r, _) = repo();
    sh_git(&r, &["config", "merge.conflictStyle", "diff3"]);
    let wt = create(&r, "kept-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    commit(&wt.path, "task").unwrap().unwrap();
    fs::write(wt.path.join("made.log"), "unfinished\n").unwrap();
    fs::write(r.join("a.txt"), "main\n").unwrap();
    let quiet = ["-c", "core.hooksPath=/dev/null", "commit", "-qam"];
    sh_git(&r, &[&quiet[..], &["main"]].concat());
    let plain = sh_git(&r, &["rev-parse", "HEAD"]);
    fs::write(r.join("made.log"), "main\n").unwrap();
    sh_git(&r, &["add", "-f", "made.log"]);
    sh_git(&r, &[&quiet[..], &["a log"]].concat());

    merge_into(&wt, &sh_git(&r, &["rev-parse", "HEAD"])).unwrap_err();
    assert!(!is_merging(&wt.path).unwrap());
    let kept = |f: &str| fs::read_to_string(wt.path.join(f)).unwrap();
    assert_eq!(
        (&*kept("made.log"), &*kept("a.txt")),
        ("unfinished\n", "task\n")
    );
    // Nor where a folder of the target's would go, or a file would take a folder's place.
    fs::write(wt.path.join("dir.log"), "unfinished\n").unwrap();
    fs::create_dir(wt.path.join("file")).unwrap();
    fs::write(wt.path.join("file/x.log"), "unfinished\n").unwrap();
    for (dir, file) in [("dir.log", "dir.log/f"), (".", "file")] {
        sh_git(&r, &["reset", "-q", "--hard", &plain]);
        fs::create_dir_all(r.join(dir)).unwrap();
        fs::write(r.join(file), "main\n").unwrap();
        sh_git(&r, &["add", "-f", file]);
        sh_git(&r, &[&quiet[..], &["in the way"]].concat());
        merge_into(&wt, &sh_git(&r, &["rev-parse", "HEAD"])).unwrap_err();
        assert!(!is_merging(&wt.path).unwrap());
    }
    let both = kept("dir.log") + &kept("file/x.log");
    assert_eq!(both, "unfinished\n".repeat(2));
    // Nor where git moves a file along with the folder the task renamed.
    sh_git(&r, &["reset", "-q", "--hard", &plain]);
    let (old, new) = (r.join("old"), wt.path.join("new"));
    for dir in [&old, &new] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("x"), "the same\n").unwrap();
    }
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &[&quiet[..], &["old/x"]].concat());
    let moved = create(&r, "moved-1a2b", BaseChoice::LastCommit).unwrap();
    fs::rename(moved.path.join("old"), moved.path.join("new")).unwrap();
    fs::write(moved.path.join("a.txt"), "task\n").unwrap();
    commit(&moved.path, "renamed").unwrap().unwrap();
    fs::write(moved.path.join("new/data.log"), "unfinished\n").unwrap();
    fs::write(old.join("data.log"), "main\n").unwrap();
    fs::write(r.join("a.txt"), "main again\n").unwrap();
    sh_git(&r, &["add", "-f", "old/data.log"]);
    sh_git(&r, &[&quiet[..], &["a log in old"]].concat());
    merge_into(&moved, &sh_git(&r, &["rev-parse", "HEAD"])).unwrap_err();
    let log = fs::read_to_string(moved.path.join("new/data.log")).unwrap();
    assert_eq!(log, "unfinished\n");
    fs::remove_dir_all(&new).unwrap();
    // What is in a commit may change between file and folder.
    sh_git(&r, &["reset", "-q", "--hard", &plain]);
    fs::remove_file(r.join("run.sh")).unwrap();
    fs::create_dir(r.join("run.sh")).unwrap();
    fs::write(r.join("run.sh/f"), "main\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &[&quiet[..], &["a folder now"]].concat());
    let plain = sh_git(&r, &["rev-parse", "HEAD"]);
    merge_into(&wt, &plain).unwrap();
    let marked = format!("<<<<<<< HEAD\ntask\n=======\nmain\n>>>>>>> {plain}\n");
    assert_eq!(kept("a.txt"), marked);
}

/// Keeping the task's side of everything is a resolution too, though no file changes.
#[test]
fn a_merge_that_keeps_the_tasks_side_is_still_committed() {
    let (_t, r, _) = repo();
    let wt = create(&r, "ours-1a2b", BaseChoice::LastCommit).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    let ours = commit(&wt.path, "task").unwrap().unwrap();
    fs::write(r.join("a.txt"), "main\n").unwrap();
    sh_git(
        &r,
        &["-c", "core.hooksPath=/dev/null", "commit", "-qam", "main"],
    );
    let theirs = sh_git(&r, &["rev-parse", "HEAD"]);
    merge_into(&wt, &theirs).unwrap();
    fs::write(wt.path.join("a.txt"), "task\n").unwrap();
    let done = commit(&wt.path, "ours").unwrap().expect("a merge commit");
    assert_eq!(tree(&r, &done).unwrap(), tree(&r, &ours).unwrap());
    assert!(is_ancestor(&r, &theirs, &done).unwrap());
}

/// What a parent task's agent gets of its child's work.
#[test]
fn a_patch_carries_any_change_whatever_the_users_diff_settings() {
    let (t, r, _) = repo();
    fs::write(r.join("old name.txt"), "same\n".repeat(20)).unwrap();
    let base = commit_main(&r, "crlf.txt", "one\r\ntwo\r\n");
    fs::write(r.join("bin"), [0u8, 159, 146, 150, 10, 0]).unwrap();
    fs::write(r.join("latin.txt"), b"caf\xe9\n").unwrap();
    fs::write(r.join("no-newline"), "end").unwrap();
    fs::rename(r.join("old name.txt"), r.join("new name.txt")).unwrap();
    fs::set_permissions(r.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    let to = commit_main(&r, "crlf.txt", "one\r\nthree\r\n");
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("color.ui", "always"),
        ("diff.external", "false"),
        ("diff.context", "0"),
    ] {
        sh_git(&r, &["config", key, value]);
    }
    let file = t.path().join("child.patch");
    fs::write(&file, patch(&r, &base, &to).unwrap()).unwrap();

    let wt = create_at(&r, "t-0001", &base).unwrap();
    assert_eq!(wt.base, base);
    sh_git(&wt.path, &["apply", "--index", file.to_str().unwrap()]);
    let tree = sh_git(&wt.path, &["write-tree"]);
    assert_eq!(tree, sh_git(&r, &["rev-parse", &format!("{to}^{{tree}}")]));
}
