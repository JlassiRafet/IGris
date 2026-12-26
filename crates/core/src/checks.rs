//! IGris runs the same locked Cargo check on two disposable commits.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use igris_contracts::{Check, CheckResult, CheckState, Overall, Report, TaskEvent};
use igris_sandbox::paths::Root;
use igris_sandbox::probe::{self, Canaries};
use igris_sandbox::srt::{self, Os, Policy, Srt};
use igris_store::TaskRecord;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use crate::Config;
use crate::engine::{Shared, blocking};
use crate::mailbox::Mailbox;
use crate::util::now;

const LIMIT: Duration = Duration::from_secs(120);
const LOG_LIMIT: usize = 64 * 1024;

pub(crate) async fn verify(
    sh: &Arc<Shared>,
    task: &TaskRecord,
    base: &str,
    final_commit: &str,
    mut cancel: watch::Receiver<bool>,
) -> Result<(), String> {
    let repo = task.repo.clone();
    let (base_sha, final_sha) = (base.to_owned(), final_commit.to_owned());
    let detected = blocking(move || {
        let has_cargo = |commit| igris_workspace::committed_file(&repo, commit, "Cargo.toml");
        Ok::<_, igris_workspace::WorkspaceError>(has_cargo(&base_sha)? || has_cargo(&final_sha)?)
    })
    .await?;
    if !detected {
        return Ok(());
    }

    let root = Root::open(&sh.cfg.paths.data).map_err(|e| e.to_string())?;
    let rel = Path::new("checks").join(&task.id);
    root.create_private_dir_all(&rel)
        .map_err(|e| e.to_string())?;
    let root = root.open_dir(&rel).map_err(|e| e.to_string())?;
    let before = run(&sh.cfg, task, &root, "base", base, &mut cancel).await;
    sh.emit(
        &task.id,
        TaskEvent::Check {
            phase: "base".into(),
            result: before.clone(),
        },
    )?;
    if *cancel.borrow() {
        return Ok(());
    }
    let mut after = run(&sh.cfg, task, &root, "final", final_commit, &mut cancel).await;
    if *cancel.borrow() {
        return Ok(());
    }
    if before.state == CheckState::Failed && after.state == CheckState::Failed {
        after.state = CheckState::FailedBefore;
    }
    let (overall, summary) = match (before.state, after.state) {
        (CheckState::Passed, CheckState::Passed) => {
            (Overall::Verified, "Cargo tests passed on both commits.")
        }
        (_, CheckState::Passed) => (
            Overall::PartlyVerified,
            "Cargo tests passed on the final commit. The base did not pass.",
        ),
        (_, CheckState::Failed) => (Overall::Failed, "Cargo tests failed on the final commit."),
        (_, CheckState::FailedBefore) => (Overall::Failed, "Cargo tests failed on both commits."),
        _ => (
            Overall::Unverified,
            "Cargo checks did not complete on the final commit. See the check logs.",
        ),
    };

    sh.store()
        .set_overall(&task.id, overall, &now())
        .map_err(|e| e.to_string())?;
    sh.emit(
        &task.id,
        TaskEvent::Check {
            phase: "final".into(),
            result: after.clone(),
        },
    )?;
    sh.emit(
        &task.id,
        TaskEvent::Report(Report {
            summary: summary.into(),
            overall,
            checks: vec![before, after],
            criteria: Vec::new(),
            flags: Vec::new(),
            review: None,
            base_commit: base.into(),
            final_commit: Some(final_commit.into()),
            failed_step: (overall == Overall::Failed).then(|| "Cargo tests".into()),
        }),
    )?;
    Ok(())
}

async fn run(
    cfg: &Config,
    task: &TaskRecord,
    root: &Root,
    phase: &str,
    commit: &str,
    cancel: &mut watch::Receiver<bool>,
) -> CheckResult {
    let started = Instant::now();
    let mut log = format!("Commit {commit}\n");
    let result = run_in_sandbox(cfg, task, root, phase, commit, &mut log, cancel).await;
    let (state, exit_code) = match result {
        Ok(result) => result,
        Err(why) => {
            log.push_str(&format!("Could not run Cargo tests: {why}\n"));
            (CheckState::CouldntRun, None)
        }
    };

    let mailbox = Root::open(&cfg.paths.runtime.join("mailbox"))
        .and_then(|r| r.remove_dir_all(Path::new(&mailbox_id(task))));
    for cleanup in [root.remove_dir_all(Path::new(phase)), mailbox] {
        if let Err(e) = cleanup
            && e.kind() != io::ErrorKind::NotFound
        {
            log.push_str(&format!("Could not remove disposable check files: {e}\n"));
        }
    }
    let path = PathBuf::from(format!("{phase}.log"));
    let log_path = root.path().join(&path);
    if let Err(e) = root.write(&path).and_then(|mut f| {
        for line in log.lines() {
            writeln!(f, "{}", crate::text::clean(line))?;
        }
        Ok(())
    }) {
        eprintln!("IGris could not write a check log: {e}");
    }
    CheckResult {
        check: Check {
            name: "Cargo tests".into(),
            command: "cargo test --locked --offline".into(),
            dir: PathBuf::from("."),
            required: true,
        },
        state,
        exit_code,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        log_path,
    }
}

