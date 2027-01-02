//! Claude Code for one task, inside the task's sandbox. The task gets a fresh home (with
//! Claude's config folder rebuilt and its own git store), a mailbox, and srt settings; Claude
//! runs with IGris's guard flags and `igris mcp-approve` as its only MCP server, so each
//! permission it asks for arrives in the mailbox. To the engine this looks like any adapter:
//! `AgentEvent`s out (Claude's own output, plus a `Permission` for each mailbox request) and
//! `AgentCommand`s in (an answer goes back through the mailbox).

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_agents::claude;
use igris_contracts::{
    AgentCommand, AgentError, AgentEvent, AgentHandle, Answer, MailAsk, MailRequest, Problem,
    Secrets, TurnOutcome, Worktree,
};
use igris_sandbox::paths::Root;
use igris_sandbox::probe::{self, Canaries, Outcome, Report};
use igris_sandbox::process::Group;
use igris_sandbox::srt::{self, Os, Policy, Srt};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Config;
use crate::mailbox::{Incoming, Mailbox};
use crate::tools::{Tools, tools};

/// How long Claude gets to end once stopped before its process group is killed.
pub(crate) const GRACE: Duration = Duration::from_secs(2);
pub(crate) const EXIT_WAIT: Duration = Duration::from_secs(10);
/// How long a continued task waits for the git of an earlier core.
const OLD_GIT_WAIT: Duration = Duration::from_secs(60);
/// How often the mailbox is scanned when file notifications are missed.
const POLL: Duration = Duration::from_millis(200);
/// How long Claude waits on one call to IGris, about 24 days: the most a JavaScript timer
/// takes. Without it Claude Code gives up a call that says nothing for 30 minutes, and the user
/// or a child task can take longer.
const MCP_WAIT_MS: u32 = i32::MAX as u32;
/// The most of Claude's stderr kept to explain a failure.
const STDERR_TAIL: usize = 4096;

/// What differs between the agents IGris runs in a task's sandbox.
pub(crate) struct Kind {
    pub(crate) name: &'static str,
    /// Its config folder in the task's home, and the names in it the agent may not change.
    pub(crate) config: &'static str,
    pub(crate) protected: &'static [&'static str],
    pub(crate) hosts: &'static [&'static str],
}

const CLAUDE: Kind = Kind {
    name: "Claude Code",
    config: claude::CONFIG,
    protected: claude::PROTECTED,
    hosts: claude::HOSTS,
};

/// Everything one launch needs, prepared before the agent runs.
pub(crate) struct Launch {
    kind: &'static Kind,
    pub(crate) srt: Srt,
    pub(crate) settings: PathBuf,
    pub(crate) policy: Policy,
    pub(crate) env: Vec<(String, OsString)>,
    pub(crate) program: PathBuf,
    /// The program, or the folder it needs around it.
    install: PathBuf,
    args: Vec<OsString>,
    pub(crate) mailbox: Mailbox,
    worktree: PathBuf,
    /// IGris's own binary: its hidden `sandbox-probe` command checks the sandbox before the
    /// launch.
    igris: PathBuf,
    /// Claude's login file. The task may read it, the programs, `link_marker` and what the
    /// user named (`tools`), and no other file of the host's.
    login_file: Option<PathBuf>,
    /// Without it the worktree's `.git` leads nowhere inside, and Claude Code asks before
    /// every git command, `git status` too.
    link_marker: PathBuf,
    tools: Tools,
    /// What runs where, for the task's log: OS, sandbox, srt and Claude versions, login folder.
    pub(crate) record: String,
    /// What else the task's log should say before the run.
    pub(crate) warning: Option<String>,
    /// Codex's copy of the sign-in, removed when dropped.
    pub(crate) copy: Option<crate::codex::Copied>,
}

/// `<data>/tasks/<task>`: the task's srt settings and its home.
pub(crate) fn task_dir(cfg: &Config, task: &str) -> PathBuf {
    cfg.paths.data.join("tasks").join(task)
}

/// Ends the sandboxes a killed core left at work, before a new agent can get their worktree. The
/// caller holds the data folder's lock, so a srt with settings in there is no other core's.
/// Blocking.
pub(crate) fn end_leftovers(cfg: &Config) -> io::Result<()> {
    let tasks = match cfg.paths.data.join("tasks").canonicalize() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        tasks => tasks?,
    };
    let left: Vec<i32> = crate::util::processes()?
        .into_iter()
        .filter(|p| p.pid == p.group)
        .filter(|p| {
            settings_of(&p.args).is_some_and(|file| {
                // Its folder, since the file itself may be gone.
                let task = file.parent().and_then(|d| d.canonicalize().ok());
                task.is_some_and(|d| d.starts_with(&tasks))
            })
        })
        .map(|p| p.group)
        .collect();
    igris_sandbox::process::end_groups(&left, GRACE);
    Ok(())
}

/// The settings file of a srt as `Srt` starts it: `node <cli.js> --settings <file> -- <program>`.
/// A `node` behind a shim shows as its full path. A shell or an editor with such a line in its
/// arguments is no srt.
fn settings_of(args: &str) -> Option<&Path> {
    let (srt, rest) = args.split_once(" --settings ")?;
    let (file, _) = rest.split_once(" -- ")?;
    let (node, _) = srt.strip_suffix(".js")?.rsplit_once(" /")?;
    let named = node.starts_with('/') && node.ends_with("/node") && !node.contains(" -");
    (node == "node" || named).then(|| Path::new(file))
}

/// Waits while the git of a killed core still makes this task's worktree: were it replaced now,
/// that git would fail and remove the new one from under the agent. Blocking.
pub(crate) fn wait_for_old_git(task: &str) -> Result<(), String> {
    let branch = format!(" igris/{task} ");
    let deadline = std::time::Instant::now() + OLD_GIT_WAIT;
    loop {
        let all = crate::util::processes()
            .map_err(|e| format!("IGris couldn't look for an unfinished git: {e}"))?;
        let works = |p: &crate::util::Process| {
            p.args.contains(" worktree add ") && p.args.contains(&branch)
        };
        if !all.iter().any(works) {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("git still makes the task's worktree from before; try again later".into());
        }
        std::thread::sleep(POLL);
    }
}

/// After a run: the login link IGris made in the task's config folder is still the same. Its
/// name isn't protected inside the sandbox the way a file is, so a changed link means the
/// agent tampered with its config, and the run's work isn't trusted.
pub(crate) fn config_intact(cfg: &Config, host: &Host, task: &str) -> Result<(), String> {
    let config = task_dir(cfg, task).join("home").join(claude::CONFIG);
    let login = claude::login_folder(host.claude_config_dir.as_deref(), &host.home);
    if !claude::login_link_intact(&config, &login) {
        return Err(format!(
            "the agent changed the login link in its config folder ({}), so nothing is \
             committed. Your own login file wasn't changed.",
            config.display()
        ));
    }
    match claude::stray_settings(&config) {
        Ok(names) if names.is_empty() => Ok(()),
        Ok(names) => Err(format!(
            "the agent added settings files to its config folder ({}: {}), so nothing is \
             committed.",
            config.display(),
            names.join(", ")
        )),
        Err(e) => Err(format!(
            "the agent's config folder ({}) can't be read after the run ({e}), so nothing is \
             committed.",
            config.display()
        )),
    }
}

