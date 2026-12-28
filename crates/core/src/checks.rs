//! The user's own check: one command per repo, named in their git config, run on what a task
//! committed before it can land.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use igris_contracts::{Check, CheckResult, CheckState, Overall, Secrets, TaskEvent};
use igris_sandbox::paths::Root;
use igris_sandbox::probe::{self, Canaries};
use igris_sandbox::srt::{self, Os, Policy};
use igris_store::TaskRecord;
use igris_workspace::UserCheck;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use crate::Config;
use crate::claude::{Host, launch_canaries};
use crate::engine::{Shared, blocking};
use crate::mailbox::Mailbox;
use crate::util::now;

/// A check still running then is stopped, and hasn't passed.
const LIMIT: Duration = Duration::from_secs(30 * 60);
const PROBE_LIMIT: Duration = Duration::from_secs(60);
const GRACE: Duration = Duration::from_secs(2);
/// How much output the log file takes, and how much of its end is held to be shown: that many
/// lines, each cut to so many characters.
const LOG_MAX: usize = 64 * 1024 * 1024;
const LAST: usize = 64 * 1024;
const SHOW: usize = 20;
const LINE: usize = 400;
const NO_RESULT: &str = "there is no result for the task's last commit";
/// How much of the end of a check's output the agent gets.
const SENT: u64 = 16 * 1024;
const CUT: &str = "\n[IGris keeps the first 64 MiB and the end]\n";

