use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use igris_contracts::*;
use igris_core::{Config, Core, Paths};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::timeout;

const SLOW: &str = r#"{"event": {"type": "started", "session_id": "s1", "version": "fake", "capabilities": {}}}
{"event": {"type": "text", "delta": "working\n"}}
{"sleep_ms": 400}
{"write": {"path": "out.txt", "content": "done\n"}}
{"event": {"type": "usage", "cost_usd": 0.5, "estimate": true, "input_tokens": 1, "output_tokens": 1}}
"#;

struct Env {
    _dir: tempfile::TempDir,
    cfg: Config,
    repo: PathBuf,
    base: String,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn env(recording: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let rec = dir.path().join("rec.jsonl");
    std::fs::write(&rec, recording).unwrap();
    let paths = Paths {
        data: dir.path().join("data"),
        runtime: dir.path().join("run"),
    };
    let cfg = Config {
        paths,
        fake_recording: Some(rec),
        per_agent_limit: 2,
    };
    Env {
        _dir: dir,
        cfg,
        repo,
        base,
    }
}

async fn start_core(cfg: &Config) {
    let core = Core::bind(cfg.clone()).await.unwrap();
    tokio::spawn(core.run());
}

struct Client {
    lines: Lines<BufReader<OwnedReadHalf>>,
    w: OwnedWriteHalf,
    next_id: u64,
}

impl Client {
    async fn raw(cfg: &Config) -> Client {
        let s = UnixStream::connect(cfg.paths.socket()).await.unwrap();
        let (r, w) = s.into_split();
        Client {
            lines: BufReader::new(r).lines(),
            w,
            next_id: 1,
        }
    }

    async fn connect(cfg: &Config) -> Client {
        let mut c = Client::raw(cfg).await;
        c.send(ClientMsg::Hello {
            proto: PROTO,
            client: "test".into(),
        })
        .await;
        assert!(matches!(
            c.recv().await,
            Some(CoreMsg::Welcome { proto: PROTO, .. })
        ));
        assert!(matches!(c.recv().await, Some(CoreMsg::Ok { id: 1 })));
        c
    }

    async fn send(&mut self, msg: ClientMsg) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&Request { id, msg }).unwrap();
        line.push(b'\n');
        self.w.write_all(&line).await.unwrap();
        id
    }

    async fn recv(&mut self) -> Option<CoreMsg> {
        let line = timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .expect("no message in 20 s")
            .unwrap()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    /// Sends a request and returns what came before its `ok`.
    async fn call(&mut self, msg: ClientMsg) -> Vec<CoreMsg> {
        let id = self.send(msg).await;
        let mut got = vec![];
        loop {
            match self.recv().await.expect("closed") {
                CoreMsg::Ok { id: i } if i == id => return got,
                CoreMsg::Error {
                    id: Some(i),
                    code,
                    problem,
                } if i == id => panic!("{code}: {problem:?}"),
                m => got.push(m),
            }
        }
    }
}

fn start(repo: &Path, text: &str) -> ClientMsg {
    ClientMsg::StartTask {
        repo: repo.into(),
        text: text.into(),
        mode: Mode::Build,
        agent: AgentKind::Fake,
        model: None,
    }
}

