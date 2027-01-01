//! Round trip for every variant, golden wire files for the socket and the mailbox, and the
//! `Secrets` redaction. Regenerate the golden files with `IGRIS_BLESS=1 cargo test`, then
//! review the diff: any change there is a wire-format change.

use std::fmt::Debug;
use std::path::PathBuf;

use igris_contracts::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use zeroize::Zeroizing;

fn rt<T: Serialize + DeserializeOwned + PartialEq + Debug>(v: &T) {
    let s = serde_json::to_string(v).unwrap();
    let back: T = serde_json::from_str(&s).unwrap_or_else(|e| panic!("{e}: {s}"));
    assert_eq!(&back, v, "{s}");
}

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn perm() -> PermissionRequest {
    PermissionRequest {
        id: "r-7f3a".into(),
        kind: ToolKind::Execute,
        command: Some("cargo test".into()),
        paths: vec![p("/w/src/lib.rs")],
        cwd: p("/w"),
        network_hosts: vec!["crates.io".into()],
        raw: json!({"tool": "Bash", "input": {"command": "cargo test"}}),
    }
}

fn check_result() -> CheckResult {
    CheckResult {
        check: Check {
            name: "test".into(),
            command: "cargo test".into(),
            dir: p("/w"),
            required: true,
        },
        state: CheckState::FailedBefore,
        exit_code: Some(101),
        duration_ms: 1234,
        log_path: p("/d/logs/test.log"),
    }
}

fn criteria() -> Vec<Criterion> {
    vec![
        Criterion {
            text: "a".into(),
            state: CriterionState::Shown {
                evidence: "test x".into(),
            },
        },
        Criterion {
            text: "b".into(),
            state: CriterionState::NotShown,
        },
        Criterion {
            text: "c".into(),
            state: CriterionState::Unchecked,
        },
        Criterion {
            text: "d".into(),
            state: CriterionState::CantBeMet {
                reason: "no db".into(),
            },
        },
    ]
}

fn agent_kinds() -> Vec<AgentKind> {
    vec![
        AgentKind::Fake,
        AgentKind::Claude,
        AgentKind::Codex,
        AgentKind::Acp {
            name: "opencode".into(),
        },
    ]
}

fn agent_events() -> Vec<AgentEvent> {
    vec![
        AgentEvent::Started {
            session_id: Some("s1".into()),
            version: Some("2.1.347".into()),
            capabilities: json!({"resume": true}),
        },
        AgentEvent::Text {
            delta: "hi\n".into(),
        },
        AgentEvent::Thought {
            text: "plan".into(),
        },
        AgentEvent::ToolUse {
            kind: ToolKind::Edit,
            title: "Edit".into(),
            detail: "src/lib.rs".into(),
        },
        AgentEvent::FileChange {
            path: p("src/lib.rs"),
            added: 3,
            removed: 1,
        },
        AgentEvent::Usage {
            cost_usd: Some(0.25),
            estimate: true,
            input_tokens: Some(10),
            output_tokens: None,
        },
        AgentEvent::Permission(perm()),
        AgentEvent::Delegate {
            request_id: "r-1".into(),
            text: "Write the parser".into(),
        },
        AgentEvent::AwaitChild {
            request_id: "r-2".into(),
            child: "write-the-parser-0a1b".into(),
        },
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed,
        },
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Interrupted,
        },
        AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: "boom".into(),
            },
        },
        AgentEvent::Exited { code: None },
    ]
}

fn report() -> Report {
    Report {
        summary: "done".into(),
        overall: Overall::PartlyVerified,
        checks: vec![check_result()],
        criteria: criteria(),
        flags: vec!["tests-changed".into()],
        review: None,
        base_commit: "abc123".into(),
        final_commit: Some("def456".into()),
        failed_step: None,
    }
}

fn task_events() -> Vec<TaskEvent> {
    let mut v = vec![
        TaskEvent::State(TaskState::NeedsYou),
        TaskEvent::Criteria(criteria()),
        TaskEvent::Check {
            phase: "final".into(),
            result: check_result(),
        },
        TaskEvent::Report(report()),
        TaskEvent::Progress {
            step: 2,
            of: 5,
            label: "baseline".into(),
        },
        TaskEvent::Note("note".into()),
    ];
    v.extend(agent_events().into_iter().map(TaskEvent::Agent));
    v
}

