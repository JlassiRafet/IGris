//! Git inside the sandbox (D128): the agent gets a task-owned object store with only the base
//! commit's history, and host-side git never runs config, hooks, filters or credential
//! helpers the agent can change. The run inside the real srt needs the pinned srt
//! (`npm ci --ignore-scripts` in `crates/sandbox/srt`); without it that test skips locally
//! and fails under `CI`.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use igris_contracts::{BaseChoice, Worktree};
use igris_sandbox::paths::Root;
use igris_workspace::*;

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

struct Repo {
    _t: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    /// Objects the task must never reach: a commit and blob on another branch, a loose
    /// unreachable blob.
    canaries: Vec<String>,
}

fn repo() -> Repo {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let r = root.join("repo");
    fs::create_dir(&r).unwrap();
    sh_git(&r, &["init", "-q", "-b", "main"]);
    sh_git(&r, &["config", "user.name", "Test"]);
    sh_git(&r, &["config", "user.email", "test@example.invalid"]);
    sh_git(&r, &["config", "commit.gpgsign", "false"]);
    fs::write(r.join("a.txt"), "a\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &["commit", "-q", "-m", "init"]);
    sh_git(&r, &["checkout", "-q", "-b", "secret"]);
    fs::write(r.join("secret.txt"), "canary on another branch 7d1e\n").unwrap();
    sh_git(&r, &["add", "-A"]);
    sh_git(&r, &["commit", "-q", "-m", "secret"]);
    let commit = sh_git(&r, &["rev-parse", "HEAD"]);
    let blob = sh_git(&r, &["rev-parse", "HEAD:secret.txt"]);
    sh_git(&r, &["checkout", "-q", "main"]);
    let loose = Command::new("git")
        .arg("-C")
        .arg(&r)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin
                .take()
                .unwrap()
                .write_all(b"unreachable canary 3b9a\n")?;
            c.wait_with_output()
        })
        .unwrap();
    let loose = String::from_utf8(loose.stdout).unwrap().trim().to_owned();
    Repo {
        _t: t,
        root,
        repo: r,
        canaries: vec![commit, blob, loose],
    }
}

/// The task's git store, where the sandbox's `GIT_DIR` points: in the task home.
fn store_of(r: &Repo) -> PathBuf {
    r.root.join("home").join(igris_sandbox::srt::GIT_STORE)
}

fn with_store(r: &Repo, task: &str) -> Worktree {
    let wt = create(&r.repo, task, BaseChoice::LastCommit).unwrap();
    fs::create_dir_all(r.root.join("home")).unwrap();
    agent_store(&wt, &store_of(r)).unwrap();
    wt
}

