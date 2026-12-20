//! Git inside the sandbox (D128): the agent gets a task-owned object store with only the base
//! commit's history, and host-side git never runs config, hooks, filters or credential
//! helpers the agent can change. The run inside the real srt needs the pinned srt
//! (`npm ci --ignore-scripts` in `crates/sandbox/srt`); without it that test skips locally
//! and fails under `CI`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use igris_contracts::{BaseChoice, Worktree};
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

fn with_store(r: &Repo, task: &str) -> Worktree {
    let wt = create(&r.repo, task, BaseChoice::LastCommit).unwrap();
    agent_store(&wt).unwrap();
    wt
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
    let store = wt.path.join(".git");
    assert!(
        store.is_dir(),
        "the worktree's .git is not a store of its own"
    );
    let inside = sh_git(
        &wt.path,
        &["cat-file", "--batch-all-objects", "--batch-check"],
    );
    for c in &r.canaries {
        assert!(!inside.contains(c.as_str()), "{c} reachable from the task");
    }
    assert!(!store.join("objects/info/alternates").exists());
    assert_eq!(
        sh_git(&wt.path, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/igris/fix-1a2b"
    );
    assert_eq!(sh_git(&wt.path, &["rev-parse", "HEAD"]), wt.base);
    assert_eq!(sh_git(&wt.path, &["remote"]), "");
    // The index matches the files: nothing shows as changed.
    assert_eq!(sh_git(&wt.path, &["status", "--porcelain"]), "");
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

/// What an agent can write: its store's config and hooks, attributes, and a nested repo.
fn plant_traps(r: &Repo, wt: &Path) -> PathBuf {
    let marker = r.root.join("trap-ran");
    let bin = r.root.join("traps");
    fs::create_dir_all(&bin).unwrap();
    let t = |n: &str| tripwire(&bin, n, &marker).display().to_string();
    let config = |dir: &Path| {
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
            sh_git(dir, &["config", k, &v]);
        }
    };
    config(wt);
    fs::create_dir_all(wt.join(".git/hooks")).unwrap();
    for hook in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "post-checkout",
        "post-index-change",
    ] {
        tripwire(&wt.join(".git/hooks"), hook, &marker);
        tripwire(&bin, hook, &marker);
    }
    fs::write(wt.join(".gitattributes"), "* filter=trap diff=trap\n").unwrap();
    let sub = wt.join("sub");
    fs::create_dir(&sub).unwrap();
    sh_git(&sub, &["init", "-q"]);
    config(&sub);
    fs::write(sub.join("x"), "x\n").unwrap();
    sh_git(
        &sub,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "add",
            "x",
        ],
    );
    sh_git(
        &sub,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=a",
            "-c",
            "user.email=a@b",
            "commit",
            "-q",
            "-m",
            "x",
        ],
    );
    marker
}

#[test]
fn host_git_never_runs_what_the_agent_can_change() {
    let r = repo();
    let wt = with_store(&r, "fix-1a2b");
    let marker = plant_traps(&r, &wt.path);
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
fn a_replaced_git_file_never_redirects_host_git() {
    // Without the store, the worktree's `.git` file names the host's records; an agent that
    // swaps it for a folder of its own must not get its config run by IGris's commit.
    let r = repo();
    let wt = create(&r.repo, "fix-1a2b", BaseChoice::LastCommit).unwrap();
    fs::remove_file(wt.path.join(".git")).unwrap();
    sh_git(&wt.path, &["init", "-q"]);
    let marker = plant_traps(&r, &wt.path);
    let _ = fs::remove_file(&marker);
    fs::write(wt.path.join("a.txt"), "changed\n").unwrap();
    let c = commit(&wt.path, "task: fix").unwrap().expect("a commit");
    assert!(!marker.exists(), "{}", fs::read_to_string(&marker).unwrap());
    assert_eq!(sh_git(&r.repo, &["rev-parse", "igris/fix-1a2b"]), c);
}

#[test]
fn removing_a_task_with_a_store_leaves_nothing() {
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
        if fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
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

    #[tokio::test]
    async fn git_works_inside_srt_and_reaches_nothing_else() {
        let Some(s) = installed() else { return };
        let r = repo();
        let wt = with_store(&r, "fix-1a2b");
        let before = host_state(&r.repo);
        let home = r.root.join("home");
        let mb = r.root.join("mb");
        for d in ["req", "ans", "srt-tmp"] {
            fs::create_dir_all(mb.join(d)).unwrap();
        }
        fs::create_dir_all(&home).unwrap();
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
            masked: vec![],
        };
        let settings = policy
            .write_settings(&Root::open(&r.root).unwrap(), "srt.json")
            .unwrap();
        let script = r#"set -e
            git status --porcelain; echo "status: ok"
            echo changed > a.txt
            git diff --stat | tail -1
            git -c user.name=agent -c user.email=agent@x commit -qam "agent commit"; echo "commit: ok"
            git log --oneline | wc -l | sed 's/^/log: /'
            git cat-file --batch-all-objects --batch-check
            git tag v-agent; git branch other
            # srt itself refuses writes to a repo's config and hooks; either way they stay here.
            git config core.editor vi 2>/dev/null || echo "config write: refused"
            (echo hook > .git/hooks/pre-commit) 2>/dev/null || echo "hook write: refused"
            ls "$1/.git" >/dev/null 2>&1 && echo "host .git: VISIBLE" || echo "host .git: hidden"
            git --git-dir="$1/.git" log --oneline >/dev/null 2>&1 && echo "host log: READ" || echo "host log: denied"
            echo done"#;
        let args: Vec<OsString> = vec![
            "-c".into(),
            script.into(),
            "_".into(),
            r.repo.clone().into(),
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
        for line in [
            "status: ok",
            "commit: ok",
            "log: 2",
            "host .git: hidden",
            "host log: denied",
            "done",
        ] {
            assert!(
                out.lines().any(|l| l.trim() == line),
                "missing {line:?}:\n{out}\n{err}"
            );
        }
        for c in &r.canaries {
            assert!(!out.contains(c.as_str()), "{c} reachable inside:\n{out}");
        }
        // The agent's tag, branch, config and hook stayed in its own store.
        assert_eq!(host_state(&r.repo), before);
        assert!(!sh_git(&r.repo, &["tag"]).contains("v-agent"));
        assert_eq!(sh_git(&r.repo, &["rev-parse", "igris/fix-1a2b"]), wt.base);
        // IGris's own commit of the task holds the agent's change and nothing srt left behind.
        let c = commit(&wt.path, "task").unwrap().expect("a commit");
        assert_eq!(
            sh_git(&r.repo, &["ls-tree", "-r", "--name-only", &c]),
            "a.txt"
        );
        assert_eq!(sh_git(&r.repo, &["show", &format!("{c}:a.txt")]), "changed");
    }
}
