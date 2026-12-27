//! The user's own check: one command per repo, named in their git config, run on what a task
//! committed before it can land.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use igris_contracts::{Check, CheckResult, CheckState, Overall, Secrets, TaskEvent, TaskState};
use igris_sandbox::paths::Root;
use igris_sandbox::probe::{self, Canaries};
use igris_sandbox::srt::{self, Os, Policy};
use igris_workspace::UserCheck;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use crate::Config;
use crate::claude::{Host, launch_canaries, task_dir};
use crate::engine::{Shared, blocking};
use crate::mailbox::Mailbox;
use crate::util::now;

/// A check still running then is stopped, and hasn't passed.
const LIMIT: Duration = Duration::from_secs(30 * 60);
const PROBE_LIMIT: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(2);
/// How much of the end of the output the log keeps, and how many lines of it the task shows.
const KEEP: usize = 256 * 1024;
const SHOW: usize = 20;

/// Runs `check` on `commit` and records how it went. The caller recorded the commit as not
/// passed, so whatever cuts this short leaves it that way; only a pass changes it.
pub(crate) async fn verify(
    sh: &Arc<Shared>,
    task: &str,
    repo: &Path,
    commit: &str,
    check: UserCheck,
    mut stop: watch::Receiver<bool>,
) -> Result<(), String> {
    sh.set_state(task, TaskState::Checking)?;
    sh.emit(
        task,
        TaskEvent::Note(format!(
            "IGris is running your check on a fresh checkout of {commit}: {}",
            check.command
        )),
    )?;
    let started = Instant::now();
    let mut log = String::new();
    let ran = run(&sh.cfg, task, repo, commit, &check, &mut log, &mut stop).await;
    let (state, exit_code, why) = match ran {
        Ok(Some(0)) => (CheckState::Passed, Some(0), None),
        Ok(code) => (CheckState::Failed, code, None),
        Err(why) => (CheckState::CouldntRun, None, Some(why)),
    };
    let log_path = task_dir(&sh.cfg, task).join("check.log");
    let (cfg, id, text) = (sh.cfg.clone(), task.to_owned(), log.clone());
    let kept = blocking(move || finish(&cfg, &id, &text)).await;
    let mut note = why.map_or_else(String::new, |w| format!("The check didn't finish: {w}.\n"));
    if let Err(e) = kept {
        note.push_str(&format!("The check's files couldn't be tidied: {e}\n"));
    }
    if state != CheckState::Passed {
        let lines: Vec<&str> = log.lines().collect();
        let from = lines.len().saturating_sub(SHOW);
        if from < lines.len() {
            note.push_str("The end of the check's output:\n");
        }
        for l in &lines[from..] {
            note.push_str(&crate::text::clean(l));
            note.push('\n');
        }
        if exit_code == Some(127) {
            note.push_str(
                "A command wasn't found. The check sees only programs in /usr and in the \
                 folders `git config igris.checkRead` names.\n",
            );
        }
    }
    if !note.is_empty() {
        sh.emit(task, TaskEvent::Note(note.trim_end().to_owned()))?;
    }
    if state == CheckState::Passed {
        sh.store()
            .set_overall(task, Overall::Verified, &now())
            .map_err(|e| e.to_string())?;
    }
    sh.emit(
        task,
        TaskEvent::Check {
            phase: "check".into(),
            result: CheckResult {
                check: Check {
                    name: "check".into(),
                    command: check.command,
                    dir: PathBuf::from("."),
                    required: true,
                },
                state,
                exit_code,
                duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                log_path,
            },
        },
    )?;
    Ok(())
}