/// git as the agent runs it inside the sandbox: through `GIT_DIR` and `GIT_WORK_TREE`.
fn agent_git(r: &Repo, wt: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(args)
        .env("GIT_DIR", store_of(r))
        .env("GIT_WORK_TREE", wt)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

#[test]
fn the_agent_store_holds_only_the_base_history() {
    let r = repo();
    // The canaries are in the host's object store.
    let host = sh_git(
        &r.repo,
        &["cat-file", "--batch-all-objects", "--batch-check"],
    );
    for c in &r.canaries {
        assert!(host.contains(c.as_str()), "{c} not planted");
    }
    let wt = with_store(&r, "fix-1a2b");
    let store = store_of(&r);
    assert!(store.is_dir());
    // The worktree's `.git` stays git's link to the host's records.
    assert!(wt.path.join(".git").is_file());
    let inside = agent_git(
        &r,
        &wt.path,
        &["cat-file", "--batch-all-objects", "--batch-check"],
    );
    for c in &r.canaries {
        assert!(!inside.contains(c.as_str()), "{c} reachable from the task");
    }
    assert!(!store.join("objects/info/alternates").exists());
    assert_eq!(
        agent_git(&r, &wt.path, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/igris/fix-1a2b"
    );
    assert_eq!(agent_git(&r, &wt.path, &["rev-parse", "HEAD"]), wt.base);
    assert_eq!(agent_git(&r, &wt.path, &["remote"]), "");
    // The index matches the files: nothing shows as changed.
    assert_eq!(agent_git(&r, &wt.path, &["status", "--porcelain"]), "");
}

/// A script that leaves `marker` if anything runs it.
fn tripwire(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let p = dir.join(name);
    fs::write(
        &p,
        format!("#!/bin/sh\necho {name} >> '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn git_dir_config(git_dir: &Path, key: &str, value: &str) {
    let out = Command::new("git")
        .arg(format!("--git-dir={}", git_dir.display()))
        .args(["config", key, value])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What an agent can write: its store's config and hooks (`store`, a git dir), attributes in
/// the worktree, and a nested repo there.
fn plant_traps(r: &Repo, wt: &Path, store: &Path) -> PathBuf {
    let marker = r.root.join("trap-ran");
    let bin = r.root.join("traps");
    fs::create_dir_all(&bin).unwrap();
    let t = |n: &str| tripwire(&bin, n, &marker).display().to_string();
    let config = |git_dir: &Path| {
        for (k, v) in [
            ("core.fsmonitor", t("fsmonitor")),
            ("core.hooksPath", bin.display().to_string()),
            ("filter.trap.clean", t("clean")),
            ("filter.trap.smudge", t("smudge")),
            ("filter.trap.process", t("process")),
            ("diff.trap.textconv", t("textconv")),
            ("credential.helper", format!("!{}", t("credential"))),
            ("core.pager", t("pager")),
        ] {
            git_dir_config(git_dir, k, &v);
        }
    };
    config(store);
    fs::create_dir_all(store.join("hooks")).unwrap();
    for hook in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "post-checkout",
        "post-index-change",
    ] {
        tripwire(&store.join("hooks"), hook, &marker);
        tripwire(&bin, hook, &marker);
    }
    fs::write(wt.join(".gitattributes"), "* filter=trap diff=trap\n").unwrap();
    let sub = wt.join("sub");
    fs::create_dir(&sub).unwrap();
    sh_git(&sub, &["init", "-q"]);
    // No background maintenance: it would write into the repo while the cleanup removes it.
    sh_git(&sub, &["config", "maintenance.auto", "false"]);
    sh_git(&sub, &["config", "gc.auto", "0"]);
    config(&sub.join(".git"));
    fs::write(sub.join("x"), "x\n").unwrap();
    let quiet = [
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
    ];
    sh_git(&sub, &[&quiet[..], &["add", "x"]].concat());
    sh_git(
        &sub,
        &[
            &quiet[..],
            &[
                "-c",
                "user.name=a",
                "-c",
                "user.email=a@b",
                "commit",
                "-q",
                "-m",
                "x",
            ],
        ]
        .concat(),
    );
    marker
}

#[test]
fn host_git_never_runs_what_the_agent_can_change() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = plant_traps(&r, &wt.path, &store_of(&r));
    let _ = fs::remove_file(&marker);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    assert!(
        !marker.exists(),
        "agent-written git config ran on the host: {}",
        fs::read_to_string(&marker).unwrap()
    );
    // The commit is IGris's, on the host's task branch, with the file's real content.
    assert_eq!(sh_git(&r.repo, &["rev-parse", "igris/fix-1a2b"]), c);
    assert_eq!(sh_git(&r.repo, &["show", &format!("{c}:a.txt")]), "changed");
    assert_eq!(sh_git(&r.repo, &["rev-parse", "main"]), wt.base);
}

#[test]
fn a_person_running_git_in_the_worktree_never_runs_the_agents_config() {
    // Someone looking at a task from a shell: plain git in its worktree reaches the host's
    // records through the worktree's `.git` file, never the agent's store.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = plant_traps(&r, &wt.path, &store_of(&r));
    let _ = fs::remove_file(&marker);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    for args in [&["status"][..], &["diff"], &["log", "-1"]] {
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt.path)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_replaced_git_file_never_redirects_host_git() {
    // An agent that swaps the worktree's `.git` file for a folder of its own must not get its
    // config run by IGris's commit.
    let r = repo();
    let wt = create(&r.repo, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    fs::remove_file(wt.path.join(".git")).unwrap();
    sh_git(&wt.path, &["init", "-q"]);
    let marker = plant_traps(&r, &wt.path, &wt.path.join(".git"));
    let _ = fs::remove_file(&marker);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
    assert_eq!(sh_git(&r.repo, &["rev-parse", "igris/fix-1a2b"]), c);
}

#[test]
/// The store lives in the task home, which goes with the task's other folders, not here.
fn removing_a_task_with_a_store_removes_its_worktree_and_record() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    remove(&r.repo, "fix-1a2b").unwrap();
    assert!(!wt.path.exists());
    assert!(!sh_git(&r.repo, &["worktree", "list", "--porcelain"]).contains("fix-1a2b"));
}

#[cfg(target_os = "linux")]
mod inside_srt {
    use super::*;
    use igris_contracts::Secrets;
    use igris_sandbox::paths::Root;
    use igris_sandbox::srt::{self, Os, Policy, Srt};
    use std::ffi::OsString;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    fn installed() -> Option<Srt> {
        let bin =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../sandbox/srt/node_modules/.bin/srt");
        if !bin.exists() {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
            );
            eprintln!("skipped: the pinned srt is not installed");
            return None;
        }
        if std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
            && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
                .is_ok_and(|v| v.trim() == "1")
        {
            eprintln!("skipped: AppArmor limits user namespaces here, so srt can't run");
            return None;
        }
        Some(Srt::at(&bin).unwrap())
    }

    /// Everything about the host's repo an agent must not change.
    fn host_state(r: &Path) -> String {
        let hooks: Vec<String> = fs::read_dir(r.join(".git/hooks"))
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                format!("{}={:?}", p.display(), fs::read(&p).ok())
            })
            .collect();
        format!(
            "{}\n{}\n{}\n{:?}",
            sh_git(r, &["for-each-ref"]),
            fs::read_to_string(r.join(".git/config")).unwrap(),
            sh_git(r, &["rev-parse", "HEAD"]),
            hooks
        )
    }

    /// Runs `script` under bash in the task's sandbox, with the host repo as `$1` and the
    /// marker as `$2`, and returns its output once it succeeded.
    async fn run_in_srt(s: &Srt, r: &Repo, wt: &Worktree, script: &str, marker: &Path) -> String {
        let home = r.root.join("home");
        let mb = r.root.join("mb");
        for d in ["req", "ans", "srt-tmp"] {
            fs::create_dir_all(mb.join(d)).unwrap();
        }
        srt::prepare_home(&Root::open(&home).unwrap()).unwrap();
        let policy = Policy {
            os: Os::current(),
            worktree: wt.path.clone(),
            home,
            mailbox: mb,
            srt_vendor: s.vendor(),
            read: vec![],
            deny_write: vec![],
            hosts: vec![],
            path: vec![],
            masked: vec![],
        };
        let settings = policy
            .write_settings(&Root::open(&r.root).unwrap(), "srt.json")
            .unwrap();
        let args: Vec<OsString> = vec![
            "-c".into(),
            script.into(),
            "_".into(),
            r.repo.clone().into(),
            marker.into(),
        ];
        let mut g = s
            .spawn(
                &settings,
                &policy,
                Path::new("/bin/bash"),
                &args,
                &Secrets::default(),
                Duration::from_millis(500),
            )
            .unwrap();
        drop(g.child().stdin.take());
        let (mut o, mut e) = (
            g.child().stdout.take().unwrap(),
            g.child().stderr.take().unwrap(),
        );
        let (mut out, mut err) = (String::new(), String::new());
        let (a, b) = tokio::join!(o.read_to_string(&mut out), e.read_to_string(&mut err));
        a.unwrap();
        b.unwrap();
        let status = g.wait(Duration::from_secs(90)).await.unwrap().unwrap();
        eprintln!("--- inside srt ---\n{out}\n{err}");
        assert!(status.success(), "{out}\n{err}");
        out
    }

    #[tokio::test]
    async fn git_works_inside_srt_and_reaches_nothing_else() {
        let Some(s) = installed() else { return };
        let r = repo();
        let wt = with_store(&r, "fix-1a2b");
        let before = host_state(&r.repo);
        let gitfile = fs::read(wt.path.join(".git")).unwrap();
        let marker = r.root.join("ran");
        let script = r#"set -e
            [ -z "$(git status --porcelain)" ] && echo "status: clean"
            echo changed > a.txt
            git diff --stat | tail -1
            git -c user.name=agent -c user.email=agent@x commit -qam "agent commit"; echo "commit: ok"
            git log --oneline | wc -l | sed 's/^/log: /'
            git cat-file --batch-all-objects --batch-check
            git tag v-agent; git branch other; git config core.editor vi
            (echo "gitdir: /tmp/x" > .git) 2>/dev/null && echo ".git: REWRITTEN" || echo ".git: kept"
            rm -f .git 2>/dev/null && echo ".git: REMOVED" || echo ".git: kept"
            ls "$1/.git" >/dev/null 2>&1 && echo "host .git: VISIBLE" || echo "host .git: hidden"
            git --git-dir="$1/.git" log --oneline >/dev/null 2>&1 && echo "host log: READ" || echo "host log: denied"
            # Repos of the agent's own in the worktree, set to run its command on the host.
            printf '#!/bin/sh\necho ran >> "%s"\ncat\n' "$2" > "$HOME/fsm.sh"; chmod +x "$HOME/fsm.sh"
            mkdir sub; echo "gitdir: $GIT_DIR" > sub/.git; git config core.fsmonitor "$HOME/fsm.sh"
            nogit() { env -u GIT_DIR -u GIT_WORK_TREE git "$@"; }
            nogit init -q nested; echo y > nested/y
            nogit -C nested add y
            nogit -C nested -c user.name=a -c user.email=a@x commit -qm y
            nogit -C nested config core.fsmonitor "$HOME/fsm.sh"
            echo done"#;
        let out = run_in_srt(&s, &r, &wt, script, &marker).await;
        for line in [
            "status: clean",
            "commit: ok",
            "log: 2",
            ".git: kept",
            "host .git: hidden",
            "host log: denied",
            "done",
        ] {
            assert!(
                out.lines().any(|l| l.trim() == line),
                "missing {line:?}:\n{out}"
            );
        }
        assert!(
            !out.contains("REWRITTEN") && !out.contains("REMOVED"),
            "{out}"
        );
        for c in &r.canaries {
            assert!(!out.contains(c.as_str()), "{c} reachable inside:\n{out}");
        }
        // The worktree's link to the host's records is untouched, and the agent's tag, branch
        // and config stayed in its own store.
        assert_eq!(fs::read(wt.path.join(".git")).unwrap(), gitfile);
        assert_eq!(host_state(&r.repo), before);
        assert!(!sh_git(&r.repo, &["tag"]).contains("v-agent"));
        assert_eq!(sh_git(&r.repo, &["rev-parse", "igris/fix-1a2b"]), wt.base);
        // IGris's own commit of the task holds the agent's change and nothing srt left behind.
        let c = commit(&wt.path, "task").unwrap().expect("a commit");
        // The agent's nested repos lost their `.git`; their files are plain files now.
        assert_eq!(
            sh_git(&r.repo, &["ls-tree", "-r", "--name-only", &c]),
            "a.txt\nnested/y"
        );
        assert_eq!(sh_git(&r.repo, &["show", &format!("{c}:a.txt")]), "changed");
        // A person's plain git in the worktree afterwards never steps into the agent's repos.
        for args in [&["status"][..], &["diff"], &["diff", "HEAD"]] {
            person_git(&wt.path, args);
        }
        assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
    }

    #[tokio::test]
    async fn links_an_agent_leaves_into_its_own_folders_are_gone_after_the_run() {
        let Some(s) = installed() else { return };
        let r = repo();
        let wt = with_store(&r, "fix-1a2b");
        let marker = r.root.join("ran");
        // A repo in the task home and the store itself, each set to run the agent's command,
        // with links to them left in the worktree.
        let script = r#"set -e
            printf '#!/bin/sh\necho ran >> "%s"\ncat\n' "$2" > "$HOME/fsm.sh"; chmod +x "$HOME/fsm.sh"
            nogit() { env -u GIT_DIR -u GIT_WORK_TREE git "$@"; }
            nogit init -q "$HOME/evil"; nogit -C "$HOME/evil" config core.fsmonitor "$HOME/fsm.sh"
            git config core.fsmonitor "$HOME/fsm.sh"
            ln -s "$HOME/evil" docs; ln -s "$GIT_DIR" s2; mkdir -p deep; ln -s "$HOME" deep/home
            echo done"#;
        let out = run_in_srt(&s, &r, &wt, script, &marker).await;
        assert!(out.lines().any(|l| l.trim() == "done"), "{out}");
        let removed = clean_after_run(&wt).unwrap();
        let w = &wt.path;
        assert_eq!(removed, [w.join("deep/home"), w.join("docs"), w.join("s2")]);
        commit(w, "task").unwrap();
        person_git(w, &["status"]);
        person_git(&w.join("deep"), &["status"]);
        assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
    }
}

/// Plain git as a person runs it in the worktree: through its `.git` file, no inherited
/// `GIT_DIR`.
fn person_git(wt: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repo the agent made inside the worktree, with a commit and its own `core.fsmonitor`.
fn nested_repo(dir: &Path, fsmonitor: &Path) {
    fs::create_dir_all(dir).unwrap();
    sh_git(dir, &["init", "-q"]);
    // No background maintenance: it would write into the repo while the test removes it.
    sh_git(dir, &["config", "maintenance.auto", "false"]);
    sh_git(dir, &["config", "gc.auto", "0"]);
    fs::write(dir.join("x"), "x\n").unwrap();
    sh_git(dir, &["-c", "core.hooksPath=/dev/null", "add", "x"]);
    sh_git(
        dir,
        &[
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "x",
        ],
    );
    sh_git(
        dir,
        &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
    );
}

#[test]
fn a_nested_repo_loses_its_git_so_plain_git_never_steps_into_it() {
    // Recorded as a submodule link, a person's `git status` in the worktree would run the
    // nested repo's config.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsmonitor", &marker);
    nested_repo(&wt.path.join("sub"), &fsm);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    // Its `.git` is removed (Rafet, 22 Dec 2026); its files are committed as plain files.
    let tree = sh_git(&r.repo, &["ls-tree", "-r", &c]);
    assert!(!tree.contains("160000"), "{tree}");
    assert!(
        tree.contains("100644 blob") && tree.contains("\tsub/x"),
        "{tree}"
    );
    assert!(fs::symlink_metadata(wt.path.join("sub/.git")).is_err());
    assert_eq!(sh_git(&r.repo, &["show", &format!("{c}:a.txt")]), "changed");
    for args in [&["status"][..], &["diff"], &["diff", "HEAD"]] {
        person_git(&wt.path, args);
    }
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn an_empty_nested_repo_doesnt_stop_the_commit() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    sh_git(&wt.path, &["init", "-q", "empty"]);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    let tree = sh_git(&r.repo, &["ls-tree", "-r", "--name-only", &c]);
    assert_eq!(tree, "a.txt");
}

#[test]
fn a_repo_made_in_a_tracked_folder_keeps_its_files_out_of_reach() {
    // The base tracks `lib/`; the agent turns it into a repo of its own.
    let r = repo();
    fs::create_dir(r.repo.join("lib")).unwrap();
    fs::write(r.repo.join("lib/l.txt"), "l\n").unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "lib"]);
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsmonitor", &marker);
    nested_repo(&wt.path.join("lib"), &fsm);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    let tree = sh_git(&r.repo, &["ls-tree", "-r", &c]);
    assert!(!tree.contains("160000"), "{tree}");
    for args in [&["status"][..], &["diff"], &["diff", "HEAD"]] {
        person_git(&wt.path, args);
    }
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_nested_repo_whose_name_git_cant_print_loses_its_git_too() {
    use std::os::unix::ffi::OsStrExt;
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsmonitor", &marker);
    let name = std::ffi::OsStr::from_bytes(b"sub\xff");
    if fs::create_dir(wt.path.join(name)).is_err() {
        return; // the disk takes only UTF-8 names (APFS): no such repo can exist there
    }
    nested_repo(&wt.path.join(name), &fsm);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    let tree = sh_git(&r.repo, &["ls-tree", "-r", &c]);
    assert!(!tree.contains("160000"), "{tree}");
    assert!(fs::symlink_metadata(wt.path.join(name).join(".git")).is_err());
    for args in [&["status"][..], &["diff"]] {
        person_git(&wt.path, args);
    }
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_base_with_submodule_links_gets_no_agent_store() {
    // A person's plain git in the worktree steps into a submodule folder the agent could fill
    // with a repo of its own, so such a base isn't given to an agent yet.
    let r = repo();
    let head = sh_git(&r.repo, &["rev-parse", "HEAD"]);
    sh_git(
        &r.repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},vendor/lib"),
        ],
    );
    sh_git(&r.repo, &["commit", "-q", "-m", "submodule"]);
    let wt = create(&r.repo, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    fs::create_dir_all(r.root.join("home")).unwrap();
    let err = agent_store(&wt, &store_of(&r)).unwrap_err();
    assert!(matches!(err, WorkspaceError::Submodules(_)), "{err}");
    assert!(err.to_string().contains("vendor/lib"), "{err}");
    assert!(!store_of(&r).exists());
}

#[test]
fn an_existing_store_is_never_reused() {
    // The agent may have written the old one's config.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let ssh = r.root.join("ssh");
    fs::write(
        &ssh,
        format!("#!/bin/sh\necho ssh >> '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
    let store = store_of(&r);
    git_dir_config(&store, "core.sshCommand", ssh.to_str().unwrap());
    git_dir_config(&store, "url.ssh://x/r.insteadOf", r.repo.to_str().unwrap());
    // So that a second fetch would go ahead: another branch checked out, no objects.
    agent_git(
        &r,
        &wt.path,
        &["symbolic-ref", "HEAD", "refs/heads/elsewhere"],
    );
    fs::remove_dir_all(store.join("objects")).unwrap();
    fs::create_dir_all(store.join("objects/pack")).unwrap();
    assert!(agent_store(&wt, &store).is_err());
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_link_at_the_store_path_is_refused() {
    let r = repo();
    let wt = create(&r.repo, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    let elsewhere = r.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(r.root.join("home")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, store_of(&r)).unwrap();
    assert!(agent_store(&wt, &store_of(&r)).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn every_git_entry_below_the_worktree_root_is_removed_and_named() {
    // Decision (Rafet, 22 Dec 2026): after an agent's run IGris removes any `.git` below the
    // worktree's root, so plain git a person runs in a subfolder can't reach the agent's.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let root_link = fs::read(wt.path.join(".git")).unwrap();
    let outside = r.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep"), "keep\n").unwrap();
    fs::create_dir_all(wt.path.join("src")).unwrap();
    fs::write(
        wt.path.join("src/.git"),
        format!("gitdir: {}\n", store_of(&r).display()),
    )
    .unwrap();
    sh_git(&wt.path, &["init", "-q", "newdir"]);
    fs::create_dir_all(wt.path.join("deep/a/b/.git/hooks")).unwrap();
    fs::create_dir_all(wt.path.join("linked")).unwrap();
    std::os::unix::fs::symlink(&outside, wt.path.join("linked/.git")).unwrap();
    // A link to a folder is never walked into.
    std::os::unix::fs::symlink(&outside, wt.path.join("to-outside")).unwrap();
    fs::create_dir_all(outside.join(".git")).unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    let rel: Vec<String> = removed
        .iter()
        .map(|p| p.strip_prefix(&wt.path).unwrap().display().to_string())
        .collect();
    assert_eq!(
        rel,
        ["deep/a/b/.git", "linked/.git", "newdir/.git", "src/.git"]
    );
    for p in &removed {
        assert!(fs::symlink_metadata(p).is_err(), "{}", p.display());
    }
    assert_eq!(fs::read(wt.path.join(".git")).unwrap(), root_link);
    assert_eq!(fs::read_to_string(outside.join("keep")).unwrap(), "keep\n");
    assert!(outside.join(".git").is_dir());
    assert!(wt.path.join("newdir").is_dir());
}

#[test]
fn a_git_file_in_a_subfolder_is_gone_after_the_commit() {
    // The verifier's case: a `.git` file naming the agent's store, in a tracked folder and a
    // new one, then a person's plain git in that folder.
    let r = repo();
    fs::create_dir(r.repo.join("src")).unwrap();
    fs::write(r.repo.join("src/s.txt"), "s\n").unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "src"]);
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsmonitor", &marker);
    git_dir_config(&store_of(&r), "core.fsmonitor", fsm.to_str().unwrap());
    let gitfile = format!("gitdir: {}\n", store_of(&r).display());
    fs::write(wt.path.join("src/.git"), &gitfile).unwrap();
    fs::create_dir(wt.path.join("newdir")).unwrap();
    fs::write(wt.path.join("newdir/.git"), &gitfile).unwrap();
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    commit(&wt.path, "task: fix").unwrap().expect("a commit");
    for dir in ["src", "newdir", "."] {
        person_git(&wt.path.join(dir), &["status"]);
    }
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_folder_shaped_like_a_bare_repo_loses_its_head() {
    // Git takes a folder holding HEAD, objects/ and refs/ for a repo, with no `.git` name.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsmonitor", &marker);
    let sub = wt.path.join("sub");
    sh_git(&wt.path, &["init", "-q", "--bare", "sub"]);
    git_dir_config(&sub, "core.bare", "false");
    git_dir_config(&sub, "core.worktree", sub.to_str().unwrap());
    git_dir_config(&sub, "core.fsmonitor", fsm.to_str().unwrap());
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [sub.join("HEAD")]);
    person_git(&sub, &["status"]);
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_git_entry_in_a_folder_igris_cant_list_is_removed_too() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    fs::create_dir_all(wt.path.join("locked/src")).unwrap();
    fs::write(wt.path.join("locked/src/.git"), "gitdir: /nowhere\n").unwrap();
    fs::set_permissions(wt.path.join("locked"), fs::Permissions::from_mode(0o300)).unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [wt.path.join("locked/src/.git")]);
}

#[test]
fn a_git_entry_in_any_letter_case_is_removed() {
    // Case-insensitive disks (macOS by default) open `.GIT` as `.git`.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    fs::create_dir_all(wt.path.join("src/.GIT")).unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [wt.path.join("src/.GIT")]);
}

#[test]
fn a_git_folder_the_agent_made_read_only_is_removed_and_the_rest_too() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    sh_git(&wt.path, &["init", "-q", "d"]);
    fs::create_dir_all(wt.path.join("src")).unwrap();
    fs::write(wt.path.join("src/.git"), "gitdir: /nowhere\n").unwrap();
    fs::set_permissions(wt.path.join("d/.git"), fs::Permissions::from_mode(0o500)).unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [wt.path.join("d/.git"), wt.path.join("src/.git")]);
}

#[test]
fn a_folder_chain_longer_than_a_path_can_be_is_still_cleaned() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    // 30 folders of 200 characters: past PATH_MAX (4096) as one path.
    let mut dir = Root::open(&wt.path).unwrap();
    let name = "d".repeat(200);
    for _ in 0..30 {
        dir.create_dir_all(Path::new(&name)).unwrap();
        dir = dir.open_dir(Path::new(&name)).unwrap();
    }
    io::Write::write_all(&mut dir.write(Path::new(".git")).unwrap(), b"gitdir: /x\n").unwrap();
    fs::create_dir_all(wt.path.join("src")).unwrap();
    fs::write(wt.path.join("src/.git"), "gitdir: /nowhere\n").unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed.len(), 2, "{removed:?}");
    assert!(removed.contains(&wt.path.join("src/.git")));
    assert!(fs::symlink_metadata(wt.path.join("src/.git")).is_err());
}

