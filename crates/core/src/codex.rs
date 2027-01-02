//! Codex for one task, inside the task's sandbox, set up and checked as Claude Code's is. Each
//! turn is a `codex exec` of its own; the next one resumes the conversation. Codex's own sandbox
//! can't nest in the task's, so it runs without one and asks for nothing: the task's sandbox is
//! the limit. It gets a copy of the user's sign-in that can't be renewed, for the length of the
//! run; renewing is the host's, through the user's own Codex.

use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use igris_agents::codex::{self, SignIn};
use igris_contracts::{
    AgentCommand, AgentError, AgentEvent, AgentHandle, Secrets, TurnOutcome, Worktree,
};
use igris_sandbox::paths::Root;
use igris_sandbox::srt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Config;
use crate::claude::{
    EXIT_WAIT, End, Found, GRACE, Host, Kind, Launch, backend, contain, finish, first_prompt,
    fresh_home, io, program_version, sandbox, tail, task_dir,
};

const CODEX: Kind = Kind {
    name: "Codex",
    config: codex::CONFIG,
    // Nothing here widens what a task may do, and the folder is rebuilt before each launch.
    protected: &[],
    hosts: codex::HOSTS,
};

/// A sign-in with less than this left (in seconds) is renewed before a launch, so that it
/// outlasts the run. Codex's tokens last ten days.
const RENEW_BEFORE: i64 = 12 * 3600;
/// A sign-in that couldn't be renewed and has less than this left starts no task: a run that
/// outlived it would fail halfway, since its copy can't be renewed.
const TOO_LATE: i64 = 3600;
/// How long a launch waits for the user's Codex to renew its sign-in.
const RENEW_WAIT: Duration = Duration::from_secs(30);

/// Removes a task's copy of the sign-in, beneath its home, whatever the agent made of it.
pub(crate) fn remove_copy(home: &Path) -> io::Result<()> {
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let (Some(task), Some(name)) = (home.parent(), home.file_name()) else {
        return Ok(());
    };
    if matches!(home.join(codex::CONFIG).symlink_metadata(), Err(e) if gone(&e)) {
        return Ok(());
    }
    let config = Path::new(name).join(codex::CONFIG);
    let removed = Root::open(task).and_then(|task| {
        // Back to owner-only first: the agent may have locked its own folders.
        task.create_private_dir_all(&config)?;
        task.remove_file(&config.join(codex::LOGIN))
    });
    match removed {
        Err(e) if !gone(&e) => Err(e),
        _ => Ok(()),
    }
}

/// The task's copy of the sign-in, by its home: gone with its launch or run, however that ends.
pub(crate) struct Copied {
    home: PathBuf,
    sign_in: SignIn,
}

impl Drop for Copied {
    fn drop(&mut self) {
        if let Err(e) = remove_copy(&self.home) {
            let home = self.home.display();
            eprintln!("IGris could not remove the Codex sign-in copy in {home}: {e}");
        }
    }
}