fn cards() -> Vec<Card> {
    [
        CardKind::Criteria,
        CardKind::FirstRepo,
        CardKind::Uncommitted,
        CardKind::Risk,
        CardKind::CommitConfig,
        CardKind::Permission(perm()),
        CardKind::Land {
            commit: "def456".into(),
            task_branch: "igris/fix-login-bug-1a2b".into(),
            task_commit: "abc123".into(),
            target_branch: "main".into(),
            target_commit: "fed789".into(),
            overall: Overall::Verified,
            flags: vec!["automation changed: .github/workflows/ci.yml".into()],
            view: Box::new(LandView {
                merge: CommitView {
                    short: "def456".into(),
                    subject: "Merge igris/fix-login-bug-1a2b into main".into(),
                    author: "Ann <ann@example.invalid>".into(),
                    author_date: "2026-12-18T10:00:00+00:00".into(),
                    committer: "Ann <ann@example.invalid>".into(),
                    committer_date: "2026-12-18T10:00:00+00:00".into(),
                    parents: vec!["fed789".into(), "abc123".into()],
                    message: "Merge igris/fix-login-bug-1a2b into main\n\nFix login".into(),
                },
                task: CommitView::default(),
                target: CommitView::default(),
                stat: DiffStat {
                    files: 3,
                    insertions: 10,
                    deletions: 2,
                    binary: 1,
                    renamed: 1,
                    deleted: 0,
                    mode_changed: 1,
                },
                diff: "diff --git a/src/a.rs b/src/a.rs\n+x\n".into(),
            }),
        },
        CardKind::Automation {
            task_commit: "abc123".into(),
            base_commit: "fed789".into(),
            files: vec![".github/workflows/ci.yml".into()],
            diff: "diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml\n+on: push\n"
                .into(),
        },
        CardKind::Conflict {
            target_branch: "main".into(),
            files: vec!["src/a.rs".into()],
        },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, kind)| Card {
        id: format!("c{i}"),
        task: "fix-login-bug-1a2b".into(),
        kind,
    })
    .collect()
}

/// Exhaustive on purpose: a new variant fails to compile until it gets a sample below.
fn client_variant(m: &ClientMsg) -> usize {
    match m {
        ClientMsg::Hello { .. } => 0,
        ClientMsg::StartTask { .. } => 1,
        ClientMsg::Subscribe { .. } => 2,
        ClientMsg::Message { .. } => 3,
        ClientMsg::Answer { .. } => 4,
        ClientMsg::Land { .. } => 5,
        ClientMsg::Drop { .. } => 6,
        ClientMsg::Stop { .. } => 7,
        ClientMsg::ListTasks => 8,
        ClientMsg::Export { .. } => 9,
        ClientMsg::CleanupScan => 10,
        ClientMsg::CleanupRun { .. } => 11,
        ClientMsg::Shutdown { .. } => 12,
    }
}

fn core_variant(m: &CoreMsg) -> usize {
    match m {
        CoreMsg::Welcome { .. } => 0,
        CoreMsg::Ok { .. } => 1,
        CoreMsg::Error { .. } => 2,
        CoreMsg::Task(_) => 3,
        CoreMsg::Event { .. } => 4,
        CoreMsg::Card(_) => 5,
        CoreMsg::CardClosed { .. } => 6,
        CoreMsg::Export { .. } => 7,
        CoreMsg::CleanupList { .. } => 8,
    }
}