/// Keeps the log and removes the checkout and home the check ran in.
fn finish(cfg: &Config, task: &str, log: &str) -> io::Result<()> {
    let (data, rel) = (Root::open(&cfg.paths.data)?, Path::new("tasks").join(task));
    data.create_private_dir_all(&rel)?;
    let dir = data.open_dir(&rel)?;
    let mut f = dir.write(Path::new("check.log"))?;
    for l in log.lines() {
        writeln!(f, "{}", crate::text::clean(l))?;
    }
    match dir.remove_dir_all(Path::new("check")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// What the check's sandbox gets besides its own checkout and home.
struct Tools {
    read: Vec<PathBuf>,
    /// `PATH` inside: the user's own entries under a folder they named, then the system's.
    path: OsString,
}

/// The folders the user named, readable, and linked at the same place under the check's home:
/// tools look for `~/.cargo/registry` or `~/.rustup`, whichever home that is.
fn tools(check: &UserCheck, host: &Host, home: &Root) -> Result<Tools, String> {
    let mut read = Vec::new();
    for named in &check.read {
        let at = |e: io::Error| format!("igris.checkRead names {}: {e}", named.display());
        if !named.is_absolute() {
            return Err(format!(
                "igris.checkRead names {}, which isn't a full path",
                named.display()
            ));
        }
        let real = named.canonicalize().map_err(at)?;
        if let Ok(rel) = named.strip_prefix(&host.home)
            && !host.home.as_os_str().is_empty()
        {
            if let Some(parent) = rel.parent() {
                home.create_private_dir_all(parent).map_err(at)?;
            }
            home.symlink(&real, rel).map_err(at)?;
        }
        read.push(real);
    }
    let own = srt::absolute_path(host.path.as_deref()).unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&own)
        .filter_map(|d| d.canonicalize().ok())
        .filter(|d| read.iter().any(|r| d.starts_with(r)))
        .collect();
    dirs.extend(["/usr/bin".into(), "/bin".into()]);
    let mut path = OsString::from("PATH=");
    path.push(std::env::join_paths(dirs).map_err(|e| e.to_string())?);
    // Debian and Ubuntu name `cc` and others through links here, all to programs in /usr.
    let links = PathBuf::from("/etc/alternatives");
    if Os::current() == Os::Linux && links.is_dir() {
        read.push(links);
    }
    Ok(Tools { read, path })
}

/// The command's exit code (`None` when a signal ended it), or why it has none.
async fn run(
    cfg: &Config,
    task: &str,
    repo: &Path,
    commit: &str,
    check: &UserCheck,
    log: &mut String,
    stop: &mut watch::Receiver<bool>,
) -> Result<Option<i32>, String> {
    cfg.paths.srt_sockets_fit(task.len()).map_err(|len| {
        format!(
            "the sandbox's sockets would need a {len}-byte path under {}; set XDG_RUNTIME_DIR \
             to a shorter folder of your own",
            cfg.paths.runtime.display()
        )
    })?;
    let (cfg2, id, repo, commit, user) = (
        cfg.clone(),
        task.to_owned(),
        repo.to_owned(),
        commit.to_owned(),
        check.clone(),
    );
    let (srt, settings, policy, host, path) = blocking(move || {
        let text = |e: io::Error| e.to_string();
        let srt = srt::installed(&cfg2.paths.srt())
            .map_err(|e| format!("the sandbox isn't ready ({e}); run `igris doctor`"))?;
        let host = Host::from_env()?;
        let data = Root::open(&cfg2.paths.data).map_err(text)?;
        let rel = Path::new("tasks").join(&id).join("check");
        match data.remove_dir_all(&rel) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(text(e)),
            _ => {}
        }
        for d in ["home", "checkout"] {
            data.create_private_dir_all(&rel.join(d)).map_err(text)?;
        }
        let dir = data.open_dir(&rel).map_err(text)?;
        let home = dir.open_dir(Path::new("home")).map_err(text)?;
        let tree = dir.path().join("checkout");
        igris_workspace::checkout(&repo, &commit, &tree, &home.path().join(srt::GIT_STORE))
            .map_err(|e| e.to_string())?;
        if fs::symlink_metadata(tree.join(probe::MARK)).is_ok() {
            return Err(format!(
                "the commit has a file named `{}`, which IGris's sandbox check uses",
                probe::MARK
            ));
        }
        srt::prepare_home(&home).map_err(text)?;
        let mut tools = tools(&user, &host, &home)?;
        tools.read.push(host.igris.clone());
        // The agent has exited, and with it the use of its mailbox.
        let mailbox = Mailbox::create(&cfg2.paths.runtime, &id).map_err(text)?;
        let policy = Policy {
            os: Os::current(),
            worktree: tree,
            home: home.path().to_owned(),
            mailbox: mailbox.dir().to_owned(),
            srt_vendor: srt.vendor(),
            read: tools.read,
            deny_write: Vec::new(),
            hosts: Vec::new(),
            masked: Vec::new(),
        };
        let settings = policy.write_settings(&dir, "srt.json").map_err(text)?;
        Ok::<_, String>((srt, settings, policy, host, tools.path))
    })
    .await?;

    // As before an agent's launch: a sandbox that doesn't hold runs nothing. This also refuses
    // an igris.checkRead that would show IGris's own folders.
    let canaries = Canaries::plant(&launch_canaries(cfg, task))
        .map_err(|e| format!("the sandbox couldn't be checked ({e})"))?;
    let report = probe::run(
        &srt,
        &settings,
        &policy,
        &host.igris,
        &["sandbox-probe".into()],
        &canaries,
        PROBE_LIMIT,
    )
    .await;
    drop(canaries);
    let report = report.map_err(|e| format!("the sandbox couldn't be checked ({e})"))?;
    if !report.passed() {
        return Err(format!(
            "IGris's sandbox check failed: {}",
            crate::claude::problems(&report)
        ));
    }

    const STOPPED: &str = "you stopped it";
    if *stop.borrow() {
        return Err(STOPPED.into());
    }
    // The checkout has its own `.git`, so the command's git needs no variables, and a test
    // that makes repos isn't pointed at this one. One pipe keeps the output in order.
    let args: Vec<OsString> = vec![
        "-u".into(),
        "GIT_DIR".into(),
        "-u".into(),
        "GIT_WORK_TREE".into(),
        path,
        "/bin/sh".into(),
        "-c".into(),
        "exec 2>&1\nexec /bin/sh -c \"$1\"".into(),
        "sh".into(),
        check.command.clone().into(),
    ];
    let mut group = srt
        .spawn(
            &settings,
            &policy,
            Path::new("/usr/bin/env"),
            &args,
            &Secrets::default(),
            GRACE,
        )
        .map_err(|e| format!("the sandbox didn't start ({e})"))?;
    drop(group.child().stdin.take());
    let out = group.child().stdout.take().expect("piped");
    let err = group.child().stderr.take().expect("piped");
    let lost = |e: io::Error| format!("its processes couldn't be followed ({e})");
    let (status, out, err) = tokio::select! {
        r = async { tokio::try_join!(group.wait(LIMIT), tail(out), tail(err)) } => r.map_err(lost)?,
        // The sender lives as long as the task holds its slot, so this is a stop.
        () = async { stop.wait_for(|s| *s).await.ok(); } => {
            group.stop().await.map_err(lost)?;
            return Err(STOPPED.into());
        }
    };
    log.push_str(&out);
    log.push_str(&err);
    match status {
        Ok(s) => Ok(s.code()),
        Err(_) => Err(format!(
            "it ran longer than {} minutes",
            LIMIT.as_secs() / 60
        )),
    }
}

/// Reads all of `pipe` and keeps its last [`KEEP`] bytes.
async fn tail(mut pipe: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut kept: Vec<u8> = Vec::new();
    let mut buf = [0; 8192];
    let mut cut = false;
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        kept.extend_from_slice(&buf[..n]);
        if kept.len() > 2 * KEEP {
            kept.drain(..kept.len() - KEEP);
            cut = true;
        }
    }
    if kept.len() > KEEP {
        kept.drain(..kept.len() - KEEP);
        cut = true;
    }
    let text = String::from_utf8_lossy(&kept).into_owned();
    Ok(if cut {
        format!("[earlier output cut]\n{text}")
    } else {
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_log_keeps_the_end_of_a_long_output() {
        let long = format!("first{}last", "x".repeat(3 * KEEP));
        let kept = tail(long.as_bytes()).await.unwrap();
        assert!(kept.starts_with("[earlier output cut]\n") && kept.ends_with("last"));
        assert!(!kept.contains("first") && kept.len() < KEEP + 100);
        assert_eq!(tail(&b"short"[..]).await.unwrap(), "short");
    }
}
