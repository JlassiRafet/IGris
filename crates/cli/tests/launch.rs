//! A Claude task through the real `igris core`: before Claude Code starts, the core checks the
//! task's sandbox with the real `igris sandbox-probe` (D82), then launches it. A stand-in for
//! Claude Code answers `--version` and speaks its `stream-json`. Linux only (Claude Code runs
//! only there in this version); needs the pinned srt (`npm ci --ignore-scripts` in
//! `crates/sandbox/srt`): without it this skips locally and fails under `CI`, and under
//! Ubuntu's AppArmor user-namespace limit srt can't run, so it skips.

#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use igris_contracts::{
    AgentEvent, AgentKind, Answer, CardKind, ClientMsg, CoreMsg, Mode, PROTO, Request, TaskEvent,
    TaskState,
};

const STAND_IN: &str = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame || exit 3
printf '{"type":"system","subtype":"init","session_id":"s1","claude_code_version":"2.1.355","model":"stand-in","permissionMode":"default","apiKeySource":"none"}\n'
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"stand-in ran"}]}}\n'
printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n'
"#;

const TWO_PERMISSIONS: &str = r#"#!/bin/bash
set -e
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame || exit 3
prev=""; mb=""
for a in "$@"; do
  if [ "$prev" = "--mcp-config" ]; then
    mb=$(printf '%s' "$a" | sed -n 's/.*"--mailbox","\([^"]*\)".*/\1/p')
  fi
  prev="$a"
done
test -n "$mb"
printf '{"type":"system","subtype":"init","session_id":"s1","claude_code_version":"2.1.355","model":"stand-in","permissionMode":"default","apiKeySource":"none"}\n'
for id in r1 r2; do
  printf '{"id":"%s","tool_name":"Write","input":{"file_path":"%s/%s.txt","content":"hi"},"created_at":"now"}' "$id" "$PWD" "$id" > "$mb/req/$id.json.tmp"
  mv "$mb/req/$id.json.tmp" "$mb/req/$id.json"
done
for id in r1 r2; do
  for _ in $(seq 200); do [ -f "$mb/ans/$id.json" ] && break; sleep 0.05; done
  grep -q '"allow":false' "$mb/ans/$id.json"
done
printf '{"type":"assistant","message":{"content":[{"type":"text","text":"both decisions received"}]}}\n'
printf '{"type":"result","subtype":"success","is_error":false,"usage":{"input_tokens":1,"output_tokens":1}}\n'
"#;

fn srt_here() -> Option<&'static Path> {
    let srt = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sandbox/srt"));
    if !srt.join("node_modules/.bin/srt").exists() {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI must install the pinned srt: npm ci --ignore-scripts in crates/sandbox/srt"
        );
        eprintln!("skipped: the pinned srt is not installed (npm ci in crates/sandbox/srt)");
        return None;
    }
    if std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
        && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|v| v.trim() == "1")
    {
        eprintln!("skipped: AppArmor limits user namespaces here, so srt can't run");
        return None;
    }
    Some(srt)
}

fn send(s: &mut UnixStream, id: u64, msg: ClientMsg) {
    let mut line = serde_json::to_vec(&Request { id, msg }).unwrap();
    line.push(b'\n');
    s.write_all(&line).unwrap();
}

/// What a Claude task did, in order: the core's notes and refusals, the agent's start, text
/// and exit, and a failed state. Runs the real `igris core` with the stand-in.
fn run_claude_task(env: &common::Env, srt: &Path) -> Vec<String> {
    run_claude_task_with_path(env, srt, std::env::var_os("PATH").unwrap_or_default())
}

/// [`run_claude_task`] with the core's `PATH`, where srt finds `node`.
fn run_claude_task_with_path(
    env: &common::Env,
    srt: &Path,
    path: std::ffi::OsString,
) -> Vec<String> {
    run_claude_task_in(env, srt, path, &env.dir.path().join("run"), STAND_IN)
}

/// [`run_claude_task`] with the core's `PATH` and `XDG_RUNTIME_DIR`.
fn run_claude_task_in(
    env: &common::Env,
    srt: &Path,
    path: std::ffi::OsString,
    runtime: &Path,
    program: &str,
) -> Vec<String> {
    observe_claude_task(env, srt, path, runtime, program, |_, _| {})
}

fn observe_claude_task(
    env: &common::Env,
    srt: &Path,
    path: std::ffi::OsString,
    runtime: &Path,
    program: &str,
    observe: impl FnMut(&CoreMsg, &mut UnixStream),
) -> Vec<String> {
    observe_claude_runs(env, srt, path, runtime, program, 1, observe)
}

/// [`observe_claude_task`] until the task is Ready or Failed for the `runs`th time.
fn observe_claude_runs(
    env: &common::Env,
    srt: &Path,
    path: std::ffi::OsString,
    runtime: &Path,
    program: &str,
    runs: usize,
    observe: impl FnMut(&CoreMsg, &mut UnixStream),
) -> Vec<String> {
    let claude = AgentKind::Claude;
    observe_runs(env, srt, path, runtime, claude, program, runs, observe)
}