pub(crate) fn prepare(
    cfg: &Config,
    host: &Host,
    task: &str,
    wt: &Worktree,
    resumes: bool,
) -> Result<Launch, String> {
    let srt = sandbox(cfg, &CODEX, task)?;
    let (program, version) = found(host).map_err(|why| format!("{why}."))?;
    let login = login_folder(host);
    let (sign_in, warning) = sign_in(&program, &login)?;
    let home = fresh_home(cfg, &CODEX, task, resumes)?;
    // Before the copy is written, so that a half-written one goes too.
    let copied = Copied {
        home: task_dir(cfg, task).join("home"),
        sign_in,
    };
    let config = igris_agents::fresh_config(&home, codex::CONFIG, codex::SESSIONS)
        .and_then(|config| {
            let mut copy = config.write(Path::new(codex::LOGIN))?;
            copy.set_permissions(fs::Permissions::from_mode(0o600))?;
            copy.write_all(copied.sign_in.copy.as_bytes())?;
            // What the user tells every Codex, as Claude Code gets their CLAUDE.md.
            match fs::read(login.join("AGENTS.md")) {
                Ok(told) => config.write(Path::new("AGENTS.md"))?.write_all(&told)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            Ok(config.path().to_owned())
        })
        .map_err(io("Codex's config folder"))?;
    let tested = if version == codex::TESTED_VERSION {
        String::new()
    } else {
        format!(" IGris was tested with Codex {}.", codex::TESTED_VERSION)
    };
    let found = Found {
        srt,
        install: codex::install(&program),
        program,
        login_file: None,
        env: vec![("CODEX_HOME".into(), config.into_os_string())],
        record: format!(
            "Codex {version} runs inside srt {} ({}); login from {}.{tested}",
            srt::VERSION,
            backend(),
            login.display(),
        ),
    };
    let mut launch = contain(cfg, host, &CODEX, task, wt, &home, found)?;
    launch.copy = Some(copied);
    launch.warning = warning;
    Ok(launch)
}

/// The Codex a launch runs and its version, or why there's none, as a sentence without its full
/// stop.
pub(crate) fn found(host: &Host) -> Result<(PathBuf, String), String> {
    let program =
        codex::locate(host.codex.as_deref(), host.path.as_deref()).map_err(|e| match e {
            AgentError::NotFound(_) => {
                "Codex wasn't found; install it, or set IGRIS_CODEX".to_owned()
            }
            other => other.to_string(),
        })?;
    let version = program_version(&program, CODEX.name, "codex-cli ")?;
    codex::supported(&version)?;
    Ok((program, version))
}

/// Where Codex keeps the user's sign-in: `$CODEX_HOME` when set, otherwise `~/.codex`.
fn login_folder(host: &Host) -> PathBuf {
    match host.codex_home.as_ref().filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => host.home.join(".codex"),
    }
}

/// The user's sign-in, renewed first when it is about to end, and what to tell the user when
/// it couldn't be.
fn sign_in(program: &Path, login: &Path) -> Result<(SignIn, Option<String>), String> {
    // One launch renews; the others then find it done.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let file = login.join(codex::LOGIN);
    let read = || {
        let text = fs::read_to_string(&file).map_err(|e| {
            let file = file.display();
            format!(
                "Codex's sign-in, {file}, can't be read ({e}). Run `codex login`. If Codex keeps \
                 it in your keyring, set cli_auth_credentials_store = \"file\" in its config.toml \
                 first: IGris reads it only from the file."
            )
        })?;
        codex::sign_in(&text).map_err(|why| format!("{why}."))
    };
    let left = |s: &SignIn| {
        let now = std::time::UNIX_EPOCH
            .elapsed()
            .map_or(0, |d| d.as_secs() as i64);
        s.expires.map_or(i64::MAX, |at| at - now)
    };
    let now = read()?;
    if left(&now) > RENEW_BEFORE {
        return Ok((now, None));
    }
    let renewed = renew(program, login, RENEW_WAIT);
    let now = read()?;
    let seconds = left(&now);
    if seconds > RENEW_BEFORE {
        return Ok((now, None));
    }
    let why = renewed
        .err()
        .map_or(String::new(), |why| format!(" ({why})"));
    if seconds <= TOO_LATE {
        return Err(format!(
            "Codex's sign-in ends within the hour and couldn't be renewed{why}. Run `codex login`."
        ));
    }
    let (hours, minutes) = (seconds / 3600, seconds % 3600 / 60);
    let warning = format!(
        "IGris couldn't renew your Codex sign-in{why}. It ends in {hours} h {minutes} min, and \
         a run still working then fails. Run `codex login` to renew it."
    );
    Ok((now, Some(warning)))
}

/// Has the user's own Codex renew its sign-in, outside any sandbox, as it does whenever it runs:
/// `account/read` with `refreshToken` on its app-server, one JSON message per line.
fn renew(program: &Path, login: &Path, wait: Duration) -> Result<(), String> {
    let mut server = Command::new(program)
        .arg("app-server")
        .env("CODEX_HOME", login)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Codex couldn't start: {e}"))?;
    let group = nix::unistd::Pid::from_raw(i32::try_from(server.id()).unwrap_or(i32::MAX));
    let version = env!("CARGO_PKG_VERSION");
    let ask = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({"id": 0, "method": "initialize",
            "params": {"clientInfo": {"name": "igris", "version": version}}}),
        serde_json::json!({"method": "initialized"}),
        serde_json::json!({"id": 1, "method": "account/read", "params": {"refreshToken": true}}),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    // It keeps its Codex until the answer, however late: one cut off after getting a new sign-in
    // and before saving it would leave the user signed out.
    std::thread::spawn(move || {
        // Held to the end: Codex ends with its input, answered or not.
        let mut stdin = server.stdin.take();
        let asked = stdin.as_mut().map(|i| i.write_all(ask.as_bytes()));
        let answer = match (asked, server.stdout.take()) {
            (Some(Ok(())), Some(out)) => io::BufReader::new(out)
                .lines()
                .map_while(Result::ok)
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
                .find(|v| v["id"] == 1)
                .map_or(
                    Err("Codex ended without an answer".into()),
                    |v| match v["error"]["message"].as_str() {
                        Some(why) => Err(crate::text::clean(why)),
                        None => Ok(()),
                    },
                ),
            _ => Err("Codex didn't take the request".into()),
        };
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        let _ = server.wait();
        let _ = tx.send(answer);
    });
    rx.recv_timeout(wait)
        .unwrap_or_else(|_| Err("Codex didn't answer in time".into()))
}