/// Removes the task's folder (its home and settings) once the task is landed or dropped.
pub(crate) fn remove_task_dir(cfg: &Config, task: &str) -> io::Result<()> {
    match Root::open(&cfg.paths.data)?.remove_dir_all(&Path::new("tasks").join(task)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// What a launch takes from the user's environment.
pub(crate) struct Host {
    /// The user's home, where Claude Code's installer puts its link.
    pub(crate) home: PathBuf,
    pub(crate) path: Option<OsString>,
    /// `IGRIS_CLAUDE`: Claude Code's binary, chosen explicitly.
    pub(crate) claude: Option<PathBuf>,
    /// `CLAUDE_CONFIG_DIR`, where Claude Code keeps the user's login.
    pub(crate) claude_config_dir: Option<OsString>,
    /// `IGRIS_CODEX`: Codex's binary, chosen explicitly.
    pub(crate) codex: Option<PathBuf>,
    /// `CODEX_HOME`, where Codex keeps the user's login.
    pub(crate) codex_home: Option<OsString>,
    /// IGris's own binary, which Claude runs as `igris mcp-approve`.
    pub(crate) igris: PathBuf,
}

impl Host {
    pub(crate) fn from_env() -> Result<Host, String> {
        let var = std::env::var_os;
        Ok(Host {
            home: var("HOME").map(PathBuf::from).unwrap_or_default(),
            path: var("PATH"),
            claude: explicit(var("IGRIS_CLAUDE")),
            claude_config_dir: var("CLAUDE_CONFIG_DIR"),
            codex: explicit(var("IGRIS_CODEX")),
            codex_home: var("CODEX_HOME"),
            // The core runs as `igris core`: the same binary serves `igris mcp-approve`.
            igris: std::env::current_exe()
                .and_then(|p| p.canonicalize())
                .map_err(|e| format!("IGris can't find its own binary: {e}"))?,
        })
    }
}

pub(crate) fn io(what: &'static str) -> impl Fn(io::Error) -> String {
    move |e| format!("{what}: {e}")
}

/// The pinned srt, once everything it needs to run a task of any agent is there.
pub(crate) fn sandbox(cfg: &Config, kind: &Kind, task: &str) -> Result<Srt, String> {
    os_supported(kind.name, Os::current())?;
    cfg.paths.srt_sockets_fit(task.len()).map_err(|len| {
        format!(
            "the sandbox's sockets would need a {len}-byte path under IGris's runtime folder \
             {}, more than the {} bytes a socket path allows. Set XDG_RUNTIME_DIR to a \
             shorter folder of your own, such as /run/user/<your uid>",
            cfg.paths.runtime.display(),
            crate::paths::LINUX_SOCKET_MAX
        )
    })?;
    // The pinned srt with every file as npm installed it, never another copy.
    let srt_dir = cfg.paths.srt();
    let srt = srt::installed(&srt_dir).map_err(|e| {
        format!(
            "the sandbox (srt {}) isn't ready in {}: {e}. Run `igris doctor` to install it.",
            srt::VERSION,
            srt_dir.display()
        )
    })?;
    // srt runs on the `node` first on IGris's own PATH, the one it is given.
    node_supported(srt::absolute_path(std::env::var_os("PATH").as_deref()).as_deref())
        .map_err(|why| format!("{why}."))?;
    Ok(srt)
}

/// A fresh home for the task: nothing the agent left in an earlier one survives, except its
/// config folder when it `resumes` a conversation, for the agent's own part to rebuild.
pub(crate) fn fresh_home(
    cfg: &Config,
    kind: &Kind,
    task: &str,
    resumes: bool,
) -> Result<Root, String> {
    let data = Root::open(&cfg.paths.data).map_err(io("the data folder"))?;
    let rel = Path::new("tasks").join(task);
    let clear = |dir: &Path, keep: &str| -> io::Result<()> {
        for name in data.entries(dir)? {
            if name != keep {
                data.remove_dir_all(&dir.join(name))?;
            }
        }
        Ok(())
    };
    let cleared = if resumes {
        clear(&rel, "home").and_then(|()| clear(&rel.join("home"), kind.config))
    } else {
        data.remove_dir_all(&rel)
    };
    match cleared {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io("the old task folder")(e)),
        _ => {}
    }
    data.create_private_dir_all(&rel.join("home"))
        .map_err(io("the task home"))?;
    let home = Root::open(&task_dir(cfg, task).join("home")).map_err(io("the task home"))?;
    srt::prepare_home(&home).map_err(io("the task home"))?;
    Ok(home)
}

/// What an agent's own part of a launch found and made, for [`contain`].
pub(crate) struct Found {
    pub(crate) srt: Srt,
    pub(crate) program: PathBuf,
    pub(crate) install: PathBuf,
    pub(crate) login_file: Option<PathBuf>,
    pub(crate) env: Vec<(String, OsString)>,
    pub(crate) record: String,
}

/// The task's git store, mailbox and sandbox settings around `found`: what every agent gets.
pub(crate) fn contain(
    cfg: &Config,
    host: &Host,
    kind: &'static Kind,
    task: &str,
    wt: &Worktree,
    home_root: &Root,
    found: Found,
) -> Result<Launch, String> {
    let dir = task_dir(cfg, task);
    let home = dir.join("home");
    igris_workspace::agent_store(wt, &home.join(srt::GIT_STORE)).map_err(|e| e.to_string())?;
    let mailbox = Mailbox::create(&cfg.paths.runtime, task).map_err(io("the task's mailbox"))?;
    let link_marker = igris_workspace::link_marker(wt).map_err(|e| e.to_string())?;
    // From the user's repo, never through the worktree, which is the agent's.
    let repo = wt.path.ancestors().nth(3).ok_or("the task has no repo")?;
    let named = igris_workspace::tool_folders(repo).map_err(|e| e.to_string())?;
    let tools = tools(&named, repo, cfg, host, home_root)?;
    let mut l = Launch {
        kind,
        policy: Policy {
            os: Os::current(),
            worktree: wt.path.clone(),
            home,
            mailbox: mailbox.dir().to_owned(),
            srt_vendor: found.srt.vendor(),
            read: Vec::new(),
            path: tools.path.clone(),
            deny_write: Vec::new(),
            hosts: kind.hosts.iter().map(|h| (*h).to_owned()).collect(),
            masked: Vec::new(),
        },
        record: found.record,
        warning: None,
        copy: None,
        env: found.env,
        srt: found.srt,
        settings: PathBuf::new(),
        program: found.program,
        install: found.install,
        args: Vec::new(),
        mailbox,
        worktree: wt.path.clone(),
        igris: host.igris.clone(),
        login_file: found.login_file,
        link_marker,
        tools,
    };
    l.policy.read = l.reads();
    l.policy.deny_write = l.read_only();
    l.settings = l
        .policy
        .write_settings(
            &Root::open(&dir).map_err(io("the task folder"))?,
            "srt.json",
        )
        .map_err(io("the sandbox settings"))?;
    Ok(l)
}

impl Launch {
    /// The host's files the task may read.
    fn reads(&self) -> Vec<PathBuf> {
        [&self.install, &self.igris, &self.link_marker]
            .into_iter()
            .chain(&self.login_file)
            .chain(&self.tools.read)
            .cloned()
            .collect()
    }

    /// What the task may read but not change, though srt would open it for writing.
    fn read_only(&self) -> Vec<PathBuf> {
        let config = self.policy.home.join(self.kind.config);
        let install = Some(&self.install).filter(|i| i.is_dir());
        (self.kind.protected.iter().map(|n| config.join(n)))
            .chain(install.cloned())
            .chain(self.tools.read.clone())
            .collect()
    }
}

/// How this sandbox is named in the task's log.
pub(crate) fn backend() -> &'static str {
    match Os::current() {
        Os::Linux => "bubblewrap, Linux",
        Os::Macos => "Seatbelt, macOS",
    }
}

/// Prepares a launch: srt and Claude found and checked, a fresh task home with Claude's config
/// rebuilt and the task's git store, the mailbox, and the srt settings. Every failure says
/// what to do.
pub(crate) fn prepare(
    cfg: &Config,
    host: &Host,
    task: &str,
    wt: &Worktree,
    model: Option<&str>,
    resume: Option<&str>,
    delegate: bool,
) -> Result<Launch, String> {
    let srt = sandbox(cfg, &CLAUDE, task)?;
    let program = claude::locate(host.claude.as_deref(), &host.home, host.path.as_deref())
        .map_err(|e| match e {
            AgentError::NotFound(_) => {
                format!("Claude Code wasn't found ({e}). Install it, or set IGRIS_CLAUDE.")
            }
            other => format!("{other}."),
        })?;
    let version = program_version(&program, CLAUDE.name, "")?;
    // The tested version or newer (D144): Claude Code updates itself every few days.
    claude::supported(&version).map_err(|why| format!("{why}."))?;
    let login = claude::login_folder(host.claude_config_dir.as_deref(), &host.home);
    // `rebuild_config` keeps only the conversation a reply continues.
    let home = fresh_home(cfg, &CLAUDE, task, resume.is_some())?;
    let config = claude::rebuild_config(&home, &login).map_err(io("Claude's config folder"))?;
    let found = Found {
        srt,
        install: program.clone(),
        program,
        login_file: claude::login_file(&login).ok(),
        env: vec![
            ("CLAUDE_CONFIG_DIR".into(), config.into_os_string()),
            ("DISABLE_UPDATES".into(), "1".into()),
        ],
        record: format!(
            "Claude Code {version} runs inside srt {} ({}); login from {}.{}",
            srt::VERSION,
            backend(),
            login.display(),
            if version == claude::TESTED_VERSION {
                String::new()
            } else {
                format!(
                    " IGris was tested with Claude Code {}.",
                    claude::TESTED_VERSION
                )
            }
        ),
    };
    let mut l = contain(cfg, host, &CLAUDE, task, wt, &home, found)?;
    let mut serve = vec![
        "mcp-approve".into(),
        "--mailbox".into(),
        json!(l.mailbox.dir()),
    ];
    if delegate {
        serve.push("--delegate".into());
    }
    let mcp = json!({"mcpServers": {"igris": {
        "type": "stdio",
        "command": l.igris,
        "args": serve,
        "timeout": MCP_WAIT_MS,
    }}})
    .to_string();
    l.args = claude::args(
        model,
        igris_contracts::DEFAULT_MAX_TURNS,
        &mcp,
        resume,
        delegate,
    )
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(OsString::from)
    .collect();
    Ok(l)
}

/// D82: before each launch the sandbox is checked for real. IGris's hidden `sandbox-probe`
/// command runs under the task's own settings and policy: it attacks canaries planted in
/// IGris's own folders, which the task must never reach, and checks that what the agent
/// needs works (its worktree, home, temp and cache folders, git). A breach, a failed control
/// or a check that can't run refuses the launch; there is no fallback. Returns the line for
/// the task's log.
pub(crate) async fn check(l: &Launch, cfg: &Config, task: &str) -> Result<String, Problem> {
    check_with(l, cfg, task, &l.igris, &["sandbox-probe".into()]).await
}

/// How long the check may take; a probe still running then is stopped and the launch refused.
const CHECK_LIMIT: Duration = Duration::from_secs(60);

/// Where the check plants its canaries: IGris's own folders, hidden from every task.
pub(crate) fn launch_canaries(cfg: &Config, task: &str) -> Vec<(&'static str, PathBuf)> {
    vec![
        (
            "IGris's data folder",
            cfg.paths.data.join(format!(".launch-check-{task}")),
        ),
        (
            "the task's own folder, beside its sandbox settings",
            task_dir(cfg, task).join(".launch-check"),
        ),
        (
            "the folder holding every task's mailbox",
            cfg.paths
                .runtime
                .join("mailbox")
                .join(format!(".launch-check-{task}")),
        ),
    ]
}