fn mailbox_id(task: &TaskRecord) -> String {
    // Normal task IDs never begin with a dash.
    format!("--{}", task.id)
}

async fn run_in_sandbox(
    cfg: &Config,
    task: &TaskRecord,
    root: &Root,
    phase: &str,
    commit: &str,
    log: &mut String,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(CheckState, Option<i32>), String> {
    if *cancel.borrow() {
        return Err("stopped by the user".into());
    }
    if Os::current() != Os::Linux {
        return Err("sandboxed Cargo checks are available on Linux".into());
    }
    let id = mailbox_id(task);
    cfg.paths
        .srt_sockets_fit(id.len())
        .map_err(|len| format!("the sandbox needs a {len}-byte socket path"))?;
    let srt = srt::installed(&cfg.paths.srt())
        .map_err(|e| format!("{e}. Run igris doctor to check the sandbox"))?;
    let (cargo, rustc, readable) = blocking(toolchain).await?;
    let dir = Path::new(phase);
    let (home_rel, tree_rel) = (dir.join("home"), dir.join("checkout"));
    root.create_private_dir_all(&home_rel)
        .map_err(|e| e.to_string())?;
    root.create_private_dir_all(&tree_rel)
        .map_err(|e| e.to_string())?;
    let home = root.open_dir(&home_rel).map_err(|e| e.to_string())?;
    let tree = root.open_dir(&tree_rel).map_err(|e| e.to_string())?;
    srt::prepare_home(&home).map_err(|e| e.to_string())?;

    let (repo, commit, checkout) = (task.repo.clone(), commit.to_owned(), tree.path().to_owned());
    let git_dir = home.path().join(srt::GIT_STORE);
    blocking(move || igris_workspace::checkout_for_check(&repo, &commit, &checkout, &git_dir))
        .await?;
    if ["Cargo.toml", "Cargo.lock"]
        .iter()
        .any(|p| fs::symlink_metadata(tree.path().join(p)).map_or(true, |m| !m.is_file()))
    {
        log.push_str("This commit has no regular root Cargo.toml and Cargo.lock.\n");
        return Ok((CheckState::NotAvailable, None));
    }
    if fs::symlink_metadata(tree.path().join(probe::MARK)).is_ok() {
        return Err(format!("the checkout already contains {}", probe::MARK));
    }
    let mailbox = Mailbox::create(&cfg.paths.runtime, &id).map_err(|e| e.to_string())?;
    let igris = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|e| e.to_string())?;
    let mut readable = readable;
    readable.push(igris.clone());
    let policy = Policy {
        os: Os::Linux,
        worktree: tree.path().to_owned(),
        home: home.path().to_owned(),
        mailbox: mailbox.dir().to_owned(),
        srt_vendor: srt.vendor(),
        read: readable,
        deny_write: Vec::new(),
        hosts: Vec::new(),
        masked: Vec::new(),
    };
    let phase_root = root.open_dir(dir).map_err(|e| e.to_string())?;
    let settings = policy
        .write_settings(&phase_root, "sandbox.json")
        .map_err(|e| e.to_string())?;
    let canary = [("check settings", phase_root.path().join("canary"))];
    let canaries = Canaries::plant(&canary).map_err(|e| e.to_string())?;
    let report = probe::run(
        &srt,
        &settings,
        &policy,
        &igris,
        &["sandbox-probe".into()],
        &canaries,
        Duration::from_secs(20),
    )
    .await
    .map_err(|e| e.to_string())?;
    if !report.passed() {
        return Err(format!("sandbox probe failed\n{report}"));
    }
    drop(canaries);

    let env = [
        (
            "CARGO_HOME".into(),
            home.path().join(".cargo").into_os_string(),
        ),
        (
            "CARGO_TARGET_DIR".into(),
            home.path().join("target").into_os_string(),
        ),
        (
            "RUSTDOC".into(),
            rustc.with_file_name("rustdoc").into_os_string(),
        ),
        ("RUSTC".into(), rustc.into_os_string()),
    ];
    let check = CargoCheck {
        srt,
        settings,
        policy,
        cargo,
        env,
    };
    if check
        .run(
            &["metadata", "--locked", "--offline", "--format-version", "1"],
            log,
            false,
            cancel,
        )
        .await?
        != Some(0)
    {
        return Ok((CheckState::CouldntRun, None));
    }
    let code = check
        .run(&["test", "--locked", "--offline"], log, true, cancel)
        .await?;
    let state = match code {
        Some(0) => CheckState::Passed,
        // Cargo passes on the test process's own code, so any other code is a failure.
        Some(_) => CheckState::Failed,
        None => CheckState::CouldntRun,
    };
    Ok((state, code))
}