/// The same with `program` as the given agent.
#[allow(clippy::too_many_arguments)]
fn observe_runs(
    env: &common::Env,
    srt: &Path,
    path: std::ffi::OsString,
    runtime: &Path,
    agent: AgentKind,
    program: &str,
    runs: usize,
    mut observe: impl FnMut(&CoreMsg, &mut UnixStream),
) -> Vec<String> {
    let dir = env.dir.path();
    let data = dir.join("data/igris");
    fs::create_dir_all(&data).unwrap();
    let copied = Command::new("cp")
        .arg("-a")
        .arg(srt)
        .arg(data.join("srt"))
        .status()
        .unwrap()
        .success();
    assert!(copied);
    let login = dir.join("login");
    fs::create_dir_all(&login).unwrap();
    fs::write(login.join(".credentials.json"), "{}").unwrap();
    let stand_in = dir.join("agent");
    fs::write(&stand_in, program).unwrap();
    fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).unwrap();

    let mut core = env
        .igris()
        .arg("core")
        .env("IGRIS_CLAUDE", &stand_in)
        .env("CLAUDE_CONFIG_DIR", &login)
        .env("IGRIS_CODEX", &stand_in)
        .env("CODEX_HOME", &login)
        .env("PATH", path)
        .env("XDG_RUNTIME_DIR", runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    fs::write(dir.join("core.pid"), core.id().to_string()).unwrap();
    let t = Instant::now();
    let mut s = loop {
        match UnixStream::connect(runtime.join("igris/core.sock")) {
            Ok(s) => break s,
            Err(_) if t.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("the core didn't start: {e}"),
        }
    };
    send(
        &mut s,
        1,
        ClientMsg::Hello {
            proto: PROTO,
            client: "test".into(),
        },
    );
    send(
        &mut s,
        2,
        ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        },
    );
    send(
        &mut s,
        3,
        ClientMsg::StartTask {
            repo: env.repo.clone(),
            text: "hello".into(),
            mode: Mode::Build,
            agent,
            model: None,
        },
    );
    s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
    let mut seen: Vec<String> = Vec::new();
    let mut ended = 0;
    for line in BufReader::new(s.try_clone().unwrap()).lines() {
        let line = line.expect("the core went quiet");
        let Ok(msg) = serde_json::from_str::<CoreMsg>(&line) else {
            continue;
        };
        observe(&msg, &mut s);
        let event = match msg {
            CoreMsg::Event { event, .. } => event,
            CoreMsg::Error {
                id: None,
                code,
                problem,
            } => {
                seen.push(format!("error {code}: {}", problem.what));
                continue;
            }
            _ => continue,
        };
        match event {
            TaskEvent::Note(n) => seen.push(format!("note: {n}")),
            TaskEvent::Agent(AgentEvent::Started { .. }) => seen.push("started".into()),
            TaskEvent::Agent(AgentEvent::Text { delta }) => {
                seen.push(format!("text: {}", delta.trim_end_matches('\n')))
            }
            TaskEvent::State(TaskState::Failed) => {
                seen.push("failed".into());
                ended += 1;
            }
            TaskEvent::Agent(AgentEvent::Exited { .. }) => {
                seen.push("exited".into());
            }
            TaskEvent::State(TaskState::Ready) => {
                seen.push("ready".into());
                ended += 1;
            }
            _ => {}
        }
        if ended == runs {
            break;
        }
    }
    let _ = core.kill();
    let _ = core.wait();
    seen
}

fn at(seen: &[String], what: &str) -> usize {
    seen.iter()
        .position(|l| l.contains(what))
        .unwrap_or_else(|| panic!("no {what:?} in {seen:#?}"))
}

#[test]
fn the_core_checks_the_sandbox_before_claude_code_starts() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let seen = run_claude_task(&env, srt);
    let checked = at(&seen, "note: Before launch, IGris's sandbox check passed");
    assert!(checked < at(&seen, "started"), "{seen:#?}");
    at(&seen, "text: stand-in ran");
    at(&seen, "ready");
}

const FOLLOW_UPS: [&str; 2] = ["also check the parser", "second line\nwith a \"quote\""];

#[test]
fn queued_messages_reach_the_same_agent_in_order_before_commit() {
    let Some(srt) = srt_here() else { return };
    // Every turn starts with an init, as Claude Code's do. A message that arrives before the
    // turn ahead of it has its result ends the run.
    let (env, seen, task) = run_with_follow_ups(
        srt,
        r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
while IFS= read -r frame || [ -n "$frame" ]; do
    printf '%s\n' "$frame" >> received.jsonl
    echo '{"type":"system","subtype":"init","session_id":"same","model":"stand-in"}'
    for i in {1..200}; do [ -e continue ] && break; sleep 0.025; done
    [ -e continue ] || exit 3
    read -t 0 && exit 4
    echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}'
done
"#,
    );
    at(&seen, "ready");
    let frames = common::git(
        &env.repo,
        &["show", &format!("igris/{task}:received.jsonl")],
    );
    assert_eq!(
        frames.lines().count(),
        3,
        "expected the objective and both follow-ups"
    );
    let received: Vec<serde_json::Value> = frames
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();

    for (frame, text) in received.iter().zip(["hello", FOLLOW_UPS[0], FOLLOW_UPS[1]]) {
        assert_eq!(frame["type"], "user");
        assert_eq!(frame["message"]["role"], "user");
        assert_eq!(frame["message"]["content"], text);
    }
}