fn requests() -> Vec<Request> {
    let t = || "fix-login-bug-1a2b".to_string();
    let mut msgs = vec![
        ClientMsg::Hello {
            proto: PROTO,
            client: "tui".into(),
        },
        ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        },
        ClientMsg::Subscribe {
            task: Some(t()),
            since_seq: 42,
        },
        ClientMsg::Message {
            task: t(),
            text: "also add a test".into(),
        },
        ClientMsg::Answer {
            card: "c5".into(),
            answer: Answer::AllowOnce,
            from: "tui".into(),
        },
        ClientMsg::Answer {
            card: "c5".into(),
            answer: Answer::AllowForTask,
            from: "tui".into(),
        },
        ClientMsg::Answer {
            card: "c5".into(),
            answer: Answer::Deny,
            from: "cli".into(),
        },
        ClientMsg::Answer {
            card: "c5".into(),
            answer: Answer::DenyAndCancel,
            from: "cli".into(),
        },
        ClientMsg::Land {
            task: t(),
            commit: "def456".into(),
            anyway: false,
        },
        ClientMsg::Drop { task: t() },
        ClientMsg::Stop { task: t() },
        ClientMsg::ListTasks,
        ClientMsg::Export { task: t() },
        ClientMsg::CleanupScan,
        ClientMsg::CleanupRun {
            items: vec![p("/d/worktrees/old")],
        },
        ClientMsg::Shutdown { keep_tasks: true },
    ];
    for (mode, agent) in [Mode::Build, Mode::Plan, Mode::Ask, Mode::Review]
        .into_iter()
        .zip(agent_kinds())
    {
        msgs.push(ClientMsg::StartTask {
            repo: p("/r"),
            text: "Fix the login bug".into(),
            mode,
            agent,
            model: Some("haiku".into()),
        });
    }
    msgs.into_iter()
        .zip(1..)
        .map(|(msg, id)| Request { id, msg })
        .collect()
}

fn core_msgs() -> Vec<CoreMsg> {
    let states = [
        TaskState::Queued,
        TaskState::Preparing,
        TaskState::Baseline,
        TaskState::Running,
        TaskState::NeedsYou,
        TaskState::Checking,
        TaskState::Reviewing,
        TaskState::Ready,
        TaskState::Landed,
        TaskState::Dropped,
        TaskState::Failed,
        TaskState::Stopped,
        TaskState::Interrupted,
    ];
    let overalls = [
        None,
        Some(Overall::Verified),
        Some(Overall::PartlyVerified),
        Some(Overall::Unverified),
        Some(Overall::Failed),
    ];
    let mut v = vec![
        CoreMsg::Welcome {
            proto: PROTO,
            core_version: "0.1.0".into(),
        },
        CoreMsg::Ok { id: 7 },
        CoreMsg::Error {
            id: None,
            code: "proto".into(),
            problem: Problem {
                what: "w".into(),
                why: "y".into(),
                fix: "f".into(),
            },
        },
        CoreMsg::CardClosed { card: "c1".into() },
        CoreMsg::Export {
            task: "t-0000".into(),
            record: json!({"events": []}),
        },
        CoreMsg::CleanupList {
            items: vec![CleanupItem {
                path: p("/d/x"),
                kind: "worktree".into(),
                bytes: 4096,
                age_days: 9,
            }],
        },
    ];
    for (i, state) in states.into_iter().enumerate() {
        v.push(CoreMsg::Task(TaskSummary {
            id: format!("t-{i:04x}"),
            title: format!("Task {i}: naïve café…"),
            repo: p("/r"),
            mode: Mode::Build,
            agent: AgentKind::Claude,
            state,
            overall: overalls[i % overalls.len()],
            cost_usd: Some(0.5),
            cost_estimate: false,
            elapsed_ms: 60_000,
            needs_you: state == TaskState::NeedsYou,
            final_commit: (state == TaskState::Ready).then(|| "abc123".into()),
            parent: (state == TaskState::Queued).then(|| "t-0000".into()),
        }));
    }
    v.extend(
        task_events()
            .into_iter()
            .zip(1..)
            .map(|(event, seq)| CoreMsg::Event {
                task: "t-0000".into(),
                seq,
                at: "2026-12-16T20:00:00Z".into(),
                event,
            }),
    );
    v.extend(cards().into_iter().map(CoreMsg::Card));
    v
}

fn mail_requests() -> Vec<MailRequest> {
    let request = |ask, tool: &str, input| MailRequest {
        id: "0f1e2d3c".into(),
        ask,
        tool_name: tool.into(),
        input,
        created_at: "2026-12-16T20:00:00Z".into(),
    };
    vec![
        request(
            MailAsk::Permission,
            "Bash",
            json!({"command": "rm -rf build"}),
        ),
        request(MailAsk::Delegate, "", json!({"task": "Write the parser"})),
        request(
            MailAsk::ChildResult,
            "",
            json!({"child": "write-the-parser-0a1b"}),
        ),
    ]
}