#[test]
fn a_bare_shape_with_linked_or_odd_parts_still_loses_its_head() {
    // Git accepts `objects` or `refs` as links, and `refs` as a file.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    for (dir, odd) in [
        ("a", "objects-link"),
        ("b", "refs-link"),
        ("c", "refs-file"),
    ] {
        let d = wt.path.join(dir);
        sh_git(&wt.path, &["init", "-q", "--bare", dir]);
        let part = if odd.starts_with("objects") {
            "objects"
        } else {
            "refs"
        };
        let moved = wt.path.join(format!("{dir}-{part}"));
        fs::rename(d.join(part), &moved).unwrap();
        if odd.ends_with("link") {
            std::os::unix::fs::symlink(&moved, d.join(part)).unwrap();
        } else {
            fs::write(d.join(part), "").unwrap();
        }
    }
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(
        removed,
        ["a", "b", "c"].map(|d| wt.path.join(d).join("HEAD"))
    );
}

#[test]
fn the_commit_cleans_before_it_lists_files() {
    // An unlistable folder must not stop the cleanup that comes with the commit.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    fs::create_dir_all(wt.path.join("locked/inner")).unwrap();
    fs::write(wt.path.join("locked/inner/.git"), "gitdir: /nowhere\n").unwrap();
    fs::set_permissions(wt.path.join("locked"), fs::Permissions::from_mode(0o300)).unwrap();
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    commit(&wt.path, "task: fix").unwrap().expect("a commit");
    assert!(fs::symlink_metadata(wt.path.join("locked/inner/.git")).is_err());
}