struct CargoCheck {
    srt: Srt,
    settings: PathBuf,
    policy: Policy,
    cargo: PathBuf,
    env: [(String, OsString); 4],
}

impl CargoCheck {
    async fn run(
        &self,
        args: &[&str],
        log: &mut String,
        keep_stdout: bool,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Option<i32>, String> {
        if *cancel.borrow() {
            return Err("stopped by the user".into());
        }
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut group = self
            .srt
            .spawn_with_env(
                &self.settings,
                &self.policy,
                &self.env,
                &self.cargo,
                &argv,
                &Default::default(),
                Duration::from_millis(300),
            )
            .map_err(|e| e.to_string())?;
        drop(group.child().stdin.take());
        let out = group.child().stdout.take().expect("piped");
        let err = group.child().stderr.take().expect("piped");
        let (status, out, err) = tokio::select! {
            result = async { tokio::try_join!(group.wait(LIMIT), output(out), output(err)) } => {
                result.map_err(|e| e.to_string())?
            }
            _ = async { let _ = cancel.wait_for(|stopped| *stopped).await; } => {
                group.stop().await.map_err(|e| e.to_string())?;
                return Err("stopped by the user".into());
            }
        };
        log.push_str(&format!("\nCargo {}\n", args.join(" ")));
        if keep_stdout {
            log.push_str(&out);
        }
        log.push_str(&err);
        match status {
            Ok(status) => {
                log.push_str(&format!("\n{status}\n"));
                Ok(status.code())
            }
            Err(reason) => {
                log.push_str(&format!("\nStopped: {reason:?}\n"));
                Ok(None)
            }
        }
    }
}

async fn output(mut pipe: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut kept = Vec::new();
    let mut buf = [0; 8192];
    let mut truncated = false;
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let room = (LOG_LIMIT - kept.len()).min(n);
        kept.extend_from_slice(&buf[..room]);
        truncated |= n > room;
    }
    let mut text = String::from_utf8_lossy(&kept).into_owned();
    if truncated {
        text.push_str("\n[output truncated]\n");
    }
    Ok(text)
}

fn toolchain() -> Result<(PathBuf, PathBuf, Vec<PathBuf>), String> {
    let path = std::env::var_os("PATH");
    let path = srt::absolute_path(path.as_deref()).unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let cargo = dir.join("cargo");
        let Ok(info) = fs::metadata(&cargo) else {
            continue;
        };
        let rustup = dir.join("rustup");
        if fs::metadata(&rustup).is_ok_and(|r| (r.dev(), r.ino()) == (info.dev(), info.ino())) {
            let mut command = Command::new(rustup);
            command
                .args(["which", "cargo"])
                .current_dir("/")
                .env_clear();
            for key in ["HOME", "RUSTUP_HOME"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            let output = command.output().map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err("rustup could not find the default installed Cargo toolchain".into());
            }
            let path = String::from_utf8(output.stdout).map_err(|e| e.to_string())?;
            let cargo = PathBuf::from(path.trim_end());
            let found = cargo
                .parent()
                .and_then(Path::parent)
                .filter(|root| root.parent().is_some_and(|p| p.ends_with("toolchains")));
            if let Some(root) = found
                && root.is_absolute()
                && !fs::symlink_metadata(root).is_ok_and(|m| m.is_symlink())
                && cargo.is_file()
                && cargo.with_file_name("rustc").is_file()
            {
                return Ok((
                    cargo.clone(),
                    cargo.with_file_name("rustc"),
                    vec![root.to_owned()],
                ));
            }
            return Err("rustup did not return a Cargo and rustc in an installed toolchain".into());
        }
        let rustc = dir.join("rustc");
        if let (Ok(cargo), Ok(rustc)) = (cargo.canonicalize(), rustc.canonicalize())
            && cargo.starts_with("/usr")
            && rustc.starts_with("/usr")
        {
            return Ok((cargo, rustc, Vec::new()));
        }
    }
    Err("install Rust with Cargo and rustc to run this check".into())
}