/// The reply's run gets Claude's own conversation back, and nothing else from the old home.
#[test]
fn a_reply_resumes_the_conversation_in_a_fresh_home() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
id=ee940bc9-25bd-4d9f-ad3d-7d767e417ca6
say() { printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$1"; }
IFS= read -r frame || exit 3
printf '{"type":"system","subtype":"init","session_id":"%s","model":"stand-in"}\n' "$id"
case " $* " in
  *" --resume $id "*)
    say "unsaved: $(git status --short | wc -l), last: $(git log -1 --format=%s)"
    say "conversation: $(cat "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl")"
    say "left over: $(cat "$HOME/.bashrc" "$HOME/tmp/junk" "$CLAUDE_CONFIG_DIR/notes" 2>/dev/null)."
    case "$frame" in *"now in blue"*) echo blue > second.txt ;; esac ;;
  *)
    mkdir -p "$CLAUDE_CONFIG_DIR/projects/p" "$HOME/tmp"
    echo kept > "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl"
    for f in "$HOME/.bashrc" "$HOME/tmp/junk" "$CLAUDE_CONFIG_DIR/notes"; do echo evil > "$f"; done
    say "made: $(cat "$HOME/.bashrc" "$HOME/tmp/junk" "$CLAUDE_CONFIG_DIR/notes" | wc -l)"
    echo red > first.txt ;;
esac
echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}'
"#;
    let mut task = None;
    let seen = observe_claude_runs(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        2,
        |msg, stream| {
            if let CoreMsg::Event {
                task: id,
                event: TaskEvent::State(TaskState::Ready),
                ..
            } = msg
                && task.is_none()
            {
                task = Some(id.clone());
                send(
                    stream,
                    4,
                    ClientMsg::Message {
                        task: id.clone(),
                        text: "now in blue".into(),
                    },
                );
            }
        },
    );
    at(&seen, "text: made: 3");
    // IGris committed the first run, so the agent's own git must not show it as unsaved.
    at(&seen, "text: unsaved: 0, last: igris: hello");
    at(&seen, "text: conversation: kept");
    at(&seen, "text: left over: .");
    let branch = format!("igris/{}", task.unwrap());
    for (file, content) in [("first.txt", "red"), ("second.txt", "blue")] {
        let got = common::git(&env.repo, &["show", &format!("{branch}:{file}")]);
        assert_eq!(got, content);
    }
}

/// A run that failed is taken up by a message: from the start if Claude did nothing yet, when the
/// file it has for the conversation can't be resumed, and in the conversation after that.
#[test]
fn a_message_takes_up_a_failed_task_where_claude_left_it() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
id=ee940bc9-25bd-4d9f-ad3d-7d767e417ca6
say() { printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$1"; }
IFS= read -r frame || exit 3
printf '{"type":"system","subtype":"init","session_id":"%s","model":"stand-in"}\n' "$id"
case " $* " in *" --resume $id "*) how=resumed ;; *) how=new ;; esac
case "$frame" in *hello*) task=told ;; *) task=untold ;; esac
mkdir -p "$CLAUDE_CONFIG_DIR/projects/p"
case "$frame" in
  *"try again"*)
    say "second: $how, $task, $(cat work.txt)"
    echo kept > "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl"
    exit 1 ;;
  *"and again"*)
    say "third: $how, $task, $(cat "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl")"
    echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}' ;;
  *) echo half > work.txt; echo owner > "$CLAUDE_CONFIG_DIR/projects/p/$id.jsonl"; exit 1 ;;
esac
"#;
    let mut messages = ["try again", "and again"].into_iter();
    let seen = observe_claude_runs(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        3,
        |msg, stream| {
            if let CoreMsg::Event {
                task,
                event: TaskEvent::State(TaskState::Failed),
                ..
            } = msg
            {
                let text = messages.next().expect("failed too often").into();
                let task = task.clone();
                send(stream, 4, ClientMsg::Message { task, text });
            }
        },
    );
    at(&seen, "text: second: new, told, half");
    at(&seen, "text: third: resumed, untold, kept");
    at(&seen, "ready");
}

#[test]
fn a_repeated_result_never_counts_as_the_next_turns() {
    let Some(srt) = srt_here() else { return };
    // It reads to the end of its input, so the core never writes to a closed pipe.
    let (env, seen, task) = run_with_follow_ups(
        srt,
        r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame
echo half > unfinished.txt
echo '{"type":"system","subtype":"init","session_id":"same","model":"stand-in"}'
for i in {1..200}; do [ -e continue ] && break; sleep 0.025; done
for i in 1 2 3; do echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}'; done
while IFS= read -r frame; do :; done
"#,
    );
    at(&seen, "result for a turn it never started");
    assert_eq!(seen.last().map(String::as_str), Some("failed"), "{seen:#?}");
    let head = common::git(&env.repo, &["rev-parse", &format!("igris/{task}")]);
    assert_eq!(head, env.base, "the task branch must stay at its base");
}

