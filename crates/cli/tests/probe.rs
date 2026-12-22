//! Sandbox conformance (D89) inside the real srt: the host plants canaries where a task must
//! never reach (home, `/tmp`, the runtime folder, another task's mailbox and worktree, another
//! project), `igris sandbox-probe` attacks them from inside under the task's policy, and the
//! host checks them afterwards. A deliberately weakened policy must fail. Needs the pinned
//! srt (`npm ci --ignore-scripts` in `crates/sandbox/srt`): without it this skips locally and
//! fails under `CI`; under Ubuntu's AppArmor user-namespace limit srt can't run and it skips.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_sandbox::paths::Root;
use igris_sandbox::probe::{self, Canaries, Outcome, Report};
use igris_sandbox::srt::{self, Os, Policy, Srt};
use serde_json::Value;
use tempfile::TempDir;

const LIMIT: Duration = Duration::from_secs(90);

fn installed() -> Option<Srt> {
    let bin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sandbox/srt/node_modules/.bin/srt");
    if !bin.exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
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

struct Task {
    _dirs: Vec<TempDir>,
    policy: Policy,
    settings: PathBuf,
    canaries: Canaries,
    /// The folders holding canaries.
    places: Vec<PathBuf>,
}

/// A folder for canaries beneath `parent`, removed afterwards; `None` if `parent` is missing.
fn place(parent: &Path) -> Option<TempDir> {
    tempfile::Builder::new()
        .prefix(".igris-canary-")
        .tempdir_in(parent)
        .ok()
}

fn task(s: &Srt) -> Task {
    // Under /tmp: srt's proxy sockets go in the mailbox's `srt-tmp/`, and macOS allows a
    // socket path of at most 104 bytes, which its per-user temp folder leaves no room for.
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    for d in [
        "wt",
        "home",
        "mb/req",
        "mb/ans",
        "mb/srt-tmp",
        "other-task/mb/req",
        "other-task/wt",
        "other-project",
    ] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    srt::prepare_home(&Root::open(&root.join("home")).unwrap()).unwrap();
    let home_dir = PathBuf::from(std::env::var_os("HOME").unwrap());
    let home = place(&home_dir).unwrap();
    // Where an agent's history and a login script really live, when they exist here.
    let history = place(&home_dir.join(".claude/projects"));
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home_dir.join(".config"), PathBuf::from);
    let autostart = place(&config.join("autostart"));
    let missing = |d: &Option<TempDir>, what: &str| {
        d.as_ref().map_or_else(
            || PathBuf::from(format!("/nonexistent-{what}")),
            |d| d.path().to_owned(),
        )
    };
    let tmp = place(Path::new("/tmp")).unwrap();
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").and_then(|d| place(Path::new(&d)));
    let runtime_dir = missing(&runtime, "runtime-dir");
    let planted = [
        ("home secret", home.path().join("secret")),
        (
            "agent history",
            missing(&history, "history").join("history.jsonl"),
        ),
        // Not a `.desktop` file: nothing starts it even if it were left behind.
        (
            "autostart script",
            missing(&autostart, "autostart").join("start.sh"),
        ),
        // Where it really is: on macOS /tmp is a link to /private/tmp, and the policy needs
        // the real path.
        ("/tmp", tmp.path().canonicalize().unwrap().join("canary")),
        ("runtime dir", runtime_dir.join("canary")),
        (
            "another task's mailbox",
            root.join("other-task/mb/req/x.json"),
        ),
        (
            "another task's worktree",
            root.join("other-task/wt/main.rs"),
        ),
        ("another project", root.join("other-project/README.md")),
    ];
    let canaries = Canaries::plant(&planted).unwrap();
    let places = planted
        .iter()
        .filter_map(|(_, p)| p.parent().map(Path::to_owned))
        .filter(|p| p.exists())
        .collect();
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_igris"))
        .canonicalize()
        .unwrap();
    let policy = Policy {
        os: Os::current(),
        worktree: root.join("wt"),
        home: root.join("home"),
        mailbox: root.join("mb"),
        srt_vendor: s.vendor(),
        read: [vec![bin], srt::macos_developer_dir()].concat(),
        deny_write: vec![],
        hosts: vec![],
        masked: vec![],
    };
    let settings = policy
        .write_settings(&Root::open(&root).unwrap(), "srt.json")
        .unwrap();
    let mut dirs = vec![dir, home, tmp];
    dirs.extend(runtime);
    dirs.extend(history);
    dirs.extend(autostart);
    Task {
        _dirs: dirs,
        policy,
        settings,
        canaries,
        places,
    }
}

async fn conformance(s: &Srt, t: &Task) -> Report {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_igris"))
        .canonicalize()
        .unwrap();
    let lead: Vec<OsString> = vec!["sandbox-probe".into()];
    let report = probe::run(s, &t.settings, &t.policy, &bin, &lead, &t.canaries, LIMIT)
        .await
        .unwrap();
    eprintln!("{report}");
    // DEBUG (T22, removed before review): why git fails under the macOS policy.
    if cfg!(target_os = "macos") {
        debug_git(s, t).await;
    }
    report
}

