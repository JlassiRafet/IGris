//! The background core: owns the task records, runs tasks, and serves clients over a Unix
//! socket (one JSON object per line). Started by the hidden `igris core` command.

// A lock guard kept alive by a `match` or `if let` deadlocks the next lock of the same mutex.
#![deny(clippy::significant_drop_in_scrutinee)]

mod checks;
mod child;
mod claude;
mod codex;
mod conn;
mod engine;
mod land;
pub mod mailbox;
pub mod paths;
pub mod text;
mod tools;
mod util;

use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use igris_contracts::{AgentError, AgentKind, Mode};
use igris_sandbox::paths::Root;
use igris_sandbox::srt;
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};

pub use igris_sandbox::srt::Os;
pub use paths::Paths;

/// At most this many tasks per agent type run at once; more wait as `Queued`.
pub const PER_AGENT_LIMIT: usize = 2;

/// How the note of an operation allowed again by an earlier "allow for this task" begins, so
/// clients can show it.
pub const REMEMBERED: &str = "Allowed again by your earlier \"allow for this task\"";

/// Where an agent's tasks run, in the words the screens show. One place, so the words change
/// when the sandbox arrives (M4) and never stay as fixed text in a client.
pub fn runs_where(agent: &AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude | AgentKind::Codex => "sandboxed (srt)",
        _ => "host, no isolation",
    }
}

/// The read-only modes IGris can enforce for a new task with this agent.
pub fn read_only_modes(agent: &AgentKind) -> &'static [Mode] {
    match agent {
        AgentKind::Fake => igris_agents::fake::READ_ONLY_MODES,
        _ => &[],
    }
}

/// The combination IGris's own runs tested Claude Code on, end to end. Claude Code at
/// `claude` or newer is offered (D144): it updates itself every few days, and the sandbox
/// holds whatever its version; a newer one is labelled with the tested version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tested {
    pub os: Os,
    pub backend: &'static str,
    pub srt: &'static str,
    pub claude: &'static str,
}

/// The one combination tested with Claude Code. macOS runs IGris's sandbox tests in CI only,
/// never Claude Code, so it isn't here.
pub const TESTED: Tested = Tested {
    os: Os::Linux,
    backend: "bubblewrap",
    srt: srt::VERSION,
    claude: igris_agents::claude::TESTED_VERSION,
};

/// What this machine has, as a launch would find it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub os: Os,
    /// The srt version IGris would run, or why it can't run one.
    pub srt: Result<String, String>,
    /// The Claude Code version IGris would run, or why it can't run one.
    pub claude: Result<String, String>,
}

/// An agent the picker shows; it can be picked only when `why_not` is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub agent: AgentKind,
    /// The agent's name in the picker.
    pub label: String,
    /// Why this machine doesn't match a tested combination, in plain words.
    pub why_not: Option<String>,
    /// Shown next to an offered agent: what it was tested with, when that differs.
    pub note: Option<String>,
}

/// Claude Code, offered where the machine matches [`TESTED`] with Claude Code at its version
/// or newer; then the fake agent, always offered.
pub fn offers(m: &Machine) -> Vec<Offer> {
    let why_not = mismatch(m);
    let (label, note) = match (&why_not, &m.claude) {
        (None, Ok(v)) => (
            format!("Claude Code {v}"),
            (v != TESTED.claude).then(|| format!("tested with {}", TESTED.claude)),
        ),
        _ => ("Claude Code".into(), None),
    };
    vec![
        Offer {
            agent: AgentKind::Claude,
            label,
            why_not,
            note,
        },
        Offer {
            agent: AgentKind::Fake,
            label: "Fake agent (replays a demo recording)".into(),
            why_not: None,
            note: None,
        },
    ]
}

/// Codex, offered on Linux with the pinned srt and Codex at its tested version or newer.
fn codex_offer(os: Os, srt: &Result<String, String>, codex: Result<String, String>) -> Offer {
    let version = match (os, srt, codex) {
        (Os::Macos, ..) => Err("Codex is tested only on Linux".to_owned()),
        (_, Err(why), _) => Err(why.clone()),
        (_, _, codex) => codex,
    };
    let tested = igris_agents::codex::TESTED_VERSION;
    Offer {
        agent: AgentKind::Codex,
        label: match &version {
            Ok(v) => format!("Codex {v}"),
            Err(_) => "Codex".into(),
        },
        note: (version.as_ref().is_ok_and(|v| v != tested))
            .then(|| format!("tested with {tested}")),
        why_not: version.err().map(|why| format!("{why}.")),
    }
}