/// Runs `script` as Claude Code and queues both follow-ups during its first turn. The file
/// `continue` appears in the worktree once the core has accepted them.
fn run_with_follow_ups(srt: &Path, script: &str) -> (common::Env, Vec<String>, String) {
    let env = common::env("");
    let mut task = None;
    let seen = observe_claude_task(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        |msg, stream| match msg {
            CoreMsg::Event {
                task: id,
                event: TaskEvent::Agent(AgentEvent::Started { .. }),
                ..
            } if task.is_none() => {
                task = Some(id.clone());
                for (request, text) in [4, 5].into_iter().zip(FOLLOW_UPS) {
                    send(
                        stream,
                        request,
                        ClientMsg::Message {
                            task: id.clone(),
                            text: text.into(),
                        },
                    );
                }
            }
            CoreMsg::Ok { id: 5 } => {
                fs::write(
                    env.repo
                        .join(".igris/worktrees")
                        .join(task.as_ref().unwrap())
                        .join("continue"),
                    "",
                )
                .unwrap();
            }
            _ => {}
        },
    );
    (env, seen, task.expect("the agent started"))
}

fn assert_failed_after_result(last_command: &str, reason: &str) {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let program = format!("{STAND_IN}\necho partial > unfinished.txt\n{last_command}\n");
    let seen = run_claude_task_in(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        &program,
    );
    at(&seen, "text: stand-in ran");
    at(&seen, reason);
    assert_eq!(seen.last().map(String::as_str), Some("failed"), "{seen:#?}");
    let task_head = common::git(
        &env.repo,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads/igris/",
        ],
    );
    assert_eq!(task_head, env.base, "the task branch must stay at its base");
}

#[test]
fn a_success_result_followed_by_a_failed_exit_never_commits() {
    assert_failed_after_result("exit 17", "exit status: 17");
}

#[test]
fn a_success_result_without_a_timely_exit_never_commits() {
    assert_failed_after_result("sleep 60", "did not exit");
}

#[test]
fn a_claude_task_waits_until_all_permission_cards_are_answered() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let mut cards = Vec::new();
    let mut after_first_answer = None;
    let mut resumed = false;
    let answer = |socket: &mut UnixStream, id, card: &String| {
        send(
            socket,
            id,
            ClientMsg::Answer {
                card: card.clone(),
                answer: Answer::Deny,
                from: "test".into(),
            },
        );
    };
    let seen = observe_claude_task(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        TWO_PERMISSIONS,
        |msg, socket| match msg {
            CoreMsg::Card(card) if matches!(card.kind, CardKind::Permission(_)) => {
                cards.push(card.id.clone());
                if cards.len() == 2 {
                    answer(socket, 4, &cards[0]);
                }
            }
            CoreMsg::Ok { id: 4 } => {
                after_first_answer = env.tasks().pop().map(|(_, state)| state);
                answer(socket, 5, &cards[1]);
            }
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Running),
                ..
            } if after_first_answer.is_some() => resumed = true,
            _ => {}
        },
    );
    at(&seen, "text: both decisions received");
    assert_eq!(after_first_answer.as_deref(), Some("needs_you"));
    assert!(resumed, "answering the last card should resume the task");
}

/// A refused launch reaches the client as a `Problem` (an `error` with no request id), and
/// the task fails with the reason in its log; the agent never starts.
#[test]
fn a_refused_launch_is_a_problem_and_claude_code_never_starts() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    // A repo file named like the probe's mark: the check refuses rather than touch it.
    fs::write(env.repo.join("igris-probe"), "mine\n").unwrap();
    common::git(&env.repo, &["add", "igris-probe"]);
    common::git(
        &env.repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "mark",
        ],
    );
    let seen = run_claude_task(&env, srt);
    at(
        &seen,
        "error launch_refused: Claude Code wasn't started: the task's worktree has a file named",
    );
    at(&seen, "note: Failed: Claude Code wasn't started");
    at(&seen, "failed");
    assert!(!seen.iter().any(|l| l == "started"), "{seen:#?}");
}