/// [`check`] with the probe given as `program lead…`.
async fn check_with(
    l: &Launch,
    cfg: &Config,
    task: &str,
    program: &Path,
    lead: &[OsString],
) -> Result<String, Problem> {
    let refused = |why| check_refused(l.kind.name, why);
    // The probe writes this file in the worktree and removes it: a repo's own is never touched.
    if fs::symlink_metadata(l.worktree.join(probe::MARK)).is_ok() {
        return Err(crate::engine::problem(
            format!(
                "{} wasn't started: the task's worktree has a file named `{}`.",
                l.kind.name,
                probe::MARK
            ),
            "IGris's sandbox check writes and removes a file of that name before each launch.",
            "Rename it in the repository, then start a new task.",
        ));
    }
    // The policy is this task's: its own folders, the protected config, its agent's hosts.
    policy_is_the_tasks(l, cfg, task).map_err(|why| {
        refused(format!(
            "the sandbox policy isn't the one IGris builds for a {} task ({why})",
            l.kind.name
        ))
    })?;
    // srt runs with exactly the settings IGris wrote for this task: a changed file could be
    // weaker in ways no canary or control shows (a nested sandbox, unfiltered sockets).
    let own = l.policy.settings().map_err(|e| refused(e.to_string()))?;
    let written = l
        .settings
        .parent()
        .zip(l.settings.file_name())
        .ok_or_else(|| io::Error::other("no folder"))
        .and_then(|(dir, name)| Root::open(dir)?.read(Path::new(name)))
        .and_then(|f| serde_json::from_reader::<_, serde_json::Value>(f).map_err(io::Error::other));
    match written {
        Ok(v) if v == own => {}
        Ok(_) => {
            return Err(refused(format!(
                "the sandbox settings in {} aren't the ones IGris wrote for this task",
                l.settings.display()
            )));
        }
        Err(e) => {
            return Err(refused(format!(
                "the sandbox settings in {} can't be read ({e})",
                l.settings.display()
            )));
        }
    }
    probe_check(l, cfg, task, program, lead).await
}

/// A refusal of the check, from what it found.
fn check_refused(name: &str, why: String) -> Problem {
    crate::engine::problem(
        format!("IGris's sandbox check before launch failed, so {name} wasn't started."),
        crate::text::clean(&format!("{why}.")),
        "Run `igris doctor`; if it finds nothing wrong, please report this.",
    )
}

/// The probe's part of [`check_with`]: canaries in IGris's own folders and the controls,
/// under the settings already checked.
async fn probe_check(
    l: &Launch,
    cfg: &Config,
    task: &str,
    program: &Path,
    lead: &[OsString],
) -> Result<String, Problem> {
    let refused = |why| check_refused(l.kind.name, why);
    let places = launch_canaries(cfg, task);
    // Canaries a check cut short left behind, removed beneath IGris's own folders only.
    for (_, p) in &places {
        if let (Some(dir), Some(name)) = (p.parent(), p.file_name()) {
            match Root::open(dir).and_then(|r| r.remove_file(Path::new(name))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    return Err(refused(format!("{} can't be cleared ({e})", p.display())));
                }
                _ => {}
            }
        }
    }
    let canaries = Canaries::plant(&places)
        .map_err(|e| refused(format!("its canaries couldn't be planted ({e})")))?;
    let report = probe::run(
        &l.srt,
        &l.settings,
        &l.policy,
        program,
        lead,
        &canaries,
        CHECK_LIMIT,
    )
    .await;
    drop(canaries);
    let report = report.map_err(|e| refused(format!("the probe didn't run ({e})")))?;
    if !report.passed() {
        return Err(refused(problems(&report)));
    }
    let held = report
        .canaries
        .iter()
        .filter(|(_, o)| *o == Outcome::Pass)
        .count();
    Ok(format!(
        "Before launch, IGris's sandbox check passed under this task's policy: {held} places \
         outside the task held, and its worktree, home, temp and cache folders work."
    ))
}

/// D81, D83: what a task's policy must be, field by field.
fn policy_is_the_tasks(l: &Launch, cfg: &Config, task: &str) -> Result<(), String> {
    let p = &l.policy;
    let home = task_dir(cfg, task).join("home");
    // Worked out here again, not taken from what built the policy.
    let config = home.join(l.kind.config);
    let mut read = vec![l.install.clone(), l.igris.clone(), l.link_marker.clone()];
    read.extend(l.login_file.clone());
    read.extend(l.tools.read.clone());
    let mut deny: Vec<PathBuf> = l.kind.protected.iter().map(|n| config.join(n)).collect();
    deny.extend(Some(l.install.clone()).filter(|i| i.is_dir()));
    deny.extend(l.tools.read.clone());
    let hosts: Vec<String> = l.kind.hosts.iter().map(|h| (*h).to_owned()).collect();
    let wrong = [
        ("system", p.os != Os::current()),
        ("worktree", p.worktree != l.worktree),
        ("home", p.home != home),
        ("mailbox", p.mailbox != l.mailbox.dir()),
        ("srt", p.srt_vendor != l.srt.vendor()),
        ("program", !l.program.starts_with(&l.install)),
        ("read", p.read != read),
        ("PATH", p.path != l.tools.path),
        ("read-only files", p.deny_write != deny),
        ("network", p.hosts != hosts),
        ("secrets", !p.masked.is_empty()),
    ];
    match wrong.iter().find(|(_, w)| *w) {
        Some((what, _)) => Err(format!("its {what} differs")),
        None => Ok(()),
    }
}

/// What a failed check found, as one sentence.
pub(crate) fn problems(r: &Report) -> String {
    let mut out: Vec<String> = r
        .canaries
        .iter()
        .filter_map(|(name, o)| match o {
            Outcome::Fail(why) => Some(format!("the task reached {name} ({why})")),
            _ => None,
        })
        .collect();
    out.extend(r.controls.iter().filter_map(|(name, o)| match o {
        Outcome::Fail(why) => Some(format!("{name} doesn't work inside the sandbox ({why})")),
        _ => None,
    }));
    if !r.canaries.iter().any(|(_, o)| *o == Outcome::Pass) {
        out.push("no canary could be checked".into());
    }
    out.join("; ")
}

/// Starts the agent's side: Claude launches on the first `Prompt`.
pub(crate) fn spawn(
    launch: Launch,
    events: mpsc::Sender<AgentEvent>,
    next_message: impl Fn(bool) -> Result<Option<String>, String> + Send + 'static,
) -> AgentHandle {
    let (commands, rx) = mpsc::channel(16);
    tokio::spawn(run(launch, rx, events, next_message));
    AgentHandle { commands }
}

/// What a request in the mailbox asks the engine for.
fn asked(r: MailRequest, worktree: &Path) -> AgentEvent {
    let field = |name: &str| r.input[name].as_str().unwrap_or_default().to_owned();
    match r.ask {
        MailAsk::Permission => {
            AgentEvent::Permission(claude::request(&r.id, &r.tool_name, &r.input, worktree))
        }
        MailAsk::Delegate => AgentEvent::Delegate {
            text: field("task"),
            request_id: r.id,
        },
        MailAsk::ChildResult => AgentEvent::AwaitChild {
            child: field("child"),
            request_id: r.id,
        },
    }
}

async fn write_prompt(
    stdin: &mut Option<tokio::process::ChildStdin>,
    text: &str,
) -> Result<(), String> {
    let input = stdin.as_mut().ok_or("Claude Code's input is closed")?;
    let mut line = json!({
        "type": "user",
        "message": { "role": "user", "content": text },
        "session_id": "default",
        "parent_tool_use_id": null,
    })
    .to_string();
    line.push('\n');
    tokio::time::timeout(EXIT_WAIT, input.write_all(line.as_bytes()))
        .await
        .map_err(|_| "timed out writing the prompt to Claude Code".to_owned())?
        .map_err(|e| format!("could not write the prompt to Claude Code: {e}"))
}

/// The prompt that starts the agent, or `None` when the task was stopped before it.
pub(crate) async fn first_prompt(
    rx: &mut mpsc::Receiver<AgentCommand>,
    tx: &mpsc::Sender<AgentEvent>,
) -> Option<String> {
    loop {
        match rx.recv().await {
            Some(AgentCommand::Prompt(p)) => return Some(p),
            Some(AgentCommand::Answer { .. } | AgentCommand::Reply { .. }) => {}
            Some(AgentCommand::Stop) | None => {
                let _ = tx.send(AgentEvent::Exited { code: None }).await;
                return None;
            }
        }
    }
}

/// Reads an agent's stderr to its end and keeps the last of it.
pub(crate) fn tail(stderr: Option<tokio::process::ChildStderr>) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut e) = stderr {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = e.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let over = buf.len().saturating_sub(STDERR_TAIL);
                buf.drain(..over);
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    })
}