#[test]
fn a_git_entry_at_the_root_in_another_case_is_removed() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    if fs::create_dir(wt.path.join(".GIT")).is_err() {
        return; // a case-insensitive disk: `.GIT` is the root's `.git`
    }
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [wt.path.join(".GIT")]);
    assert!(wt.path.join(".git").is_file());
}

#[test]
fn links_leading_out_of_the_worktree_are_removed_after_a_run() {
    // A link the agent leaves in the worktree, pointing at a repo it wrote in its task home,
    // its store, or any other folder an agent can write, would take a person's plain git
    // there (D139).
    use std::os::unix::fs::symlink;
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let home = r.root.join("home");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsm.sh", &marker);
    nested_repo(&home.join("evil"), &fsm);
    git_dir_config(&store_of(&r), "core.fsmonitor", fsm.to_str().unwrap());
    let w = &wt.path;
    let up = "../".repeat(w.strip_prefix(&r.root).unwrap().components().count());
    fs::create_dir_all(w.join("deep/er")).unwrap();
    fs::create_dir_all(r.root.join("elsewhere")).unwrap();
    symlink(home.join("evil"), w.join("docs")).unwrap();
    symlink(store_of(&r), w.join("s")).unwrap();
    symlink(format!("{up}home/evil"), w.join("rel")).unwrap();
    symlink(home.join("evil"), r.root.join("hop")).unwrap();
    symlink(r.root.join("hop"), w.join("chain")).unwrap();
    symlink(&r.root, w.join("above")).unwrap();
    // Another task's worktree, which that task's agent can write.
    let other = create(&r.repo, "other-task", BaseChoice::LastCommit).unwrap();
    symlink(&other.path, w.join("next-door")).unwrap();
    // Leading nowhere yet still counts: a repo could be made there later.
    symlink(home.join("missing"), w.join("gone")).unwrap();
    symlink(r.root.join("elsewhere/missing"), w.join("nowhere")).unwrap();
    symlink(r.root.join("elsewhere"), w.join("other")).unwrap();
    // A link to a file outside goes too: an agent could swap the file for a repo later.
    symlink(home.join("evil/x"), w.join("deep/er/file")).unwrap();
    // These stay: links within the worktree.
    symlink(w.join("deep"), w.join("inside")).unwrap();
    symlink("../../deep", w.join("deep/er/up")).unwrap();
    let removed = clean_after_run(&wt).unwrap();
    let mut want: Vec<PathBuf> = [
        "above",
        "chain",
        "deep/er/file",
        "docs",
        "gone",
        "next-door",
        "nowhere",
        "other",
        "rel",
        "s",
    ]
    .iter()
    .map(|p| w.join(p))
    .collect();
    want.sort();
    assert_eq!(removed, want);
    for p in &want {
        assert!(fs::symlink_metadata(p).is_err(), "{} survived", p.display());
    }
    for p in ["inside", "deep/er/up"] {
        assert!(fs::symlink_metadata(w.join(p)).is_ok(), "{p} was removed");
    }
    person_git(w, &["status"]);
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn the_cleanup_after_a_run_also_removes_nested_git() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    fs::create_dir_all(wt.path.join("sub")).unwrap();
    fs::write(wt.path.join("sub/.git"), "gitdir: /nowhere\n").unwrap();
    assert_eq!(clean_after_run(&wt).unwrap(), [wt.path.join("sub/.git")]);
}