fn mail_answers() -> Vec<MailAnswer> {
    let req = serde_json::to_string(&mail_requests()[0]).unwrap();
    vec![
        MailAnswer {
            id: "0f1e2d3c".into(),
            request_bytes: req.clone(),
            allow: true,
            message: None,
        },
        MailAnswer {
            id: "0f1e2d3c".into(),
            request_bytes: req,
            allow: false,
            message: Some("denied by the user".into()),
        },
    ]
}

/// Serialize `items` one per line and compare with `tests/golden/<name>.jsonl`; then parse
/// every golden line back and compare with the item.
fn golden<T: Serialize + DeserializeOwned + PartialEq + Debug>(name: &str, items: &[T]) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{name}.jsonl"));
    let lines: Vec<String> = items
        .iter()
        .map(|i| serde_json::to_string(i).unwrap())
        .collect();
    let text = lines.join("\n") + "\n";
    if std::env::var_os("IGRIS_BLESS").is_some() {
        std::fs::write(&path, &text).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(
        text, want,
        "{name}: wire format changed (rerun with IGRIS_BLESS=1 if intended)"
    );
    for (line, item) in want.lines().zip(items) {
        assert_eq!(&serde_json::from_str::<T>(line).unwrap(), item);
    }
}

#[test]
fn golden_client_msgs_cover_every_variant() {
    let reqs = requests();
    let mut seen: Vec<usize> = reqs.iter().map(|r| client_variant(&r.msg)).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen, (0..13).collect::<Vec<_>>());
    golden("client_msg", &reqs);
}

#[test]
fn golden_core_msgs_cover_every_variant() {
    let msgs = core_msgs();
    let mut seen: Vec<usize> = msgs.iter().map(core_variant).collect();
    seen.sort();
    seen.dedup();
    assert_eq!(seen, (0..9).collect::<Vec<_>>());
    golden("core_msg", &msgs);
}

#[test]
fn golden_mailbox() {
    golden("mail_request", &mail_requests());
    golden("mail_answer", &mail_answers());
}

#[test]
fn request_id_sits_beside_the_message_fields() {
    let v = serde_json::to_value(&requests()[0]).unwrap();
    assert_eq!(
        v,
        json!({"id": 1, "type": "hello", "proto": PROTO, "client": "tui"})
    );
}

#[test]
fn round_trip_types_outside_the_wire_files() {
    for m in [Role::Builder, Role::Reviewer] {
        rt(&m);
    }
    for m in [Tier::Light, Tier::Strong] {
        rt(&m);
    }
    for k in [
        ToolKind::Read,
        ToolKind::Edit,
        ToolKind::Delete,
        ToolKind::Move,
        ToolKind::Search,
        ToolKind::Execute,
        ToolKind::Fetch,
        ToolKind::Other,
    ] {
        rt(&k);
    }
    for c in [
        CheckState::Passed,
        CheckState::Failed,
        CheckState::FailedBefore,
        CheckState::CouldntRun,
        CheckState::NotAvailable,
    ] {
        rt(&CheckResult {
            state: c,
            ..check_result()
        });
    }
    for b in [BaseChoice::LastCommit, BaseChoice::IncludeChanges] {
        rt(&b);
    }
    rt(&Worktree {
        path: p("/d/wt/t"),
        branch: "igris/t".into(),
        base: "abc".into(),
    });
    for s in [
        StopReason::TimeLimit,
        StopReason::Cancelled { by: "tui".into() },
        StopReason::Crashed {
            detail: "sigsegv".into(),
        },
        StopReason::AgentExited { code: Some(1) },
    ] {
        rt(&s);
    }
    for (question, provider) in [
        (Question::Mode, ProviderKind::Rules),
        (Question::Difficulty, ProviderKind::Laya),
        (Question::Risk, ProviderKind::Jev),
    ] {
        rt(&Guess {
            question,
            choice: "build".into(),
            confidence: 0.75,
            provider,
            latency_ms: 12,
        });
    }
    rt(&ApprovalKey("execute|cargo test|/w".into()));
    rt(&Capabilities {
        read_only_modes: vec![Mode::Plan, Mode::Ask],
        approvals: true,
        effort: false,
        resume: true,
        tested_version: Some("2.1.347".into()),
        dropped_from_raw: vec!["tool_use_id".into()],
    });
    // A record written before `dropped_from_raw` existed reads as dropping nothing.
    let old: Capabilities = serde_json::from_str(
        r#"{"read_only_modes":[],"approvals":true,"effort":false,"resume":false,"tested_version":null}"#,
    )
    .unwrap();
    assert!(old.dropped_from_raw.is_empty());
    for c in [
        AgentCommand::Prompt("go".into()),
        AgentCommand::Answer {
            request_id: "r1".into(),
            answer: Answer::Deny,
        },
        AgentCommand::Reply {
            request_id: "r1".into(),
            ok: true,
            text: "write-the-parser-0a1b".into(),
        },
        AgentCommand::Stop,
    ] {
        rt(&c);
    }
    for kind in agent_kinds() {
        for role in [Role::Builder, Role::Reviewer] {
            rt(&spec(kind.clone(), role, Secrets::default()));
        }
    }
}

