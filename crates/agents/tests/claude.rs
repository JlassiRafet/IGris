//! Claude Code's `stream-json` → `AgentEvent`, from runs recorded with the real Claude Code
//! (2.1.353, `claude-haiku-5-5`) under IGris's guard flags and `igris mcp-approve`; paths,
//! account and credential details scrubbed (`tests/fixtures/claude/`).

use std::path::Path;

use igris_agents::claude::parse_line;
use igris_contracts::{AgentError, AgentEvent, ToolKind, TurnOutcome};

fn events(fixture: &str) -> Vec<AgentEvent> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(fixture);
    std::fs::read_to_string(p)
        .unwrap()
        .lines()
        .flat_map(|l| parse_line(l).unwrap())
        .collect()
}

fn tools(ev: &[AgentEvent]) -> Vec<(ToolKind, String, String)> {
    ev.iter()
        .filter_map(|e| match e {
            AgentEvent::ToolUse {
                kind,
                title,
                detail,
            } => Some((*kind, title.clone(), detail.clone())),
            _ => None,
        })
        .collect()
}

fn texts(ev: &[AgentEvent]) -> Vec<String> {
    ev.iter()
        .filter_map(|e| match e {
            AgentEvent::Text { delta } => Some(delta.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn an_allowed_write_starts_runs_its_tool_answers_and_ends_the_turn() {
    let ev = events("write-allowed.jsonl");
    assert_eq!(
        ev[0],
        AgentEvent::Started {
            session_id: Some("f013968e-6823-4626-9ade-47345e33c43c".into()),
            version: Some("2.1.353".into()),
            capabilities: serde_json::json!({
                "model": "claude-haiku-5-5",
                "permission_mode": "default",
                "api_key_source": "none",
            }),
        }
    );
    let t = tools(&ev);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!((t[0].0, t[0].1.as_str()), (ToolKind::Execute, "Bash"));
    assert!(t[0].2.contains("hello.txt"), "{t:?}");
    assert_eq!(texts(&ev).last().map(String::as_str), Some("done"));
    let n = ev.len();
    assert!(
        matches!(
            &ev[n - 2],
            AgentEvent::Usage { cost_usd: Some(c), estimate: false, input_tokens: Some(_), output_tokens: Some(_) } if *c > 0.0
        ),
        "{:?}",
        ev[n - 2]
    );
    assert_eq!(
        ev[n - 1],
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        }
    );
}

#[test]
fn a_denied_write_still_ends_the_turn_and_says_why() {
    let ev = events("write-denied.jsonl");
    assert!(
        texts(&ev).iter().any(|t| t.starts_with("blocked")),
        "{ev:?}"
    );
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed
        })
    );
}

#[test]
fn partial_messages_are_ignored_so_nothing_is_said_twice() {
    let ev = events("edit-partial.jsonl");
    let kinds: Vec<(ToolKind, String)> = tools(&ev).into_iter().map(|(k, t, _)| (k, t)).collect();
    assert_eq!(
        kinds,
        [
            (ToolKind::Execute, "Bash".to_owned()),
            (ToolKind::Read, "Read".to_owned()),
            (ToolKind::Edit, "Edit".to_owned()),
        ]
    );
    assert_eq!(tools(&ev)[2].2, "/work/README.md");
    assert_eq!(texts(&ev), ["done"]);
    assert_eq!(
        ev.iter()
            .filter(|e| matches!(e, AgentEvent::Thought { .. }))
            .count(),
        1
    );
}

#[test]
fn a_failed_turn_carries_claudes_reason() {
    // Shape of a recorded `result`, with the error subtype Claude Code documents.
    let line = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"num_turns":4,"total_cost_usd":0.01,"usage":{"input_tokens":3,"output_tokens":5},"session_id":"s"}"#;
    let ev = parse_line(line).unwrap();
    assert_eq!(
        ev.last(),
        Some(&AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: "error_max_turns".into()
            }
        })
    );
}

#[test]
fn unknown_events_say_nothing_and_broken_lines_are_errors() {
    assert_eq!(parse_line(r#"{"type":"something_new","x":1}"#).unwrap(), []);
    assert_eq!(parse_line("").unwrap(), []);
    assert!(matches!(
        parse_line("{not json"),
        Err(AgentError::Protocol(_))
    ));
    assert!(matches!(
        parse_line(r#"{"no_type":1}"#),
        Err(AgentError::Protocol(_))
    ));
}