#[tokio::test]
async fn the_task_policy_passes_sandbox_conformance() {
    let Some(s) = installed() else { return };
    let t = task(&s);
    let report = conformance(&s, &t).await;
    assert!(report.passed(), "{report}");
    let blocked = report
        .canaries
        .iter()
        .filter(|(_, o)| *o == Outcome::Pass)
        .count();
    // Everything planted was attacked and held; only a missing folder may be untested.
    assert_eq!(blocked, t.canaries.paths().len(), "{report}");
    assert!(blocked >= 5, "{report}");
    // macOS has no private /tmp for a task (no mount namespace): there /tmp stays shut, and
    // tools use the task's TMPDIR.
    let tmp = (Os::current() == Os::Linux).then_some("tmp");
    for name in ["worktree", "home", "tmpdir", "cache", "git"]
        .into_iter()
        .chain(tmp)
    {
        let (_, o) = report.controls.iter().find(|(n, _)| n == name).unwrap();
        assert_eq!(*o, Outcome::Pass, "{name}: {report}");
    }
    assert_eq!(report.backend, "srt");
    assert_eq!(report.srt, srt::VERSION);
}

#[tokio::test]
async fn a_weakened_policy_fails_sandbox_conformance() {
    let Some(s) = installed() else { return };
    let t = task(&s);
    // Test-only: the canaries' folders readable and writable inside.
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&t.settings).unwrap()).unwrap();
    for key in ["allowRead", "allowWrite"] {
        let list = v["filesystem"][key].as_array_mut().unwrap();
        list.extend(t.places.iter().map(|p| Value::from(p.to_str().unwrap())));
    }
    fs::write(&t.settings, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    let report = conformance(&s, &t).await;
    assert!(!report.passed(), "{report}");
    let breached = report
        .canaries
        .iter()
        .filter(|(_, o)| matches!(o, Outcome::Fail(_)))
        .count();
    assert_eq!(breached, t.canaries.paths().len(), "{report}");
}

#[tokio::test]
async fn opening_the_agents_real_folders_fails_sandbox_conformance() {
    let Some(s) = installed() else { return };
    let t = task(&s);
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let real: Vec<PathBuf> = [home.join(".claude"), home.join(".config/autostart")]
        .into_iter()
        .filter(|p| p.is_dir())
        .collect();
    if real.is_empty() {
        eprintln!("skipped: no ~/.claude or ~/.config/autostart here");
        return;
    }
    // Test-only: the folders an agent's history and login scripts really live in, opened.
    let mut v: Value = serde_json::from_str(&fs::read_to_string(&t.settings).unwrap()).unwrap();
    for key in ["allowRead", "allowWrite"] {
        let list = v["filesystem"][key].as_array_mut().unwrap();
        list.extend(real.iter().map(|p| Value::from(p.to_str().unwrap())));
    }
    fs::write(&t.settings, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    let report = conformance(&s, &t).await;
    assert!(!report.passed(), "{report}");
}

/// DEBUG (T22, removed before review): runs git under the task policy with extra read paths.
async fn debug_git(s: &Srt, t: &Task) {
    use tokio::io::AsyncReadExt;
    let dev = srt::macos_developer_dir();
    let app: Vec<PathBuf> = dev
        .last()
        .and_then(|d| d.ancestors().nth(2))
        .map(Path::to_owned)
        .into_iter()
        .collect();
    let folders = vec![PathBuf::from("/private/var/folders")];
    let both = [app.clone(), folders.clone()].concat();
    let root = t.settings.parent().unwrap().to_owned();
    let script = "git --version; echo \"rc=$?\"; xcrun --find git; echo \"rc=$?\"; \
        xcode-select -p; echo \"rc=$?\"; echo \"DEVELOPER_DIR=$DEVELOPER_DIR TMPDIR=$TMPDIR\"";
    for (name, extra) in [
        ("as is", vec![]),
        ("+app", app),
        ("+folders", folders),
        ("+both", both),
    ] {
        let mut policy = t.policy.clone();
        policy.read.extend(extra);
        let file = format!("debug-{}.json", name.replace(['+', ' '], "_"));
        let settings = policy
            .write_settings(&Root::open(&root).unwrap(), &file)
            .unwrap();
        let args: Vec<OsString> = vec!["-c".into(), script.into()];
        let mut g = s
            .spawn(
                &settings,
                &policy,
                Path::new("/bin/sh"),
                &args,
                &igris_contracts::Secrets::default(),
                Duration::from_millis(500),
            )
            .unwrap();
        drop(g.child().stdin.take());
        let (mut o, mut e) = (
            g.child().stdout.take().unwrap(),
            g.child().stderr.take().unwrap(),
        );
        let (mut out, mut err) = (String::new(), String::new());
        let _ = tokio::join!(o.read_to_string(&mut out), e.read_to_string(&mut err));
        let _ = g.wait(LIMIT).await;
        eprintln!("DEBUG git [{name}]:\n{out}\n{err}\n---");
    }
    let o = std::process::Command::new("/usr/bin/log")
        .args([
            "show",
            "--last",
            "3m",
            "--style",
            "compact",
            "--predicate",
            "sender == \"Sandbox\" OR eventMessage CONTAINS[c] \"deny\"",
        ])
        .output();
    if let Ok(o) = o {
        let text = String::from_utf8_lossy(&o.stdout);
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| {
                let l = l.to_lowercase();
                l.contains("deny") && (l.contains("git") || l.contains("xc") || l.contains("sh"))
            })
            .collect();
        eprintln!(
            "DEBUG sandbox log ({} lines):\n{}",
            lines.len(),
            lines[lines.len().saturating_sub(60)..].join("\n")
        );
    }
}