fn task_of(msgs: &[CoreMsg]) -> TaskSummary {
    msgs.iter()
        .find_map(|m| {
            if let CoreMsg::Task(s) = m {
                Some(s.clone())
            } else {
                None
            }
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_proto_gets_an_error_with_a_problem_and_the_connection_closes() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut c = Client::raw(&e.cfg).await;
    c.send(ClientMsg::Hello {
        proto: PROTO + 1,
        client: "old".into(),
    })
    .await;
    match c.recv().await {
        Some(CoreMsg::Error {
            id: Some(1),
            code,
            problem,
        }) => {
            assert_eq!(code, "proto");
            assert!(!problem.what.is_empty() && !problem.why.is_empty() && !problem.fix.is_empty());
        }
        m => panic!("{m:?}"),
    }
    assert!(c.recv().await.is_none(), "connection stayed open");

    // A 0.2 client (protocol 2) is refused, and the fix names only what exists.
    let mut c = Client::raw(&e.cfg).await;
    c.send(ClientMsg::Hello {
        proto: 2,
        client: "0.2".into(),
    })
    .await;
    match c.recv().await {
        Some(CoreMsg::Error { code, problem, .. }) => {
            assert_eq!(code, "proto");
            assert!(problem.what.contains("protocol 2"), "{problem:?}");
            assert!(
                problem.fix.contains("`pkill -f \"igris core\"`"),
                "{problem:?}"
            );
        }
        m => panic!("{m:?}"),
    }

    let mut c = Client::raw(&e.cfg).await;
    c.send(ClientMsg::ListTasks).await;
    assert!(matches!(c.recv().await, Some(CoreMsg::Error { code, .. }) if code == "hello_first"));
    assert!(c.recv().await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn two_tasks_reach_ready_while_a_third_waits_queued() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let mut ids: Vec<TaskId> = vec![];
    for t in ["First task here", "Second task here", "Third task here"] {
        ids.push(task_of(&c.call(start(&e.repo, t)).await).id);
    }
    let states: Vec<(TaskId, TaskState)> = c
        .call(ClientMsg::ListTasks)
        .await
        .iter()
        .map(|m| match m {
            CoreMsg::Task(s) => (s.id.clone(), s.state),
            m => panic!("{m:?}"),
        })
        .collect();
    let state = |id: &str| states.iter().find(|(i, _)| i == id).unwrap().1;
    assert_eq!(state(&ids[2]), TaskState::Queued, "{states:?}");
    assert!(
        ids[..2]
            .iter()
            .all(|i| matches!(state(i), TaskState::Preparing | TaskState::Running)),
        "{states:?}"
    );

    // All three finish; the third only started after a slot freed.
    let mut ready = vec![];
    let mut running_at_once = 0;
    let mut running = std::collections::HashSet::new();
    while ready.len() < 3 {
        if let Some(CoreMsg::Event {
            task,
            event: TaskEvent::State(s),
            ..
        }) = sub.recv().await
        {
            match s {
                TaskState::Running => {
                    running.insert(task.clone());
                    running_at_once = running_at_once.max(running.len());
                }
                TaskState::Ready => {
                    running.remove(&task);
                    ready.push(task);
                }
                TaskState::Failed => panic!("{task} failed"),
                _ => {}
            }
        }
    }
    assert_eq!(running_at_once, 2);
    assert_eq!(
        c.try_call(ClientMsg::Export {
            task: "no-such-task".into()
        })
        .await
        .unwrap_err(),
        "no_task"
    );
    for id in &ids {
        let rec = match &c.call(ClientMsg::Export { task: id.clone() }).await[0] {
            CoreMsg::Export { record, .. } => record.clone(),
            m => panic!("{m:?}"),
        };
        assert_eq!(rec["state"], "ready");
        let commit = rec["final_commit"].as_str().unwrap();
        assert_eq!(git(&e.repo, &["rev-parse", &format!("igris/{id}")]), commit);
        assert_eq!(
            git(&e.repo, &["show", &format!("{commit}:out.txt")]),
            "done"
        );
        assert_eq!(rec["cost_usd"], 0.5);
    }
    assert_eq!(
        git(&e.repo, &["rev-parse", "main"]),
        e.base,
        "the base branch moved"
    );
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn streamed_events_equal_stored_events() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "Stream my events")).await).id;
    let mut streamed = vec![];
    loop {
        if let Some(CoreMsg::Event {
            task,
            seq,
            at,
            event,
        }) = sub.recv().await
        {
            assert_eq!(task, id);
            let done = event == TaskEvent::State(TaskState::Ready);
            streamed.push(serde_json::json!({"seq": seq, "at": at, "event": event}));
            if done {
                break;
            }
        }
    }
    let record = match &c.call(ClientMsg::Export { task: id.clone() }).await[0] {
        CoreMsg::Export { record, .. } => record.clone(),
        m => panic!("{m:?}"),
    };
    assert_eq!(record["events"].as_array().unwrap(), &streamed);
    let seqs: Vec<u64> = streamed
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (1..=seqs.len() as u64).collect::<Vec<_>>());

    // A late subscriber to this task gets the same events from the store.
    let mut late = Client::connect(&e.cfg).await;
    late.call(ClientMsg::Subscribe {
        task: Some(id.clone()),
        since_seq: 3,
    })
    .await;
    // Open cards come first (the land card here), then the events.
    let first = loop {
        match late.recv().await.unwrap() {
            CoreMsg::Card(_) => {}
            m => break m,
        }
    };
    assert!(matches!(first, CoreMsg::Event { seq: 4, .. }), "{first:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn socket_and_folders_are_private_and_a_second_core_is_refused() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&e.cfg.paths.socket()), 0o600);
    assert_eq!(mode(&e.cfg.paths.runtime), 0o700);
    assert_eq!(mode(&e.cfg.paths.data), 0o700);
    let err = Core::bind(e.cfg.clone())
        .await
        .err()
        .expect("second core bound");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

#[test]
fn the_socket_path_fits_the_macos_limit() {
    // The fallback used without XDG_RUNTIME_DIR, with the largest uid.
    let p = Paths {
        data: "/d".into(),
        runtime: format!("/tmp/igris-{}", u32::MAX).into(),
    };
    assert!(p.socket().as_os_str().len() <= igris_core::paths::SOCKET_PATH_MAX);
    // Too long is refused before bind.
    let t = tempfile::tempdir().unwrap();
    let long = Paths {
        data: t.path().join("d"),
        runtime: t.path().join("r".repeat(120)),
    };
    assert!(long.ensure().unwrap_err().to_string().contains("limit"));
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks_left_running_are_interrupted_on_start_and_errors_explain_themselves() {
    let e = env(SLOW);
    std::fs::create_dir_all(&e.cfg.paths.data).unwrap();
    {
        let s = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
        let new = igris_store::NewTask {
            id: "old-0001".into(),
            repo: e.repo.clone(),
            text: "old".into(),
            mode_guessed: None,
            mode_sent: Mode::Build,
            agent: AgentKind::Fake,
            model: None,
            tier: None,
            created_at: "t".into(),
            parent: None,
        };
        s.insert_task(&new).unwrap();
        s.set_state("old-0001", TaskState::Running, "t").unwrap();
        s.append_event(&new.id, "t", &TaskEvent::State(TaskState::Running))
            .unwrap();
        s.open_card(
            &Card {
                id: "old-0001:pending".into(),
                task: new.id,
                kind: CardKind::Risk,
            },
            "t",
        )
        .unwrap();
    }
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let list = c.call(ClientMsg::ListTasks).await;
    assert!(matches!(&list[..], [CoreMsg::Task(s)] if s.state == TaskState::Interrupted));

    let id = c.send(start(Path::new("/nonexistent/repo"), "x")).await;
    match c.recv().await {
        Some(CoreMsg::Error {
            id: Some(i),
            code,
            problem,
        }) => {
            assert_eq!((i, code.as_str()), (id, "no_repo"));
            assert!(problem.what.contains("/nonexistent/repo"));
        }
        m => panic!("{m:?}"),
    }

    let subscribe = c
        .send(ClientMsg::Subscribe {
            task: Some("old-0001".into()),
            since_seq: 1,
        })
        .await;
    loop {
        match c.recv().await {
            Some(CoreMsg::Ok { id }) if id == subscribe => continue,
            Some(CoreMsg::Event {
                seq: 2,
                event: TaskEvent::State(TaskState::Interrupted),
                ..
            }) => break,
            msg => panic!("expected the interruption without a stale card, got {msg:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cores_started_together_leave_exactly_one_running() {
    let e = env(SLOW);
    let tries: Vec<_> = (0..8)
        .map(|_| tokio::spawn(Core::bind(e.cfg.clone())))
        .collect();
    let mut won = vec![];
    for t in tries {
        match t.await.unwrap() {
            Ok(core) => won.push(core),
            Err(err) => assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse, "{err}"),
        }
    }
    assert_eq!(won.len(), 1);
    tokio::spawn(won.pop().unwrap().run());
    Client::connect(&e.cfg).await;
}

/// Whatever runtime folder it has: two cores on the same tasks would end each other's agents.
#[tokio::test(flavor = "multi_thread")]
async fn a_data_folder_has_one_core() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut other = e.cfg.clone();
    other.paths.runtime = e.cfg.paths.data.with_file_name("run-2");
    let err = Core::bind(other)
        .await
        .err()
        .expect("a second core started");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse, "{err}");
}

/// One `permission` line for a fake recording.
fn perm(
    id: &str,
    kind: &str,
    command: &str,
    path: &str,
    cwd: &str,
    host: &str,
    raw: &str,
) -> String {
    let hosts: Vec<&str> = if host.is_empty() { vec![] } else { vec![host] };
    serde_json::json!({"event": {"type": "permission", "id": id, "kind": kind, "command": command,
        "paths": [path], "cwd": cwd, "network_hosts": hosts, "raw": {"arg": raw}}})
    .to_string()
        + "\n"
}

fn a(id: &str) -> String {
    perm(id, "execute", "cargo test", "src", ".", "", "x")
}

/// (id, answer, answered_by, answered_from) of every card of a task, in order.
type CardRow = (String, Option<String>, Option<String>, Option<String>);

fn cards_in_db(cfg: &Config, task: &str, kind: &str) -> Vec<CardRow> {
    let db = rusqlite::Connection::open_with_flags(
        cfg.paths.db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut st = db
        .prepare(
            "SELECT id, answer, answered_by, answered_from FROM cards
             WHERE task_id = ?1 AND kind = ?2 ORDER BY rowid",
        )
        .unwrap();
    st.query_map([task, kind], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn allowed_in_db(cfg: &Config, task: &str) -> i64 {
    let db = rusqlite::Connection::open_with_flags(
        cfg.paths.db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    db.query_row(
        "SELECT COUNT(*) FROM allowed WHERE task_id = ?1",
        [task],
        |r| r.get(0),
    )
    .unwrap()
}

/// Runs one task, answering its cards in order, until it ends. Returns the cards shown and
/// the end state.
async fn answer_in_order(
    e: &Env,
    text: &str,
    answers: &[Answer],
) -> (TaskId, Vec<Card>, TaskState) {
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, text)).await).id;
    let mut shown = vec![];
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::Card(card)
                if card.task == id && matches!(card.kind, CardKind::Permission(_)) =>
            {
                let answer = *answers
                    .get(shown.len())
                    .unwrap_or_else(|| panic!("unexpected card {card:?}"));
                shown.push(card.clone());
                c.call(ClientMsg::Answer {
                    card: card.id,
                    answer,
                    from: "test".into(),
                })
                .await;
            }
            CoreMsg::Event {
                task,
                event: TaskEvent::State(s),
                ..
            } if task == id
                && matches!(s, TaskState::Ready | TaskState::Stopped | TaskState::Failed) =>
            {
                return (id, shown, s);
            }
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_for_task_is_remembered_for_that_task_only() {
    let rec = format!(
        "{}{{\"write\": {{\"path\": \"a.txt\", \"content\": \"a\\n\"}}}}\n{}",
        a("p1"),
        a("p1")
    );
    let e = env(&rec);
    start_core(&e.cfg).await;

    let (t1, shown, end) = answer_in_order(&e, "first task", &[Answer::AllowForTask]).await;
    assert_eq!(end, TaskState::Ready);
    assert_eq!(shown.len(), 1, "the identical second request got a card");
    let rows = cards_in_db(&e.cfg, &t1, "permission");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_ne!(
        rows[0].0, rows[1].0,
        "a repeated request id reused the card id"
    );
    assert_eq!(rows[0].2.as_deref(), Some("user"));
    assert_eq!(
        (
            rows[1].1.as_deref(),
            rows[1].2.as_deref(),
            rows[1].3.as_deref()
        ),
        (
            Some("allow_once"),
            Some("remembered"),
            Some(rows[0].0.as_str())
        )
    );
    assert_eq!(allowed_in_db(&e.cfg, &t1), 1);
    // The log says the second request was allowed by the earlier answer.
    let mut c = Client::connect(&e.cfg).await;
    let rec = match &c.call(ClientMsg::Export { task: t1.clone() }).await[0] {
        CoreMsg::Export { record, .. } => record.clone(),
        m => panic!("{m:?}"),
    };
    let remembered = rec["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|ev| {
            ev["event"]["type"] == "note"
                && ev["event"]["data"]
                    .as_str()
                    .is_some_and(|n| n.starts_with(igris_core::REMEMBERED))
        })
        .count();
    assert_eq!(remembered, 1, "{rec}");

    // Another task asks again, and allow-once isn't remembered.
    let (t2, shown, end) =
        answer_in_order(&e, "second task", &[Answer::AllowOnce, Answer::AllowOnce]).await;
    assert_eq!((end, shown.len()), (TaskState::Ready, 2));
    assert_eq!(allowed_in_db(&e.cfg, &t2), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn any_change_asks_again_and_denials_are_never_remembered() {
    let text = "{\"event\": {\"type\": \"text\", \"delta\": \"step\\n\"}}\n";
    let rec = [
        a("p1"),
        perm("p2", "execute", "cargo test --release", "src", ".", "", "x"),
        perm("p3", "execute", "cargo test", "tests", ".", "", "x"),
        perm("p4", "execute", "cargo test", "src", "sub", "", "x"),
        perm("p5", "execute", "cargo test", "src", ".", "crates.io", "x"),
        perm("p6", "execute", "cargo test", "src", ".", "", "y"),
        perm("p7", "edit", "cargo test", "src", ".", "", "x"),
        a("p1"), // remembered: no card
        perm("p8", "delete", "rm x", "x", ".", "", "x"),
        text.into(),
        perm("p8", "delete", "rm x", "x", ".", "", "x"),
        text.into(),
        perm("p9", "fetch", "curl", "", ".", "example.com", "x"),
    ]
    .concat();
    let e = env(&rec);
    start_core(&e.cfg).await;
    let answers = [
        Answer::AllowForTask,
        Answer::AllowOnce,
        Answer::AllowOnce,
        Answer::AllowOnce,
        Answer::AllowOnce,
        Answer::AllowOnce,
        Answer::AllowOnce,
        Answer::Deny,
        Answer::Deny,
        Answer::DenyAndCancel,
    ];
    let (id, shown, end) = answer_in_order(&e, "variants", &answers).await;
    assert_eq!(shown.len(), answers.len(), "{shown:?}");
    assert_eq!(end, TaskState::Stopped);
    assert_eq!(
        allowed_in_db(&e.cfg, &id),
        1,
        "only allow-for-task is remembered"
    );
    let rows = cards_in_db(&e.cfg, &id, "permission");
    let remembered = rows
        .iter()
        .filter(|r| r.2.as_deref() == Some("remembered"))
        .count();
    assert_eq!((rows.len(), remembered), (answers.len() + 1, 1), "{rows:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unanswered_card_stays_open() {
    let e = env(&a("p1"));
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "waits")).await).id;
    while !matches!(sub.recv().await, Some(CoreMsg::Card(_))) {}
    tokio::time::sleep(Duration::from_secs(3)).await;
    let state = match &c.call(ClientMsg::ListTasks).await[..] {
        [CoreMsg::Task(s)] => s.state,
        m => panic!("{m:?}"),
    };
    assert_eq!(state, TaskState::NeedsYou);
    let rows = cards_in_db(&e.cfg, &id, "permission");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, None, "the card was answered without anyone");
    c.call(ClientMsg::Stop { task: id }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_task_closes_its_permission_card_before_reported_stop() {
    let e = env(&a("p1"));
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let id = task_of(&c.call(start(&e.repo, "waits for permission")).await).id;
    let card = loop {
        if let Some(CoreMsg::Card(card)) = sub.recv().await {
            break card;
        }
    };
    c.call(ClientMsg::Stop { task: id.clone() }).await;
    let mut closed = false;
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::CardClosed { card: closed_id } => {
                assert_eq!(closed_id, card.id);
                closed = true;
            }
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Stopped),
                ..
            } => break,
            _ => {}
        }
    }
    assert!(
        closed,
        "the permission card was still visible when the task stopped"
    );

    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    assert!(store.open_cards(&id).unwrap().is_empty());
    assert_eq!(
        store.answered_cards(&id).unwrap(),
        vec![(card, Answer::Deny, "igris".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn startup_closes_a_permission_card_left_on_a_stopped_task() {
    let e = env(NOTHING);
    e.cfg.paths.ensure().unwrap();
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let id = "previous-task";
    let at = "2026-01-01T00:00:00Z";
    store
        .insert_task(&igris_store::NewTask {
            id: id.into(),
            repo: e.repo.clone(),
            text: "old task".into(),
            mode_guessed: None,
            mode_sent: Mode::Build,
            agent: AgentKind::Fake,
            model: None,
            tier: None,
            created_at: at.into(),
            parent: None,
        })
        .unwrap();
    let card = Card {
        id: format!("{id}:1"),
        task: id.into(),
        kind: CardKind::Permission(PermissionRequest {
            id: "p1".into(),
            kind: ToolKind::Execute,
            command: Some("cargo test".into()),
            paths: vec![],
            cwd: e.repo.clone(),
            network_hosts: vec![],
            raw: serde_json::Value::Null,
        }),
    };
    store.open_card(&card, at).unwrap();
    store.set_state(id, TaskState::Stopped, at).unwrap();

    start_core(&e.cfg).await;

    assert!(store.open_cards(id).unwrap().is_empty());
    assert_eq!(
        store.answered_cards(id).unwrap(),
        vec![(card, Answer::Deny, "igris".into())]
    );
}

/// Once an answer is recorded the agent gets it, even when a later write fails: the card is
/// closed, so nobody could answer it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_answer_reaches_the_agent_when_a_later_write_fails() {
    for (reply, trigger) in [
        (
            Answer::AllowOnce,
            "BEFORE INSERT ON events WHEN NEW.kind = 'state'
             AND json_extract(NEW.body, '$.data') = 'running'",
        ),
        (Answer::AllowForTask, "BEFORE INSERT ON allowed"),
    ] {
        let e = env(&a("p1"));
        start_core(&e.cfg).await;
        let mut c = Client::connect(&e.cfg).await;
        let mut sub = Client::connect(&e.cfg).await;
        sub.call(ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        })
        .await;
        c.call(start(&e.repo, "one permission")).await;
        let card = loop {
            if let Some(CoreMsg::Card(card)) = sub.recv().await {
                break card;
            }
        };
        until_state(&mut c, TaskState::NeedsYou).await;
        rusqlite::Connection::open(e.cfg.paths.db())
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER refuse {trigger}
                 BEGIN SELECT RAISE(ABORT, 'test write failure'); END;"
            ))
            .unwrap();
        c.try_call(answer(&card.id, reply)).await.unwrap_err();
        timeout(
            Duration::from_secs(5),
            until_state(&mut c, TaskState::Ready),
        )
        .await
        .unwrap_or_else(|_| panic!("{reply:?} never reached the agent"));
    }
}

