//! The user's check (`git config igris.check`) end to end: the real core, the real sandbox and
//! the fake agent, driven over the socket. Linux only, as checks are.
#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Lines, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use igris_contracts::{
    AgentKind, CardKind, CheckResult, CheckState, ClientMsg, CoreMsg, Mode, Overall, PROTO,
    Request, TaskEvent, TaskState,
};

/// The fake agent writes `result.txt`.
const RECORDING: &str = r#"{"write":{"path":"result.txt","content":"from the agent\n"}}
{"event":{"type":"turn_ended","outcome":{"type":"completed"}}}
"#;

struct Run {
    env: common::Env,
    core: Child,
    socket: UnixStream,
    lines: Lines<BufReader<UnixStream>>,
    sent: u64,
}

/// What a task did up to the moment it was Ready.
#[derive(Debug, Default)]
struct Seen {
    task: String,
    commit: String,
    overall: Option<Overall>,
    results: Vec<CheckResult>,
    notes: String,
    states: Vec<TaskState>,
}

/// `None` where the sandbox can't run.
fn sandbox() -> bool {
    let srt = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sandbox/srt"));
    if !srt.join("node_modules/.bin/srt").exists() {
        assert!(std::env::var_os("CI").is_none(), "CI needs the pinned srt");
        eprintln!("skipped: the pinned srt is not installed");
        return false;
    }
    if std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
        && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|v| v.trim() == "1")
    {
        eprintln!("skipped: AppArmor limits user namespaces");
        return false;
    }
    true
}

impl Run {
    /// Starts the core in a repo set up by `prepare`, and a task in it.
    fn start(prepare: impl FnOnce(&common::Env)) -> Option<Run> {
        if !sandbox() {
            return None;
        }
        let env = common::env(RECORDING);
        prepare(&env);
        let data = env.dir.path().join("data/igris");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(env.dir.path().join("home")).unwrap();
        let srt = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sandbox/srt"));
        let copied = Command::new("cp")
            .arg("-a")
            .arg(srt)
            .arg(data.join("srt"))
            .status()
            .unwrap();
        assert!(copied.success());
        let (core, socket) = connect(&env);
        let lines = BufReader::new(socket.try_clone().unwrap()).lines();
        let mut run = Run {
            env,
            core,
            socket,
            lines,
            sent: 0,
        };
        run.hello();
        let repo = run.env.repo.clone();
        run.send(ClientMsg::StartTask {
            repo,
            text: "write the result".into(),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            model: None,
        });
        Some(run)
    }

    fn hello(&mut self) {
        self.send(ClientMsg::Hello {
            proto: PROTO,
            client: "test".into(),
        });
        self.send(ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        });
    }

    fn send(&mut self, msg: ClientMsg) -> u64 {
        self.sent += 1;
        serde_json::to_writer(&mut self.socket, &Request { id: self.sent, msg }).unwrap();
        self.socket.write_all(b"\n").unwrap();
        self.sent
    }

    fn next(&mut self) -> CoreMsg {
        serde_json::from_str(&self.lines.next().unwrap().unwrap()).unwrap()
    }

    /// Reads until the task is Ready.
    fn ready(&mut self) -> Seen {
        self.ready_after(None)
    }

    /// The same, when the request `stale` is also to be refused as stale.
    fn ready_after(&mut self, stale: Option<u64>) -> Seen {
        let mut seen = Seen::default();
        loop {
            match self.next() {
                CoreMsg::Card(card) => {
                    if let CardKind::Land {
                        commit, overall, ..
                    } = card.kind
                    {
                        (seen.task, seen.commit, seen.overall) = (card.task, commit, Some(overall));
                    }
                }
                CoreMsg::Event { event, .. } => match event {
                    TaskEvent::Check { result, .. } => seen.results.push(result),
                    TaskEvent::Note(n) => seen.notes.push_str(&format!("{n}\n")),
                    TaskEvent::State(s) => {
                        seen.states.push(s);
                        assert_ne!(s, TaskState::Failed, "{}", seen.notes);
                        if s == TaskState::Ready {
                            return seen;
                        }
                    }
                    _ => {}
                },
                CoreMsg::Error { id, code, .. } if id == stale && code == "stale" => {}
                CoreMsg::Error { problem, .. } => panic!("{problem:?}"),
                CoreMsg::Ok { id } if Some(id) == stale => panic!("it landed"),
                _ => {}
            }
        }
    }

    /// Lands `commit`; the error's code when it is refused.
    fn land(&mut self, seen: &Seen, anyway: bool) -> Result<(), String> {
        let sent = self.send(ClientMsg::Land {
            task: seen.task.clone(),
            commit: seen.commit.clone(),
            anyway,
        });
        loop {
            match self.next() {
                CoreMsg::Ok { id } if id == sent => return Ok(()),
                CoreMsg::Error {
                    id: Some(id), code, ..
                } if id == sent => return Err(code),
                _ => {}
            }
        }
    }

    /// Adds a file to the branch the user has checked out.
    fn commit(&self, file: &str) {
        fs::write(self.env.repo.join(file), "x").unwrap();
        common::git(&self.env.repo, &["add", file]);
        common::git(&self.env.repo, &["commit", "-qm", file]);
    }

    /// Lands a card whose target has moved: refused as stale, and the task is Ready again
    /// with a new card.
    fn land_moved(&mut self, seen: &Seen, meanwhile: impl FnOnce(&mut Run)) -> Seen {
        let sent = self.send(ClientMsg::Land {
            task: seen.task.clone(),
            commit: seen.commit.clone(),
            anyway: false,
        });
        meanwhile(self);
        self.ready_after(Some(sent))
    }

    fn head(&self) -> String {
        common::git(&self.env.repo, &["rev-parse", "HEAD"])
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.env.shutdown();
        let _ = self.core.kill();
        let _ = self.core.wait();
    }
}