/// The first way `m` differs from [`TESTED`], as a sentence.
fn mismatch(m: &Machine) -> Option<String> {
    let t = TESTED;
    let why = match (&m.srt, &m.claude) {
        _ if m.os != t.os => {
            let os = match t.os {
                Os::Linux => "Linux",
                Os::Macos => "macOS",
            };
            format!("Claude Code is tested only on {os} with {}", t.backend)
        }
        (Err(why), _) => why.clone(),
        (Ok(v), _) if v != t.srt => format!("srt {v} isn't the tested {}", t.srt),
        (_, Err(why)) => why.clone(),
        // The rule a launch applies (D144).
        (_, Ok(v)) => igris_agents::claude::supported(v).err()?,
    };
    Some(format!("{why}."))
}

/// [`offers`] for this machine, with Codex after Claude Code: the srt the core runs
/// (`<data>/srt`), and each agent found the way a launch finds it. Runs their `--version`, so
/// keep it off a screen's loop.
pub fn agent_offers() -> Vec<Offer> {
    let srt = Paths::from_env()
        .map_err(|e| format!("IGris's data folder: {e}"))
        .and_then(|p| srt_version(&p));
    let host = claude::Host::from_env();
    let codex = (host.as_ref().map_err(String::clone)).and_then(|h| Ok(codex::found(h)?.1));
    let codex = codex_offer(Os::current(), &srt, codex);
    let mut list = offers(&Machine {
        os: Os::current(),
        srt,
        claude: host.and_then(|h| claude_version(&h)),
    });
    list.insert(1, codex);
    list
}

/// The version of the Claude Code a launch would find, or why there's none.
fn claude_version(h: &claude::Host) -> Result<String, String> {
    let bin = igris_agents::claude::locate(h.claude.as_deref(), &h.home, h.path.as_deref())
        .map_err(|e| match e {
            AgentError::NotFound(_) => {
                "Claude Code wasn't found; install it, or set IGRIS_CLAUDE".to_owned()
            }
            other => other.to_string(),
        })?;
    claude::program_version(&bin, "Claude Code", "")
        .map_err(|e| format!("Claude Code's version: {e}"))
}

/// The version of the srt a launch runs: only the pinned one is ever accepted.
fn srt_version(paths: &Paths) -> Result<String, String> {
    // The same check a launch makes: every file as npm installed it.
    match srt::installed(&paths.srt()) {
        Ok(_) => Ok(srt::VERSION.to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(format!(
            "srt {} isn't installed; run `igris doctor` in a terminal to install it",
            srt::VERSION
        )),
        Err(e) => Err(format!("srt can't run ({e}); run `igris doctor` to fix it")),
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
    /// Held for the core's lifetime: one core per runtime folder and per data folder.
    _locks: [Flock<std::fs::File>; 2],
}

impl Core {
    /// Opens the database (marking tasks left running by a crash `Interrupted`) and binds the
    /// socket, owner-only. Fails with `AddrInUse` if another core holds the runtime or the data
    /// folder.
    pub async fn bind(mut cfg: Config) -> io::Result<Core> {
        cfg.paths.ensure()?;
        if cfg.fake_recording.is_none() {
            cfg.fake_recording = Some(write_default_recording(&cfg.paths)?);
        }
        // The lock, not the socket, decides who runs: two cores starting together could
        // otherwise each take the other's half-made socket for a stale one.
        let hold = |folder: &std::path::Path, held: &'static str| {
            let lock = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(folder.join("core.lock"))?;
            Flock::lock(lock, FlockArg::LockExclusiveNonblock).map_err(|(_, e)| match e {
                Errno::EWOULDBLOCK => io::Error::new(io::ErrorKind::AddrInUse, held),
                e => e.into(),
            })
        };
        let locks = [
            hold(&cfg.paths.runtime, "a core is already running")?,
            // Two on the same tasks would end each other's agents.
            hold(
                &cfg.paths.data,
                "another core, with another runtime folder, already runs these tasks",
            )?,
        ];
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
            _locks: locks,
        })
    }

    /// Serves clients until a `shutdown` request, SIGTERM or SIGINT, then removes the socket.
    pub async fn run(self) -> io::Result<()> {
        // `pkill` and a logout send SIGTERM. Ending on it like on `shutdown` takes every agent
        // and check along: their processes have groups of their own and would go on without us.
        let mut term = signal(SignalKind::terminate())?;
        let mut int = signal(SignalKind::interrupt())?;
        engine::schedule(&self.shared);
        tokio::spawn(land::reopen_cards(self.shared.clone()));
        loop {
            tokio::select! {
                conn = self.listener.accept() => {
                    let (stream, _) = conn?;
                    tokio::spawn(conn::serve(self.shared.clone(), stream));
                }
                () = self.shared.shutdown.notified() => break,
                _ = term.recv() => break,
                _ = int.recv() => break,
            }
        }
        self.shared.ending.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(self.shared.cfg.paths.socket());
        Ok(())
    }
}