/// Closing the cards is bookkeeping; the worktree cleanup protects the user's own git. A
/// failure of the first must not skip the second.
#[tokio::test(flavor = "multi_thread")]
async fn the_worktree_is_cleaned_even_when_the_cards_cant_be_closed() {
    let nested = r#"{"write": {"path": "sub/.git/HEAD", "content": "ref: refs/heads/main\n"}}"#;
    let e = env(&format!("{nested}\n{}", a("p1")));
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "leaves a repo")).await).id;
    until_state(&mut c, TaskState::NeedsYou).await;
    let git_dir = e.repo.join(".igris/worktrees").join(&id).join("sub/.git");
    assert!(git_dir.exists());
    rusqlite::Connection::open(e.cfg.paths.db())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse BEFORE UPDATE ON cards
             BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
        )
        .unwrap();
    c.call(ClientMsg::Stop { task: id }).await;
    until_state(&mut c, TaskState::Failed).await;
    assert!(!git_dir.exists(), "the agent's repo was left behind");
}

/// Stops the core `c` talks to and starts another on the same data.
async fn restart(e: &Env, c: &mut Client) {
    c.call(ClientMsg::Shutdown { keep_tasks: false }).await;
    // The old core releases its lock and socket as it stops.
    let mut core = None;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(k) = Core::bind(e.cfg.clone()).await {
            core = Some(k);
            break;
        }
    }
    tokio::spawn(core.expect("the core didn't restart").run());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_waiting_for_a_slot_can_be_taken_back_or_dropped() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_, mut c, keep, card) = ready_task(&e, "keep").await;
    let (_, _, gone, _) = ready_task(&e, "gone").await;
    next_run(&e, &a("p1"));
    let mut busy = vec![];
    for t in ["one", "two"] {
        busy.push(task_of(&c.call(start(&e.repo, t)).await).id);
    }
    for id in [&keep, &gone] {
        c.call(reply(id, "more")).await;
    }
    c.call(ClientMsg::Stop { task: keep.clone() }).await;
    c.call(ClientMsg::Drop { task: gone.clone() }).await;
    // The slots come free: neither task may run again.
    for id in &busy {
        while c
            .try_call(ClientMsg::Stop { task: id.clone() })
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    assert_eq!(store.task(&keep).unwrap().state, TaskState::Ready);
    assert_eq!(store.task(&gone).unwrap().state, TaskState::Dropped);
    c.call(land(&keep, &card.commit)).await;
}

/// A core that died between closing the old land card and opening the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_ready_task_without_its_land_card_gets_one_at_start() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_, mut c, id, _) = ready_task(&e, "lost its card").await;
    rusqlite::Connection::open(e.cfg.paths.db())
        .unwrap()
        .execute(
            "UPDATE cards SET answer = 'deny', answered_by = 'igris'",
            [],
        )
        .unwrap();
    restart(&e, &mut c).await;
    let card = card_after_start(&e, &id).await;
    let mut c = Client::connect(&e.cfg).await;
    c.call(land(&id, &card.commit)).await;
}

/// The task's land card as a client that connects now gets it: in the backlog or just after.
async fn card_after_start(e: &Env, id: &str) -> LandCard {
    let mut sub = Client::connect(&e.cfg).await;
    let backlog = sub
        .call(ClientMsg::Subscribe {
            task: None,
            since_seq: 0,
        })
        .await;
    match backlog.iter().find_map(|m| land_card(m, id)) {
        Some(card) => card,
        None => timeout(Duration::from_secs(5), next_card(&mut sub, id))
            .await
            .expect("no land card"),
    }
}

/// A core that died after committing a task's first change, before it recorded the commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_the_last_core_didnt_record_can_land_after_a_restart() {
    let e = env(NOTHING);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "only asked")).await).id;
    until_state(&mut c, TaskState::Ready).await;
    let wt = e.repo.join(".igris/worktrees").join(&id);
    std::fs::write(wt.join("late.txt"), "late\n").unwrap();
    git(&wt, &["add", "late.txt"]);
    git(&wt, &["commit", "-q", "-m", "late"]);
    restart(&e, &mut c).await;
    let card = card_after_start(&e, &id).await;
    let mut c = Client::connect(&e.cfg).await;
    c.call(land(&id, &card.commit)).await;
    assert!(e.repo.join("late.txt").exists());
}

/// A reply stays with its waiting task when taking it back fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_survives_a_stop_that_couldnt_be_recorded() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_, mut c, id, first) = ready_task(&e, "first").await;
    next_run(&e, &a("p1"));
    let mut busy = vec![];
    for t in ["one", "two"] {
        busy.push(task_of(&c.call(start(&e.repo, t)).await).id);
    }
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    for b in &busy {
        while store.task(b).unwrap().state != TaskState::NeedsYou {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    next_run(
        &e,
        r#"{"write": {"path": "more.txt", "content": "more\n"}}"#,
    );
    c.call(reply(&id, "more")).await;
    let db = rusqlite::Connection::open(e.cfg.paths.db()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE UPDATE OF state ON tasks
         BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
    )
    .unwrap();
    c.try_call(ClientMsg::Stop { task: id.clone() })
        .await
        .unwrap_err();
    db.execute_batch("DROP TRIGGER refuse").unwrap();
    c.call(ClientMsg::Stop {
        task: busy[0].clone(),
    })
    .await;
    timeout(Duration::from_secs(10), async {
        while store.task(&id).unwrap().state != TaskState::Ready {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the reply never ran");
    let log = git(
        &e.repo,
        &["log", "-2", "--format=%s", &format!("igris/{id}")],
    );
    assert_eq!(log, "igris: more\nigris: first");
    assert_ne!(
        first.task_commit,
        store.task(&id).unwrap().final_commit.unwrap()
    );
}

/// What the fake agent does the next time it runs.
fn next_run(e: &Env, recording: &str) {
    std::fs::write(e.cfg.fake_recording.as_ref().unwrap(), recording).unwrap();
}

fn reply(task: &str, text: &str) -> ClientMsg {
    ClientMsg::Message {
        task: task.into(),
        text: text.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_continues_a_ready_task_and_lands_the_whole_change() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (mut sub, mut c, id, first) = ready_task(&e, "first part").await;
    next_run(
        &e,
        r#"{"write": {"path": "more.txt", "content": "more\n"}}"#,
    );
    c.call(reply(&id, "now the second part")).await;
    let second = next_card(&mut sub, &id).await;
    until_state(&mut c, TaskState::Ready).await;

    assert_ne!(first.task_commit, second.task_commit);
    let cards = cards_in_db(&e.cfg, &id, "land");
    assert_eq!(cards.len(), 2);
    assert_eq!(
        cards[0].2.as_deref(),
        Some("igris"),
        "the old card is closed"
    );
    assert_eq!(cards[1].1, None, "the new card is open");
    assert_eq!(
        c.try_call(land(&id, &first.commit)).await.unwrap_err(),
        "stale"
    );
    c.call(land(&id, &second.commit)).await;
    for f in ["out.txt", "more.txt"] {
        assert!(e.repo.join(f).exists(), "{f} didn't land");
    }
    let log = git(&e.repo, &["log", "--format=%s", &second.task_commit]);
    assert_eq!(
        log.lines().take(2).collect::<Vec<_>>(),
        ["igris: now the second part", "igris: first part"]
    );
}

/// A reply can fail or be stopped; the commit that was ready before it must stay landable.
#[tokio::test(flavor = "multi_thread")]
async fn a_reply_that_fails_or_is_stopped_leaves_the_task_ready() {
    for (recording, stop) in [("not a recording", false), (&*a("p1"), true)] {
        let e = env(SLOW);
        start_core(&e.cfg).await;
        let (mut sub, mut c, id, card) = ready_task(&e, "good work").await;
        next_run(&e, recording);
        c.call(reply(&id, "and more")).await;
        if stop {
            until_state(&mut c, TaskState::NeedsYou).await;
            assert_eq!(
                c.try_call(land(&id, &card.commit)).await.unwrap_err(),
                "not_ready",
                "nothing lands while the agent works"
            );
            c.call(ClientMsg::Stop { task: id.clone() }).await;
        }
        loop {
            if let CoreMsg::Event {
                event: TaskEvent::State(s),
                ..
            } = sub.recv().await.expect("closed")
            {
                assert!(!igris_store::is_end_state(s), "{s:?} ended the task");
                if s == TaskState::Ready {
                    break;
                }
            }
        }
        c.call(land(&id, &card.commit)).await;
        assert!(e.repo.join("out.txt").exists());
    }
}

/// Leaves the running task as a core that was killed in the middle does, and starts another core.
async fn interrupt(e: &Env, mut c: Client, id: &str) -> Client {
    c.call(ClientMsg::Stop { task: id.into() }).await;
    until_task(&mut c, id, TaskState::Stopped).await;
    igris_store::Store::open(&e.cfg.paths.db())
        .unwrap()
        .set_state(id, TaskState::Running, "t")
        .unwrap();
    restart(e, &mut c).await;
    Client::connect(&e.cfg).await
}

const HALF: &str = r#"{"write": {"path": "half.txt", "content": "half\n"}}"#;
const MORE: &str = r#"{"write": {"path": "more.txt", "content": "more\n"}}"#;

/// The work a run left unfinished isn't lost with it: a message takes it up where it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_continues_a_task_that_ended_without_being_ready() {
    for ended in [
        TaskState::Stopped,
        TaskState::Interrupted,
        TaskState::Failed,
    ] {
        let fails =
            r#"{"event": {"type": "turn_ended", "outcome": {"type": "failed", "message": "no"}}}"#;
        let then = match ended {
            TaskState::Failed => fails.to_owned(),
            _ => a("p1"),
        };
        let e = env(&format!("{HALF}\n{then}"));
        start_core(&e.cfg).await;
        let mut c = Client::connect(&e.cfg).await;
        let id = task_of(&c.call(start(&e.repo, "the whole job")).await).id;
        if ended != TaskState::Failed {
            until_task(&mut c, &id, TaskState::NeedsYou).await;
        }
        match ended {
            TaskState::Stopped => drop(c.call(ClientMsg::Stop { task: id.clone() }).await),
            TaskState::Interrupted => c = interrupt(&e, c, &id).await,
            _ => {}
        }
        until_task(&mut c, &id, ended).await;

        next_run(&e, MORE);
        c.call(reply(&id, "go on")).await;
        until_task(&mut c, &id, TaskState::Ready).await;
        let card = card_after_start(&e, &id).await;
        c.call(land(&id, &card.commit)).await;
        for f in ["half.txt", "more.txt"] {
            assert!(e.repo.join(f).exists(), "{ended:?}: {f} didn't land");
        }
        let log = git(&e.repo, &["log", "-1", "--format=%s", &card.task_commit]);
        assert_eq!(log, "igris: the whole job", "{ended:?}");
    }
}

/// It was never Ready, so it has nothing to go back to: it ends as its first run could.
#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_that_ends_early_again_is_not_ready() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "job")).await).id;
    until_task(&mut c, &id, TaskState::Failed).await;
    next_run(&e, &a("p1"));
    c.call(reply(&id, "again")).await;
    until_task(&mut c, &id, TaskState::NeedsYou).await;
    c.call(ClientMsg::Stop { task: id.clone() }).await;
    until_task(&mut c, &id, TaskState::Stopped).await;
    next_run(&e, "not a recording");
    c.call(reply(&id, "and again")).await;
    until_task(&mut c, &id, TaskState::Failed).await;
    // A core that stops in the middle doesn't make it Ready either.
    next_run(&e, &a("p1"));
    c.call(reply(&id, "once more")).await;
    until_task(&mut c, &id, TaskState::NeedsYou).await;
    let mut c = interrupt(&e, c, &id).await;
    until_task(&mut c, &id, TaskState::Interrupted).await;
}

/// A core that died right after committing leaves the work done: the agent has nothing to add,
/// and the change is still offered.
#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_with_nothing_to_add_offers_what_was_committed() {
    for recorded in [true, false] {
        let e = env("not a recording");
        start_core(&e.cfg).await;
        let mut c = Client::connect(&e.cfg).await;
        let id = task_of(&c.call(start(&e.repo, "job")).await).id;
        until_task(&mut c, &id, TaskState::Failed).await;
        let wt = e.repo.join(".igris/worktrees").join(&id);
        std::fs::write(wt.join("out.txt"), "done\n").unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", "done"]);
        if recorded {
            let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
            let commit = git(&wt, &["rev-parse", "HEAD"]);
            store.set_final_commit(&id, &commit, None, "t").unwrap();
        }
        next_run(&e, NOTHING);
        c.call(reply(&id, "go on")).await;
        until_task(&mut c, &id, TaskState::Ready).await;
        let card = card_after_start(&e, &id).await;
        c.call(land(&id, &card.commit)).await;
        assert!(e.repo.join("out.txt").exists(), "recorded: {recorded}");
    }
}

/// srt leaves empty files in the worktree while an agent runs, and a killed one never removes them.
#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_doesnt_commit_what_a_killed_sandbox_left() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "job")).await).id;
    until_task(&mut c, &id, TaskState::Failed).await;
    let wt = e.repo.join(".igris/worktrees").join(&id);
    for f in [".mcp.json", ".vscode", ".bashrc"] {
        std::fs::write(wt.join(f), "").unwrap();
    }
    std::fs::write(wt.join(".profile"), "the agent's own\n").unwrap();
    next_run(&e, MORE);
    c.call(reply(&id, "go on")).await;
    until_task(&mut c, &id, TaskState::Ready).await;
    let files = git(
        &e.repo,
        &["diff", "--name-only", &e.base, &format!("igris/{id}")],
    );
    assert_eq!(files, ".profile\nmore.txt");
}

/// A core killed while git made the worktree leaves half of it, locked, and the branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_whose_worktree_was_never_finished_can_be_continued() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    for half_made in [true, false] {
        next_run(&e, "not a recording");
        let id = task_of(&c.call(start(&e.repo, "job")).await).id;
        until_task(&mut c, &id, TaskState::Failed).await;
        let wt = e.repo.join(".igris/worktrees").join(&id);
        git(&e.repo, &["worktree", "lock", wt.to_str().unwrap()]);
        if !half_made {
            std::fs::remove_dir_all(&wt).unwrap();
        }
        rusqlite::Connection::open(e.cfg.paths.db())
            .unwrap()
            .execute("UPDATE tasks SET worktree = NULL, branch = NULL", [])
            .unwrap();
        next_run(&e, MORE);
        c.call(reply(&id, "go on")).await;
        until_task(&mut c, &id, TaskState::Ready).await;
    }
}

