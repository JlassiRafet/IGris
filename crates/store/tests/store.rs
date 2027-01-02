use std::path::{Path, PathBuf};

use igris_contracts::*;
use igris_store::*;

const T0: &str = "2026-12-16T20:00:00Z";
const T1: &str = "2026-12-16T20:05:00Z";

fn new_task(id: &str, agent: AgentKind) -> NewTask {
    NewTask {
        id: id.into(),
        repo: PathBuf::from("/r/app"),
        text: "Fix the login bug".into(),
        mode_guessed: Some(Mode::Build),
        mode_sent: Mode::Build,
        agent,
        model: Some("haiku".into()),
        tier: Some(Tier::Light),
        created_at: T0.into(),
        parent: None,
    }
}

fn db(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("igris.db")
}

fn note(n: u32) -> TaskEvent {
    TaskEvent::Note(format!("n{n}"))
}

#[test]
fn data_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let card = Card {
        id: "c1".into(),
        task: "fix-1a2b".into(),
        kind: CardKind::Land {
            commit: "def".into(),
            task_branch: "igris/fix-1a2b".into(),
            task_commit: "abc".into(),
            target_branch: "main".into(),
            target_commit: "fed".into(),
            overall: Overall::Verified,
            flags: vec![],
            view: Default::default(),
        },
    };
    let key = ApprovalKey("execute|cargo test|/w".into());
    {
        let s = Store::open(&db(&dir)).unwrap();
        s.insert_task(&new_task(
            "fix-1a2b",
            AgentKind::Acp {
                name: "opencode".into(),
            },
        ))
        .unwrap();
        s.set_worktree(
            "fix-1a2b",
            &Worktree {
                path: "/r/app/.igris/worktrees/fix-1a2b".into(),
                branch: "igris/fix-1a2b".into(),
                base: "abc".into(),
            },
            T1,
        )
        .unwrap();
        s.set_final_commit("fix-1a2b", "def", None, T1).unwrap();
        s.set_agent_session("fix-1a2b", "sess-1", T1).unwrap();
        s.set_cost("fix-1a2b", 0.25, true, T1).unwrap();
        s.append_event("fix-1a2b", T1, &TaskEvent::State(TaskState::Running))
            .unwrap();
        s.open_card(&card, T1).unwrap();
        s.allow("fix-1a2b", &key).unwrap();
    }
    let s = Store::open(&db(&dir)).unwrap();
    let t = s.task("fix-1a2b").unwrap();
    assert_eq!(
        t.agent,
        AgentKind::Acp {
            name: "opencode".into()
        }
    );
    assert_eq!(
        (t.state, t.mode_sent, t.tier),
        (TaskState::Queued, Mode::Build, Some(Tier::Light))
    );
    assert_eq!(t.branch.as_deref(), Some("igris/fix-1a2b"));
    assert_eq!(t.final_commit.as_deref(), Some("def"));
    assert_eq!((t.cost_usd, t.cost_estimate), (Some(0.25), Some(true)));
    assert_eq!(t.repo, Path::new("/r/app"));
    assert_eq!(s.tasks().unwrap(), vec![t]);
    assert_eq!(
        s.events_since("fix-1a2b", 0).unwrap()[0].event,
        TaskEvent::State(TaskState::Running)
    );
    assert_eq!(s.open_cards("fix-1a2b").unwrap(), vec![card]);
    assert!(s.is_allowed("fix-1a2b", &key).unwrap());
    assert!(
        !s.is_allowed("fix-1a2b", &ApprovalKey("execute|cargo test|/other".into()))
            .unwrap()
    );
}

#[test]
fn seq_order_holds_per_task() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    s.insert_task(&new_task("a-0001", AgentKind::Fake)).unwrap();
    s.insert_task(&new_task("b-0002", AgentKind::Fake)).unwrap();
    for n in 1..=100 {
        assert_eq!(
            s.append_event("a-0001", T1, &note(n)).unwrap(),
            u64::from(n)
        );
        if n % 10 == 0 {
            s.append_event("b-0002", T1, &note(n)).unwrap();
        }
    }
    let later = s.events_since("a-0001", 50).unwrap();
    assert_eq!(
        later.iter().map(|e| e.seq).collect::<Vec<_>>(),
        (51..=100).collect::<Vec<_>>()
    );
    assert_eq!(later[0].event, note(51));
    assert_eq!(s.events_since("b-0002", 0).unwrap().len(), 10);
    assert!(s.events_since("a-0001", u64::MAX).unwrap().is_empty());
}