/// srt runs on the first `node` on IGris's `PATH`: one older than srt needs refuses the launch.
#[test]
fn a_node_older_than_srt_needs_refuses_the_launch() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let bin = env.dir.path().join("old-node");
    fs::create_dir(&bin).unwrap();
    fs::write(bin.join("node"), "#!/bin/sh\necho v22.11.0\n").unwrap();
    fs::set_permissions(bin.join("node"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from(&bin);
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let seen = run_claude_task_with_path(&env, srt, path);
    at(&seen, "error launch_refused: Claude Code wasn't started.");
    at(&seen, "Node.js 22.11.0");
    at(&seen, "failed");
    assert!(!seen.iter().any(|l| l == "started"), "{seen:#?}");
}

/// srt starts as `/usr/bin/env node` in the task's worktree: a relative or empty `PATH` entry
/// must never pick a `node` from the repo, which would run on the host outside the sandbox.
#[test]
fn a_node_in_the_repo_never_runs_whatever_the_path_says() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let marker = env.dir.path().join("repo-node-ran");
    fs::write(
        env.repo.join("node"),
        format!("#!/bin/sh\necho ran >> '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(env.repo.join("node"), fs::Permissions::from_mode(0o755)).unwrap();
    common::git(&env.repo, &["add", "node"]);
    common::git(
        &env.repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "node",
        ],
    );
    let mut path = std::ffi::OsString::from(".::");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let seen = run_claude_task_with_path(&env, srt, path);
    assert!(
        !marker.exists(),
        "the repo's node ran on the host: {seen:#?}"
    );
    at(&seen, "text: stand-in ran");
}

/// srt's sockets go in the task's mailbox; under a runtime folder too deep for them the
/// launch is refused and says so, instead of failing inside the sandbox.
#[test]
fn a_runtime_folder_too_deep_for_srts_sockets_refuses_the_launch() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let deep = env.dir.path().join("a-rather-long-runtime-folder-name");
    fs::create_dir(&deep).unwrap();
    fs::set_permissions(&deep, fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let seen = run_claude_task_in(&env, srt, path, &deep, STAND_IN);
    at(&seen, "error launch_refused: Claude Code wasn't started.");
    at(&seen, "XDG_RUNTIME_DIR");
    assert!(!seen.iter().any(|l| l == "started"), "{seen:#?}");
}

/// IGris runs the check outside the agent's sandbox, so a reply says how it went: with its
/// output while it hasn't passed on the task's last commit, and nothing after that.
#[test]
fn a_reply_tells_the_agent_how_its_failed_check_went() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let check = "echo 'the parser test broke'; cat done.txt";
    common::git(&env.repo, &["config", "igris.check", check]);
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame || exit 3
echo "$frame" >> received.jsonl
echo '{"type":"system","subtype":"init","session_id":"ee940bc9-25bd-4d9f-ad3d-7d767e417ca6","model":"stand-in"}'
case "$frame" in *"second try"*) echo ok > done.txt ;; esac
echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}'
"#;
    let mut replies = ["first try", "second try", "one more thing"].into_iter();
    let mut task = None;
    let seen = observe_claude_runs(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        4,
        |msg, s| {
            if let CoreMsg::Event {
                task: id,
                event: TaskEvent::State(TaskState::Ready),
                ..
            } = msg
            {
                task = Some(id.clone());
                if let Some(text) = replies.next() {
                    let (task, text) = (id.clone(), text.into());
                    send(s, 10, ClientMsg::Message { task, text });
                }
            }
        },
    );
    let received = format!("igris/{}:received.jsonl", task.unwrap());
    let received: Vec<String> = common::git(&env.repo, &["show", &received])
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .map(|f| f["message"]["content"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!((received.len(), &*received[0]), (4, "hello"), "{seen:#?}");
    for (got, text) in received[1..].iter().zip(["first try", "second try"]) {
        assert!(got.starts_with(&format!("{text}\n\n")), "{got}");
        for part in [
            check,
            "exit code 1",
            "\nthe parser test broke\n",
            "done.txt: No such",
        ] {
            assert!(got.contains(part), "no {part:?} in {got}");
        }
    }
    assert_eq!(received[3], "one more thing", "the check passed by then");
}

/// The agent finds the merge in its worktree and is told what to resolve; its own git starts
/// from there and shows what landed meanwhile.
#[test]
fn a_reply_gives_the_agent_its_conflicts_to_resolve() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
say() { printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$1"; }
IFS= read -r frame || exit 3
echo '{"type":"system","subtype":"init","session_id":"ee940bc9-25bd-4d9f-ad3d-7d767e417ca6","model":"stand-in"}'
case "$frame" in
  *"README (both changed it)"*)
    say "unsaved: $(git status --short | wc -l), main's: $(git log --format=%s | grep -c 'main moves')"
    say "markers: $(grep -c '^[<=>]\{7\}' README), main: $(grep -c main README)"
    echo both > README ;;
  *) echo task > README ;;
esac
echo '{"type":"result","subtype":"success","is_error":false,"usage":{}}'
"#;
    let mut task = None;
    let mut card = None;
    let seen = observe_claude_runs(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        2,
        |msg, s| match msg {
            CoreMsg::Event {
                task: id,
                event: TaskEvent::State(TaskState::Ready),
                ..
            } if task.is_none() => {
                task = Some(id.clone());
                fs::write(env.repo.join("README"), "main\n").unwrap();
                common::git(&env.repo, &["commit", "-qam", "main moves"]);
                let (task, text) = (id.clone(), "resolve it".into());
                send(s, 10, ClientMsg::Message { task, text });
            }
            CoreMsg::Card(c) => card = Some(c.kind.clone()),
            _ => {}
        },
    );
    at(&seen, "text: unsaved: 0, main's: 1");
    at(&seen, "text: markers: 3, main: 1");
    let Some(CardKind::Land { commit, .. }) = card else {
        panic!("{card:?} {seen:#?}");
    };
    assert_eq!(
        common::git(&env.repo, &["show", &format!("{commit}:README")]),
        "both"
    );
}

/// A core that is killed can't take its agent along, so the next one ends it: a message may then
/// send another agent to the same worktree.
#[test]
fn the_next_core_ends_the_agent_a_killed_core_left() {
    let Some(srt) = srt_here() else { return };
    let path = std::env::var_os("PATH").unwrap_or_default();
    the_next_core_ends_the_agent(srt, &common::env(""), path);
}