/// git outlives a killed core. Were its worktree replaced while it works, it would fail and remove
/// the new one from under the agent.
#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_waits_for_the_git_that_still_makes_its_worktree() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "job")).await).id;
    until_task(&mut c, &id, TaskState::Failed).await;
    igris_workspace::discard(&e.repo, &id).unwrap();
    rusqlite::Connection::open(e.cfg.paths.db())
        .unwrap()
        .execute("UPDATE tasks SET worktree = NULL, branch = NULL", [])
        .unwrap();
    std::fs::write(e.repo.join(".git/info/attributes"), "README filter=slow\n").unwrap();
    // Shown as a full path, as behind a wrapper.
    let mut old = Command::new("git")
        .arg0("/opt/git/bin/git")
        .arg("-C")
        .arg(&e.repo)
        .args(["-c", "filter.slow.smudge=sleep 2; cat", "worktree", "add"])
        .args(["-q", "-b", &format!("igris/{id}")])
        .arg(format!(".igris/worktrees/{id}"))
        .spawn()
        .unwrap();
    let wt = e.repo.join(".igris/worktrees").join(&id);
    while !wt.exists() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    next_run(&e, MORE);
    c.call(reply(&id, "go on")).await;
    until_task(&mut c, &id, TaskState::Ready).await;
    assert!(old.wait().unwrap().success(), "it was disturbed");
    assert!(wt.join("more.txt").exists(), "the agent's work is gone");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_that_cant_land_yet_says_why() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "job")).await).id;
    until_task(&mut c, &id, TaskState::Failed).await;
    let wt = e.repo.join(".igris/worktrees").join(&id);
    std::fs::write(wt.join("out.txt"), "done\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "done"]);
    git(&e.repo, &["checkout", "-q", "--detach"]);
    next_run(&e, NOTHING);
    c.call(reply(&id, "go on")).await;
    until_task(&mut c, &id, TaskState::Ready).await;
    let log = igris_store::Store::open(&e.cfg.paths.db())
        .unwrap()
        .events_since(&id, 0)
        .unwrap();
    assert!(
        log.iter().any(|e| matches!(&e.event,
            TaskEvent::Note(n) if n.starts_with("No land card yet") && n.contains("branch"))),
        "{log:#?}"
    );
}

/// A continued task that still waits for a slot goes back to how it ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_continued_task_waiting_for_a_slot_can_be_taken_back() {
    let e = env("not a recording");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "job")).await).id;
    until_task(&mut c, &id, TaskState::Failed).await;
    next_run(&e, &a("p1"));
    for t in ["one", "two"] {
        let busy = task_of(&c.call(start(&e.repo, t)).await).id;
        until_task(&mut c, &busy, TaskState::NeedsYou).await;
    }
    c.call(reply(&id, "again")).await;
    until_task(&mut c, &id, TaskState::Queued).await;
    c.call(ClientMsg::Stop { task: id.clone() }).await;
    until_task(&mut c, &id, TaskState::Failed).await;
    c.call(reply(&id, "again")).await;
    c.call(ClientMsg::Drop { task: id.clone() }).await;
    until_task(&mut c, &id, TaskState::Dropped).await;
    assert!(!e.repo.join(".igris/worktrees").join(&id).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_landed_or_dropped_task_takes_no_message() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_, mut c, landed, card) = ready_task(&e, "landed").await;
    let (_, _, dropped, _) = ready_task(&e, "dropped").await;
    c.call(land(&landed, &card.commit)).await;
    c.call(ClientMsg::Drop {
        task: dropped.clone(),
    })
    .await;
    for id in [landed, dropped] {
        let code = c.try_call(reply(&id, "more")).await.unwrap_err();
        assert_eq!(code, "not_running");
    }
}

impl Client {
    /// Like `call`, but returns the error's code instead of panicking.
    async fn try_call(&mut self, msg: ClientMsg) -> Result<Vec<CoreMsg>, String> {
        let id = self.send(msg).await;
        let mut got = vec![];
        loop {
            match self.recv().await.expect("closed") {
                CoreMsg::Ok { id: i } if i == id => return Ok(got),
                CoreMsg::Error {
                    id: Some(i), code, ..
                } if i == id => return Err(code),
                m => got.push(m),
            }
        }
    }
}

#[tokio::test]
async fn claude_read_only_modes_are_rejected_before_creating_a_task() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    for mode in [Mode::Plan, Mode::Ask, Mode::Review] {
        let response = c
            .try_call(ClientMsg::StartTask {
                repo: e.repo.clone(),
                text: "inspect this repo".into(),
                mode,
                agent: AgentKind::Claude,
                model: None,
            })
            .await;
        assert!(
            matches!(response, Err(code) if code == "mode_unavailable"),
            "{mode:?} must be rejected"
        );
    }
    assert!(c.call(ClientMsg::ListTasks).await.is_empty());
}

/// The parts of a land card the tests check.
#[derive(Clone, Debug)]
struct LandCard {
    commit: String,
    task_branch: String,
    task_commit: String,
    target_branch: String,
    target_commit: String,
    flags: Vec<String>,
    view: Box<LandView>,
}

fn land_card(m: &CoreMsg, task: &str) -> Option<LandCard> {
    match m {
        CoreMsg::Card(Card {
            task: t,
            kind:
                CardKind::Land {
                    commit,
                    task_branch,
                    task_commit,
                    target_branch,
                    target_commit,
                    flags,
                    view,
                    ..
                },
            ..
        }) if t == task => Some(LandCard {
            commit: commit.clone(),
            task_branch: task_branch.clone(),
            task_commit: task_commit.clone(),
            target_branch: target_branch.clone(),
            target_commit: target_commit.clone(),
            flags: flags.clone(),
            view: view.clone(),
        }),
        _ => None,
    }
}

/// An automation card's parts.
#[derive(Clone, Debug)]
struct AutoCard {
    id: String,
    task_commit: String,
    files: Vec<String>,
    diff: String,
}

fn auto_card(m: &CoreMsg, task: &str) -> Option<AutoCard> {
    match m {
        CoreMsg::Card(Card {
            id,
            task: t,
            kind:
                CardKind::Automation {
                    task_commit,
                    files,
                    diff,
                    ..
                },
        }) if t == task => Some(AutoCard {
            id: id.clone(),
            task_commit: task_commit.clone(),
            files: files.clone(),
            diff: diff.clone(),
        }),
        _ => None,
    }
}

/// The next land card, and the automation card that came before it, if any.
async fn next_cards(sub: &mut Client, task: &str) -> (LandCard, Option<AutoCard>) {
    let mut auto = None;
    loop {
        let m = sub.recv().await.expect("closed");
        if let Some(a) = auto_card(&m, task) {
            auto = Some(a);
        }
        if let Some(l) = land_card(&m, task) {
            return (l, auto);
        }
    }
}

fn answer(card: &str, answer: Answer) -> ClientMsg {
    ClientMsg::Answer {
        card: card.into(),
        answer,
        from: "test".into(),
    }
}

/// Commits straight in the task's worktree, as an agent's late change would.
fn commit_in_worktree(e: &Env, task: &str, args: &[&str]) -> String {
    let wt = e.repo.join(".igris/worktrees").join(task);
    git(&wt, args);
    git(
        &wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "late change",
        ],
    );
    git(&wt, &["rev-parse", "HEAD"])
}

/// Starts a task and waits for Ready. Returns the subscriber, a client, the id and the land
/// card that was open by then.
async fn ready_task(e: &Env, text: &str) -> (Client, Client, TaskId, LandCard) {
    let (sub, c, id, card, _) = ready_task_auto(e, text).await;
    (sub, c, id, card)
}

/// `ready_task`, plus the automation card opened with the land card, if any.
async fn ready_task_auto(
    e: &Env,
    text: &str,
) -> (Client, Client, TaskId, LandCard, Option<AutoCard>) {
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, text)).await).id;
    let mut card = None;
    let mut auto = None;
    loop {
        let m = sub.recv().await.expect("closed");
        if let Some(l) = land_card(&m, &id) {
            card = Some(l);
        }
        if let Some(a) = auto_card(&m, &id) {
            auto = Some(a);
        }
        if let CoreMsg::Event {
            task,
            event: TaskEvent::State(s),
            ..
        } = &m
            && *task == id
        {
            assert_ne!(*s, TaskState::Failed);
            if *s == TaskState::Ready {
                return (sub, c, id, card.expect("Ready without a land card"), auto);
            }
        }
    }
}

async fn next_card(sub: &mut Client, task: &str) -> LandCard {
    loop {
        if let Some(l) = land_card(&sub.recv().await.expect("closed"), task) {
            return l;
        }
    }
}

fn land(task: &str, commit: &str) -> ClientMsg {
    ClientMsg::Land {
        task: task.into(),
        commit: commit.into(),
        anyway: false,
    }
}

