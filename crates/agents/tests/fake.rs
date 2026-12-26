use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_agents::fake::Fake;
use igris_contracts::*;
use tokio::sync::mpsc::{self, Receiver};
use tokio::time::timeout;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/fake")
        .join(name)
}

/// Starts the fake on `recording` in `<tmp>/wt` and sends the first prompt.
async fn start(recording: &str) -> (tempfile::TempDir, AgentHandle, Receiver<AgentEvent>) {
    start_in_mode(&fixture(recording), Mode::Build).await
}

async fn start_in_mode(
    recording: &Path,
    mode: Mode,
) -> (tempfile::TempDir, AgentHandle, Receiver<AgentEvent>) {
    let t = tempfile::tempdir().unwrap();
    let wt = t.path().join("wt");
    std::fs::create_dir(&wt).unwrap();
    let spec = AgentSpec {
        kind: AgentKind::Fake,
        program: recording.into(),
        args: vec![],
        cwd: wt,
        mode,
        role: Role::Builder,
        model: None,
        effort: None,
        resume: None,
        max_turns: DEFAULT_MAX_TURNS,
        env: Secrets::default(),
    };
    let (tx, rx) = mpsc::channel(64);
    let h = Fake::default().spawn(spec, tx).unwrap();
    h.commands
        .send(AgentCommand::Prompt("go".into()))
        .await
        .unwrap();
    (t, h, rx)
}

#[tokio::test]
async fn a_prompt_after_a_recorded_result_survives_the_rest_of_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("result.jsonl");
    std::fs::write(
        &path,
        r#"{"event":{"type":"turn_ended","outcome":{"type":"completed"}}}
{"sleep_ms":100}
"#,
    )
    .unwrap();
    let (_dir, agent, mut events) = start_in_mode(&path, Mode::Build).await;
    let completed = AgentEvent::TurnEnded {
        outcome: TurnOutcome::Completed,
    };
    assert_eq!(next(&mut events).await, completed);
    agent
        .commands
        .send(AgentCommand::Prompt("one more".into()))
        .await
        .unwrap();
    assert_eq!(next(&mut events).await, completed);
    agent.commands.send(AgentCommand::Stop).await.unwrap();
    assert_eq!(
        next(&mut events).await,
        AgentEvent::Exited { code: Some(0) }
    );
}

#[tokio::test]
async fn a_recorded_exit_ends_the_replay_before_any_more_writes() {
    let dir = tempfile::tempdir().unwrap();
    let recording = dir.path().join("exit.jsonl");
    std::fs::write(
        &recording,
        r#"{"event":{"type":"exited","code":17}}
{"write":{"path":"too-late","content":"late"}}
"#,
    )
    .unwrap();
    let (t, _agent, mut events) = start_in_mode(&recording, Mode::Build).await;
    assert_eq!(
        next(&mut events).await,
        AgentEvent::Exited { code: Some(17) }
    );
    assert_eq!(
        timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap(),
        None
    );
    assert!(!t.path().join("wt/too-late").exists());
}

async fn next(rx: &mut Receiver<AgentEvent>) -> AgentEvent {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("no event in 5 s")
        .expect("channel closed")
}

/// Events up to and including the end of the turn.
async fn turn(rx: &mut Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut v = vec![];
    loop {
        let e = next(rx).await;
        let end = matches!(e, AgentEvent::TurnEnded { .. });
        v.push(e);
        if end {
            return v;
        }
    }
}

fn name(e: &AgentEvent) -> String {
    serde_json::to_value(e).unwrap()["type"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn events_arrive_in_order_and_edits_land_in_the_worktree() {
    let (t, h, mut rx) = start("edit.jsonl").await;
    let events = turn(&mut rx).await;
    let names: Vec<String> = events.iter().map(name).collect();
    assert_eq!(
        names,
        [
            "started",
            "text",
            "tool_use",
            "file_change",
            "usage",
            "turn_ended"
        ]
    );
    assert_eq!(
        events[3],
        AgentEvent::FileChange {
            path: "src/hello.txt".into(),
            added: 2,
            removed: 0
        }
    );
    assert_eq!(
        std::fs::read_to_string(t.path().join("wt/src/hello.txt")).unwrap(),
        "hello\nworld\n"
    );
    h.commands.send(AgentCommand::Stop).await.unwrap();
    assert_eq!(next(&mut rx).await, AgentEvent::Exited { code: Some(0) });
}

#[tokio::test]
async fn read_only_modes_skip_recorded_writes() {
    for mode in [Mode::Plan, Mode::Ask, Mode::Review] {
        let (t, h, mut rx) = start_in_mode(&fixture("edit.jsonl"), mode).await;
        let events = turn(&mut rx).await;
        assert!(
            !t.path().join("wt/src/hello.txt").exists(),
            "{mode:?} wrote a file"
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, AgentEvent::FileChange { .. }))
        );
        assert_eq!(
            events.last(),
            Some(&AgentEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            })
        );
        h.commands.send(AgentCommand::Stop).await.unwrap();
        assert_eq!(next(&mut rx).await, AgentEvent::Exited { code: Some(0) });
    }
}