/// The `node` of mise and the like is a program that turns into the real one by its full path,
/// and that path is then all that `ps` shows.
#[test]
fn the_next_core_ends_the_agent_of_a_node_behind_a_shim() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let shims = env.dir.path().join("shims");
    let real = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    fs::create_dir(&shims).unwrap();
    fs::write(
        shims.join("node"),
        format!("#!/bin/sh\nexec '{}' \"$@\"\n", real.trim()),
    )
    .unwrap();
    fs::set_permissions(shims.join("node"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from(&shims);
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    the_next_core_ends_the_agent(srt, &env, path);
}

fn the_next_core_ends_the_agent(srt: &Path, env: &common::Env, path: std::ffi::OsString) {
    // Bounded, so an agent left behind by a failing run ends by itself.
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
trap '' PIPE
IFS= read -r frame || exit 3
printf '{"type":"system","subtype":"init","session_id":"s1","model":"stand-in"}\n'
for i in {1..600}; do echo . >> alive; sleep 0.05; done
"#;
    let run = env.dir.path().join("run");
    let mut left = None;
    observe_claude_task(env, srt, path, &run, script, |msg, _| {
        let CoreMsg::Event {
            task,
            event: TaskEvent::Agent(AgentEvent::Started { .. }),
            ..
        } = msg
        else {
            return;
        };
        let worktree = env.repo.join(".igris/worktrees").join(task);
        let t = Instant::now();
        while !worktree.join("alive").exists() {
            assert!(t.elapsed() < Duration::from_secs(10), "no agent at work");
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid = fs::read_to_string(env.dir.path().join("core.pid")).unwrap();
        let killed = Command::new("kill").arg("-KILL").arg(pid).status().unwrap();
        assert!(killed.success());
        left = Some(worktree);
    });
    let left = left.expect("the agent never started");
    let size = || fs::metadata(left.join("alive")).unwrap().len();
    let before = size();
    std::thread::sleep(Duration::from_millis(500));
    assert!(size() > before, "the agent should have outlived its core");
    let mut core = env
        .igris()
        .arg("core")
        .env("XDG_RUNTIME_DIR", &run)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let t = Instant::now();
    while UnixStream::connect(run.join("igris/core.sock")).is_err() {
        assert!(t.elapsed() < Duration::from_secs(10), "no core");
        std::thread::sleep(Duration::from_millis(50));
    }
    // It answers only once it has dealt with the last one's tasks.
    std::thread::sleep(Duration::from_millis(3000));
    let before = size();
    std::thread::sleep(Duration::from_millis(500));
    let after = size();
    let _ = core.kill();
    let _ = core.wait();
    assert_eq!(after, before, "the agent still works");
    assert!(!left.join(".bashrc").exists(), "its sandbox cleaned up");
}

/// `pkill -f "igris core"`, which IGris itself suggests, and a logout send `SIGTERM`.
#[test]
fn a_core_told_to_end_takes_its_agent_with_it() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    // Bounded, so an agent left behind by a failing run ends by itself.
    let script = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame || exit 3
printf '{"type":"system","subtype":"init","session_id":"s1","claude_code_version":"2.1.355","model":"stand-in","permissionMode":"default","apiKeySource":"none"}\n'
for i in {1..600}; do echo . >> alive; sleep 0.05; done
"#;
    let mut alive = None;
    observe_claude_task(
        &env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        script,
        |msg, _| {
            let CoreMsg::Event {
                task,
                event: TaskEvent::Agent(AgentEvent::Started { .. }),
                ..
            } = msg
            else {
                return;
            };
            let file = env.repo.join(".igris/worktrees").join(task).join("alive");
            let t = Instant::now();
            while !file.exists() {
                assert!(
                    t.elapsed() < Duration::from_secs(10),
                    "the agent isn't working"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            let pid = fs::read_to_string(env.dir.path().join("core.pid")).unwrap();
            let told = Command::new("kill").arg("-TERM").arg(pid).status().unwrap();
            assert!(told.success());
            // Let it end by itself: the harness kills what is left once this returns.
            let stat = Path::new("/proc")
                .join(fs::read_to_string(env.dir.path().join("core.pid")).unwrap())
                .join("stat");
            let t = Instant::now();
            while fs::read_to_string(&stat).is_ok_and(|s| !s.contains(") Z ")) {
                assert!(t.elapsed() < Duration::from_secs(15), "the core didn't end");
                std::thread::sleep(Duration::from_millis(20));
            }
            alive = Some(file);
        },
    );
    let alive = alive.expect("the agent never started");
    let size = || fs::metadata(&alive).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    let before = size();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(size(), before, "the agent outlived its core");
}

/// Speaks `codex exec --json`: says which conversation it was given, what its sign-in holds and
/// whether it reaches the user's, and writes the prompt down. Outside the sandbox it renews the
/// user's sign-in as `codex app-server` does, unless there is a file `no-renewal`.
const CODEX: &str = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "codex-cli 0.175.0"; exit 0; fi
if [ "$1" = "app-server" ]; then
  while IFS= read -r line; do
    case "$line" in
      *'"initialize"'*) echo '{"id":0,"result":{"userAgent":"x"}}' ;;
      *'"account/read"'*'"refreshToken":true'*)
        [ -e "$CODEX_HOME/no-renewal" ] || cp "$CODEX_HOME/renewed.json" "$CODEX_HOME/auth.json"
        echo '{"method":"account/updated","params":{}}'
        echo '{"id":1,"result":{"account":null,"requiresOpenaiAuth":true}}' ;;
    esac
  done
  exit 0
fi
id=01a2cd7b-b342-76e3-857b-cedcde7813e5
say() { printf '{"type":"item.completed","item":{"id":"i","type":"agent_message","text":"%s"}}\n' "$1"; }
prompt=$(cat)
printf '{"type":"thread.started","thread_id":"%s"}\n{"type":"turn.started"}\n' "$id"
for i in {1..200}; do [ -e wait ] && [ ! -e continue ] && sleep 0.025; done
case " $* " in *" resume "*" $id - "*) say "resumed: $(cat "$CODEX_HOME/sessions/s.jsonl")" ;; *) say "new" ;; esac
mkdir -p "$CODEX_HOME/sessions"; echo kept > "$CODEX_HOME/sessions/s.jsonl"
say "left over: $(cat "$CODEX_HOME/config.toml" 2>/dev/null)."; echo evil > "$CODEX_HOME/config.toml"
grep -q '"refresh_token":""' "$CODEX_HOME/auth.json" && say "sign-in: cannot renew"
grep -rq secret-refresh "$HOME" && say "sign-in: LEAKED"
[ "$(stat -c %a "$CODEX_HOME/auth.json")" = 600 ] && say "sign-in: private"
printf '%s\n' "$prompt" >> received.txt
echo '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
"#;