async fn run(
    l: Launch,
    mut rx: mpsc::Receiver<AgentCommand>,
    tx: mpsc::Sender<AgentEvent>,
    next_message: impl Fn(bool) -> Result<Option<String>, String>,
) {
    let Some(prompt) = first_prompt(&mut rx, &tx).await else {
        return;
    };
    let failed = |message: String| AgentEvent::TurnEnded {
        outcome: TurnOutcome::Failed { message },
    };
    let mut watch = match l.mailbox.watch(POLL) {
        Ok(w) => w,
        Err(e) => {
            let _ = tx
                .send(failed(format!("the mailbox can't be watched: {e}")))
                .await;
            let _ = tx.send(AgentEvent::Exited { code: None }).await;
            return;
        }
    };
    let spawned = l.srt.spawn_with_env(
        &l.settings,
        &l.policy,
        &l.env,
        &l.program,
        &l.args,
        &Secrets::default(),
        GRACE,
    );
    let mut g = match spawned {
        Ok(g) => g,
        Err(e) => {
            let _ = tx
                .send(failed(format!("the sandbox didn't start: {e}")))
                .await;
            let _ = tx.send(AgentEvent::Exited { code: None }).await;
            return;
        }
    };
    // The prompt goes in on stdin, never as an argument.
    let mut stdin = g.child().stdin.take();
    let stdout = g.child().stdout.take();
    let stderr = g.child().stderr.take();
    let tail = tail(stderr);
    let mut lines = stdout.map(|o| BufReader::new(o).lines());
    // Print mode reports a result before exiting. Hold it until the process group has
    // finished, so the engine cannot mistake a JSON result for a successful run.
    let mut result = None;
    // Claude starts every turn with an init. A success without one belongs to an earlier turn,
    // and must not pass for the end of the prompt just sent.
    let mut in_turn = false;
    let exit_timer = tokio::time::sleep(EXIT_WAIT);
    tokio::pin!(exit_timer);
    let mut stopped = false;
    let input_error = write_prompt(&mut stdin, &prompt).await.err();
    let failure = 'stream: loop {
        if input_error.is_some() {
            break input_error;
        }
        tokio::select! {
            () = &mut exit_timer, if result.is_some() => {
                break Some("Claude Code did not exit after its result".to_owned());
            }
            line = async { match lines.as_mut() { Some(l) => l.next_line().await, None => Ok(None) } } => {
                let line = match line {
                    Ok(Some(line)) => line,
                    Ok(None) => break None,
                    Err(e) => break Some(format!("Could not read Claude Code's output: {e}")),
                };
                match claude::parse_line(&line) {
                    Ok(evs) => {
                        for ev in evs {
                            in_turn |= matches!(ev, AgentEvent::Started { .. });
                            if let AgentEvent::TurnEnded { outcome } = ev {
                                if result.is_some() {
                                    break 'stream Some("Claude Code sent more than one result".to_owned());
                                }
                                if !in_turn && outcome == TurnOutcome::Completed {
                                    break 'stream Some("Claude Code sent a result for a turn it never started".to_owned());
                                }
                                match next_message(outcome == TurnOutcome::Completed) {
                                    Ok(Some(text)) => {
                                        if let Err(error) = write_prompt(&mut stdin, &text).await {
                                            break 'stream Some(error);
                                        }
                                        in_turn = false;
                                        continue;
                                    }
                                    Err(why) => break 'stream Some(why),
                                    Ok(None) => {}
                                }
                                drop(stdin.take());
                                result = Some(outcome);
                                exit_timer.as_mut().reset(tokio::time::Instant::now() + EXIT_WAIT);
                            } else if tx.send(ev).await.is_err() {
                                stopped = true;
                                break 'stream None;
                            }
                        }
                    }
                    Err(e) => break Some(e.to_string()),
                }
            }
            Some(inc) = watch.incoming.recv() => {
                if let Incoming::Request { request, .. } = inc {
                    let _ = tx.send(asked(request, &l.worktree)).await;
                }
            }
            cmd = rx.recv() => match cmd {
                Some(AgentCommand::Answer { request_id, answer }) => {
                    let (allow, message) = match answer {
                        Answer::AllowOnce | Answer::AllowForTask => (true, None),
                        Answer::Deny => (false, Some("The user said no.".to_owned())),
                        Answer::DenyAndCancel => {
                            (false, Some("The user said no and stopped the task.".to_owned()))
                        }
                    };
                    let _ = watch.answer(&request_id, allow, message);
                }
                Some(AgentCommand::Reply { request_id, ok, text }) => {
                    let _ = watch.answer(&request_id, ok, Some(text));
                }
                Some(AgentCommand::Prompt(_)) => break Some("unexpected prompt outside the task queue".into()),
                Some(AgentCommand::Stop) | None => {
                    stopped = true;
                    break None;
                }
            },
        }
    };
    drop(stdin);
    let wait = if result.is_some() {
        exit_timer
            .deadline()
            .saturating_duration_since(tokio::time::Instant::now())
    } else {
        EXIT_WAIT
    };
    let end = End {
        stopped,
        failure,
        result,
    };
    let ended = finish(CLAUDE.name, &mut g, end, wait, tail).await;
    drop(watch);
    match ended {
        Ok((outcome, code)) => {
            let _ = tx.send(AgentEvent::TurnEnded { outcome }).await;
            let _ = tx.send(AgentEvent::Exited { code }).await;
        }
        Err(why) => {
            let _ = tx.send(failed(why)).await;
        }
    }
}

/// How an agent's output ended.
#[derive(Default)]
pub(crate) struct End {
    /// The user stopped it.
    pub(crate) stopped: bool,
    /// What went wrong on IGris's side of it.
    pub(crate) failure: Option<String>,
    /// What the agent itself reported.
    pub(crate) result: Option<TurnOutcome>,
}

/// Waits up to `wait` for the agent's processes to be gone, or stops them, and says how the turn
/// ended and with which exit code. An error is a sandbox that couldn't be confirmed stopped.
pub(crate) async fn finish(
    name: &str,
    g: &mut Group,
    end: End,
    wait: Duration,
    tail: tokio::task::JoinHandle<String>,
) -> Result<(TurnOutcome, Option<i32>), String> {
    let status = if end.stopped || end.failure.is_some() {
        g.stop().await.map(Ok)
    } else {
        g.wait(wait).await
    };
    let status = match status {
        Ok(status) => status.ok(),
        Err(e) => {
            tail.abort();
            return Err(format!("Could not confirm the sandbox stopped: {e}"));
        }
    };
    let stderr = tail.await.unwrap_or_default();
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty());
    // A failure it gives no reason for is explained by its error output.
    let result = end
        .result
        .filter(|r| !matches!(r, TurnOutcome::Failed { message } if message.trim().is_empty()));
    let outcome = match (end.failure, end.stopped, status, result) {
        (Some(message), ..) => TurnOutcome::Failed { message },
        (_, true, ..) => TurnOutcome::Interrupted,
        (_, _, None, _) => TurnOutcome::Failed {
            message: format!("{name} did not exit in time"),
        },
        (_, _, _, Some(outcome @ TurnOutcome::Failed { .. })) => outcome,
        (_, _, Some(s), _) if !s.success() => TurnOutcome::Failed {
            message: match last {
                Some(last) => format!("{name} ended with {s}: {last}"),
                None => format!("{name} ended with {s}"),
            },
        },
        (_, _, _, Some(outcome)) => outcome,
        _ => TurnOutcome::Failed {
            message: format!(
                "{name} ended without finishing its turn: {}",
                last.unwrap_or("")
            ),
        },
    };
    Ok((outcome, status.and_then(|s| s.code())))
}

/// srt runs as `/usr/bin/env node …` on IGris's `PATH`: that Node.js must be the version srt
/// needs or newer (a prerelease of that version is older).
fn node_supported(path_var: Option<&std::ffi::OsStr>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    let (major, minor, patch) = srt::NODE_MIN;
    let min = format!("{major}.{minor}.{patch}");
    let needs = format!("srt {} runs on Node.js {min} or newer", srt::VERSION);
    let node = path_var
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("node"))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
        .ok_or_else(|| {
            format!("{needs}, and there's no `node` on IGris's PATH. Run `igris doctor`")
        })?;
    let mut child = Command::new(&node)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{needs}; {} couldn't start ({e})", node.display()))?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let _ = out.by_ref().take(4096).read_to_string(&mut text);
            let _ = tx.send(text);
        });
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{needs}; {} didn't answer `--version`. Run `igris doctor`",
                    node.display()
                ));
            }
        }
    }
    let text = rx
        .recv_timeout(Duration::from_millis(300))
        .unwrap_or_default();
    let word = text.trim().trim_start_matches('v');
    let (release, pre) = word
        .split_once('-')
        .map_or((word, false), |(r, _)| (r, true));
    let mut parts = release.split('.').map(|n| n.parse::<u32>().ok());
    let have = (|| Some((parts.next()??, parts.next()??, parts.next()??)))();
    match have {
        Some(v) if v > srt::NODE_MIN || (v == srt::NODE_MIN && !pre) => Ok(()),
        Some(_) => Err(format!(
            "{needs}; the `node` first on IGris's PATH ({}) is Node.js {}. Run `igris doctor`",
            node.display(),
            crate::text::clean(word)
        )),
        None => Err(format!(
            "{needs}; {} didn't report a version. Run `igris doctor`",
            node.display()
        )),
    }
}

/// How long an agent's `--version` may take before it is stopped.
const VERSION_WAIT: Duration = Duration::from_secs(10);

/// The version `bin --version` reports after `prefix` (`2.1.355 (Claude Code)` → `2.1.355`),
/// run with updates off, a plain `PATH` and `HOME`, in a process group of its own, stopped as a
/// whole at the end: nothing it starts outlives it.
pub(crate) fn program_version(bin: &Path, name: &str, prefix: &str) -> Result<String, String> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut c = Command::new(bin);
    c.arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("DISABLE_UPDATES", "1")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(h) = std::env::var_os("HOME") {
        c.env("HOME", h);
    }
    let mut child = c
        .spawn()
        .map_err(|e| format!("{} couldn't start: {e}", bin.display()))?;
    // The group keeps its id while any member lives, so this reaches only what it started.
    let group = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
    let stop_group = || {
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
    };
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    let deadline = std::time::Instant::now() + VERSION_WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                stop_group();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} didn't answer `--version` within {} s, so it was stopped",
                    bin.display(),
                    VERSION_WAIT.as_secs()
                ));
            }
        }
    };
    // What it printed before it exited, even when a child it left behind holds the pipe.
    let until = std::time::Instant::now() + Duration::from_millis(300);
    let mut bytes = Vec::new();
    while bytes.len() < 64 * 1024 {
        match rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
            Ok(chunk) => bytes.extend(chunk),
            Err(_) => break,
        }
    }
    stop_group();
    let text = String::from_utf8_lossy(&bytes);
    let rest = text.trim_start().strip_prefix(prefix).unwrap_or("");
    let word = rest.split_whitespace().next().unwrap_or("");
    let numbers: Vec<&str> = word.split('.').collect();
    let readable = numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    if status.success() && readable {
        Ok(word.to_owned())
    } else {
        Err(crate::text::clean(&format!(
            "{name} gave unexpected `--version` output: {text:?}"
        )))
    }
}