fn connect(env: &common::Env) -> (Child, UnixStream) {
    let home = env.dir.path().join("home");
    let path = format!("{}:/usr/bin:/bin", home.join("tools/bin").display());
    // The core's own PATH also needs the Node.js the sandbox runs on.
    let path = match std::env::var("PATH") {
        Ok(own) => format!("{path}:{own}"),
        Err(_) => path,
    };
    let core = env
        .igris()
        .arg("core")
        .env("HOME", home)
        .env("PATH", path)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    loop {
        match UnixStream::connect(env.socket()) {
            Ok(socket) => {
                socket
                    .set_read_timeout(Some(Duration::from_secs(60)))
                    .unwrap();
                return (core, socket);
            }
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("the core didn't start: {e}"),
        }
    }
}

fn set(env: &common::Env, command: &str) {
    common::git(&env.repo, &["config", "igris.check", command]);
}

#[test]
fn a_passing_check_runs_on_the_commit_alone_and_lets_it_land() {
    let Some(mut run) = Run::start(|env| {
        // The user's uncommitted work isn't part of what lands, so the check never sees it.
        fs::write(env.repo.join("README"), "unfinished\n").unwrap();
        fs::write(env.repo.join("untracked"), "x").unwrap();
        let secret = env.dir.path().join("secret");
        fs::write(&secret, "s3cret").unwrap();
        set(
            env,
            &format!(
                "test \"$(cat result.txt)\" = 'from the agent' && test \"$(cat README)\" = x \
                 && test ! -e untracked && git log --oneline | grep -q init \
                 && test -z \"$GIT_DIR\" && ! cat {} && echo all fine",
                secret.display()
            ),
        );
    }) else {
        return;
    };
    let seen = run.ready();
    assert_eq!(seen.results.len(), 1, "{seen:?}");
    let r = &seen.results[0];
    let log = fs::read_to_string(&r.log_path).unwrap();
    assert_eq!(
        (r.state, r.exit_code),
        (CheckState::Passed, Some(0)),
        "{log}"
    );
    assert!(log.contains("all fine") && !log.contains("s3cret"), "{log}");
    assert!(seen.states.contains(&TaskState::Checking));
    assert_eq!(seen.overall, Some(Overall::Verified));
    common::git(&run.env.repo, &["restore", "README"]);
    run.land(&seen, false).unwrap();
    assert_eq!(run.head(), seen.commit);
}