#[tokio::test]
async fn stop_mid_turn_interrupts_then_exits() {
    let (t, h, mut rx) = start("slow.jsonl").await;
    assert_eq!(name(&next(&mut rx).await), "text");
    h.commands.send(AgentCommand::Stop).await.unwrap();
    assert_eq!(
        next(&mut rx).await,
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted
        }
    );
    assert_eq!(next(&mut rx).await, AgentEvent::Exited { code: None });
    assert!(!t.path().join("wt/never.txt").exists());
}

#[tokio::test]
async fn stop_while_waiting_on_a_permission_interrupts_then_exits() {
    let (_t, h, mut rx) = start("permission.jsonl").await;
    next(&mut rx).await;
    assert_eq!(name(&next(&mut rx).await), "permission");
    h.commands.send(AgentCommand::Stop).await.unwrap();
    assert_eq!(
        next(&mut rx).await,
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted
        }
    );
    assert_eq!(next(&mut rx).await, AgentEvent::Exited { code: None });
}

#[tokio::test]
async fn a_deny_shows_in_the_next_event_and_skips_the_guarded_write() {
    let (t, h, mut rx) = start("permission.jsonl").await;
    next(&mut rx).await;
    assert_eq!(name(&next(&mut rx).await), "permission");
    // An answer for another request is not this one's.
    h.commands
        .send(AgentCommand::Answer {
            request_id: "other".into(),
            answer: Answer::AllowOnce,
        })
        .await
        .unwrap();
    h.commands
        .send(AgentCommand::Answer {
            request_id: "p1".into(),
            answer: Answer::Deny,
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut rx).await,
        AgentEvent::Text {
            delta: "Permission p1 was denied.\n".into()
        }
    );
    let rest: Vec<String> = turn(&mut rx).await.iter().map(name).collect();
    assert_eq!(rest, ["text", "turn_ended"]);
    assert!(!t.path().join("wt/notes.txt").exists());
}

#[tokio::test]
async fn an_allow_lets_the_guarded_write_happen() {
    let (t, h, mut rx) = start("permission.jsonl").await;
    next(&mut rx).await;
    next(&mut rx).await;
    h.commands
        .send(AgentCommand::Answer {
            request_id: "p1".into(),
            answer: Answer::AllowOnce,
        })
        .await
        .unwrap();
    assert_eq!(name(&next(&mut rx).await), "file_change");
    turn(&mut rx).await;
    assert_eq!(
        std::fs::read_to_string(t.path().join("wt/notes.txt")).unwrap(),
        "approved\n"
    );
}

#[tokio::test]
async fn a_write_outside_the_worktree_fails_the_turn() {
    let (t, _h, mut rx) = start("escape.jsonl").await;
    match next(&mut rx).await {
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed { message },
        } => assert!(message.contains("outside.txt")),
        e => panic!("unexpected {e:?}"),
    }
    assert_eq!(next(&mut rx).await, AgentEvent::Exited { code: Some(1) });
    assert!(!t.path().join("outside.txt").exists());
}

#[test]
fn a_missing_or_broken_recording_is_an_error() {
    assert!(matches!(
        igris_agents::fake::load(&fixture("nope.jsonl")),
        Err(AgentError::NotFound(_))
    ));
    let t = tempfile::tempdir().unwrap();
    let bad = t.path().join("bad.jsonl");
    std::fs::write(&bad, "{\"event\": {\"type\": \"text\"}}\n").unwrap();
    assert!(
        matches!(igris_agents::fake::load(&bad), Err(AgentError::Protocol(m)) if m.contains(":1:"))
    );
}