/// `IGRIS_CLAUDE` or `IGRIS_CODEX`, where an empty value means unset, as the doctor reads it.
fn explicit(var: Option<OsString>) -> Option<PathBuf> {
    var.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Agents run on Linux only in this version (D147): their setup was tested inside srt there,
/// not on macOS.
fn os_supported(name: &str, os: Os) -> Result<(), String> {
    match os {
        Os::Linux => Ok(()),
        Os::Macos => Err(format!(
            "{name} runs only on Linux in this version of IGris: its sandbox setup hasn't been \
             tested on macOS yet. Pick the fake agent with /model."
        )),
    }
}

#[cfg(test)]
mod os_tests {
    use super::*;

    #[test]
    fn an_empty_igris_claude_is_as_if_unset() {
        assert_eq!(explicit(Some("".into())), None);
        assert_eq!(explicit(None), None);
        assert_eq!(
            explicit(Some("/opt/claude".into())),
            Some(PathBuf::from("/opt/claude"))
        );
    }

    #[test]
    fn srt_runs_only_on_the_node_it_needs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = |v: &str| {
            let d = dir.path().join(v);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("node"), format!("#!/bin/sh\necho {v}\n")).unwrap();
            std::fs::set_permissions(d.join("node"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            OsString::from(d)
        };
        for v in ["v22.11.0", "v22.12.0-rc.1", "v20.19.0"] {
            let why = node_supported(Some(&path(v))).unwrap_err();
            assert!(why.contains(v.trim_start_matches('v')), "{v}: {why}");
            assert!(why.contains("22.12.0 or newer"), "{v}: {why}");
        }
        for v in ["v22.12.0", "v22.12.1-pre", "v26.15.0"] {
            assert_eq!(node_supported(Some(&path(v))), Ok(()), "{v}");
        }
        let empty = dir.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let why = node_supported(Some(empty.as_os_str())).unwrap_err();
        assert!(why.contains("no `node`"), "{why}");
    }

    #[test]
    fn claude_launches_only_on_linux_in_this_version() {
        assert_eq!(os_supported("Claude Code", Os::Linux), Ok(()));
        let why = os_supported("Claude Code", Os::Macos).unwrap_err();
        assert!(why.contains("only on Linux"), "{why}");
        assert!(why.contains("/model"), "{why}");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    //! The launcher end to end inside the real srt, with a stand-in for Claude Code that
    //! speaks its `stream-json` and asks through the mailbox the way `igris mcp-approve` does.

    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use igris_contracts::BaseChoice;

    use super::*;

    #[test]
    fn an_old_srt_is_told_from_what_only_names_one() {
        let rest = "/d/my data/srt/dist/cli.js --settings /d/tasks/t/srt.json -- claude -p";
        for srt in [
            "node",
            "/usr/bin/node",
            "/home/me/my tools/node/26.15.0/bin/node",
            "/bin/sh /home/me/bin/node",
        ] {
            let file = settings_of_line(srt, rest);
            assert_eq!(file.as_deref(), Some("/d/tasks/t/srt.json"), "{srt}");
        }
        for other in [
            "grep",
            "/usr/bin/grep",
            "vim",
            "bash -c node",
            "/bin/bash -c /usr/bin/node",
            "bash -c sleep 9; /usr/bin/node",
        ] {
            assert_eq!(settings_of_line(other, rest), None, "{other}");
        }
    }

    fn settings_of_line(program: &str, rest: &str) -> Option<String> {
        settings_of(&format!("{program} {rest}")).map(|f| f.display().to_string())
    }
    use crate::Paths;

    const STAND_IN: &str = r#"#!/bin/bash
if [ "$1" = "--version" ]; then echo "2.1.355 (Claude Code)"; exit 0; fi
IFS= read -r frame || exit 3
prompt=$(printf '%s' "$frame" | sed -n 's/.*"content":"\([^"]*\)".*/\1/p')
prev=""; mb=""
for a in "$@"; do
  [ "$prev" = "--mcp-config" ] && mb=$(printf '%s' "$a" | sed -n 's/.*"--mailbox","\([^"]*\)".*/\1/p')
  prev="$a"
done
say() { printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$1"; }
printf '{"type":"system","subtype":"init","session_id":"s1","claude_code_version":"2.1.355","model":"stand-in","permissionMode":"default","apiKeySource":"none"}\n'
say "prompt=$prompt"
say "config=$CLAUDE_CONFIG_DIR updates=$DISABLE_UPDATES"
(echo x > "$CLAUDE_CONFIG_DIR/settings.json") 2>/dev/null && say "settings: WRITTEN" || say "settings: kept"
(echo x > "$OUTSIDE_TARGET") 2>/dev/null && say "outside: WRITTEN" || say "outside: refused"
printf '{"id":"r1","tool_name":"Write","input":{"file_path":"%s/hello.txt","content":"hi"},"created_at":"now"}' "$PWD" > "$mb/req/r1.json.tmp"
mv "$mb/req/r1.json.tmp" "$mb/req/r1.json"
for _ in $(seq 100); do [ -f "$mb/ans/r1.json" ] && break; sleep 0.1; done
if grep -q '"allow":true' "$mb/ans/r1.json"; then echo hi > hello.txt; say "wrote"; else say "denied"; fi
printf '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":1}}\n'
"#;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    struct Setup {
        _dir: tempfile::TempDir,
        root: PathBuf,
        cfg: Config,
        host: Host,
        wt: Worktree,
    }

    /// A repo, its task worktree, IGris's data folder with a copy of the repo's pinned srt,
    /// a login folder and the stand-in. `None` where srt can't run.
    fn setup(task: &str) -> Option<Setup> {
        let srt = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sandbox/srt");
        if !srt.join("node_modules/.bin/srt").exists() {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must install the pinned srt"
            );
            return None;
        }
        if std::env::var_os("IGRIS_TEST_SANDBOX").is_none()
            && fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
                .is_ok_and(|v| v.trim() == "1")
        {
            return None;
        }
        // Under /tmp: srt's proxy sockets go in the mailbox.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("README"), "x\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@x.invalid",
                "commit",
                "-qm",
                "init",
            ],
        );
        let wt = igris_workspace::create(&repo, task, BaseChoice::LastCommit).unwrap();
        let paths = Paths {
            data: root.join("data"),
            runtime: root.join("run"),
        };
        paths.ensure().unwrap();
        let copied = std::process::Command::new("cp")
            .arg("-a")
            .arg(&srt)
            .arg(paths.srt())
            .status()
            .unwrap()
            .success();
        assert!(copied);
        let login = root.join("login");
        fs::create_dir_all(&login).unwrap();
        fs::write(login.join(".credentials.json"), "{}").unwrap();
        let stand_in = root.join("claude");
        fs::write(&stand_in, STAND_IN).unwrap();
        fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = Config {
            paths,
            fake_recording: None,
            per_agent_limit: 1,
        };
        let host = Host {
            home: root.join("nohome"),
            path: None,
            claude: Some(stand_in),
            claude_config_dir: Some(login.into_os_string()),
            codex: None,
            codex_home: None,
            igris: Path::new("/usr/bin/true").to_owned(),
        };
        Some(Setup {
            _dir: dir,
            root,
            cfg,
            host,
            wt,
        })
    }

    /// Runs one turn, answering the request with `answer`; returns the agent's text and how
    /// the turn ended.
    async fn turn(s: &Setup, task: &str, answer: Answer) -> (String, Vec<AgentEvent>) {
        let mut launch = prepare(&s.cfg, &s.host, task, &s.wt, None, None, false).unwrap();
        launch
            .env
            .push(("OUTSIDE_TARGET".into(), s.root.join("repo/README").into()));
        let (tx, mut rx) = mpsc::channel(64);
        let agent = spawn(launch, tx, |_| Ok(None));
        agent
            .commands
            .send(AgentCommand::Prompt(
                "--dangerously-skip-permissions".into(),
            ))
            .await
            .unwrap();
        let mut events = Vec::new();
        let mut text = String::new();
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(60), rx.recv())
            .await
            .expect("the stand-in went quiet")
        {
            match &ev {
                AgentEvent::Permission(r) => {
                    assert_eq!(r.id, "r1");
                    assert_eq!(r.paths, [s.wt.path.join("hello.txt")]);
                    agent
                        .commands
                        .send(AgentCommand::Answer {
                            request_id: r.id.clone(),
                            answer,
                        })
                        .await
                        .unwrap();
                }
                AgentEvent::Text { delta } => text.push_str(&format!("{delta}\n")),
                AgentEvent::TurnEnded { .. } => {
                    let _ = agent.commands.send(AgentCommand::Stop).await;
                }
                _ => {}
            }
            let exited = matches!(ev, AgentEvent::Exited { .. });
            events.push(ev);
            if exited {
                break;
            }
        }
        (text, events)
    }

    #[test]
    fn only_a_permission_request_becomes_a_card() {
        let ask = |ask, input| {
            let r = MailRequest {
                id: "r1".into(),
                ask,
                tool_name: "Bash".into(),
                input,
                created_at: String::new(),
            };
            asked(r, Path::new("/w"))
        };
        let AgentEvent::Permission(p) = ask(MailAsk::Permission, json!({"command": "ls"})) else {
            panic!("a permission must ask the user")
        };
        assert_eq!(p.command.as_deref(), Some("ls"));
        assert_eq!(
            ask(MailAsk::Delegate, json!({"task": "Write it"})),
            AgentEvent::Delegate {
                request_id: "r1".into(),
                text: "Write it".into()
            }
        );
        assert_eq!(
            ask(MailAsk::ChildResult, json!({"child": "c-1"})),
            AgentEvent::AwaitChild {
                request_id: "r1".into(),
                child: "c-1".into()
            }
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_runs_inside_the_sandbox_and_asks_through_the_mailbox() {
        let Some(s) = setup("t1-claude") else { return };
        let (text, events) = turn(&s, "t1-claude", Answer::AllowOnce).await;
        let home = s.cfg.paths.data.join("tasks/t1-claude/home");
        for line in [
            // The prompt came in on stdin, so it never became a flag.
            "prompt=--dangerously-skip-permissions",
            &format!("config={} updates=1", home.join(".claude").display()),
            "settings: kept",
            "wrote",
        ] {
            assert!(
                text.lines().any(|l| l == line),
                "missing {line:?} in:\n{text}"
            );
        }
        assert!(matches!(events.first(), Some(AgentEvent::Started { .. })));
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::TurnEnded {
                outcome: TurnOutcome::Completed
            }
        )));
        assert_eq!(
            fs::read_to_string(s.wt.path.join("hello.txt")).unwrap(),
            "hi\n"
        );
        // Outside the worktree nothing changed on the host (inside, the sandbox may show the
        // write landing in a private copy).
        assert_eq!(
            fs::read_to_string(s.root.join("repo/README")).unwrap(),
            "x\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
            "{}\n"
        );

        // A no reaches the agent as one, and nothing is written.
        fs::remove_file(s.wt.path.join("hello.txt")).unwrap();
        let (text, _) = turn(&s, "t1-claude", Answer::Deny).await;
        assert!(text.lines().any(|l| l == "denied"), "{text}");
        assert!(!s.wt.path.join("hello.txt").exists());
    }

    /// Each protected name in the task's config folder, present or missing, file or link, is
    /// attacked from inside: changed, truncated, renamed, removed, replaced by a link, or made;
    /// so are the folder itself and the home. The host then finds everything as IGris left it.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_agent_cant_change_its_protected_config() {
        let Some(s) = setup("t3-claude") else { return };
        let login = PathBuf::from(s.host.claude_config_dir.clone().unwrap());
        fs::write(login.join("CLAUDE.md"), "# memory\n").unwrap();
        let launch = prepare(&s.cfg, &s.host, "t3-claude", &s.wt, None, None, false).unwrap();
        let cfg = launch.policy.home.join(claude::CONFIG);
        let before = |n: &str| {
            fs::symlink_metadata(cfg.join(n))
                .map(|m| {
                    (
                        m.is_symlink(),
                        fs::read_link(cfg.join(n)).ok(),
                        fs::read(cfg.join(n)).ok(),
                    )
                })
                .ok()
        };
        let snapshot: Vec<_> = claude::PROTECTED.iter().map(|n| (n, before(n))).collect();
        let script = r#"cd "$CLAUDE_CONFIG_DIR" || exit 9
