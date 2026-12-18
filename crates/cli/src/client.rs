//! A connection to the core, starting the core in the background when none is running.

use std::collections::VecDeque;
use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::time::{Duration, Instant};

use igris_contracts::{ClientMsg, CoreMsg, PROTO, Problem, Request};
use igris_core::Paths;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::out::problem_of;

pub struct Client {
    lines: Lines<BufReader<OwnedReadHalf>>,
    w: OwnedWriteHalf,
    next_id: u64,
}

/// Connects, starting `igris core` first if nothing answers on the socket.
pub async fn connect() -> Result<Client, Problem> {
    let paths = Paths::from_env().map_err(|e| {
        problem_of(
            "IGris couldn't find its folders.",
            e.to_string(),
            "Set HOME, or XDG_DATA_HOME and XDG_RUNTIME_DIR.",
        )
    })?;
    let sock = paths.socket();
    let stream = match UnixStream::connect(&sock).await {
        Ok(s) => s,
        Err(_) => {
            start_core()?;
            wait_for(&sock).await?
        }
    };
    let (r, w) = stream.into_split();
    let mut c = Client {
        lines: BufReader::new(r).lines(),
        w,
        next_id: 1,
    };
    c.call(ClientMsg::Hello {
        proto: PROTO,
        client: "cli".into(),
    })
    .await?;
    Ok(c)
}

fn start_core() -> Result<(), Problem> {
    let exe = std::env::current_exe().map_err(|e| {
        problem_of(
            "IGris couldn't start its core.",
            e.to_string(),
            "Run `igris core` in another terminal.",
        )
    })?;
    // Its own process group, so Ctrl+C here doesn't stop the core and its tasks.
    // shortcut: the core's own errors go nowhere until it writes a log (M3).
    std::process::Command::new(exe)
        .arg("core")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .map_err(|e| {
            problem_of(
                "IGris couldn't start its core.",
                e.to_string(),
                "Run `igris core` in another terminal.",
            )
        })
}

async fn wait_for(sock: &std::path::Path) -> Result<UnixStream, Problem> {
    let t = Instant::now();
    loop {
        if let Ok(s) = UnixStream::connect(sock).await {
            return Ok(s);
        }
        if t.elapsed() > Duration::from_secs(10) {
            return Err(problem_of(
                "The IGris core didn't start.",
                format!("Nothing answered on {} within 10 s.", sock.display()),
                "Run `igris core` in another terminal to see its error.",
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Client {
    pub async fn send(&mut self, msg: ClientMsg) -> Result<u64, Problem> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&Request { id, msg }).map_err(|e| gone(e.to_string()))?;
        line.push(b'\n');
        self.w
            .write_all(&line)
            .await
            .map_err(|e| gone(e.to_string()))?;
        Ok(id)
    }

    /// The next message; `None` when the core closed the connection.
    pub async fn recv(&mut self) -> Result<Option<CoreMsg>, Problem> {
        let Some(line) = self
            .lines
            .next_line()
            .await
            .map_err(|e| gone(e.to_string()))?
        else {
            return Ok(None);
        };
        serde_json::from_str(&line)
            .map(Some)
            .map_err(|e| gone(e.to_string()))
    }

    /// Sends a request; returns what came before its `ok`, or the core's problem.
    pub async fn call(&mut self, msg: ClientMsg) -> Result<Vec<CoreMsg>, Problem> {
        let mut got = VecDeque::new();
        self.call_into(msg, &mut got).await?;
        Ok(got.into())
    }

    /// Like `call`, but keeps every other message in `pending`, on success and on error, so
    /// events that arrive before the reply aren't lost.
    pub async fn call_into(
        &mut self,
        msg: ClientMsg,
        pending: &mut VecDeque<CoreMsg>,
    ) -> Result<(), Problem> {
        self.call_coded(msg, pending).await.map_err(|(_, p)| p)
    }

    /// Like `call_into`, and a refusal keeps the core's error code (`stale`, `automation`, …).
    pub async fn call_coded(
        &mut self,
        msg: ClientMsg,
        pending: &mut VecDeque<CoreMsg>,
    ) -> Result<(), (String, Problem)> {
        let id = self.send(msg).await.map_err(|p| (String::new(), p))?;
        loop {
            match self
                .recv()
                .await
                .map_err(|p| (String::new(), p))?
                .ok_or_else(|| (String::new(), gone("the connection closed".into())))?
            {
                CoreMsg::Ok { id: i } if i == id => return Ok(()),
                CoreMsg::Error {
                    id: Some(i),
                    code,
                    problem,
                } if i == id => return Err((code, problem)),
                CoreMsg::Welcome { .. } => {}
                m => pending.push_back(m),
            }
        }
    }
}

pub fn gone(why: String) -> Problem {
    problem_of(
        "The connection to the IGris core broke.",
        why,
        "Run the command again; `igris export <task>` shows what a task did.",
    )
}