/// Starts the agent's side: Codex launches on the first `Prompt`, and again for each message
/// after it. `resume` is the conversation to go on with.
pub(crate) fn spawn(
    launch: Launch,
    model: Option<String>,
    resume: Option<String>,
    events: mpsc::Sender<AgentEvent>,
    next_message: impl Fn(bool) -> Result<Option<String>, String> + Send + 'static,
) -> AgentHandle {
    let (commands, rx) = mpsc::channel(16);
    tokio::spawn(run(launch, model, resume, rx, events, next_message));
    AgentHandle { commands }
}

async fn run(
    mut l: Launch,
    model: Option<String>,
    mut conversation: Option<String>,
    mut rx: mpsc::Receiver<AgentCommand>,
    tx: mpsc::Sender<AgentEvent>,
    next_message: impl Fn(bool) -> Result<Option<String>, String>,
) {
    if let Some(mut prompt) = first_prompt(&mut rx, &tx).await {
        let (outcome, exit) = loop {
            let ended = turn(
                &l,
                model.as_deref(),
                &mut conversation,
                &prompt,
                &mut rx,
                &tx,
            )
            .await;
            let (outcome, code) = match ended {
                Ok(ended) => ended,
                // Not known to have stopped, so no `Exited`.
                Err(message) => break (TurnOutcome::Failed { message }, None),
            };
            let done = outcome == TurnOutcome::Completed && code == Some(0);
            match next_message(done) {
                Ok(Some(text)) => prompt = text,
                Ok(None) => break (outcome, Some(code)),
                Err(message) => break (TurnOutcome::Failed { message }, Some(code)),
            }
        };
        let _ = tx.send(AgentEvent::TurnEnded { outcome }).await;
        // The sign-in goes with the run, before the next one can start.
        drop(l.copy.take());
        if let Some(code) = exit {
            let _ = tx.send(AgentEvent::Exited { code }).await;
        }
    }
}