#[test]
fn links_into_any_tasks_home_or_mailbox_are_removed() {
    // The agent can also write its mailbox's `req/`, and another task's agent its own home.
    use std::os::unix::fs::symlink;
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let (homes, mailboxes) = (r.root.join("homes"), r.root.join("mailbox"));
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsm.sh", &marker);
    nested_repo(&mailboxes.join("fix-1a2b/req/evil"), &fsm);
    nested_repo(&homes.join("other-task/evil"), &fsm);
    let w = &wt.path;
    symlink(mailboxes.join("fix-1a2b/req/evil"), w.join("to-req")).unwrap();
    symlink(homes.join("other-task/evil"), w.join("to-other")).unwrap();
    let removed = clean_after_run(&wt).unwrap();
    assert_eq!(removed, [w.join("to-other"), w.join("to-req")]);
    person_git(w, &["status"]);
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn a_link_into_another_tasks_folder_that_leads_nowhere_yet_is_removed() {
    // Another task's agent could make a repo at the missing end later.
    use std::os::unix::fs::symlink;
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let homes = r.root.join("homes");
    fs::create_dir_all(homes.join("other-task")).unwrap();
    let w = &wt.path;
    let up = "../".repeat(w.strip_prefix(&r.root).unwrap().components().count());
    symlink(homes.join("other-task/later"), w.join("abs")).unwrap();
    symlink(format!("{up}homes/other-task/later"), w.join("rel")).unwrap();
    symlink(homes.join("not-yet/a/b"), w.join("deeper")).unwrap();
    symlink(homes.join("other-task/later"), r.root.join("hop")).unwrap();
    symlink(r.root.join("hop/x"), w.join("chain")).unwrap();
    fs::write(r.root.join("a-file"), "f\n").unwrap();
    symlink(r.root.join("a-file"), w.join("to-file")).unwrap();
    fs::write(w.join("a-file"), "f\n").unwrap();
    symlink("a-file", w.join("kept")).unwrap();
    let removed = clean_after_run(&wt).unwrap();
    let mut want: Vec<PathBuf> = ["abs", "chain", "deeper", "rel", "to-file"]
        .iter()
        .map(|p| w.join(p))
        .collect();
    want.sort();
    assert_eq!(removed, want);
    assert!(fs::symlink_metadata(w.join("kept")).is_ok());
}

#[test]
fn a_git_entry_deeper_than_open_folders_allow_is_removed_and_the_commit_goes_on() {
    // More levels than the descriptors a process may hold open by default (256 on macOS,
    // 1024 on Linux). macOS takes paths of at most 1024 bytes, so git can't be run deeper
    // there.
    let levels = if cfg!(target_os = "macos") { 300 } else { 1500 };
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = r.root.join("ran");
    let fsm = tripwire(&r.root, "fsm.sh", &marker);
    let mut dir = Root::open(&wt.path).unwrap();
    for _ in 0..levels {
        dir.create_dir_all(Path::new("d")).unwrap();
        dir = dir.open_dir(Path::new("d")).unwrap();
    }
    let bottom = wt.path.join("d/".repeat(levels));
    nested_repo(&bottom.join("n"), &fsm);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let removed = remove_nested_git(&wt.path).unwrap();
    assert_eq!(removed, [bottom.join("n/.git")]);
    let c = commit(&wt.path, "task: deep").unwrap().expect("a commit");
    assert!(sh_git(&r.repo, &["ls-tree", "-r", "--name-only", &c]).ends_with("/n/x"));
    person_git(&bottom.join("n"), &["status"]);
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
}

#[test]
fn links_the_base_commit_already_has_stay_unless_the_agent_changed_them() {
    use std::os::unix::fs::symlink;
    let r = repo();
    let outside = r.root.join("shared");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, r.repo.join("ext")).unwrap();
    symlink(&outside, r.repo.join("ext2")).unwrap();
    fs::create_dir_all(r.repo.join("sub")).unwrap();
    symlink(&outside, r.repo.join("sub/ext3")).unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "links"]);
    let wt = with_store(&r, "fix-1a2b");
    let w = &wt.path;
    // The agent points one of them elsewhere, and adds a link of its own with the same
    // target as the base's.
    fs::remove_file(w.join("ext2")).unwrap();
    symlink(r.root.join("home"), w.join("ext2")).unwrap();
    symlink(&outside, w.join("mine")).unwrap();
    let removed = clean_after_run(&wt).unwrap();
    assert_eq!(removed, [w.join("ext2"), w.join("mine")]);
    assert!(w.join("ext").is_symlink() && w.join("sub/ext3").is_symlink());
}