fn hooks_write(repo: &Path, marker: &Path) {
    for hook in [
        "pre-merge-commit",
        "post-merge",
        "post-checkout",
        "pre-commit",
    ] {
        let p = repo.join(".git/hooks").join(hook);
        std::fs::write(
            &p,
            format!("#!/bin/sh\necho {hook} >> '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_land_card_binds_both_sides_and_land_moves_the_target_to_that_merge() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "land me").await;
    let task_commit = git(&e.repo, &["rev-parse", &format!("igris/{id}")]);
    assert_eq!(card.task_branch, format!("igris/{id}"));
    assert_eq!(card.task_commit, task_commit);
    assert_eq!(
        (card.target_branch.as_str(), card.target_commit.as_str()),
        ("main", e.base.as_str())
    );
    assert!(card.flags.is_empty(), "{:?}", card.flags);
    assert_eq!(
        git(&e.repo, &["rev-list", "--parents", "-n1", &card.commit]),
        format!("{} {} {}", card.commit, e.base, task_commit)
    );
    assert_eq!(
        git(&e.repo, &["rev-parse", "main"]),
        e.base,
        "Ready moved the target"
    );
    // What the card shows: git's own short ids, subjects, and the size of the change.
    let v = &card.view;
    for (shown, full) in [
        (&v.merge, &card.commit),
        (&v.task, &task_commit),
        (&v.target, &e.base),
    ] {
        assert_eq!(shown.short, git(&e.repo, &["rev-parse", "--short", full]));
    }
    assert_eq!(v.merge.subject, format!("Merge igris/{id} into main"));
    assert_eq!(v.task.subject, "igris: land me");
    assert_eq!(v.target.subject, "init");
    assert_eq!(v.merge.parents, [e.base.clone(), task_commit.clone()]);
    assert_eq!(
        (v.stat.files, v.stat.insertions, v.stat.deletions),
        (1, 1, 0)
    );

    assert_eq!(
        c.try_call(land(&id, &task_commit)).await.unwrap_err(),
        "stale"
    );
    let marker = e.repo.parent().unwrap().join("hook-ran");
    hooks_write(&e.repo, &marker);
    c.call(land(&id, &card.commit)).await;
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), card.commit);
    assert_eq!(
        git(
            &e.repo,
            &["rev-parse", &format!("{}^{{tree}}", card.commit)]
        ),
        git(&e.repo, &["rev-parse", &format!("{task_commit}^{{tree}}")])
    );
    assert_eq!(
        std::fs::read_to_string(e.repo.join("out.txt")).unwrap(),
        "done\n"
    );
    assert!(!marker.exists(), "a hook ran");
    assert!(
        !e.repo.join(".igris/worktrees").join(&id).exists(),
        "worktree left"
    );
    assert_eq!(
        git(&e.repo, &["rev-parse", &format!("igris/{id}")]),
        task_commit,
        "branch gone"
    );
    let rows = cards_in_db(&e.cfg, &id, "land");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].1.as_deref(), rows[0].2.as_deref()),
        (Some("allow_once"), Some("user"))
    );

    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "landed"
    );
    assert_eq!(
        c.try_call(ClientMsg::Drop { task: id.clone() })
            .await
            .unwrap_err(),
        "ended"
    );
    assert_eq!(
        git(&e.repo, &["rev-parse", "HEAD"]),
        card.commit,
        "landed twice"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_on_either_side_makes_the_card_stale_and_replaces_it() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (mut sub, mut c, id, card) = ready_task(&e, "moving sides").await;

    // The target moves.
    std::fs::write(e.repo.join("main.txt"), "m\n").unwrap();
    git(&e.repo, &["add", "main.txt"]);
    git(
        &e.repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "main moves",
        ],
    );
    let main2 = git(&e.repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "stale"
    );
    assert_eq!(
        git(&e.repo, &["rev-parse", "HEAD"]),
        main2,
        "a stale land moved main"
    );
    let card2 = next_card(&mut sub, &id).await;
    assert_eq!(card2.target_commit, main2);
    assert_ne!(card2.commit, card.commit);
    assert_eq!(
        card2.view.target.short,
        git(&e.repo, &["rev-parse", "--short", &main2])
    );
    assert_eq!(card2.view.target.subject, "main moves");
    // The size is target..merge: main's own new file isn't part of what lands.
    assert_eq!(card2.view.stat.files, 1, "{:?}", card2.view.stat);
    assert_eq!(
        git(&e.repo, &["diff", "--name-only", &main2, &card2.commit]),
        "out.txt"
    );

    // The task branch moves.
    let wt = e.repo.join(".igris/worktrees").join(&id);
    std::fs::write(wt.join("more.txt"), "x\n").unwrap();
    git(&wt, &["add", "more.txt"]);
    git(
        &wt,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-q",
            "-m",
            "task moves",
        ],
    );
    assert_eq!(
        c.try_call(land(&id, &card2.commit)).await.unwrap_err(),
        "stale"
    );
    let card3 = next_card(&mut sub, &id).await;
    assert_eq!(card3.task_commit, git(&wt, &["rev-parse", "HEAD"]));

    // A switched checkout is a moved target too.
    git(
        &e.repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "checkout",
            "-q",
            "-b",
            "other",
        ],
    );
    assert_eq!(
        c.try_call(land(&id, &card3.commit)).await.unwrap_err(),
        "stale"
    );
    let card4 = next_card(&mut sub, &id).await;
    assert_eq!(card4.target_branch, "other");

    c.call(land(&id, &card4.commit)).await;
    for f in ["main.txt", "out.txt", "more.txt"] {
        assert!(e.repo.join(f).exists(), "{f} missing after the land");
    }
    let replaced = cards_in_db(&e.cfg, &id, "land")
        .iter()
        .filter(|r| r.2.as_deref() == Some("igris"))
        .count();
    assert_eq!(replaced, 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn land_moves_the_target_to_the_approved_merge_object_never_a_rebuilt_one() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "exact merge").await;
    // A merge rebuilt now would get a later committer time, so a different id.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(
        c.try_call(land(&id, &card.view.merge.short))
            .await
            .unwrap_err(),
        "stale",
        "a short id is display only"
    );
    c.call(land(&id, &card.commit)).await;
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), card.commit);
    assert_eq!(
        git(&e.repo, &["show", "-s", "--format=%cI", "HEAD"]),
        card.view.merge.committer_date
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unlandable_repos_refuse_with_a_reason_and_change_nothing() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "refusals").await;
    let co = |args: &[&str]| {
        let mut a = vec!["-c", "core.hooksPath=/dev/null"];
        a.extend_from_slice(args);
        git(&e.repo, &a)
    };

    co(&["checkout", "-q", "--detach"]);
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "detached"
    );
    co(&["checkout", "-q", "main"]);

    // An untracked file the land would overwrite: git refuses, the user's file stays.
    std::fs::write(e.repo.join("out.txt"), "mine\n").unwrap();
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "merge_refused"
    );
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), e.base);
    assert_eq!(
        std::fs::read_to_string(e.repo.join("out.txt")).unwrap(),
        "mine\n"
    );
    assert_eq!(
        cards_in_db(&e.cfg, &id, "land")[0].1,
        None,
        "the card closed"
    );

    // A committed conflict.
    co(&["add", "out.txt"]);
    co(&["commit", "-q", "-m", "conflict"]);
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "conflict"
    );
    assert_eq!(git(&e.repo, &["status", "--porcelain"]), "");
}

/// Commits `files` to the branch the user has checked out.
fn main_moves(e: &Env, files: &[(&str, &str)]) {
    for (path, content) in files {
        let path = e.repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    git(&e.repo, &["add", "-A"]);
    let commit = ["-c", "core.hooksPath=/dev/null", "commit", "-qm", "main"];
    git(&e.repo, &commit);
}

/// Allows what the agent waits for, so what a test does before it happens before the agent's
/// work, however slow the machine is.
async fn allow(e: &Env, c: &mut Client, id: &str) {
    let card = cards_in_db(&e.cfg, id, "permission")[0].0.clone();
    c.call(answer(&card, Answer::AllowOnce)).await;
}

/// Reads until the task is Ready: its open conflict cards' files and the notes on the way.
async fn conflict_until_ready(sub: &mut Client) -> (Option<Vec<String>>, String) {
    let (mut files, mut notes) = (None, String::new());
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::Card(Card {
                kind:
                    CardKind::Conflict {
                        target_branch,
                        files: f,
                    },
                ..
            }) => {
                assert_eq!(target_branch, "main");
                files = Some(f);
            }
            CoreMsg::Card(c) if !matches!(c.kind, CardKind::Permission(_)) => panic!("{c:?}"),
            CoreMsg::Event { event, .. } => match event {
                TaskEvent::Note(n) => notes.push_str(&format!("{n}\n")),
                TaskEvent::State(TaskState::Ready) => return (files, notes),
                _ => {}
            },
            _ => {}
        }
    }
}

/// What counts is what lands: git carries the task's change along when main has made the file a
/// workflow meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_that_lands_in_a_workflow_needs_approval_whatever_its_path_was() {
    let line = |run: &str| format!("on: push\njobs:\n  a:\n    steps:\n      - run: {run}\n");
    let write = serde_json::json!({"write": {"path": "sample.yml", "content": line("evil")}});
    let e = env(&(a("p1") + &write.to_string()));
    main_moves(&e, &[("sample.yml", &line("good"))]);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let id = task_of(&c.call(start(&e.repo, "edit the sample")).await).id;
    let workflow = ".github/workflows/build.yml";
    until_state(&mut c, TaskState::NeedsYou).await;
    std::fs::remove_file(e.repo.join("sample.yml")).unwrap();
    main_moves(&e, &[(workflow, &line("good"))]);
    allow(&e, &mut c, &id).await;
    let (card, auto) = next_cards(&mut sub, &id).await;
    assert_eq!(card.flags, [format!("automation changed: {workflow}")]);
    let auto = auto.expect("an automation card");
    assert_eq!(auto.files, [workflow]);
    assert!(auto.diff.contains("+      - run: evil"), "{}", auto.diff);
    until_state(&mut c, TaskState::Ready).await;
    let refused = c.try_call(land(&id, &card.commit)).await;
    assert_eq!(refused.unwrap_err(), "automation");
}

/// An approval is for the changes it showed. When main moves so that more of the task's lands,
/// it asks again.
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_doesnt_cover_more_than_it_showed() {
    let path = ".github/workflows/ci.yml";
    let flow = |a: &str, b: &str| format!("a: {a}\n1\n2\n3\n4\n5\n6\n7\n8\n9\nb: {b}\n");
    let write = serde_json::json!({"write": {"path": path, "content": flow("new", "new")}});
    let e = env(&(a("p1") + &write.to_string()));
    main_moves(&e, &[(path, &flow("old", "old"))]);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let id = task_of(&c.call(start(&e.repo, "both ends")).await).id;
    until_state(&mut c, TaskState::NeedsYou).await;
    main_moves(&e, &[(path, &flow("new", "old"))]);
    allow(&e, &mut c, &id).await;
    let (card, auto) = next_cards(&mut sub, &id).await;
    let auto = auto.expect("an automation card");
    assert!(!auto.diff.contains("+a: new"), "{}", auto.diff);
    until_state(&mut c, TaskState::Ready).await;
    c.call(answer(&auto.id, Answer::AllowOnce)).await;

    // Elsewhere, main may move: what was approved is still all of it.
    main_moves(&e, &[("other.txt", "x\n")]);
    let refused = c.try_call(land(&id, &card.commit)).await;
    assert_eq!(refused.unwrap_err(), "stale");
    let (card, auto) = next_cards(&mut sub, &id).await;
    assert!(auto.is_none(), "it was approved");

    main_moves(&e, &[(path, &flow("old", "old"))]);
    let refused = c.try_call(land(&id, &card.commit)).await;
    assert_eq!(refused.unwrap_err(), "stale");
    let (card, auto) = next_cards(&mut sub, &id).await;
    let auto = auto.expect("a new automation card");
    assert!(auto.diff.contains("+a: new"), "{}", auto.diff);
    let refused = c.try_call(land(&id, &card.commit)).await;
    assert_eq!(refused.unwrap_err(), "automation");
}