/// One `codex exec`: how it ended and its exit code. An error is a process that couldn't be
/// confirmed stopped.
async fn turn(
    l: &Launch,
    model: Option<&str>,
    conversation: &mut Option<String>,
    prompt: &str,
    rx: &mut mpsc::Receiver<AgentCommand>,
    tx: &mpsc::Sender<AgentEvent>,
) -> Result<(TurnOutcome, Option<i32>), String> {
    let failed = |message: String| Ok((TurnOutcome::Failed { message }, None));
    let args: Vec<OsString> = match codex::args(model, conversation.as_deref()) {
        Ok(args) => args.into_iter().map(OsString::from).collect(),
        Err(e) => return failed(e.to_string()),
    };
    let none = Secrets::default();
    let spawned = l.srt.spawn_with_env(
        &l.settings,
        &l.policy,
        &l.env,
        &l.program,
        &args,
        &none,
        GRACE,
    );
    let mut g = match spawned {
        Ok(g) => g,
        Err(e) => return failed(format!("the sandbox didn't start: {e}")),
    };
    let stdin = g.child().stdin.take();
    let mut lines = g.child().stdout.take().map(|o| BufReader::new(o).lines());
    let tail = tail(g.child().stderr.take());
    let mut end = End::default();
    // The prompt goes in on stdin, never as an argument; its end is the end of the prompt.
    let write = async {
        match stdin {
            Some(mut input) => input.write_all(prompt.as_bytes()).await,
            None => Err(io::Error::other("its input is closed")),
        }
    };
    match tokio::time::timeout(EXIT_WAIT, write).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => end.failure = Some(format!("could not write the prompt to Codex: {e}")),
        Err(_) => end.failure = Some("timed out writing the prompt to Codex".into()),
    }
    let exit = tokio::time::sleep(EXIT_WAIT);
    tokio::pin!(exit);
    while end.failure.is_none() && !end.stopped {
        tokio::select! {
            () = &mut exit, if end.result.is_some() => {
                end.failure = Some("Codex did not exit after its result".into());
            }
            line = async { match lines.as_mut() { Some(l) => l.next_line().await, None => Ok(None) } } => {
                let events = match line {
                    Ok(Some(line)) => codex::parse_line(&line).map_err(|e| e.to_string()),
                    Ok(None) => break,
                    Err(e) => Err(format!("Could not read Codex's output: {e}")),
                };
                match events {
                    Ok(events) => for ev in events {
                        match ev {
                            AgentEvent::TurnEnded { outcome } => {
                                end.result = Some(outcome);
                                exit.as_mut().reset(tokio::time::Instant::now() + EXIT_WAIT);
                                continue;
                            }
                            AgentEvent::Started { session_id: Some(ref id), .. } => {
                                *conversation = Some(id.clone());
                            }
                            _ => {}
                        }
                        end.stopped |= tx.send(ev).await.is_err();
                    }
                    Err(why) => end.failure = Some(why),
                }
            }
            cmd = rx.recv() => match cmd {
                Some(AgentCommand::Prompt(_)) => {
                    end.failure = Some("unexpected prompt outside the task queue".into());
                }
                // Codex asks for nothing, so there is nothing to answer.
                Some(AgentCommand::Answer { .. } | AgentCommand::Reply { .. }) => {}
                Some(AgentCommand::Stop) | None => end.stopped = true,
            },
        }
    }
    let left = exit
        .deadline()
        .saturating_duration_since(tokio::time::Instant::now());
    let wait = if end.result.is_some() {
        left
    } else {
        EXIT_WAIT
    };
    let (mut outcome, code) = finish(CODEX.name, &mut g, end, wait, tail).await?;
    // The reason can be anything Codex printed, and it goes to the task's log.
    if let TurnOutcome::Failed { message } = &mut outcome {
        *message = codex::why_failed(message);
        if let Some(copied) = &l.copy {
            *message = copied.sign_in.hide(message);
        }
    }
    Ok((outcome, code))
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_folder_the_agent_locked_still_gives_up_its_copy_of_the_sign_in() {
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        for (folder, locked) in [
            ("home/.codex", 0o500),
            ("home/.codex", 0o000),
            ("home", 0o000),
        ] {
            let task = tempfile::tempdir().unwrap();
            let home = task.path().join("home");
            let copy = home.join(".codex/auth.json");
            fs::create_dir_all(home.join(".codex")).unwrap();
            fs::write(&copy, "a copy").unwrap();
            mode(&task.path().join(folder), locked);

            let removed = remove_copy(&home);

            mode(&task.path().join(folder), 0o700);
            assert!(removed.is_ok(), "{folder} {locked:o}: {removed:?}");
            assert!(!copy.exists(), "{folder} {locked:o}");
        }
    }

    #[test]
    fn a_sign_in_that_isnt_in_a_file_says_how_to_put_it_there() {
        let login = tempfile::tempdir().unwrap();
        let why = sign_in(Path::new("/bin/false"), login.path())
            .err()
            .unwrap();
        assert!(why.contains("cli_auth_credentials_store"), "{why}");
    }

    /// Cutting Codex off between getting the new sign-in and saving it would lose the user's.
    #[test]
    fn a_slow_renewal_is_left_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        let script = "#!/bin/sh\nread a; read b; read c; sleep 1; echo new >\"$CODEX_HOME/saved\"\n\
                      echo '{\"id\":1,\"result\":{}}'; read d\n";
        fs::write(&codex, script).unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();

        let late = renew(&codex, dir.path(), Duration::from_millis(100));

        assert_eq!(late, Err("Codex didn't answer in time".into()));
        let until = Instant::now() + Duration::from_secs(10);
        while !dir.path().join("saved").exists() {
            assert!(Instant::now() < until, "the renewal was cut off");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
