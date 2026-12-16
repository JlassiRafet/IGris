use std::os::unix::fs::PermissionsExt;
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
    assert!(out.status.success(), "git {args:?}");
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
    let first = late.recv().await.unwrap();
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
        };
        s.insert_task(&new).unwrap();
        s.set_state("old-0001", TaskState::Running, "t").unwrap();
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