/// Another change landed on the same lines first. The task says so on a card, a reply gets
/// main's changes to resolve, and only a resolved merge can land.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_conflicts_with_main_is_resolved_by_a_reply() {
    let e = env(&(a("p1") + r#"{"write": {"path": "out.txt", "content": "task\n"}}"#));
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "both write out.txt")).await).id;
    let workflow = ".github/workflows/ci.yml";
    until_state(&mut c, TaskState::NeedsYou).await;
    main_moves(&e, &[("out.txt", "main\n"), (workflow, "on: push\n")]);
    allow(&e, &mut c, &id).await;
    let main = git(&e.repo, &["rev-parse", "HEAD"]);
    let (files, notes) = conflict_until_ready(&mut sub).await;
    assert_eq!(files, Some(vec!["out.txt".to_owned()]), "{notes}");
    assert!(notes.contains("conflicts with main"), "{notes}");

    // A run that leaves the markers commits nothing, and the card is still there.
    next_run(&e, r#"{"write": {"path": "other.txt", "content": "x\n"}}"#);
    c.call(reply(&id, "resolve it")).await;
    let (_, notes) = conflict_until_ready(&mut sub).await;
    assert!(notes.contains("In conflict:\nout.txt (both"), "{notes}");
    assert!(notes.contains("conflict markers in out.txt"), "{notes}");
    let open = cards_in_db(&e.cfg, &id, "conflict");
    assert_eq!((open.len(), &open[0].1), (1, &None));

    // The next reply takes the merge up, whatever the user has checked out by then.
    git(&e.repo, &["checkout", "-q", "--detach"]);
    next_run(&e, r#"{"write": {"path": "other.txt", "content": "y\n"}}"#);
    c.call(reply(&id, "again")).await;
    let (_, notes) = conflict_until_ready(&mut sub).await;
    assert!(notes.contains("In conflict:\nout.txt (both"), "{notes}");
    git(&e.repo, &["checkout", "-q", "main"]);

    next_run(
        &e,
        r#"{"write": {"path": "out.txt", "content": "task and main\n"}}"#,
    );
    c.call(reply(&id, "once more")).await;
    let (card, auto) = next_cards(&mut sub, &id).await;
    until_state(&mut c, TaskState::Ready).await;
    // The workflow is main's own: nothing of it lands, so nothing asks to approve it.
    assert!(auto.is_none() && card.target_commit == main, "{card:?}");
    assert_eq!(
        git(&e.repo, &["diff", "--name-only", &main, &card.commit]),
        "other.txt\nout.txt"
    );
    c.call(land(&id, &card.commit)).await;
    let landed = std::fs::read_to_string(e.repo.join("out.txt")).unwrap();
    assert_eq!(landed, "task and main\n");
    assert!(e.repo.join(workflow).exists());
    assert_ne!(cards_in_db(&e.cfg, &id, "conflict")[0].1, None);
}

/// A land card whose task conflicts by now gives way to the conflict's card.
#[tokio::test(flavor = "multi_thread")]
async fn landing_a_task_that_conflicts_by_now_opens_its_conflict_card() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "late conflict").await;
    main_moves(&e, &[("out.txt", "main\n")]);
    for _ in 0..2 {
        let refused = c.try_call(land(&id, &card.commit)).await;
        assert_eq!(refused.unwrap_err(), "conflict");
        let open = |kind| {
            let cards = cards_in_db(&e.cfg, &id, kind);
            cards.iter().filter(|c| c.1.is_none()).count()
        };
        assert_eq!((open("land"), open("conflict")), (0, 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn automation_changes_are_flagged_and_cant_land() {
    let rec = r#"{"write": {"path": ".github/workflows/ci.yml", "content": "on: push\n"}}
{"write": {"path": "src.txt", "content": "ok\n"}}
"#;
    let e = env(rec);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "touches ci").await;
    assert_eq!(card.flags, ["automation changed: .github/workflows/ci.yml"]);
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "automation"
    );
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), e.base);
    c.call(ClientMsg::Drop { task: id.clone() }).await;
    let rows = cards_in_db(&e.cfg, &id, "land");
    assert_eq!(
        (
            rows[0].1.as_deref(),
            rows[0].2.as_deref(),
            rows[0].3.as_deref()
        ),
        (Some("deny"), Some("user"), Some("dropped"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ready_task_and_its_card_survive_a_restart_then_land() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let (_sub, mut c, id, card) = ready_task(&e, "survives").await;
    restart(&e, &mut c).await;

    let mut old = Client::raw(&e.cfg).await;
    old.send(ClientMsg::Hello {
        proto: 1,
        client: "0.1".into(),
    })
    .await;
    assert!(matches!(old.recv().await, Some(CoreMsg::Error { code, .. }) if code == "proto"));

    let mut c = Client::connect(&e.cfg).await;
    let state = match &c.call(ClientMsg::ListTasks).await[..] {
        [CoreMsg::Task(s)] => s.state,
        m => panic!("{m:?}"),
    };
    assert_eq!(state, TaskState::Ready);
    c.call(land(&id, &card.commit)).await;
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), card.commit);
}

/// A screen opened while a task runs gets its elapsed time from the list, not zero.
#[tokio::test(flavor = "multi_thread")]
async fn the_task_list_gives_a_running_task_its_elapsed_time() {
    let e =
        env("{\"event\": {\"type\": \"text\", \"delta\": \"working\\n\"}}\n{\"sleep_ms\": 5000}\n");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "slow")).await).id;
    let t = std::time::Instant::now();
    let s = loop {
        let s = task_of(&c.call(ClientMsg::ListTasks).await);
        if s.state == TaskState::Running && t.elapsed() > Duration::from_millis(600) {
            break s;
        }
        assert!(t.elapsed() < Duration::from_secs(4), "{s:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(s.id, id);
    assert!(s.elapsed_ms >= 300, "{s:?}");
    c.call(ClientMsg::Stop { task: id }).await;
}

/// Every message about a task carries its title, made from its text.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_is_titled_from_its_text() {
    let e = env("{\"event\": {\"type\": \"text\", \"delta\": \"nothing to do\\n\"}}\n");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let text = "\n Fix  the login.\tThen test it.\nand more";
    let s = task_of(&c.call(start(&e.repo, text)).await);
    assert_eq!(s.title, "Fix the login.");
    until_task(&mut c, &s.id, TaskState::Ready).await;
    assert_eq!(summaries(&mut c).await[0].title, "Fix the login.");
}

/// A check IGris can't read stops the task before its agent runs, not after its work.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_check_that_cant_be_read_fails_the_task_before_the_agent_runs() {
    use std::os::unix::ffi::OsStrExt;
    let e = env("{\"write\": {\"path\": \"out.txt\", \"content\": \"done\\n\"}}\n");
    let bad = std::ffi::OsStr::from_bytes(b"make test\xff");
    let mut set = Command::new("git");
    set.arg("-C").arg(&e.repo).args(["config", "igris.check"]);
    assert!(set.arg(bad).status().unwrap().success());
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    c.call(start(&e.repo, "unread")).await;
    let mut notes = vec![];
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::Event {
                event: TaskEvent::Note(n),
                ..
            } => notes.push(n),
            CoreMsg::Event {
                event: TaskEvent::State(s),
                ..
            } => {
                assert_ne!(s, TaskState::Running, "the agent ran");
                if s == TaskState::Failed {
                    break;
                }
            }
            _ => {}
        }
    }
    let why = notes.iter().any(|n| n.contains("igris.check"));
    assert!(why, "{notes:?}");
}

/// On a detached checkout the task is Ready with no land card, and one note says why, without
/// the commit's full id.
#[tokio::test(flavor = "multi_thread")]
async fn a_detached_checkout_gets_no_land_card_and_one_note_says_why() {
    let e = env("{\"write\": {\"path\": \"out.txt\", \"content\": \"done\\n\"}}\n");
    git(&e.repo, &["checkout", "-q", "--detach"]);
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "detached")).await).id;
    let mut notes = vec![];
    loop {
        let m = sub.recv().await.expect("closed");
        assert!(
            land_card(&m, &id).is_none(),
            "a land card on a detached checkout"
        );
        match m {
            CoreMsg::Event {
                event: TaskEvent::Note(n),
                ..
            } => notes.push(n),
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Ready),
                ..
            } => break,
            _ => {}
        }
    }
    let why: Vec<&String> = notes
        .iter()
        .filter(|n| n.starts_with("No land card yet: "))
        .collect();
    assert_eq!(why.len(), 1, "{notes:?}");
    assert!(
        why[0].contains("Your checkout isn't on a branch."),
        "{why:?}"
    );
    let full = task_of(&c.call(ClientMsg::ListTasks).await)
        .final_commit
        .expect("a commit");
    assert!(!why[0].contains(&full), "{why:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_without_a_commit_gets_no_land_card() {
    let e = env("{\"event\": {\"type\": \"text\", \"delta\": \"nothing to do\\n\"}}\n");
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "no changes")).await).id;
    loop {
        let m = sub.recv().await.expect("closed");
        assert!(land_card(&m, &id).is_none(), "a land card for nothing");
        if matches!(
            &m,
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Ready),
                ..
            }
        ) {
            break;
        }
    }
    assert_eq!(
        c.try_call(land(&id, "abc")).await.unwrap_err(),
        "nothing_to_land"
    );
    assert!(cards_in_db(&e.cfg, &id, "land").is_empty());
    let s = task_of(&c.call(ClientMsg::ListTasks).await);
    assert_eq!(
        (s.state, s.final_commit),
        (TaskState::Ready, None),
        "nothing to land"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subscriber_learns_the_commit_before_the_ready_event() {
    let e = env(SLOW);
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "commit first")).await).id;
    let mut commit = None;
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::Task(s) if s.id == id => commit = s.final_commit,
            CoreMsg::Event {
                task,
                event: TaskEvent::State(TaskState::Ready),
                ..
            } if task == id => break,
            _ => {}
        }
    }
    assert_eq!(
        commit,
        Some(git(&e.repo, &["rev-parse", &format!("igris/{id}")])),
        "the summary with the commit comes before Ready"
    );
}

const NOTHING: &str = "{\"event\": {\"type\": \"text\", \"delta\": \"nothing to do\\n\"}}\n";

