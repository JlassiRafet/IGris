//! `igris mcp-approve --mailbox <dir>`: the MCP stdio server Claude asks for permission
//! (`--permission-prompt-tool mcp__<server>__approve`), and with `--delegate` for child tasks. It runs inside the task's sandbox,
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

use igris_contracts::{MailAnswer, MailAsk, MailRequest};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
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

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Delegate {
    /// What the child does, in 2 to 5 words, such as "Write CSV parser": the user sees the child
    /// under this name.
    title: String,
    /// Everything the child needs: what to do, what is out of its scope, and how to check it.
    task: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct Child {
    /// The child task's id, from `delegate`.
    child: String,
}

#[derive(Clone)]
struct Approve {
    mailbox: PathBuf,
    router: ToolRouter<Self>,
}

/// The tools only a task that may delegate gets.
const DELEGATION: [&str; 2] = ["delegate", "child_result"];

#[tool_handler(router = self.router)]
impl ServerHandler for Approve {}

#[tool_router]
impl Approve {
    /// Asks IGris whether Claude may use a tool; waits for the user's answer.
    #[tool(name = "approve")]
    async fn approve(&self, Parameters(ask): Parameters<Ask>) -> CallToolResult {
        let input = Value::Object(ask.input);
        let decision =
            match ask_core(&self.mailbox, MailAsk::Permission, ask.tool_name, input).await {
                Ok(Answered::Yes(_)) => json!({"behavior": "allow"}),
                Ok(Answered::No(why)) => deny(&why),
                Err(e) => deny(&format!("IGris couldn't ask for permission: {e}.")),
            };
        CallToolResult::success(vec![ContentBlock::text(decision.to_string())])
    }

    /// Hands one self-contained part of your task to a new agent, which works on it at the same
    /// time in a separate copy of the repo. Returns the child task's id at once. Use it when parts
    /// can be done independently, or when the user asks for it; at most 8 per task. The child sees
    /// only the text you give it and the repo as it was when your task started, not your changes.
    /// Get what it did with child_result before you finish: children still working then are stopped.
    /// You stay responsible for the whole result.
    #[tool(name = "delegate")]
    async fn delegate(&self, Parameters(d): Parameters<Delegate>) -> CallToolResult {
        // The core names a task after its first line.
        let task = format!("{}\n\n{}", d.title.trim(), d.task);
        self.relay(MailAsk::Delegate, json!({"task": task}), |id| {
            format!("Child task {id} is started. Call child_result with this id to get its work.")
        })
        .await
    }

    /// Waits until a child task you started with delegate is done, then returns its report and a
    /// patch of its changes. Nothing is applied for you: review the patch and apply what you want.
    #[tool(name = "child_result")]
    async fn child_result(&self, Parameters(c): Parameters<Child>) -> CallToolResult {
        self.relay(MailAsk::ChildResult, json!({"child": c.child}), |text| text)
            .await
    }
}

impl Approve {
    async fn relay(
        &self,
        ask: MailAsk,
        input: Value,
        say: impl FnOnce(String) -> String,
    ) -> CallToolResult {
        let failed = |why: String| CallToolResult::error(vec![ContentBlock::text(why)]);
        match ask_core(&self.mailbox, ask, String::new(), input).await {
            Ok(Answered::Yes(text)) => {
                CallToolResult::success(vec![ContentBlock::text(say(text.unwrap_or_default()))])
            }
            Ok(Answered::No(why)) => failed(why),
            Err(e) => failed(format!("IGris couldn't be asked: {e}.")),
        }
    }
}

pub fn main(mailbox: &Path, delegate: bool) -> ExitCode {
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
        let mut router = Approve::tool_router();
        if !delegate {
            for tool in DELEGATION {
                router.remove_route(tool);
            }
        }
        let server = Approve {
            mailbox: mailbox.to_owned(),
            router,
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

/// The core's answer, once it is known to be for this very request.
enum Answered {
    Yes(Option<String>),
    No(String),
}

async fn ask_core(
    mailbox: &Path,
    ask: MailAsk,
    tool_name: String,
    input: Value,
) -> io::Result<Answered> {
    let id = random_id()?;
    let request = serde_json::to_string(&MailRequest {
        id: id.clone(),
        ask,
        tool_name,
        input,
        created_at: unix_millis(),
    })?;
    let ans = mailbox.join("ans");
    // Watch before the request exists, so an answer can't slip in unseen.
    let wake = Wake::new(&ans);
    write_request(&mailbox.join("req"), &id, &request)?;
    let answer = ans.join(format!("{id}.json"));
    loop {
        if let Some(bytes) = read_answer(&answer)? {
            return Ok(decide(&bytes, &id, &request));
        }
        wake.wait().await;
    }
}

fn decide(answer: &[u8], id: &str, request: &str) -> Answered {
    Answered::No(match serde_json::from_slice::<MailAnswer>(answer) {
        Ok(a) if a.id == id && a.request_bytes == request => match (a.allow, a.message) {
            (true, m) => return Answered::Yes(m),
            (false, Some(m)) if !m.is_empty() => m,
            (false, _) => "IGris denied this.".into(),
        },
        Ok(_) => "IGris denied this: the answer was for a different request.".into(),
        Err(_) => "IGris denied this: its answer couldn't be read.".into(),
    })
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

/// Wakes the waiting loop when `ans/` changes, or every 100 ms where the system gives no watch:
/// on macOS, or when an editor has used up the user's.
struct Wake {
    #[cfg(target_os = "linux")]
    ready: std::sync::Arc<tokio::sync::Notify>,
    #[cfg(target_os = "linux")]
    watcher: Option<notify::RecommendedWatcher>,
}

impl Wake {
    #[cfg(target_os = "linux")]
    fn new(dir: &Path) -> Wake {
        use notify::Watcher;
        let ready = std::sync::Arc::new(tokio::sync::Notify::new());
        let r = ready.clone();
        let watcher = notify::recommended_watcher(move |_| r.notify_one()).and_then(|mut w| {
            w.watch(dir, notify::RecursiveMode::NonRecursive)?;
            Ok(w)
        });
        Wake {
            ready,
            watcher: watcher.ok(),
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn new(_dir: &Path) -> Wake {
        Wake {}
    }

    async fn wait(&self) {
        #[cfg(target_os = "linux")]
        if self.watcher.is_some() {
            // The timeout only bounds a missed event; the file is checked again either way.
            let _ = tokio::time::timeout(Duration::from_secs(1), self.ready.notified()).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_file_watch_it_looks_often() {
        // A folder that isn't there can't be watched.
        let wake = Wake::new(Path::new("/nowhere/at/all"));
        let looked = tokio::time::timeout(Duration::from_millis(500), wake.wait());
        assert!(looked.await.is_ok());
    }
}