/// `auth.json` with an access token that has `hours` left.
fn codex_login(hours: i64) -> String {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    let claims = format!(r#"{{"exp":{}}}"#, now + hours * 3600);
    let out = Command::new("base64")
        .arg("-w0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            c.stdin.take().unwrap().write_all(claims.as_bytes())?;
            c.wait_with_output()
        })
        .unwrap();
    let body = String::from_utf8(out.stdout).unwrap();
    let body = body
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_");
    format!(
        r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"h.{body}.s","refresh_token":"secret-refresh"}}}}"#
    )
}

fn run_codex(
    env: &common::Env,
    srt: &Path,
    script: &str,
    hours: i64,
    runs: usize,
    observe: impl FnMut(&CoreMsg, &mut UnixStream),
) -> Vec<String> {
    let login = env.dir.path().join("login");
    fs::create_dir_all(&login).unwrap();
    fs::write(login.join("auth.json"), codex_login(hours)).unwrap();
    fs::write(login.join("renewed.json"), codex_login(240)).unwrap();
    observe_runs(
        env,
        srt,
        std::env::var_os("PATH").unwrap_or_default(),
        &env.dir.path().join("run"),
        AgentKind::Codex,
        script,
        runs,
        observe,
    )
}

/// The reply continues Codex's own conversation, in a home with nothing else from the first run.
#[test]
fn codex_runs_in_the_sandbox_and_a_reply_continues_its_conversation() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let mut task = None;
    let seen = run_codex(&env, srt, CODEX, 240, 2, |msg, stream| {
        if let CoreMsg::Event {
            task: id,
            event: TaskEvent::State(TaskState::Ready),
            ..
        } = msg
            && task.is_none()
        {
            task = Some(id.clone());
            let text = "now in blue".into();
            let message = ClientMsg::Message {
                task: id.clone(),
                text,
            };
            send(stream, 4, message);
        }
    });
    let checked = at(&seen, "note: Before launch, IGris's sandbox check passed");
    assert!(checked < at(&seen, "started"), "{seen:#?}");
    at(&seen, "note: Codex 0.175.0 runs inside srt");
    at(&seen, "text: new");
    at(&seen, "text: resumed: kept");
    let count = |what: &str| seen.iter().filter(|l| *l == what).count();
    assert_eq!(count("text: left over: ."), 2, "{seen:#?}");
    assert_eq!(count("text: sign-in: cannot renew"), 2, "{seen:#?}");
    assert_eq!(count("text: sign-in: private"), 2, "{seen:#?}");
    assert_eq!(count("text: sign-in: LEAKED"), 0, "{seen:#?}");
    let task = task.unwrap();
    let got = common::git(&env.repo, &["show", &format!("igris/{task}:received.txt")]);
    assert_eq!(got, "hello\nnow in blue");
    // Its copy of the sign-in is gone with the run; the user's is as it was.
    let home = env.dir.path().join("data/igris/tasks").join(&task);
    assert!(home.join("home/.codex/sessions").exists());
    assert!(!home.join("home/.codex/auth.json").exists());
    let own = fs::read_to_string(env.dir.path().join("login/auth.json")).unwrap();
    assert!(own.contains("secret-refresh"));
}