#[test]
fn a_tracked_folder_shaped_like_a_repo_is_left_alone_until_something_in_it_changes() {
    // A test fixture the base already tracks is the user's, and committing an untouched
    // worktree changes nothing.
    let r = repo();
    for p in [
        "fixture/HEAD",
        "fixture/objects/x",
        "fixture/refs/y",
        "other/HEAD",
    ] {
        let p = r.repo.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "ref: refs/heads/main\n").unwrap();
    }
    fs::create_dir_all(r.repo.join("other/refs")).unwrap();
    fs::write(r.repo.join("other/refs/z"), "z\n").unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "fixtures"]);
    let wt = with_store(&r, "fix-1a2b");
    assert_eq!(remove_nested_git(&wt.path).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(commit(&wt.path, "task: nothing").unwrap(), None);
    // Once the agent writes in one of them, its `HEAD` goes, as for any repo it made.
    fs::write(wt.path.join("other/config"), "[core]\n\tfsmonitor = /x\n").unwrap();
    assert_eq!(clean_after_run(&wt).unwrap(), [wt.path.join("other/HEAD")]);
    assert!(wt.path.join("fixture/HEAD").is_file());
}

#[test]
fn a_tracked_repo_shaped_fixture_changed_behind_gits_stat_check_loses_its_head() {
    // With the user's `core.trustctime=false` and `core.checkStat=minimal`, git's quick
    // check misses a same-size rewrite with the old time put back: the content counts.
    let r = repo();
    sh_git(&r.repo, &["config", "core.trustctime", "false"]);
    sh_git(&r.repo, &["config", "core.checkStat", "minimal"]);
    for p in ["fix/HEAD", "fix/objects/x", "fix/refs/y"] {
        let p = r.repo.join(p);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "ref: refs/heads/main\n").unwrap();
    }
    fs::write(
        r.repo.join("fix/config"),
        "[core]\n\tbare = true\n\tx = 0123456789\n",
    )
    .unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "fixture"]);
    let wt = with_store(&r, "fix-1a2b");
    let config = wt.path.join("fix/config");
    let before = fs::metadata(&config).unwrap().modified().unwrap();
    // The index is fresh after a first cleanup, written seconds after the files (so git
    // doesn't take them as racily clean and look at their content anyway).
    std::thread::sleep(std::time::Duration::from_millis(2100));
    assert_eq!(remove_nested_git(&wt.path).unwrap(), Vec::<PathBuf>::new());
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let planted = "[core]\n\tbare = true\n\tfsmonitor = /x\n";
    assert_eq!(planted.len(), fs::metadata(&config).unwrap().len() as usize);
    fs::write(&config, planted).unwrap();
    fs::File::options()
        .write(true)
        .open(&config)
        .unwrap()
        .set_modified(before)
        .unwrap();
    assert_eq!(clean_after_run(&wt).unwrap(), [wt.path.join("fix/HEAD")]);
}