#[test]
fn a_failing_check_shows_its_output_and_lands_only_anyway() {
    let Some(mut run) = Run::start(|env| set(env, "echo 'two tests broke' >&2; exit 7")) else {
        return;
    };
    let base = run.head();
    let seen = run.ready();
    let r = &seen.results[0];
    assert_eq!((r.state, r.exit_code), (CheckState::Failed, Some(7)));
    assert!(seen.notes.contains("two tests broke"), "{}", seen.notes);
    assert_eq!(seen.overall, Some(Overall::Failed));
    assert_eq!(run.land(&seen, false), Err("check_not_passed".into()));
    assert_eq!(run.head(), base);
    run.land(&seen, true).unwrap();
    assert_eq!(run.head(), seen.commit);
}

/// A check that can't start proves nothing, so it doesn't count as a pass.
#[test]
fn a_check_that_cant_run_doesnt_let_the_task_land() {
    let Some(mut run) = Run::start(|env| {
        set(env, "true");
        let missing = env.dir.path().join("missing");
        common::git(
            &env.repo,
            &["config", "igris.read", missing.to_str().unwrap()],
        );
    }) else {
        return;
    };
    let seen = run.ready();
    assert_eq!(seen.results[0].state, CheckState::CouldntRun);
    assert!(seen.notes.contains("missing"), "{}", seen.notes);
    assert_eq!(seen.overall, Some(Overall::Failed));
    assert_eq!(run.land(&seen, false), Err("check_not_passed".into()));
}

/// The commit is made by then: trouble with the check's own files doesn't lose it.
#[test]
fn a_check_without_a_log_still_leaves_the_commit_to_land() {
    let Some(mut run) = Run::start(|env| {
        set(env, "true");
        let data = env.dir.path().join("data/igris");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("checks"), "in the way").unwrap();
    }) else {
        return;
    };
    let seen = run.ready();
    assert!(seen.notes.contains("couldn't run"), "{}", seen.notes);
    assert_eq!(seen.overall, Some(Overall::Failed));
    assert_eq!(run.land(&seen, false), Err("check_not_passed".into()));
    // There is no result for a reply to pass on, and the log says so.
    let (task, text) = (seen.task.clone(), "fix it".into());
    run.send(ClientMsg::Message { task, text });
    let notes = run.ready().notes;
    assert!(notes.contains("wasn't told how your check"), "{notes}");
    run.land(&seen, true).unwrap();
}

/// A tool folder in the user's home is found on `PATH` and at the same place under `~`, and
/// stays read-only; the rest of that home stays hidden.
#[test]
fn a_check_uses_the_tool_folders_the_user_names() {
    let Some(mut run) = Run::start(|env| {
        let tools = env.dir.path().join("home/tools");
        fs::create_dir_all(tools.join("bin")).unwrap();
        fs::write(tools.join("data"), "shared").unwrap();
        fs::write(env.dir.path().join("home/private"), "x").unwrap();
        // srt opens this one for writing by itself when it can be read.
        let npm = env.dir.path().join("home/.npm/_logs");
        fs::create_dir_all(&npm).unwrap();
        let tool = tools.join("bin/mytool");
        fs::write(&tool, "#!/bin/sh\ncat ~/tools/data\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        set(
            env,
            &format!(
                "test \"$(mytool)\" = shared && ! (echo x > ~/tools/data) \
                 && test -d ~/.npm/_logs && ! touch ~/.npm/_logs/x && test ! -e {}/home/private",
                env.dir.path().display()
            ),
        );
        // One inside another, in either order, and one twice.
        for named in [
            tools.join("bin"),
            tools.clone(),
            tools.join("bin"),
            tools,
            npm,
        ] {
            common::git(
                &env.repo,
                &["config", "--add", "igris.read", named.to_str().unwrap()],
            );
        }
    }) else {
        return;
    };
    let seen = run.ready();
    let log = fs::read_to_string(&seen.results[0].log_path).unwrap();
    assert_eq!(seen.results[0].state, CheckState::Passed, "{log}");
    let data = run.env.dir.path().join("home/tools/data");
    assert_eq!(fs::read_to_string(data).unwrap(), "shared");
}

