//! The background core: owns the task records, runs tasks, and serves clients over a Unix
//! socket (one JSON object per line). Started by the hidden `igris core` command.

// A lock guard kept alive by a `match` or `if let` deadlocks the next lock of the same mutex.
#![deny(clippy::significant_drop_in_scrutinee)]

mod claude;
mod conn;
mod engine;
mod land;
pub mod mailbox;
pub mod paths;
pub mod text;
mod util;

use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;

use igris_sandbox::paths::Root;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;

pub use paths::Paths;

/// At most this many tasks per agent type run at once; more wait as `Queued`.
pub const PER_AGENT_LIMIT: usize = 2;

/// How the note of an operation allowed again by an earlier "allow for this task" begins, so
/// clients can show it.
pub const REMEMBERED: &str = "Allowed again by your earlier \"allow for this task\"";

/// Where an agent's tasks run, in the words the screens show. One place, so the words change
/// when the sandbox arrives (M4) and never stay as fixed text in a client.
pub fn runs_where(agent: &igris_contracts::AgentKind) -> &'static str {
    match agent {
        igris_contracts::AgentKind::Claude => "sandboxed (srt)",
        _ => "host, no isolation",
    }
}

const DEFAULT_FAKE_RECORDING: &str = include_str!("default-fake.jsonl");

#[derive(Clone, Debug)]
pub struct Config {
    pub paths: Paths,
    /// Recording the fake agent replays. `None`: the built-in one.
    pub fake_recording: Option<PathBuf>,
    pub per_agent_limit: usize,
}

impl Config {
    /// Paths from the XDG variables; `IGRIS_FAKE_RECORDING` picks the fake agent's recording.
    pub fn from_env() -> io::Result<Config> {
        Ok(Config {
            paths: Paths::from_env()?,
            fake_recording: std::env::var_os("IGRIS_FAKE_RECORDING").map(PathBuf::from),
            per_agent_limit: PER_AGENT_LIMIT,
        })
    }
}

pub struct Core {
    listener: UnixListener,
    shared: Arc<engine::Shared>,
    /// Held for the core's lifetime: one core per runtime folder.
    _lock: Flock<std::fs::File>,
}

impl Core {
    /// Opens the database (marking tasks left running by a crash `Interrupted`) and binds the
    /// socket, owner-only. Fails with `AddrInUse` if another core holds the runtime folder.
    pub async fn bind(mut cfg: Config) -> io::Result<Core> {
        cfg.paths.ensure()?;
        if cfg.fake_recording.is_none() {
            cfg.fake_recording = Some(write_default_recording(&cfg.paths)?);
        }
        // The lock, not the socket, decides who runs: two cores starting together could
        // otherwise each take the other's half-made socket for a stale one.
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(cfg.paths.runtime.join("core.lock"))?;
        let lock =
            Flock::lock(lock, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| match e {
                Errno::EWOULDBLOCK => {
                    io::Error::new(io::ErrorKind::AddrInUse, "a core is already running")
                }
                e => e.into(),
            })?;
        let sock = cfg.paths.socket();
        if sock.exists() {
            // Left by a core that died: we hold the lock, and the folder is ours and private.
            std::fs::remove_file(&sock)?;
        }
        let listener = UnixListener::bind(&sock)?;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
        let shared = engine::Shared::open(cfg).map_err(io::Error::other)?;
        Ok(Core {
            listener,
            shared,
            _lock: lock,
        })
    }

    /// Serves clients until a `shutdown` request, then removes the socket.
    pub async fn run(self) -> io::Result<()> {
        engine::schedule(&self.shared);
        loop {
            tokio::select! {
                conn = self.listener.accept() => {
                    let (stream, _) = conn?;
                    tokio::spawn(conn::serve(self.shared.clone(), stream));
                }
                () = self.shared.shutdown.notified() => break,
            }
        }
        let _ = std::fs::remove_file(self.shared.cfg.paths.socket());
        Ok(())
    }
}

/// The hidden `igris core` command.
pub fn main_entry() -> io::Result<()> {
    let cfg = Config::from_env()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async { Core::bind(cfg).await?.run().await })
}

fn write_default_recording(paths: &Paths) -> io::Result<PathBuf> {
    let root = Root::open(&paths.data)?;
    root.create_dir_all("fake".as_ref())?;
    let rel = std::path::Path::new("fake/default.jsonl");
    io::Write::write_all(&mut root.write(rel)?, DEFAULT_FAKE_RECORDING.as_bytes())?;
    Ok(paths.data.join(rel))
}