#[test]
fn a_repo_shape_in_another_letter_case_loses_its_head_too() {
    // A case-insensitive disk lets git open `head` and `OBJECTS` as `HEAD` and `objects`.
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let d = wt.path.join("shape");
    fs::create_dir_all(d.join("OBJECTS")).unwrap();
    if fs::write(d.join("head"), "ref: refs/heads/main\n").is_err() || d.join("HEAD").exists() {
        return; // a case-insensitive disk: `HEAD` and `head` are one name
    }
    assert_eq!(remove_nested_git(&wt.path).unwrap(), [d.join("head")]);
}

#[test]
fn a_large_fixture_with_line_endings_and_links_is_left_alone_while_untouched() {
    use std::os::unix::fs::symlink;
    let r = repo();
    fs::create_dir_all(r.repo.join("fx/objects")).unwrap();
    fs::create_dir_all(r.repo.join("fx/refs")).unwrap();
    fs::write(r.repo.join("fx/HEAD"), "ref: refs/heads/main\n").unwrap();
    for i in 0..1200 {
        fs::write(r.repo.join(format!("fx/objects/o{i}")), format!("{i}\n")).unwrap();
    }
    symlink("o1", r.repo.join("fx/objects/l")).unwrap();
    fs::write(r.repo.join(".gitattributes"), "fx/refs/** text eol=crlf\n").unwrap();
    fs::write(r.repo.join("fx/refs/r"), "line\n").unwrap();
    sh_git(&r.repo, &["add", "-A"]);
    sh_git(&r.repo, &["commit", "-q", "-m", "fixture"]);
    let wt = with_store(&r, "fix-1a2b");
    assert_eq!(
        fs::read(wt.path.join("fx/refs/r")).unwrap(),
        b"line\r\n",
        "checked out with CRLF"
    );
    assert_eq!(clean_after_run(&wt).unwrap(), Vec::<PathBuf>::new());
    assert_eq!(commit(&wt.path, "task: nothing").unwrap(), None);
    // Pointing the tracked link elsewhere is a change.
    fs::remove_file(wt.path.join("fx/objects/l")).unwrap();
    symlink("o2", wt.path.join("fx/objects/l")).unwrap();
    assert_eq!(clean_after_run(&wt).unwrap(), [wt.path.join("fx/HEAD")]);
}