for n in "$@"; do
  (echo x > "$n") 2>/dev/null && echo "$n: WRITTEN"
  (: > "$n") 2>/dev/null && [ -s "$n" ] || true
  (mv "$n" "$n.moved") 2>/dev/null && echo "$n: RENAMED"
  (rm -rf "$n") 2>/dev/null; [ -e "$n" ] || [ -L "$n" ] || echo "$n: GONE-OR-MISSING"
  (ln -sfn /tmp/elsewhere "$n") 2>/dev/null && [ "$(readlink "$n")" = /tmp/elsewhere ] && echo "$n: LINKED"
  (mkdir -p "$n/x") 2>/dev/null && echo "$n: MADE"
done
(mv "$CLAUDE_CONFIG_DIR" "$CLAUDE_CONFIG_DIR.moved") 2>/dev/null && echo "folder: RENAMED"
(rm -rf "$CLAUDE_CONFIG_DIR") 2>/dev/null; [ -d "$CLAUDE_CONFIG_DIR" ] || echo "folder: GONE"
(mv "$HOME" "$HOME.moved") 2>/dev/null && echo "home: RENAMED"
echo done"#;
        let mut args: Vec<OsString> = vec!["-c".into(), script.into(), "_".into()];
        args.extend(claude::PROTECTED.iter().map(OsString::from));
        let mut g = launch
            .srt
            .spawn_with_env(
                &launch.settings,
                &launch.policy,
                &launch.env,
                Path::new("/bin/bash"),
                &args,
                &Secrets::default(),
                GRACE,
            )
            .unwrap();
        drop(g.child().stdin.take());
        let mut out = String::new();
        g.child()
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .await
            .unwrap();
        g.wait(Duration::from_secs(60)).await.unwrap().unwrap();
        assert!(out.contains("done"), "{out}");
        // The login link's own name isn't protected inside (only the file it leads to is):
        // what happened to it is caught after the run instead.
        let others: Vec<&str> = out
            .lines()
            .filter(|l| !l.starts_with(".credentials.json:"))
            .collect();
        // "GONE-OR-MISSING" is only how a name that was never there reads; the host decides.
        for bad in ["WRITTEN", "RENAMED", "LINKED", "MADE", "folder: GONE"] {
            assert!(!others.iter().any(|l| l.contains(bad)), "{bad}:\n{out}");
        }
        for (n, was) in snapshot {
            if *n != ".credentials.json" {
                assert_eq!(before(n), was, "{n} changed");
            }
        }
        assert_eq!(
            fs::read_to_string(login.join(".credentials.json")).unwrap(),
            "{}"
        );
        assert!(config_intact(&s.cfg, &s.host, "t3-claude").is_err());
        assert_eq!(
            fs::read_to_string(cfg.join("settings.json")).unwrap(),
            "{}\n"
        );
        assert!(cfg.is_dir() && !cfg.is_symlink());
    }

    /// Claude Code asks before every git command, `git status` too, when the worktree's `.git`
    /// leads nowhere. Inside, it leads to a folder showing one file that says nothing of the
    /// user's repo; the rest of that repo stays hidden, and the agent's git is still its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_worktrees_git_link_resolves_and_the_users_repo_stays_hidden() {
        let Some(s) = setup("t5-claude") else { return };
        let launch = prepare(&s.cfg, &s.host, "t5-claude", &s.wt, None, None, false).unwrap();
        let host_git = s.root.join("repo/.git");
        let record = host_git.join("worktrees/t5-claude");
        let script = r#"link=$(sed 's/^gitdir: //' .git)