#[test]
fn a_land_card_stored_by_0_2_loads_without_its_diff() {
    let mut v = serde_json::to_value(&cards()[6].kind).unwrap();
    v["view"].as_object_mut().unwrap().remove("diff");
    let kind: CardKind = serde_json::from_value(v).unwrap();
    let CardKind::Land { view, .. } = kind else {
        panic!("a land card")
    };
    assert_eq!(view.diff, "");
}

#[test]
fn a_task_without_a_title_loads_with_an_empty_one() {
    let line = r#"{"type":"task","id":"t-0001","repo":"/r","mode":"build","agent":{"type":"claude"},"state":"ready","overall":null,"cost_usd":null,"cost_estimate":false,"elapsed_ms":0,"needs_you":false,"final_commit":null,"parent":null}"#;
    let CoreMsg::Task(s) = serde_json::from_str(line).unwrap() else {
        panic!("a task")
    };
    assert_eq!((s.id.as_str(), s.title.as_str()), ("t-0001", ""));
}

#[test]
fn unknown_or_extra_input_is_rejected() {
    assert!(serde_json::from_str::<Request>(r#"{"id":1,"type":"format_disk"}"#).is_err());
    let extra = r#"{"id":"a","tool_name":"Bash","input":{},"created_at":"t","allow":true}"#;
    assert!(serde_json::from_str::<MailRequest>(extra).is_err());
    let extra = r#"{"id":"a","request_bytes":"{}","allow":true,"message":null,"scope":"all"}"#;
    assert!(serde_json::from_str::<MailAnswer>(extra).is_err());
}

fn spec(kind: AgentKind, role: Role, env: Secrets) -> AgentSpec {
    AgentSpec {
        kind,
        program: p("/usr/bin/claude"),
        args: vec!["-p".into()],
        cwd: p("/w"),
        mode: Mode::Build,
        role,
        model: None,
        effort: Some("high".into()),
        resume: None,
        max_turns: DEFAULT_MAX_TURNS,
        env,
    }
}

#[test]
fn secrets_never_show_in_debug_or_json() {
    let value = "sk-ant-fake_value_do_not_print";
    let env = Secrets(vec![(
        "ANTHROPIC_API_KEY".into(),
        Zeroizing::new(value.into()),
    )]);
    assert_eq!(format!("{env:?}"), "Secrets(<redacted>)");
    let s = spec(AgentKind::Claude, Role::Builder, env);
    let debug = format!("{s:?} {s:#?}");
    let json = serde_json::to_string(&s).unwrap();
    for out in [&debug, &json] {
        assert!(
            !out.contains(value) && !out.contains("ANTHROPIC_API_KEY"),
            "{out}"
        );
    }
    assert!(!json.contains("\"env\""));
    // Deserializing never invents secrets.
    assert_eq!(
        serde_json::from_str::<AgentSpec>(&json).unwrap().env,
        Secrets::default()
    );
}