#[test]
fn recover_interrupts_only_unfinished_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    for (id, state) in [
        ("run-0001", TaskState::Running),
        ("needs-0002", TaskState::NeedsYou),
        ("land-0003", TaskState::Landed),
        ("drop-0004", TaskState::Dropped),
        ("ready-0005", TaskState::Ready),
    ] {
        s.insert_task(&new_task(id, AgentKind::Claude)).unwrap();
        s.set_state(id, state, T0).unwrap();
    }
    let mut ids = s.recover(T1).unwrap();
    ids.sort();
    assert_eq!(ids, ["needs-0002", "run-0001"]);
    let run = s.task("run-0001").unwrap();
    assert_eq!(
        (run.state, run.ended_at.as_deref()),
        (TaskState::Interrupted, Some(T1))
    );
    let landed = s.task("land-0003").unwrap();
    assert_eq!(
        (landed.state, landed.ended_at.as_deref()),
        (TaskState::Landed, Some(T0))
    );
    let ready = s.task("ready-0005").unwrap();
    assert_eq!(
        (ready.state, ready.ended_at.as_deref()),
        (TaskState::Ready, None),
        "a Ready task runs nothing and must survive a restart"
    );
    assert!(s.recover(T1).unwrap().is_empty());
}

/// A message continues a task that ended, so its end is the last one.
#[test]
fn a_task_that_runs_again_has_not_ended() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    s.insert_task(&new_task("again", AgentKind::Claude))
        .unwrap();
    s.set_state("again", TaskState::Stopped, T0).unwrap();
    s.set_state("again", TaskState::Queued, T0).unwrap();
    assert_eq!(s.task("again").unwrap().ended_at, None);
    s.set_state("again", TaskState::Failed, T1).unwrap();
    assert_eq!(s.task("again").unwrap().ended_at.as_deref(), Some(T1));
}

#[test]
fn recovery_returns_a_task_that_was_ready_before_to_ready() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    // The core stopped while the agent worked on a reply to a Ready task.
    s.insert_task(&new_task("replied", AgentKind::Claude))
        .unwrap();
    s.append_event("replied", T0, &TaskEvent::State(TaskState::Ready))
        .unwrap();
    s.set_state("replied", TaskState::Running, T0).unwrap();
    let card = Card {
        id: "replied:1".into(),
        task: "replied".into(),
        kind: CardKind::Risk,
    };
    s.open_card(&card, T0).unwrap();

    assert!(s.recover(T1).unwrap().is_empty());
    let t = s.task("replied").unwrap();
    assert_eq!((t.state, t.ended_at), (TaskState::Ready, None));
    assert_eq!(s.open_cards("replied").unwrap(), [card]);
    let events = s.events_since("replied", 1).unwrap();
    assert!(
        matches!(&events[0].event, TaskEvent::Note(n) if n.contains("Send it again")),
        "{events:?}"
    );
    assert_eq!(events[1].event, TaskEvent::State(TaskState::Ready));
}

/// The agent's work is committed before the check starts, so a core that dies during the check
/// loses only the check: also for a task that was never Ready.
#[test]
fn recovery_returns_a_task_whose_check_was_cut_short_to_ready() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    for id in ["first", "replied"] {
        s.insert_task(&new_task(id, AgentKind::Claude)).unwrap();
    }
    s.append_event("replied", T0, &TaskEvent::State(TaskState::Ready))
        .unwrap();
    for id in ["first", "replied"] {
        s.set_final_commit(id, "abc", Some(Overall::Failed), T0)
            .unwrap();
        s.set_state(id, TaskState::Checking, T0).unwrap();
    }
    assert!(s.recover(T1).unwrap().is_empty());
    for (id, since) in [("first", 0), ("replied", 1)] {
        let t = s.task(id).unwrap();
        assert_eq!((t.state, t.ended_at), (TaskState::Ready, None), "{id}");
        assert_eq!(t.overall, Some(Overall::Failed), "{id}");
        let events = s.events_since(id, since).unwrap();
        assert_eq!(events.len(), 2, "{id}: {events:?}");
        assert!(
            matches!(&events[0].event, TaskEvent::Note(n) if n.contains("check")),
            "{events:?}"
        );
        assert_eq!(events[1].event, TaskEvent::State(TaskState::Ready));
    }
}