/// Runs `check` on `commit` and records how it went. The caller recorded the task as not
/// passed, so whatever cuts this short leaves it that way; only a pass changes it.
pub(crate) async fn verify(
    sh: &Arc<Shared>,
    task: &str,
    repo: &Path,
    commit: &str,
    check: UserCheck,
    mut stop: watch::Receiver<bool>,
) -> Result<(), String> {
    let started = Instant::now();
    let (cfg, id, name) = (sh.cfg.clone(), task.to_owned(), format!("{commit}.log"));
    let (file, log_path) = blocking(move || {
        let dir = Root::open(&cfg.paths.data)?;
        dir.create_private_dir_all(&logs(&id))?;
        let dir = dir.open_dir(&logs(&id))?;
        Ok::<_, io::Error>((dir.write(Path::new(&name))?, dir.path().join(&name)))
    })
    .await
    .map_err(|e| format!("the check's log can't be written: {e}"))?;
    sh.emit(
        task,
        TaskEvent::Note(format!(
            "IGris is running your check on a fresh checkout of {commit}: {}\nIts output goes \
             to {}",
            check.command,
            log_path.display()
        )),
    )?;
    let log = Mutex::new(Log::new(file));
    let ran = run(&sh.cfg, task, repo, commit, &check, &log, &mut stop).await;
    let mut log = log.into_inner().unwrap_or_else(|p| p.into_inner());
    log.finish();
    let (state, exit_code, why) = match ran {
        Ok(Some(0)) => (CheckState::Passed, Some(0), None),
        Ok(code) => (CheckState::Failed, code, None),
        Err(why) => (CheckState::CouldntRun, None, Some(why)),
    };
    let (cfg, id) = (sh.cfg.clone(), task.to_owned());
    let tidied = blocking(move || remove(&cfg, &check_dir(&id))).await;
    let mut note = why.map_or_else(String::new, |w| format!("The check didn't finish: {w}.\n"));
    if let Err(e) = tidied {
        note.push_str(&format!("The check's files couldn't be removed: {e}\n"));
    }
    if let Some(e) = &log.lost {
        note.push_str(&format!("The check's log isn't complete: {e}\n"));
    }
    if state != CheckState::Passed {
        let end = log.end();
        if !end.is_empty() {
            note.push_str(&format!(
                "The end of the check's output:\n{}\n",
                end.join("\n")
            ));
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
            .set_overall(task, Some(Overall::Verified), &now())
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

/// What a reply's agent is told of the check that hasn't passed on the task's last commit:
/// IGris runs it outside the agent's sandbox. And what the task's log says of that. `None` when
/// there is nothing to tell.
pub(crate) async fn unpassed(
    sh: &Shared,
    rec: &TaskRecord,
) -> Result<Option<(String, String)>, String> {
    let (Some(Overall::Failed), Some(last)) = (rec.overall, rec.final_commit.clone()) else {
        return Ok(None);
    };
    let events = sh.store().events_since(&rec.id, 0);
    let ran = events.map_err(|e| e.to_string())?.into_iter().rev();
    let Some(ran) = ran
        .filter_map(|e| match e.event {
            TaskEvent::Check { result, .. } => Some(result),
            _ => None,
        })
        .next()
        .filter(|r| r.state != CheckState::Passed)
    else {
        return Err(NO_RESULT.into());
    };
    let (cfg, repo, id) = (sh.cfg.clone(), rec.repo.clone(), rec.id.clone());
    blocking(move || {
        let name = ran.log_path.file_name().unwrap_or_default();
        let on = Path::new(name).file_stem().unwrap_or_default();
        let on = on.to_string_lossy();
        // An earlier commit's check says nothing about this one.
        if !igris_workspace::is_ancestor(&repo, &last, &on).map_err(|e| e.to_string())? {
            return Err(NO_RESULT.into());
        }
        let end = Root::open(&cfg.paths.data).and_then(|d| end_of(d.read(&logs(&id).join(name))?));
        let (end, note) = match end {
            Ok(end) => (end, " and the end of its output.".to_owned()),
            Err(e) => (
                "(IGris can't read it)".into(),
                format!(", but not its output: the log can't be read: {e}."),
            ),
        };
        let merged = if on == last {
            ""
        } else {
            ", merged into their branch"
        };
        let went = match ran.exit_code {
            Some(code) => format!("It failed with exit code {code}."),
            None => "It didn't finish.".into(),
        };
        let told = format!(
            "IGris ran the user's check on your last commit{merged}: {}\n{went} The end of its \
             output:\n\n{}",
            ran.check.command,
            if end.is_empty() { "(none)" } else { &end }
        );
        let note = format!("The agent also gets the result of your check{note}");
        Ok::<_, String>(Some((told, note)))
    })
    .await
}

/// The last [`SENT`] bytes of a log, in whole lines unless one line is longer than that.
fn end_of(mut log: File) -> io::Result<String> {
    // One more byte says whether the first line is whole.
    let from = log.metadata()?.len().saturating_sub(SENT + 1);
    log.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    log.take(SENT + 1).read_to_end(&mut end)?;
    let end = String::from_utf8_lossy(&end);
    let whole = match end.split_once('\n') {
        Some((_, rest)) if from > 0 && !rest.trim().is_empty() => rest,
        _ => &end,
    };
    Ok(whole.trim_end().to_owned())
}

/// Where a check runs, beneath the data folder: its checkout, home and sandbox settings.
fn check_dir(task: &str) -> PathBuf {
    Path::new("tasks").join(task).join("check")
}

/// A task's check logs beneath the data folder, one per commit. They outlast the task's own
/// folder, which goes when it lands: they are the record of what IGris checked.
fn logs(task: &str) -> PathBuf {
    Path::new("checks").join(task)
}

pub(crate) fn remove_logs(cfg: &Config, task: &str) -> io::Result<()> {
    remove(cfg, &logs(task))
}

fn remove(cfg: &Config, rel: &Path) -> io::Result<()> {
    match Root::open(&cfg.paths.data)?.remove_dir_all(rel) {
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
    for (i, named) in check.read.iter().enumerate() {
        let at = |e: io::Error| format!("igris.checkRead names {}: {e}", named.display());
        if !named.is_absolute() {
            return Err(format!(
                "igris.checkRead names {}, which isn't a full path",
                named.display()
            ));
        }
        let real = named.canonicalize().map_err(at)?;
        read.push(real.clone());
        // Named twice, or inside another named folder: that one's link leads to it.
        if check.read[..i].contains(named)
            || check
                .read
                .iter()
                .any(|o| o != named && named.starts_with(o))
        {
            continue;
        }
        if let Ok(rel) = named.strip_prefix(&host.home)
            && !host.home.as_os_str().is_empty()
        {
            if let Some(parent) = rel.parent() {
                home.create_private_dir_all(parent).map_err(at)?;
            }
            home.symlink(&real, rel).map_err(at)?;
        }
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
    if links.is_dir() {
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
    log: &Mutex<Log>,
    stop: &mut watch::Receiver<bool>,
) -> Result<Option<i32>, String> {
    // As for Claude Code: no real agent runs in IGris's sandbox on macOS yet.
    if Os::current() != Os::Linux {
        return Err("IGris runs checks only on Linux for now".into());
    }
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
        let rel = check_dir(&id);
        remove(&cfg2, &rel).map_err(text)?;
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
    let (status, ..) = tokio::select! {
        r = async { tokio::try_join!(group.wait(LIMIT), pump(out, log), pump(err, log)) } => r.map_err(lost)?,
        // The sender lives as long as the task holds its slot, so this is a stop.
        () = async { stop.wait_for(|s| *s).await.ok(); } => {
            group.stop().await.map_err(lost)?;
            return Err(STOPPED.into());
        }
    };
    match status {
        Ok(s) => Ok(s.code()),
        Err(_) => Err(format!(
            "it ran longer than {} minutes",
            LIMIT.as_secs() / 60
        )),
    }
}

/// The check's output, made safe to print as it arrives: all of it goes to the log file, and
/// the end stays here to be shown.
struct Log {
    file: File,
    left: usize,
    /// How much of the output the file doesn't have.
    cut: usize,
    last: String,
    lost: Option<io::Error>,
}

impl Log {
    fn new(file: File) -> Log {
        Log {
            file,
            left: LOG_MAX - CUT.len(),
            cut: 0,
            last: String::new(),
            lost: None,
        }
    }

    fn add(&mut self, text: &str) {
        let safe: String = text
            .split_inclusive('\n')
            .map(|l| match l.strip_suffix('\n') {
                Some(l) => crate::text::clean(&l.replace('\t', "    ")) + "\n",
                None => crate::text::clean(&l.replace('\t', "    ")),
            })
            .collect();
        self.last.push_str(&safe);
        if self.last.len() > 2 * LAST {
            let from = self.last.ceil_char_boundary(self.last.len() - LAST);
            self.last.drain(..from);
        }
        if self.left == 0 {
            self.cut += safe.len();
            return;
        }
        let written = if safe.len() <= self.left {
            self.left -= safe.len();
            self.file.write_all(safe.as_bytes())
        } else {
            self.left = 0;
            self.cut = safe.len();
            self.file.write_all(CUT.as_bytes())
        };
        if let Err(e) = written {
            self.left = 0;
            self.lost = Some(e);
        }
    }

    /// Ends a file that was cut with the end of the output.
    fn finish(&mut self) {
        let end = self.last.len().saturating_sub(self.cut.min(LAST));
        let end = &self.last[self.last.ceil_char_boundary(end)..];
        if self.lost.is_none() {
            self.lost = self.file.write_all(end.as_bytes()).err();
        }
    }

    /// The last lines; of a long one, its end.
    fn end(&self) -> Vec<String> {
        let lines: Vec<&str> = self.last.lines().collect();
        lines[lines.len().saturating_sub(SHOW)..]
            .iter()
            .map(|l| match l.char_indices().rev().nth(LINE - 1) {
                Some((i, first)) if i > 0 => format!("…{}", &l[i + first.len_utf8()..]),
                _ => (*l).to_owned(),
            })
            .collect()
    }
}

/// Reads `pipe` to its end into the log. A character cut by a read waits for its rest.
async fn pump(mut pipe: impl AsyncRead + Unpin, log: &Mutex<Log>) -> io::Result<()> {
    let mut part: Vec<u8> = Vec::new();
    let mut buf = [0; 8192];
    loop {
        let n = pipe.read(&mut buf).await?;
        part.extend_from_slice(&buf[..n]);
        let whole = match std::str::from_utf8(&part) {
            Err(e) if e.error_len().is_none() && n > 0 => e.valid_up_to(),
            _ => part.len(),
        };
        let text = String::from_utf8_lossy(&part[..whole]).into_owned();
        part.drain(..whole);
        log.lock().unwrap_or_else(|p| p.into_inner()).add(&text);
        if n == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_log_has_all_of_the_output_and_shows_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let log = Mutex::new(Log::new(File::create(&path).unwrap()));
        // 8192-byte reads cut some of these two-byte characters in half.
        let long = format!("first\n{}\n\tred \u{1b}[31mx\nlast", "xé".repeat(LAST));
        pump(long.as_bytes(), &log).await.unwrap();
        let log = log.into_inner().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            long.replace('\t', "    ").replace('\u{1b}', "\\u{1b}")
        );
        let end = log.end();
        assert_eq!(end.last().unwrap(), "last");
        assert!(end.iter().all(|l| l.chars().count() <= LINE));
        assert!(log.lost.is_none() && log.last.len() <= 2 * LAST);
    }

    #[test]
    fn a_log_that_never_ends_doesnt_fill_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let mut log = Log::new(File::create(&path).unwrap());
        log.add(&"a".repeat(8191));
        let block = "b".repeat(8192);
        for _ in 0..LOG_MAX / block.len() {
            log.add(&block);
        }
        log.add(&format!("{} the end\n", "x".repeat(10 * LINE)));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.len() <= LOG_MAX && text.len() > LOG_MAX - 10_000);
        assert!(text.ends_with(CUT));
        // A long line keeps its end: that is where the error is.
        let last = log.end().pop().unwrap();
        assert!(
            last.starts_with('…') && last.ends_with("x the end"),
            "{last}"
        );
        assert_eq!(last.chars().count(), LINE);
        log.finish();
        let sent = end_of(File::open(&path).unwrap()).unwrap();
        assert!(sent.ends_with("x the end"), "{sent}");
        assert!(fs::metadata(&path).unwrap().len() <= (LOG_MAX + LAST) as u64);
    }

    #[test]
    fn the_agent_gets_the_last_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        let sent = |text: &str| {
            fs::write(&path, text).unwrap();
            end_of(File::open(&path).unwrap()).unwrap()
        };
        assert_eq!(sent("short\n"), "short");
        let full = "x".repeat(SENT as usize - 4) + "\nend";
        assert_eq!(sent(&format!("before\n{full}")), full);
        assert_eq!(sent(&format!("before\nx{full}")), "end");
        assert!(sent(&"y".repeat(SENT as usize * 2)).len() >= SENT as usize);
    }
}