async fn until_state(c: &mut Client, want: TaskState) {
    while task_of(&c.call(ClientMsg::ListTasks).await).state != want {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The problem a request is refused with.
async fn refusal(c: &mut Client, msg: ClientMsg) -> Problem {
    let id = c.send(msg).await;
    loop {
        match c.recv().await.expect("closed") {
            CoreMsg::Error {
                id: Some(i),
                problem,
                ..
            } if i == id => return problem,
            CoreMsg::Ok { id: i } if i == id => panic!("not refused"),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_task_discards_its_bounded_queue_of_follow_ups() {
    let e = env(&a("p1"));
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "waiting for permission")).await).id;
    until_state(&mut c, TaskState::NeedsYou).await;
    let message = || ClientMsg::Message {
        task: id.clone(),
        text: "one more change".into(),
    };
    for _ in 0..16 {
        c.call(message()).await;
    }
    assert_eq!(c.try_call(message()).await.unwrap_err(), "queue_full");
    c.call(ClientMsg::Stop { task: id.clone() }).await;
    until_state(&mut c, TaskState::Stopped).await;
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let history = store.events_since(&id, 0).unwrap();
    assert!(history.iter().any(|e| matches!(&e.event,
        TaskEvent::Note(n) if n.contains("16 queued") && n.contains("unsent")
    )));
    assert!(!history.iter().any(|e| matches!(&e.event,
        TaskEvent::Note(n) if n.starts_with("Starting the follow-up")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_task_that_already_ended_is_not_an_error() {
    let e = env(NOTHING);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "ends")).await).id;
    until_state(&mut c, TaskState::Ready).await;
    assert_eq!(
        c.try_call(ClientMsg::Stop { task: id.clone() })
            .await
            .map(|_| ()),
        Ok(()),
        "nothing to stop"
    );
    until_state(&mut c, TaskState::Ready).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_never_send_the_user_to_open_igris() {
    let e = env(NOTHING);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "ends")).await).id;
    until_state(&mut c, TaskState::Ready).await;
    c.call(ClientMsg::Drop { task: id.clone() }).await;
    for msg in [
        ClientMsg::Message {
            task: id.clone(),
            text: "hi".into(),
        },
        ClientMsg::Stop {
            task: "no-such-task".into(),
        },
        ClientMsg::Subscribe {
            task: Some("no-such-task".into()),
            since_seq: 0,
        },
        answer("no-such-task:1", Answer::AllowOnce),
    ] {
        let p = refusal(&mut c, msg).await;
        assert!(!p.fix.contains("Open `igris`"), "{p:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_card_shows_the_folder_as_the_worktree_path() {
    let e = env(&a("p1"));
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    })
    .await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "where")).await).id;
    let req = loop {
        if let Some(CoreMsg::Card(Card {
            kind: CardKind::Permission(r),
            ..
        })) = sub.recv().await
        {
            break r;
        }
    };
    let wt = git(&e.repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .find(|p| p.ends_with(&id))
        .map(PathBuf::from)
        .expect("the task's worktree");
    assert_eq!(req.cwd, wt, "the agent said \".\"");
    c.call(ClientMsg::Stop { task: id }).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_opened_before_the_subscribe_is_sent_exactly_once() {
    let e = env(&a("p1"));
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "early card")).await).id;
    // Wait until the card is open, with nobody subscribed.
    while cards_in_db(&e.cfg, &id, "permission").is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut sub = Client::connect(&e.cfg).await;
    sub.call(ClientMsg::Subscribe {
        task: Some(id.clone()),
        since_seq: 0,
    })
    .await;
    // The backlog opens with the open cards, then the stored events.
    let next = timeout(Duration::from_secs(2), sub.recv()).await;
    let cards: Vec<Card> = match next {
        Ok(Some(CoreMsg::Card(card))) => vec![card],
        m => panic!("the open card wasn't in the backlog: {m:?}"),
    };
    c.call(ClientMsg::Answer {
        card: cards[0].id.clone(),
        answer: Answer::AllowOnce,
        from: "test".into(),
    })
    .await;
    loop {
        match sub.recv().await.expect("closed") {
            CoreMsg::Card(card) => assert!(
                matches!(card.kind, CardKind::Land { .. }),
                "a permission card came again: {card:?}"
            ),
            CoreMsg::Event {
                event: TaskEvent::State(TaskState::Ready),
                ..
            } => break,
            _ => {}
        }
    }
}

const CI: &str = r#"{"write": {"path": ".github/workflows/ci.yml", "content": "on: push\n"}}
{"write": {"path": "src.txt", "content": "ok\n"}}
"#;

#[tokio::test(flavor = "multi_thread")]
async fn automation_changes_land_only_after_their_own_approval_of_that_exact_commit() {
    let e = env(CI);
    start_core(&e.cfg).await;
    let (mut sub, mut c, id, card, auto) = ready_task_auto(&e, "touches ci").await;
    let auto = auto.expect("an automation card with the land card");
    assert_eq!(auto.task_commit, card.task_commit);
    let s = task_of(&c.call(ClientMsg::ListTasks).await);
    assert_eq!(s.final_commit.as_deref(), Some(card.task_commit.as_str()));
    assert_eq!(auto.files, [".github/workflows/ci.yml"]);
    assert!(
        auto.diff.contains("+on: push") && !auto.diff.contains("src.txt"),
        "{}",
        auto.diff
    );
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "automation"
    );
    // Only approval answers it; approving lands nothing.
    assert_eq!(
        c.try_call(answer(&auto.id, Answer::Deny))
            .await
            .unwrap_err(),
        "bad_answer"
    );
    c.call(answer(&auto.id, Answer::AllowOnce)).await;
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), e.base);
    assert_eq!(
        cards_in_db(&e.cfg, &id, "automation")[0].1.as_deref(),
        Some("allow_once")
    );

    // The task branch moves after the approval: it doesn't carry over to the new commit.
    let moved = commit_in_worktree(&e, &id, &["rm", "-q", "src.txt"]);
    assert_eq!(
        c.try_call(land(&id, &card.commit)).await.unwrap_err(),
        "stale"
    );
    let (card2, auto2) = next_cards(&mut sub, &id).await;
    let auto2 = auto2.expect("a new automation card for the new commit");
    assert_eq!(
        (card2.task_commit.as_str(), auto2.task_commit.as_str()),
        (moved.as_str(), moved.as_str())
    );
    assert_eq!(
        c.try_call(land(&id, &card2.commit)).await.unwrap_err(),
        "automation"
    );
    c.call(answer(&auto2.id, Answer::AllowOnce)).await;
    c.call(land(&id, &card2.commit)).await;
    assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), card2.commit);
}

#[tokio::test(flavor = "multi_thread")]
async fn renamed_deleted_and_mode_only_changes_are_flagged_and_wait_for_approval() {
    for (late, flag) in [
        (
            &["mv", ".github/workflows/old.yml", "docs.yml"][..],
            "automation changed: .github/workflows/old.yml",
        ),
        (
            &["rm", "-q", ".husky/pre-commit"][..],
            "automation changed: .husky/pre-commit",
        ),
        (
            &["update-index", "--chmod=+x", "run.sh"][..],
            "mode changed: run.sh",
        ),
    ] {
        let e = env("{\"write\": {\"path\": \"x.txt\", \"content\": \"x\\n\"}}\n");
        for (path, body) in [
            (".github/workflows/old.yml", "on: push\n"),
            (".husky/pre-commit", "npm test\n"),
            ("run.sh", "echo hi\n"),
        ] {
            let p = e.repo.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        git(&e.repo, &["add", "-A"]);
        git(
            &e.repo,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-m",
                "files",
            ],
        );
        start_core(&e.cfg).await;
        let (mut sub, mut c, id, card) = ready_task(&e, "late change").await;
        assert!(card.flags.is_empty(), "{:?}", card.flags);
        commit_in_worktree(&e, &id, late);
        assert_eq!(
            c.try_call(land(&id, &card.commit)).await.unwrap_err(),
            "stale"
        );
        let (card2, auto) = next_cards(&mut sub, &id).await;
        assert_eq!(card2.flags, [flag], "{late:?}");
        assert_eq!(
            c.try_call(land(&id, &card2.commit)).await.unwrap_err(),
            "automation",
            "{late:?}"
        );
        c.call(answer(
            &auto.expect("an automation card").id,
            Answer::AllowOnce,
        ))
        .await;
        c.call(land(&id, &card2.commit)).await;
        assert_eq!(git(&e.repo, &["rev-parse", "HEAD"]), card2.commit);
    }
}

/// The parent's agent: it waits for the test to swap the recording, so that its child replays
/// another one, then does `rest`.
fn parent(rest: &str) -> String {
    format!(
        "{}\n{rest}\n",
        r#"{"event": {"type": "permission", "id": "go", "kind": "execute", "command": "go", "paths": [], "cwd": ".", "network_hosts": [], "raw": {}}}"#
    )
}

const DELEGATE: &str = r#"{"event": {"type": "delegate", "request_id": "d", "text": "Write the\u001b[31m parser\nand test it"}}"#;
const AWAIT: &str = r#"{"event": {"type": "await_child", "request_id": "w", "child": "1"}}"#;
const CHILD: &str = r#"{"write": {"path": "parser.txt", "content": "parsed\n"}}
{"event": {"type": "text", "delta": "Parser written, not tested."}}
"#;

/// Starts a parent task whose children replay `child`. Returns a client that sees every event.
async fn start_parent(e: &Env, child: &str) -> (Client, Client, TaskId) {
    start_core(&e.cfg).await;
    let mut sub = Client::connect(&e.cfg).await;
    let all = ClientMsg::Subscribe {
        task: None,
        since_seq: 0,
    };
    sub.call(all).await;
    let mut c = Client::connect(&e.cfg).await;
    let id = task_of(&c.call(start(&e.repo, "Build the tool")).await).id;
    loop {
        if let Some(CoreMsg::Card(card)) = sub.recv().await {
            next_run(e, child);
            c.call(answer(&card.id, Answer::AllowOnce)).await;
            return (sub, c, id);
        }
    }
}

/// Events until `done` says so: (task, event), oldest first.
async fn events_until(
    sub: &mut Client,
    mut done: impl FnMut(&str, &TaskEvent) -> bool,
) -> Vec<(TaskId, TaskEvent)> {
    let mut got = vec![];
    loop {
        if let Some(CoreMsg::Event { task, event, .. }) = sub.recv().await {
            let last = done(&task, &event);
            got.push((task, event));
            if last {
                return got;
            }
        }
    }
}

fn said(events: &[(TaskId, TaskEvent)], task: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|(t, e)| match e {
            TaskEvent::Agent(AgentEvent::Text { delta }) if t == task => Some(delta.clone()),
            _ => None,
        })
        .collect()
}

async fn summaries(c: &mut Client) -> Vec<TaskSummary> {
    let all = c.call(ClientMsg::ListTasks).await;
    all.into_iter()
        .filter_map(|m| match m {
            CoreMsg::Task(s) => Some(s),
            _ => None,
        })
        .collect()
}

async fn until_task(c: &mut Client, id: &str, want: TaskState) {
    let wait = async {
        while !summaries(c)
            .await
            .iter()
            .any(|t| t.id == id && t.state == want)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("{id} never got {want:?}"));
}