#[test]
fn recovery_closes_pending_cards_and_records_the_interruption_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    for (task, state) in [
        ("new", TaskState::NeedsYou),
        ("legacy", TaskState::Interrupted),
    ] {
        s.insert_task(&new_task(task, AgentKind::Fake)).unwrap();
        s.set_state(task, state, T0).unwrap();
        s.append_event(task, T0, &TaskEvent::State(TaskState::NeedsYou))
            .unwrap();
        for suffix in ["answered", "pending"] {
            s.open_card(
                &Card {
                    id: format!("{task}:{suffix}"),
                    task: task.into(),
                    kind: CardKind::Risk,
                },
                T0,
            )
            .unwrap();
        }
        s.answer_card(
            &format!("{task}:answered"),
            Answer::AllowOnce,
            "user",
            "tui",
            T0,
        )
        .unwrap();
    }

    assert_eq!(s.recover(T1).unwrap(), ["new"]);
    assert!(s.recover(T1).unwrap().is_empty());
    for (task, ended) in [("new", T1), ("legacy", T0)] {
        assert!(
            s.open_cards(task).unwrap().is_empty(),
            "{task} has an open card"
        );
        let answers = s.answered_cards(task).unwrap();
        assert_eq!(answers.len(), 2);
        assert_eq!(
            (answers[0].1, answers[0].2.as_str()),
            (Answer::AllowOnce, "user")
        );
        assert_eq!(
            (answers[1].1, answers[1].2.as_str()),
            (Answer::Deny, "igris")
        );
        assert_eq!(
            s.events_since(task, 1).unwrap(),
            [StoredEvent {
                seq: 2,
                at: ended.into(),
                event: TaskEvent::State(TaskState::Interrupted),
            }]
        );
    }
}

#[test]
fn a_failed_recovery_can_be_retried_without_losing_the_transition() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    s.insert_task(&new_task("task", AgentKind::Fake)).unwrap();
    let observer = rusqlite::Connection::open(db(&dir)).unwrap();
    observer
        .execute_batch(
            "CREATE TRIGGER refuse_event BEFORE INSERT ON events
        BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
        )
        .unwrap();
    assert!(s.recover(T1).is_err());
    assert_eq!(s.task("task").unwrap().state, TaskState::Queued);
    observer.execute_batch("DROP TRIGGER refuse_event").unwrap();
    assert_eq!(s.recover(T1).unwrap(), ["task"]);
}

#[test]
fn unknown_user_version_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    drop(Store::open(&db(&dir)).unwrap());
    rusqlite::Connection::open(db(&dir))
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    match Store::open(&db(&dir)) {
        Err(StoreError::UnknownVersion {
            found: 99,
            known: 2,
        }) => {}
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("opened a database from a newer IGris"),
    }
}

#[test]
fn a_card_is_answered_once() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    s.insert_task(&new_task("t-0001", AgentKind::Fake)).unwrap();
    s.open_card(
        &Card {
            id: "c1".into(),
            task: "t-0001".into(),
            kind: CardKind::Risk,
        },
        T0,
    )
    .unwrap();
    assert!(
        s.answer_card("c1", Answer::Deny, "user", "tui", T1)
            .unwrap()
    );
    assert!(
        !s.answer_card("c1", Answer::AllowOnce, "user", "tui", T1)
            .unwrap()
    );
    assert!(
        !s.answer_card("nope", Answer::AllowOnce, "user", "tui", T1)
            .unwrap()
    );
    assert!(s.open_cards("t-0001").unwrap().is_empty());
    let answered = s.answered_cards("t-0001").unwrap();
    assert_eq!(answered.len(), 1);
    let (card, answer, by) = &answered[0];
    assert_eq!(
        (card.id.as_str(), *answer, by.as_str()),
        ("c1", Answer::Deny, "user"),
        "the first answer, and who gave it"
    );
    assert!(matches!(card.kind, CardKind::Risk));
}

#[test]
fn missing_task_and_foreign_keys_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    assert!(matches!(s.task("ghost"), Err(StoreError::NoTask(_))));
    assert!(matches!(
        s.set_state("ghost", TaskState::Running, T0),
        Err(StoreError::NoTask(_))
    ));
    assert!(s.append_event("ghost", T0, &note(1)).is_err());
}

#[cfg(unix)]
#[test]
fn database_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&db(&dir)).unwrap();
    s.insert_task(&new_task("t-0001", AgentKind::Fake)).unwrap();
    for f in ["igris.db", "igris.db-wal"] {
        let mode = std::fs::metadata(dir.path().join(f))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{f}");
    }
}

#[test]
fn a_database_from_before_child_tasks_keeps_its_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let path = db(&dir);
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../migrations/0001.sql"))
        .unwrap();
    old.execute_batch(
        r#"INSERT INTO repos (id, path) VALUES (1, '/r/app');
           INSERT INTO tasks (id, repo_id, text, mode_sent, agent, state, created_at, updated_at)
           VALUES ('old-0001', 1, 'Old', 'build', '{"type":"fake"}', 'ready', 'T', 'T');
           PRAGMA user_version = 1;"#,
    )
    .unwrap();
    drop(old);

    let s = Store::open(&path).unwrap();
    assert_eq!(s.task("old-0001").unwrap().parent, None);
    let mut child = new_task("child-0002", AgentKind::Fake);
    child.parent = Some(("old-0001".into(), "c0ffee".into()));
    s.insert_task(&child).unwrap();
    let children = s.children("old-0001").unwrap();
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].parent.as_deref(), Some("old-0001"));
    assert_eq!(children[0].base_commit.as_deref(), Some("c0ffee"));
    assert!(s.children("child-0002").unwrap().is_empty());
}