/// The work is committed by then, so stopping the check keeps the task: Ready, not checked.
#[test]
fn stopping_a_check_keeps_the_task_but_it_hasnt_passed() {
    let Some(mut run) = Run::start(|env| set(env, "echo so ' ' far; echo x > mark; sleep 300"))
    else {
        return;
    };
    let tree = checking(&mut run);
    let task = run.env.tasks()[0].0.clone();
    let started = Instant::now();
    run.send(ClientMsg::Stop { task });
    let seen = run.ready();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(seen.results[0].state, CheckState::CouldntRun);
    assert_eq!(seen.overall, Some(Overall::Failed));
    assert!(seen.notes.contains("so   far"), "{}", seen.notes);
    assert!(!tree.exists(), "the checkout was left behind");
    assert_eq!(run.land(&seen, false), Err("check_not_passed".into()));
}

/// A core that dies during a check leaves the finished work landable, and not as passed.
#[test]
fn a_core_killed_during_a_check_brings_the_task_back_unchecked() {
    let Some(mut run) =
        Run::start(|env| set(env, "echo started; sleep 1; echo x > mark; sleep 300"))
    else {
        return;
    };
    checking(&mut run);
    run.core.kill().unwrap();
    run.core.wait().unwrap();
    let (core, socket) = connect(&run.env);
    run.lines = BufReader::new(socket.try_clone().unwrap()).lines();
    (run.core, run.socket) = (core, socket);
    run.hello();
    // A new client gets the open card and the task's past notes in either order.
    let (mut card, mut notes) = (None, String::new());
    while card.is_none() || !notes.contains("Its output goes to") {
        match run.next() {
            CoreMsg::Card(c) => {
                if let CardKind::Land {
                    commit, overall, ..
                } = c.kind
                {
                    card = Some((c.task, commit, overall));
                }
            }
            CoreMsg::Event {
                event: TaskEvent::Note(n),
                ..
            } => notes.push_str(&n),
            _ => {}
        }
    }
    // The task's log still says where the output so far is.
    let logs = run.env.dir.path().join("data/igris/checks");
    let log = fs::read_dir(fs::read_dir(logs).unwrap().next().unwrap().unwrap().path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(notes.contains(log.to_str().unwrap()), "{notes}");
    assert_eq!(fs::read_to_string(log).unwrap(), "started\n");
    let (task, commit, overall) = card.unwrap();
    assert_eq!(overall, Overall::Failed);
    let seen = Seen {
        task,
        commit,
        ..Seen::default()
    };
    assert_eq!(run.land(&seen, false), Err("check_not_passed".into()));
    run.land(&seen, true).unwrap();
}

/// Each commit has its own check and its own log, which holds all of the output.
#[test]
fn a_replys_commit_is_checked_again_and_the_first_log_stays() {
    let command = "git log -1 --format=%B HEAD^2; seq 100000; exit 1";
    let Some(mut run) = Run::start(|env| set(env, command)) else {
        return;
    };
    let first = run.ready();
    let recording = RECORDING.replace("from the agent", "again");
    fs::write(run.env.dir.path().join("rec.jsonl"), recording).unwrap();
    run.send(ClientMsg::Message {
        task: first.task.clone(),
        text: "do it again".into(),
    });
    let second = run.ready();
    assert_ne!(first.commit, second.commit);
    for (seen, prompt) in [(&first, "write the result"), (&second, "do it again")] {
        assert_eq!(seen.results.len(), 1);
        let log = fs::read_to_string(&seen.results[0].log_path).unwrap();
        assert!(log.contains(prompt), "{}", &log[..200]);
        assert!(log.contains("\n1\n2\n3\n") && log.contains("\n99999\n100000\n"));
        assert!(seen.notes.contains("100000"));
    }
}

/// What lands is the merge. When the target has moved, Land checks the new merge first and
/// brings a new card: nothing lands on the old answer.
#[test]
fn a_moved_target_is_checked_again_before_it_lands() {
    let Some(mut run) = Run::start(|env| set(env, "true")) else {
        return;
    };
    let seen = run.ready();
    run.commit("other");
    let main = run.head();
    let again = run.land_moved(&seen, |_| ());
    assert_eq!(run.head(), main, "nothing lands without a new yes");
    assert_eq!(again.results.len(), 1);
    assert_eq!(again.overall, Some(Overall::Verified));
    run.land(&again, false).unwrap();
    assert_eq!(run.head(), again.commit);
}

/// Two changes that pass alone can break together.
#[test]
fn a_merge_that_fails_the_check_doesnt_land() {
    let command = "test ! -e other || { echo broken together; exit 1; }";
    let Some(mut run) = Run::start(|env| set(env, command)) else {
        return;
    };
    let seen = run.ready();
    assert_eq!(seen.overall, Some(Overall::Verified));
    run.commit("other");
    let again = run.land_moved(&seen, |_| ());
    assert_eq!(again.overall, Some(Overall::Failed));
    assert_eq!(run.land(&again, false), Err("check_not_passed".into()));
}

/// The target can move while the agent works too: the first check is already of the merge.
#[test]
fn a_target_that_moved_during_the_work_is_part_of_the_check() {
    let Some(mut run) = Run::start(|env| set(env, "ls")) else {
        return;
    };
    let seen = run.ready();
    run.commit("other");
    let recording = RECORDING.replace("from the agent", "again");
    fs::write(run.env.dir.path().join("rec.jsonl"), recording).unwrap();
    run.send(ClientMsg::Message {
        task: seen.task,
        text: "again".into(),
    });
    let again = run.ready();
    let log = fs::read_to_string(&again.results[0].log_path).unwrap();
    assert_eq!(log, "README\nother\nresult.txt\n");
    assert_eq!(again.overall, Some(Overall::Verified));
    run.land(&again, false).unwrap();
}

#[test]
fn a_second_check_can_be_stopped_and_the_task_stays() {
    let command = "test ! -e other || { echo x > mark; sleep 300; }";
    let Some(mut run) = Run::start(|env| set(env, command)) else {
        return;
    };
    let seen = run.ready();
    run.commit("other");
    let again = run.land_moved(&seen, |run| {
        checking(run);
        let task = run.env.tasks()[0].0.clone();
        run.send(ClientMsg::Stop { task });
    });
    assert_eq!(again.results[0].state, CheckState::CouldntRun);
    assert_eq!(again.overall, Some(Overall::Failed));
    run.land(&again, true).unwrap();
}

/// No agent runs while a moved target is checked, so new tasks don't wait for it.
#[test]
fn a_second_check_doesnt_hold_up_other_tasks() {
    let command = "test ! -e other || { echo x > mark; sleep 300; }";
    let Some(mut run) = Run::start(|env| set(env, command)) else {
        return;
    };
    let seen = run.ready();
    run.commit("other");
    run.send(ClientMsg::Land {
        task: seen.task.clone(),
        commit: seen.commit.clone(),
        anyway: false,
    });
    checking(&mut run);
    // As many as may run at once, in a repo with no check.
    let repo = run.env.dir.path().join("elsewhere");
    let from = run.env.repo.to_str().unwrap();
    common::git(
        run.env.dir.path(),
        &["clone", "-q", from, repo.to_str().unwrap()],
    );
    let slow = format!("{{\"sleep_ms\":300000}}\n{RECORDING}");
    fs::write(run.env.dir.path().join("rec.jsonl"), slow).unwrap();
    for text in ["one", "two"] {
        run.send(ClientMsg::StartTask {
            repo: repo.clone(),
            text: text.into(),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            model: None,
        });
    }
    let started = Instant::now();
    loop {
        let states: Vec<String> = run.env.tasks().into_iter().map(|t| t.1).collect();
        if states.iter().filter(|s| *s == "running").count() == 2 {
            break;
        }
        let late = started.elapsed() > Duration::from_secs(20);
        assert!(!late, "a task still waits: {states:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waits until the check's command runs; the checkout it runs in.
fn checking(run: &mut Run) -> std::path::PathBuf {
    let tasks = run.env.dir.path().join("data/igris/tasks");
    let started = Instant::now();
    loop {
        let trees = fs::read_dir(&tasks)
            .into_iter()
            .flatten()
            .map(|t| t.unwrap().path().join("check/checkout"));
        if let Some(tree) = trees.into_iter().find(|t| t.join("mark").exists()) {
            return tree;
        }
        assert!(started.elapsed() < Duration::from_secs(40), "no check ran");
        std::thread::sleep(Duration::from_millis(50));
    }
}