/// The hidden `igris core` command.
pub fn main_entry() -> io::Result<()> {
    let cfg = Config::from_env()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let ended = runtime.block_on(async { Core::bind(cfg).await?.run().await });
    // This ends the agents at once. A git that hangs doesn't keep the core from ending.
    runtime.shutdown_timeout(Duration::from_secs(2));
    ended
}

fn write_default_recording(paths: &Paths) -> io::Result<PathBuf> {
    let root = Root::open(&paths.data)?;
    root.create_dir_all("fake".as_ref())?;
    let rel = std::path::Path::new("fake/default.jsonl");
    io::Write::write_all(&mut root.write(rel)?, DEFAULT_FAKE_RECORDING.as_bytes())?;
    Ok(paths.data.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tested() -> Machine {
        Machine {
            os: Os::Linux,
            srt: Ok(TESTED.srt.into()),
            claude: Ok(TESTED.claude.into()),
        }
    }

    /// Claude's offer, and that the fake is offered after it whatever the machine.
    fn claude(m: &Machine) -> Offer {
        let list = offers(m);
        assert_eq!(list.len(), 2, "{list:?}");
        assert_eq!(list[1].agent, AgentKind::Fake);
        assert_eq!(list[1].why_not, None, "the fake is always offered");
        assert_eq!(list[0].agent, AgentKind::Claude);
        list[0].clone()
    }

    #[test]
    fn the_record_is_linux_with_the_pinned_srt_and_the_tested_claude() {
        assert_eq!(
            TESTED,
            Tested {
                os: Os::Linux,
                backend: "bubblewrap",
                srt: "0.0.83",
                claude: "2.1.355",
            }
        );
    }

    #[test]
    fn claude_is_offered_on_the_tested_combination() {
        let c = claude(&tested());
        assert_eq!(c.why_not, None);
        assert_eq!(c.label, "Claude Code 2.1.355");
    }

    #[test]
    fn a_newer_claude_is_offered_with_a_note() {
        for v in ["2.1.400", "2.2.0", "3.0.0"] {
            let c = claude(&Machine {
                claude: Ok(v.into()),
                ..tested()
            });
            assert_eq!(c.why_not, None, "{v}");
            assert_eq!(c.label, format!("Claude Code {v}"));
            assert_eq!(c.note.as_deref(), Some("tested with 2.1.355"), "{v}");
        }
        assert_eq!(claude(&tested()).note, None);
    }

    #[test]
    fn an_older_or_unreadable_claude_is_not_offered() {
        let c = claude(&Machine {
            claude: Ok("2.1.300".into()),
            ..tested()
        });
        assert_eq!(c.label, "Claude Code");
        assert_eq!(
            c.why_not.as_deref(),
            Some("Claude Code 2.1.300 is older than the tested 2.1.355; update Claude Code.")
        );
        let c = claude(&Machine {
            claude: Ok("next".into()),
            ..tested()
        });
        assert_eq!(
            c.why_not.as_deref(),
            Some("Claude Code reported its version as \"next\", which IGris can't read.")
        );
    }

    #[test]
    fn codex_is_offered_at_its_tested_version_or_newer_and_else_says_why() {
        let srt = Ok(srt::VERSION.to_owned());
        let c = codex_offer(Os::Linux, &srt, Ok("0.175.0".into()));
        assert_eq!((c.agent, c.why_not, c.note), (AgentKind::Codex, None, None));
        assert_eq!(c.label, "Codex 0.175.0");
        let c = codex_offer(Os::Linux, &srt, Ok("0.180.0".into()));
        assert_eq!(c.note.as_deref(), Some("tested with 0.175.0"));
        for (os, srt, codex, why) in [
            (
                Os::Linux,
                &srt,
                Err("Codex wasn't found".into()),
                "Codex wasn't found.",
            ),
            (
                Os::Linux,
                &Err("no srt".into()),
                Ok("0.175.0".into()),
                "no srt.",
            ),
            (
                Os::Macos,
                &srt,
                Ok("0.175.0".into()),
                "Codex is tested only on Linux.",
            ),
        ] {
            assert_eq!(codex_offer(os, srt, codex).why_not.as_deref(), Some(why));
        }
        assert_eq!(runs_where(&AgentKind::Codex), "sandboxed (srt)");
    }

    #[test]
    fn another_srt_version_is_not_offered() {
        let m = Machine {
            srt: Ok("0.0.84".into()),
            ..tested()
        };
        assert_eq!(
            claude(&m).why_not.as_deref(),
            Some("srt 0.0.84 isn't the tested 0.0.83.")
        );
    }

    #[test]
    fn a_missing_srt_or_claude_says_why() {
        let m = Machine {
            srt: Err("srt 0.0.83 isn't installed".into()),
            ..tested()
        };
        assert_eq!(
            claude(&m).why_not.as_deref(),
            Some("srt 0.0.83 isn't installed.")
        );
        let m = Machine {
            claude: Err("Claude Code wasn't found".into()),
            ..tested()
        };
        assert_eq!(
            claude(&m).why_not.as_deref(),
            Some("Claude Code wasn't found.")
        );
    }

    #[test]
    fn only_the_pinned_srt_as_npm_installed_it_counts() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths {
            data: d.path().join("data"),
            runtime: d.path().join("run"),
        };
        let Err(why) = srt_version(&paths) else {
            panic!("no srt counted");
        };
        assert_eq!(
            why,
            "srt 0.0.83 isn't installed; run `igris doctor` in a terminal to install it"
        );
        // Laid out like srt 0.0.83, but not npm's files.
        let pkg = paths
            .srt()
            .join("node_modules/@anthropic-ai/sandbox-runtime");
        std::fs::create_dir_all(pkg.join("dist")).unwrap();
        std::fs::write(
            pkg.join("package.json"),
            r#"{"name":"@anthropic-ai/sandbox-runtime","version":"0.0.83"}"#,
        )
        .unwrap();
        std::fs::write(pkg.join("dist/cli.js"), "").unwrap();
        for arch in ["x64", "arm64"] {
            let helper = pkg.join("vendor/seccomp").join(arch);
            std::fs::create_dir_all(&helper).unwrap();
            std::fs::write(helper.join("apply-seccomp"), "").unwrap();
        }
        std::fs::create_dir_all(paths.srt().join("node_modules/.bin")).unwrap();
        std::os::unix::fs::symlink(
            "../@anthropic-ai/sandbox-runtime/dist/cli.js",
            paths.srt().join("node_modules/.bin/srt"),
        )
        .unwrap();
        for (name, text) in [
            ("package.json", srt::PACKAGE_JSON),
            ("package-lock.json", srt::PACKAGE_LOCK),
        ] {
            std::fs::write(paths.srt().join(name), text).unwrap();
        }
        let Err(why) = srt_version(&paths) else {
            panic!("a fake srt counted");
        };
        assert!(why.contains("igris doctor"), "{why}");
    }

    #[test]
    fn a_wrapper_script_on_path_says_what_it_is() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let wrapper = d.path().join("claude");
        std::fs::write(&wrapper, "#!/bin/sh\nexec /opt/elsewhere/claude \"$@\"\n").unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let host = claude::Host {
            home: d.path().join("nohome"),
            path: Some(d.path().as_os_str().to_owned()),
            claude: None,
            claude_config_dir: None,
            codex: None,
            codex_home: None,
            igris: PathBuf::from("/usr/bin/true"),
        };
        let why = claude_version(&host).unwrap_err();
        assert!(why.contains("is a script"), "{why}");
        assert!(why.contains("IGRIS_CLAUDE"), "{why}");
        let host = claude::Host { path: None, ..host };
        assert_eq!(
            claude_version(&host).unwrap_err(),
            "Claude Code wasn't found; install it, or set IGRIS_CLAUDE"
        );
    }

    #[test]
    fn macos_is_not_offered_claude() {
        let m = Machine {
            os: Os::Macos,
            ..tested()
        };
        assert_eq!(
            claude(&m).why_not.as_deref(),
            Some("Claude Code is tested only on Linux with bubblewrap.")
        );
    }
}
