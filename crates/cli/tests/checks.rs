#![cfg(target_os = "linux")]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use igris_contracts::{
    AgentKind, CardKind, CheckState, ClientMsg, CoreMsg, Mode, Overall, PROTO, Request, TaskEvent,
    TaskState,
};

const RECORDING: &str = r##"{"write":{"path":"src/lib.rs","content":"#[test] fn value() { assert_eq!(1, 2); }"}}
{"event":{"type":"turn_ended","outcome":{"type":"completed"}}}
"##;

fn send(socket: &mut UnixStream, id: u64, msg: ClientMsg) {
    serde_json::to_writer(&mut *socket, &Request { id, msg }).unwrap();
    socket.write_all(b"\n").unwrap();
}

#[test]
fn a_new_cargo_test_failure_is_reported_and_blocks_landing() {
    let Some((env, mut core, mut socket, base)) = start(RECORDING) else {
        return;
    };
    let mut events = BufReader::new(socket.try_clone().unwrap()).lines();
    let mut checks = Vec::new();
    let mut report = None;
    let mut card = None;
    let mut land_error = None;
    for line in events.by_ref() {
        let msg = serde_json::from_str::<CoreMsg>(&line.unwrap()).unwrap();
        match msg {
            CoreMsg::Event {
                event: TaskEvent::Check { phase, result },
                ..
            } => checks.push((phase, result)),
            CoreMsg::Event {
                event: TaskEvent::Report(value),
                ..
            } => report = Some(value),
            CoreMsg::Card(value) if matches!(value.kind, CardKind::Land { .. }) => {
                card = Some(value)
            }
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Ready),
                ..
            } => {
                let card = card.as_ref().expect("land card before Ready");
                let CardKind::Land { commit, .. } = &card.kind else {
                    unreachable!()
                };
                send(
                    &mut socket,
                    4,
                    ClientMsg::Land {
                        task: card.task.clone(),
                        commit: commit.clone(),
                        anyway: false,
                    },
                );
            }
            CoreMsg::Error {
                id: Some(4), code, ..
            } => {
                land_error = Some(code);
                break;
            }
            CoreMsg::Ok { id: 4 } => break,
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Failed),
                ..
            } => panic!("task failed before review"),
            _ => {}
        }
    }
    let logs: Vec<_> = checks
        .iter()
        .map(|(_, result)| fs::read_to_string(&result.log_path).unwrap_or_default())
        .collect();
    assert_eq!(
        checks
            .iter()
            .map(|(p, r)| (p.as_str(), r.state))
            .collect::<Vec<_>>(),
        [("base", CheckState::Passed), ("final", CheckState::Failed)],
        "{checks:#?}\n{}",
        logs.join("\n")
    );
    assert!(logs[1].contains("assertion"), "{}", logs[1]);
    let report = report.unwrap();
    assert_eq!(report.overall, Overall::Failed);
    assert_eq!(report.base_commit, base);
    let card = card.unwrap();
    let CardKind::Land {
        overall,
        commit,
        task_commit,
        ..
    } = card.kind
    else {
        unreachable!()
    };
    assert_eq!(overall, Overall::Failed);
    assert_eq!(report.final_commit.as_deref(), Some(task_commit.as_str()));
    assert_eq!(land_error.as_deref(), Some("checks_failed"));
    assert_eq!(common::git(&env.repo, &["rev-parse", "HEAD"]), base);
    assert!(
        fs::read_to_string(env.repo.join("src/lib.rs"))
            .unwrap()
            .contains("working copy")
    );

    common::git(&env.repo, &["restore", "src/lib.rs"]);
    send(
        &mut socket,
        5,
        ClientMsg::Land {
            task: card.task,
            commit: commit.clone(),
            anyway: true,
        },
    );
    let mut override_noted = false;
    let mut landed = false;
    for line in events {
        match serde_json::from_str::<CoreMsg>(&line.unwrap()).unwrap() {
            CoreMsg::Event {
                event: TaskEvent::Note(note),
                ..
            } => {
                override_noted |= note.contains("land despite a failed required check");
            }
            CoreMsg::Ok { id: 5 } => {
                landed = true;
                break;
            }
            CoreMsg::Error {
                id: Some(5),
                problem,
                ..
            } => panic!("{problem:?}"),
            _ => {}
        }
    }
    env.shutdown();
    assert!(core.wait().unwrap().success());
    assert!(landed && override_noted);
    assert_eq!(common::git(&env.repo, &["rev-parse", "HEAD"]), commit);
}

