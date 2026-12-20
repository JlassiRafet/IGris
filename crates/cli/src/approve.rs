//! `igris mcp-approve --mailbox <dir>`: the MCP stdio server Claude asks for permission
//! (`--permission-prompt-tool mcp__<server>__approve`). It runs inside the task's sandbox,
//! where only the mailbox's `req/` is writable and `ans/` is read-only.
//!
//! Each call writes one request, `req/<random id>.json` (tmp, fsync, rename), then waits for
//! the core's `ans/<id>.json`: woken by inotify on Linux, polling every 100 ms elsewhere (file
//! events don't reach a process inside macOS's sandbox). The reply is Claude's shape: one text
//! block, `{"behavior":"allow"}` or `{"behavior":"deny","message":…}`, nothing structured.
//! An answer that doesn't echo the exact request bytes is a deny. No answer means wait: there
//! is no timeout, and nothing here ever allows on its own.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use igris_contracts::{MailAnswer, MailRequest};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ServiceExt, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// An answer bigger than this isn't the core's (it echoes a request of at most 4 MiB).
const ANSWER_MAX: u64 = 16 << 20;

/// What Claude sends to the permission prompt tool.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct Ask {
    /// The tool Claude wants to use.
    tool_name: String,
    /// That tool's input.
    input: Map<String, Value>,
}

#[derive(Clone)]
struct Approve {
    mailbox: PathBuf,
}

#[tool_router(server_handler)]
impl Approve {
    /// Asks IGris whether Claude may use a tool; waits for the user's answer.
    #[tool(name = "approve")]
    async fn approve(&self, Parameters(ask): Parameters<Ask>) -> CallToolResult {
        let decision = match ask_core(&self.mailbox, ask).await {
            Ok(d) => d,
            Err(e) => deny(&format!("IGris couldn't ask for permission: {e}.")),
        };
        CallToolResult::success(vec![ContentBlock::text(decision.to_string())])
    }
}

pub fn main(mailbox: &Path) -> ExitCode {
    for sub in ["req", "ans"] {
        if !mailbox.join(sub).is_dir() {
            eprintln!(
                "igris mcp-approve: {} is not a task mailbox: it has no {sub}/ folder",
                mailbox.display()
            );
            return ExitCode::FAILURE;
        }
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("igris mcp-approve: {e}");
            return ExitCode::FAILURE;
        }
    };
    let served = rt.block_on(async {
        let server = Approve {
            mailbox: mailbox.to_owned(),
        };
        server
            .serve(rmcp::transport::stdio())
            .await
            .map_err(io::Error::other)?
            .waiting()
            .await
            .map_err(io::Error::other)?;
        io::Result::Ok(())
    });
    // A stdin read can't be cancelled (tokio docs); don't wait for one at exit.
    rt.shutdown_background();
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("igris mcp-approve: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn ask_core(mailbox: &Path, ask: Ask) -> io::Result<Value> {
    let id = random_id()?;
    let request = serde_json::to_string(&MailRequest {
        id: id.clone(),
        tool_name: ask.tool_name,
        input: Value::Object(ask.input),
        created_at: unix_millis(),
    })?;
    let ans = mailbox.join("ans");
    // Watch before the request exists, so an answer can't slip in unseen.
    let wake = Wake::new(&ans)?;
    write_request(&mailbox.join("req"), &id, &request)?;
    let answer = ans.join(format!("{id}.json"));
    loop {
        if let Some(bytes) = read_answer(&answer)? {
            return Ok(decide(&bytes, &id, &request));
        }
        wake.wait().await;
    }
}

fn decide(answer: &[u8], id: &str, request: &str) -> Value {
    match serde_json::from_slice::<MailAnswer>(answer) {
        Ok(a) if a.id == id && a.request_bytes == request => match (a.allow, a.message) {
            (true, _) => json!({"behavior": "allow"}),
            (false, Some(m)) if !m.is_empty() => deny(&m),
            (false, _) => deny("IGris denied this."),
        },
        Ok(_) => deny("IGris denied this: the answer was for a different request."),
        Err(_) => deny("IGris denied this: its answer couldn't be read."),
    }
}

fn deny(message: &str) -> Value {
    json!({"behavior": "deny", "message": message})
}

fn write_request(req: &Path, id: &str, request: &str) -> io::Result<()> {
    let tmp = req.join(format!("{id}.json.tmp"));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(&tmp)?;
    f.write_all(request.as_bytes())?;
    f.sync_all()?;
    fs::rename(&tmp, req.join(format!("{id}.json")))
}

/// The answer's bytes once it exists. Opened without following a link.
fn read_answer(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    f.take(ANSWER_MAX).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// 16 hex digits from the OS: inside srt's PID namespace a pid-based id repeats across runs.
fn random_id() -> io::Result<String> {
    let mut r = [0u8; 8];
    File::open("/dev/urandom")?.read_exact(&mut r)?;
    Ok(r.iter().map(|b| format!("{b:02x}")).collect())
}

/// Milliseconds since the Unix epoch. The core shows the request, not this field.
fn unix_millis() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    d.as_millis().to_string()
}

/// Wakes the waiting loop when `ans/` changes (Linux), or every 100 ms.
struct Wake {
    #[cfg(target_os = "linux")]
    ready: std::sync::Arc<tokio::sync::Notify>,
    #[cfg(target_os = "linux")]
    _watcher: notify::RecommendedWatcher,
}

impl Wake {
    #[cfg(target_os = "linux")]
    fn new(dir: &Path) -> io::Result<Wake> {
        use notify::Watcher;
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let r = ready.clone();
        let mut watcher =
            notify::recommended_watcher(move |_| r.notify_one()).map_err(io::Error::other)?;
        watcher
            .watch(dir, notify::RecursiveMode::NonRecursive)
            .map_err(io::Error::other)?;
        Ok(Wake {
            ready,
            _watcher: watcher,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn new(_dir: &Path) -> io::Result<Wake> {
        Ok(Wake {})
    }

    async fn wait(&self) {
        #[cfg(target_os = "linux")]
        {
            // The timeout only bounds a missed event; the file is checked again either way.
            let _ = tokio::time::timeout(Duration::from_secs(1), self.ready.notified()).await;
        }
        #[cfg(not(target_os = "linux"))]
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
