//! The connection to the core, on its own thread: requests go out from a channel, and what the
//! core sends comes back as messages for the loop. `igris` has started the core already.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use igris_contracts::{ClientMsg, CoreMsg, PROTO, Problem, Request};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::OwnedWriteHalf;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::app::Msg;

const LIST: u64 = 2;

/// Connects in the background; the returned sender takes requests for the core.
pub fn start(tx: Sender<Msg>) -> UnboundedSender<ClientMsg> {
    let sock = igris_core::Paths::from_env()
        .map(|p| p.socket())
        .map_err(|e| e.to_string());
    start_at(tx, sock)
}

fn start_at(tx: Sender<Msg>, sock: Result<PathBuf, String>) -> UnboundedSender<ClientMsg> {
    let (req_tx, req_rx) = unbounded_channel();
    std::thread::spawn(move || {
        let why = match (
            sock,
            tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build(),
        ) {
            (Ok(sock), Ok(rt)) => rt.block_on(serve(&tx, &sock, req_rx)),
            (Err(e), _) => e,
            (_, Err(e)) => e.to_string(),
        };
        let _ = tx.send(Msg::CoreGone(why));
    });
    req_tx
}

async fn send(w: &mut OwnedWriteHalf, id: u64, msg: ClientMsg) -> Result<(), String> {
    let mut line = serde_json::to_vec(&Request { id, msg }).map_err(|e| e.to_string())?;
    line.push(b'\n');
    w.write_all(&line).await.map_err(|e| e.to_string())
}

/// Runs until the connection ends; returns why.
async fn serve(tx: &Sender<Msg>, sock: &Path, mut reqs: UnboundedReceiver<ClientMsg>) -> String {
    let stream = match UnixStream::connect(sock).await {
        Ok(s) => s,
        Err(e) => return format!("{}: {e}", sock.display()),
    };
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    let hello = ClientMsg::Hello {
        proto: PROTO,
        client: "tui".into(),
    };
    if let Err(e) = send(&mut w, 1, hello).await {
        return e;
    }
    // Wait for the answer to hello before asking more: a core that refuses it hangs up, and
    // requests it never read would make the refusal arrive as a reset instead.
    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => return "the core closed the connection".into(),
            Err(e) => return e.to_string(),
        };
        match serde_json::from_str::<CoreMsg>(&line) {
            Ok(CoreMsg::Welcome { proto, .. }) if proto == PROTO => break,
            // A core left running by another IGris version: say how to get past it.
            Ok(CoreMsg::Welcome { .. }) => return mismatch(tx),
            Ok(CoreMsg::Error { code, .. }) if code == "proto" => return mismatch(tx),
            Ok(m @ CoreMsg::Error { .. }) => {
                let _ = tx.send(Msg::from(m));
                return String::new();
            }
            _ => {}
        }
    }
    // Home needs the task list and what changes from now on, not every task's history.
    let first = [
        ClientMsg::ListTasks,
        ClientMsg::Subscribe {
            task: None,
            since_seq: u64::MAX,
        },
    ];
    for (i, msg) in first.into_iter().enumerate() {
        if let Err(e) = send(&mut w, i as u64 + 2, msg).await {
            return e;
        }
    }
    let mut next = 4;
    let mut listed = Some(Vec::new());
    loop {
        tokio::select! {
            req = reqs.recv() => {
                let Some(msg) = req else { return String::new() };
                if let Err(e) = send(&mut w, next, msg).await {
                    return e;
                }
                next += 1;
            }
            line = lines.next_line() => {
                let line = match line {
                    Ok(Some(l)) => l,
                    Ok(None) => return "the core closed the connection".into(),
                    Err(e) => return e.to_string(),
                };
                let Ok(msg) = serde_json::from_str::<CoreMsg>(&line) else {
                    continue;
                };
                let out = match msg {
                    CoreMsg::Task(s) if listed.is_some() => {
                        if let Some(l) = &mut listed {
                            l.push(s);
                        }
                        continue;
                    }
                    CoreMsg::Ok { id: LIST } => match listed.take() {
                        Some(l) => Msg::Tasks(l),
                        None => continue,
                    },
                    CoreMsg::Welcome { .. } | CoreMsg::Ok { .. } => continue,
                    m => Msg::from(m),
                };
                if tx.send(out).is_err() {
                    return String::new();
                }
            }
        }
    }
}

/// Shows the protocol mismatch and ends the link quietly, so the hang-up doesn't hide it.
fn mismatch(tx: &Sender<Msg>) -> String {
    let _ = tx.send(Msg::from(CoreMsg::Error {
        id: None,
        code: "proto".into(),
        problem: proto_mismatch(),
    }));
    String::new()
}