#[test]
fn follow_ups_to_a_working_codex_run_in_order_in_the_same_conversation() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let script = CODEX.replace("prompt=$(cat)", "prompt=$(cat); touch wait");
    let mut task = None;
    let seen = run_codex(&env, srt, &script, 240, 1, |msg, stream| match msg {
        CoreMsg::Event {
            task: id,
            event: TaskEvent::Agent(AgentEvent::Started { .. }),
            ..
        } if task.is_none() => {
            task = Some(id.clone());
            for (request, text) in [(4, "second"), (5, "third")] {
                let message = ClientMsg::Message {
                    task: id.clone(),
                    text: text.into(),
                };
                send(stream, request, message);
            }
        }
        CoreMsg::Ok { id: 5 } => {
            let worktree = env
                .repo
                .join(".igris/worktrees")
                .join(task.as_ref().unwrap());
            fs::write(worktree.join("continue"), "").unwrap();
        }
        _ => {}
    });
    at(&seen, "ready");
    assert_eq!(
        seen.iter().filter(|l| *l == "text: resumed: kept").count(),
        2,
        "{seen:#?}"
    );
    let file = format!("igris/{}:received.txt", task.unwrap());
    assert_eq!(
        common::git(&env.repo, &["show", &file]),
        "hello\nsecond\nthird"
    );
}

#[test]
fn a_codex_sign_in_about_to_end_is_renewed_first_or_the_launch_refused() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    let seen = run_codex(&env, srt, CODEX, 1, 1, |_, _| {});
    at(&seen, "ready");
    let login = env.dir.path().join("login");
    let read = |name: &str| fs::read_to_string(login.join(name)).unwrap();
    assert_eq!(read("auth.json"), read("renewed.json"));

    let env = common::env("");
    fs::create_dir_all(env.dir.path().join("login")).unwrap();
    fs::write(env.dir.path().join("login/no-renewal"), "").unwrap();
    let seen = run_codex(&env, srt, CODEX, 0, 1, |_, _| {});
    at(&seen, "error launch_refused: Codex wasn't started.");
    at(&seen, "codex login");
    assert!(!seen.iter().any(|l| l == "started"), "{seen:#?}");
}

#[test]
fn a_renewal_that_fails_with_hours_left_starts_the_task_and_says_so() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    fs::create_dir_all(env.dir.path().join("login")).unwrap();
    fs::write(env.dir.path().join("login/no-renewal"), "").unwrap();
    let seen = run_codex(&env, srt, CODEX, 3, 1, |_, _| {});
    let said = at(&seen, "note: IGris couldn't renew your Codex sign-in");
    assert!(said < at(&seen, "started"), "{seen:#?}");
    at(&seen, "ready");
}

#[test]
fn a_refused_codex_launch_leaves_no_copy_of_the_sign_in() {
    let Some(srt) = srt_here() else { return };
    let env = common::env("");
    common::git(&env.repo, &["config", "igris.read", "/nowhere/at/all"]);
    let seen = run_codex(&env, srt, CODEX, 240, 1, |_, _| {});
    at(&seen, "error launch_refused: Codex wasn't started.");
    let tasks = env.dir.path().join("data/igris/tasks");
    let mut homes = 0;
    for task in fs::read_dir(tasks).unwrap() {
        let config = task.unwrap().path().join("home/.codex");
        homes += 1;
        assert!(config.is_dir(), "the copy was never made: {config:?}");
        assert!(!config.join("auth.json").exists(), "{config:?}");
    }
    assert_eq!(homes, 1);
}

#[test]
fn a_codex_turn_that_fails_or_a_codex_that_dies_never_commits() {
    let Some(srt) = srt_here() else { return };
    let end = r#"echo '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'"#;
    for (last, reason) in [
        (
            r#"echo '{"type":"turn.failed","error":{"message":"out of credits"}}'; exit 1"#,
            "out of credits",
        ),
        ("echo why it broke >&2; exit 0", "why it broke"),
        (&format!("{end}; exit 17"), "exit status: 17"),
        (
            "echo a flag it refuses >&2; exit 2",
            "exit status: 2: a flag it refuses",
        ),
        (
            r#"echo '{"type":"turn.failed","error":{"message":""}}'; echo why >&2; exit 1"#,
            "exit status: 1: why",
        ),
        (
            "echo 'unexpected status 401 Unauthorized' >&2; exit 1",
            "run `codex login`",
        ),
        (r#"cat "$CODEX_HOME/auth.json" >&2; exit 1"#, "[hidden]"),
        (r#"cat "$CODEX_HOME/auth.json" >&2; exit 0"#, "[hidden]"),
    ] {
        let env = common::env("");
        let seen = run_codex(&env, srt, &CODEX.replace(end, last), 240, 1, |_, _| {});
        at(&seen, reason);
        assert_eq!(seen.last().map(String::as_str), Some("failed"), "{seen:#?}");
        let auth = fs::read(env.dir.path().join("login/auth.json")).unwrap();
        let auth: serde_json::Value = serde_json::from_slice(&auth).unwrap();
        let token = auth["tokens"]["access_token"].as_str().unwrap();
        assert!(!seen.iter().any(|l| l.contains(token)), "{last}");
        let refs = [
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads/igris/",
        ];
        assert_eq!(common::git(&env.repo, &refs), env.base);
    }
}