/// A test process can end with any code, and cargo passes it on: only 0 is a pass.
#[test]
fn a_test_that_exits_with_its_own_code_blocks_landing() {
    let recording = RECORDING.replace("assert_eq!(1, 2);", "std::process::exit(7);");
    let Some((env, mut core, mut socket, base)) = start(&recording) else {
        return;
    };
    let mut result = None;
    let mut card = None;
    let mut land_error = None;
    for line in BufReader::new(socket.try_clone().unwrap()).lines() {
        match serde_json::from_str::<CoreMsg>(&line.unwrap()).unwrap() {
            CoreMsg::Event {
                event: TaskEvent::Check { phase, result: r },
                ..
            } if phase == "final" => result = Some((r.state, r.exit_code)),
            CoreMsg::Card(value) if matches!(value.kind, CardKind::Land { .. }) => {
                card = Some(value)
            }
            // The card is sent before Ready, and a land before Ready is refused as such.
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Ready),
                ..
            } => {
                let card = card.take().expect("land card before Ready");
                let CardKind::Land { commit, .. } = card.kind else {
                    unreachable!()
                };
                common::git(&env.repo, &["restore", "src/lib.rs"]);
                send(
                    &mut socket,
                    4,
                    ClientMsg::Land {
                        task: card.task,
                        commit,
                        anyway: false,
                    },
                );
            }
            CoreMsg::Error {
                id: Some(4), code, ..
            } => {
                land_error = Some(code);
                break;
            }
            CoreMsg::Ok { id: 4 } => break,
            _ => {}
        }
    }
    env.shutdown();
    assert!(core.wait().unwrap().success());
    assert_eq!(result, Some((CheckState::Failed, Some(7))));
    assert_eq!(land_error.as_deref(), Some("checks_failed"));
    assert_eq!(common::git(&env.repo, &["rev-parse", "HEAD"]), base);
}

#[test]
fn stopping_during_cargo_checks_never_opens_a_land_card() {
    let recording = RECORDING.replace(
        "assert_eq!(1, 2);",
        r#"std::fs::write(\"check-is-running\", \"1\").unwrap(); std::thread::sleep(std::time::Duration::from_secs(30));"#,
    );
    let Some((env, mut core, mut socket, base)) = start(&recording) else {
        return;
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(12)))
        .unwrap();
    let mut stopped = false;
    let mut checkout = None;
    for line in BufReader::new(socket.try_clone().unwrap()).lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<CoreMsg>(&line).unwrap() {
            CoreMsg::Event {
                task,
                event: TaskEvent::Check { phase, result },
                ..
            } if phase == "base" && result.state == CheckState::Passed => {
                let tree = result.log_path.parent().unwrap().join("final/checkout");
                let marker = tree.join("check-is-running");
                let start = Instant::now();
                while !marker.is_file() && start.elapsed() < Duration::from_secs(15) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                if !marker.is_file() {
                    break;
                }
                checkout = Some(tree);
                send(&mut socket, 4, ClientMsg::Stop { task });
            }
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Stopped),
                ..
            } => {
                stopped = true;
                break;
            }
            CoreMsg::Card(card) if matches!(card.kind, CardKind::Land { .. }) => break,
            _ => {}
        }
    }
    env.shutdown();
    assert!(core.wait().unwrap().success());
    assert!(!checkout.expect("the final test started").exists());
    assert!(stopped, "Stop did not end verification promptly");
    assert_eq!(common::git(&env.repo, &["rev-parse", "HEAD"]), base);
}

fn start(recording: &str) -> Option<(common::Env, std::process::Child, UnixStream, String)> {
    let srt = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../sandbox/srt"));
    if !srt.join("node_modules/.bin/srt").exists() {
        assert!(std::env::var_os("CI").is_none(), "CI needs the pinned srt");
        eprintln!("skipped: the pinned srt is not installed");
        return None;
    }
    if fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        .is_ok_and(|v| v.trim() == "1")
    {
        eprintln!("skipped: AppArmor limits user namespaces");
        return None;
    }
    let env = common::env(recording);
    fs::create_dir(env.repo.join("src")).unwrap();
    fs::write(
        env.repo.join("Cargo.toml"),
        "[package]\nname = \"check-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(
        env.repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"check-fixture\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    fs::write(
        env.repo.join("src/lib.rs"),
        "#[test] fn value() { assert_eq!(1, 1); }\n",
    )
    .unwrap();
    common::git(&env.repo, &["add", "-A"]);
    common::git(&env.repo, &["commit", "-qm", "add a passing Cargo project"]);
    let base = common::git(&env.repo, &["rev-parse", "HEAD"]);
    // The checked-in base passes even though the user's current file fails.
    fs::write(
        env.repo.join("src/lib.rs"),
        "#[test] fn value() { panic!(\"working copy\"); }\n",
    )
    .unwrap();
    let data = env.dir.path().join("data/igris");
    fs::create_dir_all(&data).unwrap();
    assert!(
        Command::new("cp")
            .arg("-a")
            .arg(srt)
            .arg(data.join("srt"))
            .status()
            .unwrap()
            .success()
    );

    let core = env
        .igris()
        .arg("core")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let mut socket = loop {
        match UnixStream::connect(env.socket()) {
            Ok(socket) => break socket,
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("the core didn't start: {e}"),
        }
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(120)))
        .unwrap();
    send(
        &mut socket,
        1,
        ClientMsg::Hello {
            proto: PROTO,
            client: "test".into(),
        },
    );
    send(
        &mut socket,
        2,
        ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        },
    );
    send(
        &mut socket,
        3,
        ClientMsg::StartTask {
            repo: env.repo.clone(),
            text: "change the test".into(),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            model: None,
        },
    );
    Some((env, core, socket, base))
}
