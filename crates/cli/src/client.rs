//! A connection to the core, starting the core in the background when none is running.

use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::time::{Duration, Instant};

use igris_contracts::{ClientMsg, CoreMsg, PROTO, Problem, Request};
use igris_core::Paths;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::out::problem_of;

/// Makes sure a core of this version answers, starting `igris core` first if nothing answers on
/// the socket. The screens then open their own connection.
pub async fn connect() -> Result<(), Problem> {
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
    hello(stream).await
}

/// Says hello in this version's protocol and waits for the core's answer.
async fn hello(stream: UnixStream) -> Result<(), Problem> {
    let (r, mut w) = stream.into_split();
    let hello = Request {
        id: 1,
        msg: ClientMsg::Hello {
            proto: PROTO,
            client: "cli".into(),
        },
    };
    let mut line = serde_json::to_vec(&hello).map_err(|e| gone(e.to_string()))?;
    line.push(b'\n');
    w.write_all(&line).await.map_err(|e| gone(e.to_string()))?;
    let mut lines = BufReader::new(r).lines();
    loop {
        let line = lines
            .next_line()
            .await
            .map_err(|e| gone(e.to_string()))?
            .ok_or_else(|| gone("the connection closed".into()))?;
        match serde_json::from_str(&line).map_err(|e| gone(e.to_string()))? {
            CoreMsg::Ok { id: 1 } => return Ok(()),
            // The old core's own fix names no way to stop it.
            CoreMsg::Error { code, .. } if code == "proto" => {
                return Err(igris_tui::proto_mismatch());
            }
            CoreMsg::Error { problem, .. } => return Err(problem),
            _ => {}
        }
    }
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

fn gone(why: String) -> Problem {
    problem_of(
        "The connection to the IGris core broke.",
        why,
        "Run `igris` again; tasks keep running in the core.",
    )
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, Write};

    use super::*;

    /// A 0.2 core refuses a newer client with its own fix, which names no way to stop it.
    #[test]
    fn a_core_from_another_version_gets_a_fix_that_names_how_to_stop_it() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("core.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&s).read_line(&mut line).unwrap();
            let refusal = r#"{"type":"error","id":1,"code":"proto","problem":{"what":"This client speaks protocol 3; the core speaks 2.","why":"The client and the core come from different IGris versions.","fix":"Restart the core with the same igris binary (quit tasks first), or update IGris."}}"#;
            writeln!(&s, "{refusal}").unwrap();
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let p = rt
            .block_on(async { hello(UnixStream::connect(&sock).await.unwrap()).await })
            .unwrap_err();
        assert!(p.fix.contains("pkill -f \"igris core\""), "{p:?}");
    }
}