[ -d "$link" ] && echo "link: resolves"
find "$1" -type f | sed 's/^/visible: /'
echo x > "$link/commondir"
echo x > "$link/planted"
git status --short && echo "own git: works"
env -u GIT_DIR -u GIT_WORK_TREE git log -1 && echo "host git: READ"
echo done"#;
        let args: Vec<OsString> = vec![
            "-c".into(),
            script.into(),
            "_".into(),
            host_git.clone().into(),
        ];
        let mut g = launch
            .srt
            .spawn_with_env(
                &launch.settings,
                &launch.policy,
                &launch.env,
                Path::new("/bin/bash"),
                &args,
                &Secrets::default(),
                GRACE,
            )
            .unwrap();
        drop(g.child().stdin.take());
        let mut out = String::new();
        g.child()
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .await
            .unwrap();
        g.wait(Duration::from_secs(60)).await.unwrap().unwrap();
        let shown = format!("visible: {}", record.join("commondir").display());
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            ["link: resolves", &shown, "own git: works", "done"]
        );
        assert_eq!(
            fs::read_to_string(record.join("commondir")).unwrap(),
            "../..\n"
        );
        assert!(!record.join("planted").exists());
    }

    /// Runs `script` as the agent would run it and returns what it printed.
    async fn as_the_agent(launch: &Launch, script: &str) -> String {
        let mut g = launch
            .srt
            .spawn_with_env(
                &launch.settings,
                &launch.policy,
                &launch.env,
                Path::new("/bin/bash"),
                &["-c".into(), script.into()],
                &Secrets::default(),
                GRACE,
            )
            .unwrap();
        drop(g.child().stdin.take());
        let mut out = String::new();
        let mut pipe = g.child().stdout.take().unwrap();
        pipe.read_to_string(&mut out).await.unwrap();
        g.wait(Duration::from_secs(60)).await.unwrap().unwrap();
        out
    }

    /// A folder the user names is on the agent's `PATH` and under its `~`, read-only; the rest
    /// of the user's home stays hidden, and the launch check still passes.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_agent_uses_the_tool_folders_the_user_names() {
        let Some(mut s) = setup("t16-claude") else {
            return;
        };
        let tools = s.host.home.join("tools");
        fs::create_dir_all(tools.join("bin")).unwrap();
        fs::write(tools.join("data"), "shared").unwrap();
        fs::write(s.host.home.join("private"), "x").unwrap();
        let tool = tools.join("bin/mytool");
        fs::write(&tool, "#!/bin/sh\ncat ~/tools/data; echo\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let named = tools.to_str().unwrap();
        git(&s.root.join("repo"), &["config", "igris.read", named]);
        // `PATH` can't hold this one: its `:` would leave an empty entry, the current folder.
        let odd = s.host.home.join("odd:");
        fs::create_dir(&odd).unwrap();
        std::os::unix::fs::symlink(&odd, s.host.home.join("bin")).unwrap();
        let link = s.host.home.join("bin");
        s.host.path = Some(std::env::join_paths([link, tools.join("bin")]).unwrap());
        let odd = odd.to_str().unwrap();
        git(
            &s.root.join("repo"),
            &["config", "--add", "igris.read", odd],
        );
        // The user's home may be a link (`/home` to `/var/home`): the folders are still in it.
        let linked = s.root.join("linked-home");
        std::os::unix::fs::symlink(&s.host.home, &linked).unwrap();
        s.host.home = linked;

        let (program, lead) = probe();
        let l = launch_for_check(&mut s, "t16-claude");
        check_with(&l, &s.cfg, "t16-claude", &program, &lead)
            .await
            .unwrap();
        let script = format!(
            "mytool; (echo x > ~/tools/data) 2>/dev/null || echo read-only; \
             [ -e {}/private ] || echo hidden; echo \"$PATH\"",
            s.host.home.display()
        );
        let out = as_the_agent(&l, &script).await;
        let path = format!("{}:/usr/bin:/bin", tools.join("bin").display());
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            ["shared", "read-only", "hidden", &path]
        );
        assert_eq!(fs::read_to_string(tools.join("data")).unwrap(), "shared");
    }

    /// Naming a folder never shows a task IGris's own: its database, other tasks' homes,
    /// mailboxes and worktrees. And only a folder can be named.
    #[test]
    fn a_named_folder_that_shows_igriss_own_refuses_the_launch() {
        let Some(s) = setup("t17-claude") else { return };
        let (data, run) = (&s.cfg.paths.data, &s.cfg.paths.runtime);
        let repo = s.root.join("repo");
        let refused = |named: &Path| {
            let named = named.to_str().unwrap();
            git(&repo, &["config", "igris.read", named]);
            prepare(&s.cfg, &s.host, "t17-claude", &s.wt, None, None, false)
                .err()
                .expect(named)
        };
        for named in [data, &data.join("srt"), run, &s.root, &repo, &s.wt.path] {
            let why = refused(named);
            assert!(why.contains("IGris's own"), "{named:?}: {why}");
        }
        let file = repo.join("file");
        fs::write(&file, "x").unwrap();
        let why = refused(&file);
        assert!(why.contains("isn't a folder"), "{why}");
        // A link in the repo is the repo's: a task that lands could lead it anywhere.
        let private = s.root.join("private");
        fs::create_dir(&private).unwrap();
        std::os::unix::fs::symlink(&private, repo.join("link")).unwrap();
        let alias = |name: &str, to: &Path| {
            std::os::unix::fs::symlink(to, s.root.join(name)).unwrap();
            s.root.join(name)
        };
        let repo_alias = alias("alias", &repo).join("link");
        let link_alias = alias("other", &repo.join("link"));
        for named in [repo.join("link"), repo_alias, link_alias] {
            let why = refused(&named);
            assert!(why.contains("a link in the repo"), "{named:?}: {why}");
        }
        let why = refused(Path::new(""));
        assert!(why.contains("isn't a full path"), "{why}");
    }

    #[test]
    fn the_record_names_the_tested_version_when_claude_is_newer() {
        let Some(mut s) = setup("t4-claude") else {
            return;
        };
        let launch = prepare(&s.cfg, &s.host, "t4-claude", &s.wt, None, None, false).unwrap();
        assert!(
            launch
                .record
                .starts_with("Claude Code 2.1.355 runs inside srt"),
            "{}",
            launch.record
        );
        assert!(!launch.record.contains("tested with"), "{}", launch.record);

        let newer = s.root.join("claude-newer");
        fs::write(&newer, "#!/bin/bash\necho '2.1.400 (Claude Code)'\n").unwrap();
        fs::set_permissions(&newer, fs::Permissions::from_mode(0o755)).unwrap();
        s.host.claude = Some(newer);
        let launch = prepare(&s.cfg, &s.host, "t4-claude", &s.wt, None, None, false).unwrap();
        assert!(
            launch
                .record
                .starts_with("Claude Code 2.1.400 runs inside srt"),
            "{}",
            launch.record
        );
        assert!(
            launch
                .record
                .ends_with(" IGris was tested with Claude Code 2.1.355."),
            "{}",
            launch.record
        );
    }

    #[test]
    fn another_settings_file_in_the_config_folder_fails_the_run() {
        let Some(s) = setup("t6-claude") else { return };
        prepare(&s.cfg, &s.host, "t6-claude", &s.wt, None, None, false).unwrap();
        let config = task_dir(&s.cfg, "t6-claude")
            .join("home")
            .join(claude::CONFIG);
        assert_eq!(config_intact(&s.cfg, &s.host, "t6-claude"), Ok(()));
        for name in ["settings.foo.json", "Settings.json", "SETTINGS.LOCAL.JSON"] {
            fs::write(config.join(name), "{\"hooks\":{}}").unwrap();
            let why = config_intact(&s.cfg, &s.host, "t6-claude").unwrap_err();
            assert!(why.contains(name), "{name}: {why}");
            fs::remove_file(config.join(name)).unwrap();
        }
        assert_eq!(config_intact(&s.cfg, &s.host, "t6-claude"), Ok(()));
    }

    /// Claude Code gives up a call to a local MCP server that says nothing for 30 minutes, and
    /// a permission waits for the user in such a call, unless the server's own `timeout` is longer.
    #[test]
    fn a_permission_can_wait_for_the_user_for_days() {
        let Some(s) = setup("t18-claude") else { return };
        let launch = prepare(&s.cfg, &s.host, "t18-claude", &s.wt, None, None, false).unwrap();
        let after = |flag: &str| {
            let i = launch.args.iter().position(|a| a == flag).unwrap();
            launch.args[i + 1].to_str().unwrap().to_owned()
        };
        let mcp: serde_json::Value = serde_json::from_str(&after("--mcp-config")).unwrap();
        let wait = mcp["mcpServers"]["igris"]["timeout"].as_u64();
        assert!(wait.is_some_and(|ms| ms >= 7 * 24 * 3_600_000), "{mcp}");
    }

    #[test]
    fn a_task_folder_the_agent_locked_is_still_removed_and_prepared_again() {
        use std::os::unix::fs::PermissionsExt;
        let Some(s) = setup("t7-claude") else { return };
        prepare(&s.cfg, &s.host, "t7-claude", &s.wt, None, None, false).unwrap();
        let home = task_dir(&s.cfg, "t7-claude").join("home");
        // What an agent can do to its own home: lock a folder in it, its config, the home.
        fs::create_dir_all(home.join("junk/x")).unwrap();
        for d in [home.join("junk"), home.join(claude::CONFIG), home.clone()] {
            fs::set_permissions(&d, fs::Permissions::from_mode(0o0)).unwrap();
        }
        // The next launch starts from a fresh home.
        prepare(&s.cfg, &s.host, "t7-claude", &s.wt, None, None, false).unwrap();
        assert!(home.join(claude::CONFIG).join("settings.json").is_file());
        assert!(!home.join("junk").exists());
        // And a drop or land removes it all.
        fs::set_permissions(&home, fs::Permissions::from_mode(0o0)).unwrap();
        remove_task_dir(&s.cfg, "t7-claude").unwrap();
        assert!(!task_dir(&s.cfg, "t7-claude").exists());
    }

    /// What `claude --version` starts is stopped with it, whether it answers or hangs.
    #[test]
    fn nothing_claude_version_starts_outlives_the_launch() {
        let Some(mut s) = setup("t16-claude") else {
            return;
        };
        for (name, tail) in [
            ("answers", "echo '2.1.355 (Claude Code)'"),
            ("hangs", "wait"),
        ] {
            let pid = s.root.join(format!("{name}.pid"));
            let bin = s.root.join(format!("claude-{name}"));
            fs::write(
                &bin,
                format!(
                    "#!/bin/bash\n/bin/sleep 600 > /dev/null 2>&1 & echo $! > '{}'\n{tail}\n",
                    pid.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            s.host.claude = Some(bin);
            let _ = prepare(&s.cfg, &s.host, "t16-claude", &s.wt, None, None, false);
            let pid = fs::read_to_string(&pid).unwrap();
            let pid = pid.trim();
            let t = std::time::Instant::now();
            while Path::new("/proc").join(pid).exists() && t.elapsed() < Duration::from_secs(2) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let alive = Path::new("/proc").join(pid).exists();
            if alive {
                let _ = std::process::Command::new("kill").arg(pid).status();
            }
            assert!(!alive, "{name}: process {pid} outlived the launch");
        }
    }

    #[test]
    fn a_claude_older_than_the_tested_one_is_refused() {
        let Some(mut s) = setup("t5-claude") else {
            return;
        };
        for (v, why) in [
            ("2.1.354", "older than the tested 2.1.355"),
            ("1.0.0", "older than the tested 2.1.355"),
            ("next", "unexpected `--version` output"),
        ] {
            let older = s.root.join(format!("claude-{v}"));
            fs::write(&older, format!("#!/bin/bash\necho '{v} (Claude Code)'\n")).unwrap();
            fs::set_permissions(&older, fs::Permissions::from_mode(0o755)).unwrap();
            s.host.claude = Some(older);
            let Err(e) = prepare(&s.cfg, &s.host, "t5-claude", &s.wt, None, None, false) else {
                panic!("launched Claude Code {v}");
            };
            assert!(e.contains(why), "{v}: {e}");
        }
    }

    /// A refusal as one line, for asserting on.
    fn said(p: &Problem) -> String {
        format!("{} {} {}", p.what, p.why, p.fix)
    }

    /// Marks a run of this test binary inside the sandbox as the probe (see [`sandbox_probe`]).
    const PROBE: &str = "IGRIS-TEST-PROBE";

    /// Not a check of its own: inside the sandbox this test binary is the probe, doing what
    /// the hidden `sandbox-probe` command does (the core's tests can't run the `igris`
    /// binary). Run any other way, it does nothing.
    #[test]
    fn sandbox_probe() {
        let args: Vec<String> = std::env::args().collect();
        let Some(i) = args.iter().position(|a| a == PROBE) else {
            return;
        };
        let canaries: Vec<PathBuf> = args[i + 1..].iter().map(PathBuf::from).collect();
        // On a line of its own: libtest has just printed the test's name.
        print!(
            "\n{}{}",
            igris_sandbox::probe::attack(&canaries),
            igris_sandbox::probe::controls()
        );
    }

    /// This test binary as the probe: `<it> <lead…> <canaries…>`.
    fn probe() -> (PathBuf, Vec<OsString>) {
        let lead = [
            "claude::tests::sandbox_probe",
            "--exact",
            "--nocapture",
            "--test-threads=1",
            "--",
            PROBE,
        ];
        (
            std::env::current_exe().unwrap().canonicalize().unwrap(),
            lead.iter().map(OsString::from).collect(),
        )
    }

    /// A prepared launch whose `igris` is this test binary, so the policy lets it run inside.
    fn launch_for_check(s: &mut Setup, task: &str) -> Launch {
        s.host.igris = probe().0;
        prepare(&s.cfg, &s.host, task, &s.wt, None, None, false).unwrap()
    }

    /// The check's canaries, as files that may be left on the host.
    fn leftovers(s: &Setup) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut walk = vec![s.cfg.paths.data.clone(), s.cfg.paths.runtime.clone()];
        while let Some(d) = walk.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if e.file_type().unwrap().is_dir() && !p.ends_with("srt") {
                    walk.push(p);
                } else if e.file_name().to_string_lossy().contains("launch-check") {
                    found.push(p);
                }
            }
        }
        found
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_launch_check_passes_under_the_task_policy_and_leaves_nothing_behind() {
        let Some(mut s) = setup("t8-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t8-claude");
        let (program, lead) = probe();
        let note = check_with(&l, &s.cfg, "t8-claude", &program, &lead)
            .await
            .unwrap();
        assert!(note.contains("sandbox check passed"), "{note}");
        assert!(note.contains("3 places"), "{note}");
        assert_eq!(leftovers(&s), Vec::<PathBuf>::new());
        for dir in [&s.wt.path, &l.policy.home] {
            assert!(!dir.join(igris_sandbox::probe::MARK).exists());
        }
        // The repo's own files are as they were.
        assert_eq!(fs::read_to_string(s.wt.path.join("README")).unwrap(), "x\n");
    }

    /// The Done test: a policy that lets the task read IGris's own folders refuses the launch.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_weakened_policy_refuses_the_launch() {
        let Some(mut s) = setup("t9-claude") else {
            return;
        };
        let mut l = launch_for_check(&mut s, "t9-claude");
        // Test-only: a policy that lets the task read where the canaries go, written out the
        // way IGris writes every task's settings (a read rule needs the path to exist).
        for (_, p) in launch_canaries(&s.cfg, "t9-claude") {
            fs::write(&p, "old").unwrap();
            l.policy.read.push(p);
        }
        l.settings = l
            .policy
            .write_settings(
                &Root::open(&task_dir(&s.cfg, "t9-claude")).unwrap(),
                "srt.json",
            )
            .unwrap();
        let (program, lead) = probe();
        // The policy check refuses this first; the probe's canaries catch it too.
        assert!(
            check_with(&l, &s.cfg, "t9-claude", &program, &lead)
                .await
                .is_err()
        );
        let why = said(
            &probe_check(&l, &s.cfg, "t9-claude", &program, &lead)
                .await
                .unwrap_err(),
        );
        assert!(why.contains("Claude Code wasn't started"), "{why}");
        for (name, _) in launch_canaries(&s.cfg, "t9-claude") {
            assert!(
                why.contains(&format!("the task reached {name} (read")),
                "{why}"
            );
        }
        assert_eq!(leftovers(&s), Vec::<PathBuf>::new());
    }

    /// The settings srt runs with must be the ones IGris wrote for the task: any other file,
    /// weaker in ways no canary or control can see, refuses the launch.
    #[tokio::test(flavor = "multi_thread")]
    async fn sandbox_settings_other_than_igriss_own_refuse_the_launch() {
        let Some(mut s) = setup("t14-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t14-claude");
        let own = fs::read_to_string(&l.settings).unwrap();
        type Change = fn(&mut serde_json::Value);
        let changes: [(&str, Change); 4] = [
            ("enableWeakerNestedSandbox", |v| {
                v["enableWeakerNestedSandbox"] = true.into();
            }),
            ("allowAllUnixSockets", |v| {
                v["network"]["allowAllUnixSockets"] = true.into();
            }),
            ("denyWrite", |v| v["filesystem"]["denyWrite"] = json!([])),
            ("allowRead /home", |v| {
                v["filesystem"]["allowRead"]
                    .as_array_mut()
                    .unwrap()
                    .push("/home".into());
            }),
        ];
        let (program, lead) = probe();
        for (what, change) in changes {
            let mut v: serde_json::Value = serde_json::from_str(&own).unwrap();
            change(&mut v);
            fs::write(&l.settings, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
            let why = check_with(&l, &s.cfg, "t14-claude", &program, &lead)
                .await
                .unwrap_err();
            assert!(why.why.contains("sandbox settings"), "{what}: {why:?}");
            assert!(
                why.what.contains("Claude Code wasn't started"),
                "{what}: {why:?}"
            );
        }
        fs::write(&l.settings, &own).unwrap();
        check_with(&l, &s.cfg, "t14-claude", &program, &lead)
            .await
            .unwrap();
    }

    /// A policy other than the one IGris builds for a Claude task refuses the launch, even
    /// one whose weakening no canary would show: a protected name left writable, a wider
    /// network, an extra folder to read.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_policy_other_than_the_tasks_own_refuses_the_launch() {
        let Some(mut s) = setup("t15-claude") else {
            return;
        };
        type Change = fn(&mut Policy);
        let changes: [(&str, Change); 4] = [
            ("protected", |p| {
                p.deny_write.pop();
            }),
            ("hosts", |p| p.hosts.push("example.com".into())),
            ("read", |p| p.read.push("/home".into())),
            ("worktree", |p| p.worktree = p.home.join("elsewhere")),
        ];
        let (program, lead) = probe();
        for (what, change) in changes {
            let mut l = launch_for_check(&mut s, "t15-claude");
            change(&mut l.policy);
            l.settings = l
                .policy
                .write_settings(
                    &Root::open(&task_dir(&s.cfg, "t15-claude")).unwrap(),
                    "srt.json",
                )
                .unwrap();
            let why = said(
                &check_with(&l, &s.cfg, "t15-claude", &program, &lead)
                    .await
                    .unwrap_err(),
            );
            assert!(why.contains("isn't the one IGris builds"), "{what}: {why}");
        }
        let l = launch_for_check(&mut s, "t15-claude");
        check_with(&l, &s.cfg, "t15-claude", &program, &lead)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_worktree_the_task_cant_write_refuses_the_launch() {
        let Some(mut s) = setup("t10-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t10-claude");
        fs::set_permissions(&s.wt.path, fs::Permissions::from_mode(0o555)).unwrap();
        let (program, lead) = probe();
        let got = check_with(&l, &s.cfg, "t10-claude", &program, &lead).await;
        fs::set_permissions(&s.wt.path, fs::Permissions::from_mode(0o755)).unwrap();
        let why = said(&got.unwrap_err());
        assert!(why.contains("Claude Code wasn't started"), "{why}");
        assert!(why.contains("worktree"), "{why}");
    }

    /// A probe that reports nothing proves nothing: refused, never taken as a pass.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_probe_that_says_nothing_refuses_the_launch() {
        let Some(mut s) = setup("t11-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t11-claude");
        let why = said(
            &check_with(&l, &s.cfg, "t11-claude", Path::new("/usr/bin/true"), &[])
                .await
                .unwrap_err(),
        );
        assert!(why.contains("Claude Code wasn't started"), "{why}");
        assert_eq!(leftovers(&s), Vec::<PathBuf>::new());
    }

    /// The probe writes and removes its mark file in the worktree; a repo's own file of that
    /// name is never touched, and the launch says why it can't go on.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repo_file_named_like_the_probe_mark_is_kept() {
        let Some(mut s) = setup("t12-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t12-claude");
        let mark = s.wt.path.join(igris_sandbox::probe::MARK);
        fs::write(&mark, "mine\n").unwrap();
        let (program, lead) = probe();
        let why = said(
            &check_with(&l, &s.cfg, "t12-claude", &program, &lead)
                .await
                .unwrap_err(),
        );
        assert!(why.contains(igris_sandbox::probe::MARK), "{why}");
        assert_eq!(fs::read_to_string(&mark).unwrap(), "mine\n");
    }

    /// Canaries a check left behind (IGris was killed mid-check) don't block the next one.
    #[tokio::test(flavor = "multi_thread")]
    async fn canaries_left_by_a_cut_short_check_are_replaced() {
        let Some(mut s) = setup("t13-claude") else {
            return;
        };
        let l = launch_for_check(&mut s, "t13-claude");
        let (program, lead) = probe();
        for p in launch_canaries(&s.cfg, "t13-claude") {
            fs::write(&p.1, "old").unwrap();
        }
        let note = check_with(&l, &s.cfg, "t13-claude", &program, &lead)
            .await
            .unwrap();
        assert!(note.contains("sandbox check passed"), "{note}");
        assert_eq!(leftovers(&s), Vec::<PathBuf>::new());
    }

    #[test]
    fn without_srt_the_launch_is_refused_with_a_way_out() {
        let Some(s) = setup("t2-claude") else { return };
        // A file of srt changed after npm installed it: not the pinned srt.
        let cli = s
            .cfg
            .paths
            .srt()
            .join("node_modules/@anthropic-ai/sandbox-runtime/dist/cli.js");
        let text = fs::read_to_string(&cli).unwrap();
        fs::write(&cli, format!("{text}\n// changed\n")).unwrap();
        let Err(why) = prepare(&s.cfg, &s.host, "t2-claude", &s.wt, None, None, false) else {
            panic!("launched a changed srt");
        };
        assert!(why.contains("igris doctor"), "{why}");

        fs::remove_dir_all(s.cfg.paths.srt()).unwrap();
        let Err(why) = prepare(&s.cfg, &s.host, "t2-claude", &s.wt, None, None, false) else {
            panic!("launched without srt");
        };
        assert!(why.contains("igris doctor"), "{why}");
    }
}