/// A core left running by another IGris version, and how to get past it.
pub fn proto_mismatch() -> Problem {
    Problem {
        what: format!("This IGris speaks protocol {PROTO}; the running core doesn't."),
        why: "The core was started by a different IGris version.".into(),
        fix: "Stop the old core with `pkill -f \"igris core\"` (its running tasks stop too), then run `igris` again.".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use igris_contracts::{AgentKind, Mode, TaskState};
    use igris_core::{Config, Core, Paths};

    use super::*;
    use crate::app::{Model, update};

    /// A core from another version refuses the hello and hangs up: the notice says how to stop
    /// it, and the hang-up that follows doesn't replace that with "the connection broke".
    #[test]
    fn a_core_from_another_version_gets_a_fix_that_names_how_to_stop_it() {
        // What a 0.2 core answers; and a core that greets in its own protocol.
        let refusal = r#"{"type":"error","id":1,"code":"proto","problem":{"what":"This client speaks protocol 3; the core speaks 2.","why":"w","fix":"Restart the core."}}"#;
        let welcome = r#"{"type":"welcome","proto":2,"core_version":"0.2.0"}"#;
        for answer in [refusal, welcome] {
            mismatch_shows_the_fix(answer);
        }
    }

    fn mismatch_shows_the_fix(answer: &'static str) {
        use std::io::{BufRead, Write};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("core.sock");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = std::io::BufReader::new(&s);
            let mut hello = String::new();
            r.read_line(&mut hello).unwrap();
            assert!(hello.contains("\"hello\""), "{hello}");
            // The client waits for this answer before sending more; if it didn't, the
            // hang-up below would reach it as a reset. Not answering fails the test.
            s.set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            let mut more = String::new();
            if r.read_line(&mut more).is_ok() {
                return;
            }
            (&s).write_all(answer.as_bytes()).unwrap();
            (&s).write_all(b"\n").unwrap();
        });
        let (tx, rx) = channel();
        let _core = start_at(tx, Ok(sock));
        let mut m = Model::new("0.x", PathBuf::from("/r"), |_| "host", Instant::now());
        loop {
            let msg = rx.recv_timeout(Duration::from_secs(10)).expect("a message");
            let last = matches!(msg, Msg::CoreGone(_));
            update(&mut m, msg);
            if last {
                break;
            }
        }
        let n = m.notice.expect("a notice");
        assert!(n.contains("pkill -f \"igris core\""), "{answer}: {n}");
        assert!(!n.contains("broke"), "{answer}: {n}");
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(ok.success(), "git {args:?}");
    }

    /// The real link against a real core: a task sent from the input shows up in the model's
    /// list, with its states, from what the core sends alone.
    #[test]
    fn a_task_started_through_the_link_comes_back_from_the_core() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.invalid"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README"), "x\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let cfg = Config {
            paths: Paths {
                data: dir.path().join("data"),
                runtime: dir.path().join("run"),
            },
            fake_recording: None,
            per_agent_limit: 2,
        };
        let sock = cfg.paths.socket();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async { Core::bind(cfg).await.unwrap().run().await })
        });
        let t = Instant::now();
        while std::os::unix::net::UnixStream::connect(&sock).is_err() {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "the core didn't start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        let (tx, rx) = channel();
        let core = start_at(tx, Ok(sock));
        let mut m = Model::new("0.x", repo.clone(), |_| "host", Instant::now());
        let mut seen = Vec::new();
        let t = Instant::now();
        let mut sent = false;
        loop {
            let msg = rx.recv_timeout(Duration::from_secs(10)).expect("a message");
            if let Msg::Tasks(l) = &msg {
                assert!(l.is_empty(), "a fresh core has no tasks");
            }
            let first_list = matches!(msg, Msg::Tasks(_));
            assert!(update(&mut m, msg).is_none());
            if first_list && !sent {
                core.send(ClientMsg::StartTask {
                    repo: repo.clone(),
                    text: "add a csv export".into(),
                    mode: Mode::Build,
                    agent: AgentKind::Fake,
                    model: None,
                })
                .unwrap();
                sent = true;
            }
            if let [task] = m.tasks.as_slice() {
                if seen.last() != Some(&task.s.state) {
                    seen.push(task.s.state);
                }
                if task.s.state == TaskState::Ready {
                    break;
                }
            }
            assert!(
                t.elapsed() < Duration::from_secs(30),
                "states so far: {seen:?}"
            );
        }
        assert_eq!(seen.first(), Some(&TaskState::Queued), "{seen:?}");
        assert_eq!(m.tabs, [m.tasks[0].s.id.clone()]);
        core.send(ClientMsg::Shutdown { keep_tasks: false })
            .unwrap();
    }
}