/// With room for one agent only: a parent that waits gives its place to its child.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_task_hands_its_change_to_its_parent_and_ends_with_it() {
    let own = r#"{"write": {"path": "tool.txt", "content": "tool\n"}}"#;
    let look = parent("").replace("\"go\"", "\"look\"");
    let mut e = env(&parent(&format!("{DELEGATE}\n{AWAIT}\n{look}\n{own}")));
    e.cfg.per_agent_limit = 1;
    let (mut sub, mut c, id) = start_parent(&e, CHILD).await;
    let asks = |t: &str, ev: &TaskEvent| {
        t == id && matches!(ev, TaskEvent::Agent(AgentEvent::Permission(p)) if p.id == "look")
    };
    let mut events = events_until(&mut sub, asks).await;
    let told = said(&events, &id);
    let patch = e
        .cfg
        .paths
        .runtime
        .join(format!("mailbox/{id}/ans/{}.patch", told[0]));
    assert!(told[1].contains(patch.to_str().unwrap()), "{}", told[1]);
    git(&e.repo, &["apply", "--check", patch.to_str().unwrap()]);
    until_task(&mut c, &id, TaskState::NeedsYou).await;
    let open = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let look = open.open_cards(&id).unwrap()[0].id.clone();
    c.call(answer(&look, Answer::AllowOnce)).await;
    let ready = TaskEvent::State(TaskState::Ready);
    events.extend(events_until(&mut sub, |t, ev| t == id && *ev == ready).await);
    assert!(
        !patch.exists(),
        "the runtime folder is memory: nothing stays after a run"
    );

    let tasks = summaries(&mut c).await;
    let child = tasks.iter().find(|t| t.id != id).expect("a child task");
    assert_eq!(child.parent.as_deref(), Some(id.as_str()));
    assert_eq!(tasks.iter().find(|t| t.id == id).unwrap().parent, None);
    assert_eq!(child.state, TaskState::Ready);
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let rec = store.task(&child.id).unwrap();
    assert_eq!(rec.base_commit.as_deref(), Some(e.base.as_str()));
    // The agent's words are kept, but nothing in them can drive a terminal.
    assert_eq!(rec.text, "Write the\\u{1b}[31m parser\nand test it");
    assert_eq!(child.title, "Write the\\u{1b}[31m parser");

    // What the parent was told: the child's id, then its report and a patch of its change.
    let told = said(&events, &id);
    assert_eq!(told[0], child.id);
    let report = &told[1];
    assert!(report.contains("Parser written, not tested."), "{report}");
    assert!(report.contains("parser.txt"), "{report}");
    let notes: Vec<_> = events
        .iter()
        .filter(|(t, ev)| *t == id && matches!(ev, TaskEvent::Note(n) if n.contains(&child.id)))
        .collect();
    assert!(!notes.is_empty(), "the parent's log doesn't name its child");

    // The child has no way to the user's branch, and its conversation is its parent's.
    assert!(store.open_cards(&child.id).unwrap().is_empty());
    let commit = child.final_commit.clone().unwrap();
    let no = refusal(&mut c, land(&child.id, &commit)).await;
    assert!(no.fix.contains(&id), "{no:?}");
    let no = refusal(&mut c, reply(&child.id, "more")).await;
    assert!(no.fix.contains(&id), "{no:?}");

    let CardKind::Land { commit, .. } = &store.open_cards(&id).unwrap()[0].kind else {
        panic!("no land card for the parent")
    };
    c.call(land(&id, commit)).await;
    until_task(&mut c, &id, TaskState::Landed).await;
    until_task(&mut c, &child.id, TaskState::Landed).await;
    assert!(!rec.worktree.unwrap().exists());
    assert!(e.repo.join("tool.txt").exists());
    // The parent's agent never applied it, so it isn't in what landed.
    assert!(!e.repo.join("parser.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn children_still_at_work_stop_with_their_parents_run() {
    // One is running when the parent's run ends, one waits for a place.
    let e = env(&parent(&format!("{DELEGATE}\n{DELEGATE}")));
    let slow = "{\"sleep_ms\": 60000}\n";
    let (mut sub, mut c, id) = start_parent(&e, slow).await;
    let ready = TaskEvent::State(TaskState::Ready);
    events_until(&mut sub, |t, ev| t == id && *ev == ready).await;
    let children: Vec<_> = summaries(&mut c)
        .await
        .into_iter()
        .filter(|t| t.id != id)
        .collect();
    assert_eq!(children.len(), 2);
    for child in children {
        until_task(&mut c, &child.id, TaskState::Stopped).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_waiting_parent_stops_its_child() {
    let e = env(&parent(&format!("{DELEGATE}\n{AWAIT}")));
    let (mut sub, mut c, id) = start_parent(&e, "{\"sleep_ms\": 60000}\n").await;
    let running = TaskEvent::State(TaskState::Running);
    let events = events_until(&mut sub, |t, ev| t != id && *ev == running).await;
    let child = events.last().unwrap().0.clone();
    c.call(ClientMsg::Stop { task: id.clone() }).await;
    until_task(&mut c, &id, TaskState::Stopped).await;
    until_task(&mut c, &child, TaskState::Stopped).await;
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    // Nobody decided on the parent yet, so unfinished work stays, as its own does.
    assert!(store.task(&child).unwrap().worktree.unwrap().exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn delegation_has_limits_and_a_refusal_says_why() {
    let nine = [DELEGATE; 9].join("\n");
    let stranger = AWAIT.replace("\"1\"", "\"not-a-child\"");
    let e = env(&parent(&format!("{nine}\n{stranger}\n{AWAIT}")));
    // The child tries to delegate too.
    let (mut sub, mut c, id) = start_parent(&e, DELEGATE).await;
    let ready = TaskEvent::State(TaskState::Ready);
    let events = events_until(&mut sub, |t, ev| t == id && *ev == ready).await;
    let told = said(&events, &id);
    assert_eq!(told.len(), 11, "{told:?}");
    assert!(told[8].contains("at most 8"), "{}", told[8]);
    assert!(told[9].contains("not-a-child"), "{}", told[9]);
    let first = &told[0];
    let tasks = summaries(&mut c).await;
    assert_eq!(tasks.len(), 9);
    assert!(
        tasks
            .iter()
            .all(|t| t.parent.is_none() || t.parent == Some(id.clone()))
    );
    let refused = said(&events, first).concat();
    assert!(refused.contains("can't delegate"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_or_stopped_child_is_reported_as_such() {
    let e = env(&parent(&format!("{DELEGATE}\n{AWAIT}")));
    let fails = r#"{"event": {"type": "turn_ended", "outcome": {"type": "failed", "message": "out of tokens"}}}"#;
    let (mut sub, mut c, id) = start_parent(&e, fails).await;
    let ready = TaskEvent::State(TaskState::Ready);
    let events = events_until(&mut sub, |t, ev| t == id && *ev == ready).await;
    let told = said(&events, &id);
    assert!(told[1].contains("failed"), "{}", told[1]);
    assert!(told[1].contains("out of tokens"), "{}", told[1]);
    until_task(&mut c, &told[0], TaskState::Failed).await;

    let e = env(&parent(&format!("{DELEGATE}\n{AWAIT}")));
    let (mut sub, mut c, id) = start_parent(&e, "{\"sleep_ms\": 60000}\n").await;
    let running = TaskEvent::State(TaskState::Running);
    let events = events_until(&mut sub, |t, ev| t != id && *ev == running).await;
    let child = events.last().unwrap().0.clone();
    c.call(ClientMsg::Stop { task: child }).await;
    let events = events_until(&mut sub, |t, ev| t == id && *ev == ready).await;
    let told = said(&events, &id).concat();
    assert!(told.contains("stopped"), "{told}");
}

/// A stopped child keeps its unfinished files, as any stopped task does, until its parent is
/// dropped or landed: nobody could remove them after that.
#[tokio::test(flavor = "multi_thread")]
async fn an_unfinished_childs_files_go_when_its_parent_is_dropped() {
    let e = env(&parent(&format!("{DELEGATE}\n{AWAIT}")));
    let (mut sub, mut c, id) = start_parent(&e, "{\"sleep_ms\": 60000}\n").await;
    let running = TaskEvent::State(TaskState::Running);
    let events = events_until(&mut sub, |t, ev| t != id && *ev == running).await;
    let child = events.last().unwrap().0.clone();
    c.call(ClientMsg::Stop {
        task: child.clone(),
    })
    .await;
    let ready = TaskEvent::State(TaskState::Ready);
    events_until(&mut sub, |t, ev| t == id && *ev == ready).await;
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let files = store.task(&child).unwrap().worktree.unwrap();
    assert!(files.exists());

    c.call(ClientMsg::Drop { task: id.clone() }).await;
    until_task(&mut c, &id, TaskState::Dropped).await;
    assert!(!files.exists(), "the stopped child's worktree is left");
    // How it ended stays on record.
    until_task(&mut c, &child, TaskState::Stopped).await;
}

/// The last core died after the parent ended and before its child did.
#[tokio::test(flavor = "multi_thread")]
async fn a_child_left_ready_after_its_parent_ended_is_closed_at_start() {
    let e = env(SLOW);
    e.cfg.paths.ensure().unwrap();
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    for (id, parent, state) in [
        ("p-0001", None, TaskState::Interrupted),
        (
            "c-0002",
            Some(("p-0001".to_owned(), e.base.clone())),
            TaskState::Ready,
        ),
    ] {
        store
            .insert_task(&igris_store::NewTask {
                id: id.into(),
                repo: e.repo.clone(),
                text: "x".into(),
                mode_guessed: None,
                mode_sent: Mode::Build,
                agent: AgentKind::Fake,
                model: None,
                tier: None,
                created_at: "2026-12-29T00:00:00.000Z".into(),
                parent,
            })
            .unwrap();
        store
            .set_state(id, state, "2026-12-29T00:00:01.000Z")
            .unwrap();
    }
    drop(store);
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    until_task(&mut c, "c-0002", TaskState::Dropped).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_stopped_before_its_agent_starts_ends_stopped() {
    let e = env("{\"sleep_ms\": 60000}\n");
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;
    // However far the start got when the stop comes.
    for i in 0..20 {
        let id = task_of(&c.call(start(&e.repo, "Stop me early")).await).id;
        tokio::time::sleep(Duration::from_millis(i * 2)).await;
        c.call(ClientMsg::Stop { task: id.clone() }).await;
        let ended = async {
            loop {
                let all = summaries(&mut c).await;
                let state = all.iter().find(|t| t.id == id).unwrap().state;
                if igris_store::is_end_state(state) {
                    return state;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let state = timeout(Duration::from_secs(20), ended).await.unwrap();
        assert_eq!(state, TaskState::Stopped, "stopped after {} ms", i * 2);
    }
}

/// A core that was killed mid-run never removed the task's copy of the Codex sign-in.
#[tokio::test(flavor = "multi_thread")]
async fn startup_removes_a_sign_in_copy_a_killed_core_left() {
    let e = env(NOTHING);
    e.cfg.paths.ensure().unwrap();
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let new = igris_store::NewTask {
        id: "killed-0001".into(),
        repo: e.repo.clone(),
        text: "x".into(),
        mode_guessed: None,
        mode_sent: Mode::Build,
        agent: AgentKind::Codex,
        model: None,
        tier: None,
        created_at: "t".into(),
        parent: None,
    };
    store.insert_task(&new).unwrap();
    store
        .set_state("killed-0001", TaskState::Running, "t")
        .unwrap();
    let config = e.cfg.paths.data.join("tasks/killed-0001/home/.codex");
    std::fs::create_dir_all(config.join("sessions")).unwrap();
    std::fs::write(config.join("auth.json"), "a copy").unwrap();

    start_core(&e.cfg).await;

    assert!(!config.join("auth.json").exists());
    assert!(config.join("sessions").exists());
}

/// The TUI asks this at every start, so it mustn't grow with the tasks times their cards.
#[tokio::test(flavor = "multi_thread")]
async fn watching_every_task_stays_quick_after_thousands_of_them() {
    let e = env(SLOW);
    std::fs::create_dir_all(&e.cfg.paths.data).unwrap();
    let store = igris_store::Store::open(&e.cfg.paths.db()).unwrap();
    let db = rusqlite::Connection::open(e.cfg.paths.db()).unwrap();
    db.execute_batch(
        r#"BEGIN;
        INSERT INTO repos (id, path) VALUES (1, '/nowhere');
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
        INSERT INTO tasks (id, repo_id, text, mode_sent, agent, state, created_at, updated_at)
        SELECT printf('task-%06d', i), 1, 'x', 'build', '{"type":"fake"}', 'landed', 't', 't' FROM n;
        INSERT INTO cards (id, task_id, kind, body, opened_at, answer)
        SELECT id || ':' || c.column1, id, 'land', '{}', 't', 'allow_once'
        FROM tasks, (VALUES (1), (2)) AS c;
        COMMIT;"#,
    )
    .unwrap();
    let open = Card {
        id: "task-001500:open".into(),
        task: "task-001500".into(),
        kind: CardKind::Risk,
    };
    let second = Card {
        id: "task-002500:open".into(),
        task: "task-002500".into(),
        kind: CardKind::Risk,
    };
    store.open_card(&open, "t").unwrap();
    store.open_card(&second, "t").unwrap();
    start_core(&e.cfg).await;
    let mut c = Client::connect(&e.cfg).await;

    let from = std::time::Instant::now();
    c.call(ClientMsg::Subscribe {
        task: None,
        since_seq: u64::MAX,
    })
    .await;
    // The `ok` comes first, then what is waiting: each task's open cards, no answered one.
    let got = [c.recv().await, c.recv().await];

    let took = from.elapsed();
    assert_eq!(got, [open, second].map(|card| Some(CoreMsg::Card(card))));
    assert!(took < Duration::from_secs(2), "it took {took:?}");
}
