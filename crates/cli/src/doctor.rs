//! `igris doctor`: what IGris needs to run agents, one line per check, each ✗ with its fix.
//! The checks only read. The one change the doctor makes is installing the pinned srt into
//! IGris's data folder, and only after a yes typed in a terminal.

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use igris_agents::{claude, codex};
use igris_contracts::{AgentError, Problem};
use igris_core::Paths;
use igris_core::paths::{LINUX_SOCKET_MAX, LONGEST_TASK_ID, SOCKET_PATH_MAX};
use igris_core::text::clean;
use igris_sandbox::host::{self, Userns};
use igris_sandbox::paths::Root;
use igris_sandbox::srt::{self, Os};
use nix::sys::signal::{Signal, killpg};
use nix::sys::stat::{Mode, umask};
use nix::unistd::Pid;

use crate::out::{colour, paint, problem, problem_of};

/// `println!` that doesn't panic when whoever reads the output has gone (`igris doctor | head`).
macro_rules! say {
    ($($arg:tt)*) => {{
        let _ = writeln!(io::stdout(), $($arg)*);
    }};
}

/// Landing uses `git merge-tree --write-tree`, new in git 2.38.
const GIT_MIN: (u32, u32, u32) = (2, 38, 0);
const SRT: &str = "srt";

enum Outcome {
    /// What was found.
    Pass(String),
    Fail(Problem),
    /// Why this can't be checked here.
    NotChecked(String),
}

struct Check {
    name: &'static str,
    outcome: Outcome,
}

impl Check {
    fn failed(&self) -> bool {
        matches!(self.outcome, Outcome::Fail(_))
    }
}

/// What the checks look at, read once from the environment.
struct Host {
    os: Os,
    /// `PATH` and `HOME`: srt runs with these, so programs are found and run with them too.
    path: Option<OsString>,
    home: Option<OsString>,
    paths: Paths,
    /// Claude's own default config folder: `$CLAUDE_CONFIG_DIR` if set, else `~/.claude`.
    claude: Option<PathBuf>,
    /// `IGRIS_CLAUDE`: Claude Code's program, chosen explicitly.
    igris_claude: Option<PathBuf>,
    /// `IGRIS_CODEX`, and Codex's config folder.
    igris_codex: Option<PathBuf>,
    codex: Option<PathBuf>,
    proc_sys: PathBuf,
    /// Standard input and output are a terminal, so the doctor may ask.
    interactive: bool,
}

impl Host {
    fn from_env() -> io::Result<Host> {
        let home = std::env::var_os("HOME").filter(|v| !v.is_empty());
        let named = |name: &str| {
            let v = std::env::var_os(name).filter(|v| !v.is_empty());
            v.map(PathBuf::from)
        };
        let config = |name: &str, default: &str| {
            named(name).or_else(|| home.as_ref().map(|h| Path::new(h).join(default)))
        };
        Ok(Host {
            os: Os::current(),
            path: std::env::var_os("PATH"),
            paths: Paths::from_env()?,
            claude: config("CLAUDE_CONFIG_DIR", ".claude"),
            igris_claude: named("IGRIS_CLAUDE"),
            igris_codex: named("IGRIS_CODEX"),
            codex: config("CODEX_HOME", codex::CONFIG),
            home,
            proc_sys: PathBuf::from("/proc/sys"),
            interactive: io::stdin().is_terminal() && io::stdout().is_terminal(),
        })
    }
}

/// Every check, in the order printed. A new check is one more entry here.
fn checks(h: &Host) -> Vec<Check> {
    let mut out = vec![
        srt_check(h, false),
        versioned(
            h,
            "Node.js",
            "node",
            srt::NODE_MIN,
            &format!(
                "srt {} runs on Node.js {} or newer: the `node` first on your PATH.",
                srt::VERSION,
                dotted(srt::NODE_MIN)
            ),
        ),
    ];
    if h.os == Os::Linux {
        out.extend([
            tool(
                h,
                "bwrap",
                "bubblewrap",
                "srt builds each task's sandbox with it.",
            ),
            tool(
                h,
                "socat",
                "socat",
                "srt relays the sandbox's network to its proxy through it.",
            ),
            tool(
                h,
                "rg",
                "ripgrep",
                "srt finds the paths the sandbox must hide with it.",
            ),
            tool(h, "bash", "bash", "srt starts each task with it."),
            tool(h, "which", "which", "srt finds the programs above with it."),
            userns(h),
        ]);
    }
    out.extend([
        versioned(
            h,
            "git",
            "git",
            GIT_MIN,
            "IGris lands work with `git merge-tree --write-tree`, new in git 2.38.",
        ),
        runtime(h),
    ]);
    let (claude, codex) = (claude_code(h), codex_check(h));
    // One agent is enough: without Claude Code nothing is broken once Codex can run.
    let home = h.home.as_deref().map(PathBuf::from).unwrap_or_default();
    let absent = claude::locate(h.igris_claude.as_deref(), &home, h.path.as_deref());
    if matches!(absent, Err(AgentError::NotFound(_))) && matches!(codex.outcome, Outcome::Pass(_)) {
        let why = match &h.igris_claude {
            Some(named) => format!("IGRIS_CLAUDE names {}, which isn't there", named.display()),
            None => "it wasn't found; install it, or set IGRIS_CLAUDE".into(),
        };
        out.push(Check {
            outcome: Outcome::NotChecked(clean(&format!(
                "further: {why} (only tasks for Claude Code need it)"
            ))),
            ..claude
        });
    } else {
        out.extend([claude, sign_in(h)]);
    }
    out.push(codex);
    out
}

pub fn main() -> ExitCode {
    let host = match Host::from_env() {
        Ok(h) => h,
        Err(e) => {
            problem(&problem_of(
                "IGris can't find its folders.",
                e.to_string(),
                "Set HOME, then run `igris doctor` again.",
            ));
            return ExitCode::FAILURE;
        }
    };
    let on = colour(io::stdout().is_terminal());
    let mut list = checks(&host);
    for c in &list {
        print(c, on);
    }
    if let Some(c) = list.iter_mut().find(|c| c.name == SRT && c.failed()) {
        let question = format!(
            "Install srt {} into {}? [y/N] ",
            srt::VERSION,
            host.paths.srt().display()
        );
        if host.interactive && yes(&question) {
            *c = match install(&host.paths) {
                Ok(()) => srt_check(&host, true),
                Err(p) => Check {
                    name: SRT,
                    outcome: Outcome::Fail(p),
                },
            };
            print(c, on);
        }
    }
    let failed = list.iter().filter(|c| c.failed()).count();
    if failed == 0 {
        say!("No check failed.");
        ExitCode::SUCCESS
    } else {
        say!(
            "{failed} of {} checks failed; fix each ✗ above, then run `igris doctor` again.",
            list.len()
        );
        ExitCode::FAILURE
    }
}

fn print(c: &Check, on: bool) {
    match &c.outcome {
        Outcome::Pass(found) => say!("{} {}: {found}", paint("✓", "32", on), c.name),
        Outcome::Fail(p) => {
            say!("{} {}", paint("✗", "31", on), p.what);
            say!("  Why: {}", p.why);
            say!("  Fix: {}", p.fix);
        }
        Outcome::NotChecked(why) => {
            say!("{} {}: not checked {why}", paint("-", "33", on), c.name);
        }
    }
}

fn yes(question: &str) -> bool {
    let mut out = io::stdout();
    let _ = write!(out, "{question}");
    let _ = out.flush();
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// The pinned srt in `<data>/srt`, every file as npm installs it. `installed`: npm has just
/// run, so a ✗ now isn't fixed by asking again.
fn srt_check(h: &Host, installed: bool) -> Check {
    let dir = h.paths.srt();
    let outcome = match srt::installed(&dir) {
        Ok(_) => Outcome::Pass(format!("{} in {}", srt::VERSION, dir.display())),
        Err(e) => {
            let fix = if installed {
                format!(
                    "Remove {} and run `igris doctor` again to install srt afresh.",
                    dir.display()
                )
            } else if h.interactive {
                "Answer y below to install it with npm.".to_owned()
            } else {
                format!(
                    "Run `igris doctor` in a terminal and answer y: it installs srt {} into {} \
                     with `npm ci` from the lockfile built into igris.",
                    srt::VERSION,
                    dir.display()
                )
            };
            Outcome::Fail(if e.kind() == io::ErrorKind::NotFound {
                problem_of(
                    if installed {
                        format!("srt {} still isn't installed after npm ci.", srt::VERSION)
                    } else {
                        format!("srt {} isn't installed.", srt::VERSION)
                    },
                    format!(
                        "IGris runs every agent inside srt, from {}, and launches none without it.",
                        dir.display()
                    ),
                    fix,
                )
            } else {
                problem_of(
                    format!(
                        "The srt in {} isn't the pinned {}.",
                        dir.display(),
                        srt::VERSION
                    ),
                    e.to_string(),
                    fix,
                )
            })
        }
    };
    Check { name: SRT, outcome }
}

/// Writes the pinned `package.json` and lockfile built into igris to `<data>/srt`, beneath
/// IGris's data folder and never through a link out of it, then runs `npm ci` there.
fn install(paths: &Paths) -> Result<(), Problem> {
    // The folders IGris makes and the files npm makes follow the umask; srt's must be
    // writable by their owner only, or the check after the install refuses them.
    let was = umask(Mode::from_bits_truncate(0o077));
    let done = install_owner_only(paths);
    umask(was);
    done
}

fn install_owner_only(paths: &Paths) -> Result<(), Problem> {
    let dir = paths.srt();
    let npm_failed = |why: String| {
        problem_of(
            "srt couldn't be installed.",
            why,
            "Check that npm (it comes with Node.js) is on your PATH and that you're online, \
             then run `igris doctor` again.",
        )
    };
    let write = || -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.data)?;
        let data = Root::open(&paths.data)?;
        data.create_dir_all(Path::new(SRT))?;
        let dir = data.open_dir(Path::new(SRT))?;
        for (name, text) in [
            ("package.json", srt::PACKAGE_JSON),
            ("package-lock.json", srt::PACKAGE_LOCK),
        ] {
            dir.write(Path::new(name))?.write_all(text.as_bytes())?;
        }
        Ok(())
    };
    write().map_err(|e| {
        problem_of(
            "srt couldn't be installed.",
            format!(
                "{} isn't a folder IGris can write into: {e}.",
                dir.display()
            ),
            format!(
                "IGris installs srt only into a real folder of its own, never through a link. \
                 Move whatever is at {} out of the way, or fix its permissions, then run \
                 `igris doctor` again.",
                dir.display()
            ),
        )
    })?;
    let status = Command::new("npm")
        // What srt's tree depends on is given here, so a user's npm config can't change it.
        .args([
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--install-strategy=hoisted",
            "--bin-links",
            "--no-dry-run",
        ])
        .current_dir(&dir)
        .status()
        .map_err(|e| npm_failed(format!("npm couldn't start: {e}.")))?;
    match status.code() {
        Some(0) => Ok(()),
        Some(n) => Err(npm_failed(format!("npm exited with code {n}."))),
        None => Err(npm_failed("npm was stopped by a signal.".to_owned())),
    }
}

/// A program on `PATH` at `min` or newer; `why` says what IGris needs it for.
fn versioned(
    h: &Host,
    name: &'static str,
    program: &str,
    min: (u32, u32, u32),
    why: &str,
) -> Check {
    let fix = format!(
        "Install {name} {} or newer with your package manager and put it first on your PATH, \
         then run `igris doctor` again.",
        dotted(min)
    );
    let outcome = match find(h, program) {
        None => Outcome::Fail(problem_of(format!("{name} isn't installed."), why, fix)),
        Some(p) => match version_of(h, &p) {
            Err(why) => Outcome::Fail(problem_of(
                format!("{name} at {} didn't report its version.", p.display()),
                why,
                fix,
            )),
            // A prerelease (`22.12.0-rc.1`) comes before its release.
            Ok((v, word)) if v < min || (v == min && word.contains('-')) => {
                Outcome::Fail(problem_of(
                    format!("{name} {} is older than {}.", clean(&word), dotted(min)),
                    why,
                    fix,
                ))
            }
            Ok((v, _)) => Outcome::Pass(format!("{} ({})", dotted(v), p.display())),
        },
    };
    Check { name, outcome }
}

/// A program srt needs on `PATH` (Linux), from the distribution package `package`.
fn tool(h: &Host, name: &'static str, package: &str, why: &str) -> Check {
    let outcome = match find(h, name) {
        Some(p) => Outcome::Pass(p.display().to_string()),
        None => Outcome::Fail(problem_of(
            format!("{name} isn't installed."),
            why,
            format!(
                "Install the `{package}` package with your package manager, then run \
                 `igris doctor` again."
            ),
        )),
    };
    Check { name, outcome }
}

fn userns(h: &Host) -> Check {
    let outcome = match host::userns(&h.proc_sys) {
        Userns::Allowed => match find(h, "bwrap") {
            None => Outcome::Pass("allowed by the settings (no bwrap to try them)".to_owned()),
            Some(bwrap) => match bwrap_makes_two(h, &bwrap) {
                Ok(()) => Outcome::Pass("allowed".to_owned()),
                Err(said) => Outcome::Fail(problem_of(
                    "This system can't make the user namespaces the sandbox needs, so IGris \
                     won't launch agents here.",
                    format!(
                        "The settings in {} allow them, but bwrap couldn't make one inside \
                         another: {said}",
                        h.proc_sys.display()
                    ),
                    "IGris changes nothing on your system. If IGris runs inside a container or \
                     another sandbox, run it on the host or in a virtual machine; otherwise ask \
                     whoever manages this machine about its user namespace limits.",
                )),
            },
        },
        Userns::Off(setting) => Outcome::Fail(problem_of(
            "This system doesn't allow unprivileged user namespaces, so IGris won't launch \
             agents here.",
            format!(
                "{} is 0 or missing. The sandbox (bubblewrap) needs user namespaces, and IGris \
                 never runs an agent outside it.",
                h.proc_sys.join(setting).display()
            ),
            "IGris changes nothing on your system. Allowing user namespaces is your or your \
             administrator's choice; otherwise run IGris on a machine that allows them.",
        )),
        // An AppArmor profile can let bwrap through the limit, so only trying it tells.
        Userns::AppArmorLimit => match find(h, "bwrap")
            .ok_or_else(|| "there is no bwrap to try".to_owned())
            .and_then(|bwrap| bwrap_makes_two(h, &bwrap))
        {
            Ok(()) => Outcome::Pass("allowed for bubblewrap by an AppArmor profile".to_owned()),
            Err(said) => Outcome::Fail(problem_of(
                "Ubuntu's AppArmor limit on user namespaces stops the sandbox, so IGris won't \
                 launch agents here.",
                format!(
                    "{} is 1, and no AppArmor profile lets bubblewrap make one namespace inside \
                     another: {said}",
                    h.proc_sys
                        .join("kernel/apparmor_restrict_unprivileged_userns")
                        .display()
                ),
                concat!(
                    "IGris changes nothing on your system. You can allow them for bubblewrap \
                     alone, leaving the limit on for everything else: ",
                    env!("CARGO_PKG_REPOSITORY"),
                    "#ubuntu-2404-and-later has the steps. Then run `igris doctor` again."
                ),
            )),
        },
    };
    Check {
        name: "user namespaces",
        outcome,
    }
}

/// Runs `igris version` in a bwrap inside a bwrap: srt's seccomp helper makes a namespace of
/// its own inside the first one. The settings can allow user namespaces while a limit higher
/// up (a container's) leaves none to make, and Ubuntu's own profile for bwrap allows only the
/// first. Runs igris itself inside, so nothing else need be on `PATH`. Changes nothing.
fn bwrap_makes_two(h: &Host, bwrap: &Path) -> Result<(), String> {
    let igris = std::env::current_exe().map_err(|e| format!("igris can't find itself ({e})"))?;
    let mut cmd = Command::new(bwrap);
    cmd.args(["--unshare-user", "--ro-bind", "/", "/"])
        .args(["--dev", "/dev", "--proc", "/proc", "--"])
        .arg(bwrap)
        .args(["--unshare-user", "--unshare-pid"])
        .args(["--ro-bind", "/", "/", "--"])
        .arg(igris)
        .arg("version")
        .env_clear();
    if let Some(path) = &h.path {
        cmd.env("PATH", path);
    }
    let said = match run_briefly(cmd) {
        Ran::Said(..) => return Ok(()),
        Ran::Failed(said) => said,
        Ran::NotStarted(why) => format!("it couldn't start ({why})"),
        Ran::Hung => return Err(format!("it didn't finish within {} s", WAIT.as_secs())),
    };
    let last = said
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no message");
    Err(clean(&last.chars().take(300).collect::<String>()))
}

/// Read-only: what [`Paths::ensure`] would refuse when the core starts.
fn runtime(h: &Host) -> Check {
    let dir = &h.paths.runtime;
    let socket = h.paths.socket();
    let len = socket.as_os_str().len();
    let outcome = if len > SOCKET_PATH_MAX {
        Outcome::Fail(problem_of(
            format!(
                "The runtime folder {} is too deep for IGris's socket.",
                dir.display()
            ),
            format!(
                "The socket path {} is {len} bytes; the limit is {SOCKET_PATH_MAX}.",
                socket.display()
            ),
            "Set XDG_RUNTIME_DIR to a shorter folder of your own, then run `igris doctor` again.",
        ))
    } else {
        match fs::symlink_metadata(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => match makeable(dir) {
                Ok(()) => {
                    Outcome::Pass(format!("{} (IGris makes it when it starts)", dir.display()))
                }
                Err(why) => Outcome::Fail(problem_of(
                    format!("IGris can't make its runtime folder {}.", dir.display()),
                    why,
                    "Set XDG_RUNTIME_DIR to a folder of your own, then run `igris doctor` again.",
                )),
            },
            Ok(m) if m.is_dir() && m.uid() == nix::unistd::getuid().as_raw() => {
                Outcome::Pass(dir.display().to_string())
            }
            Ok(_) => Outcome::Fail(problem_of(
                format!(
                    "The runtime folder {} isn't a folder owned by you.",
                    dir.display()
                ),
                "IGris keeps its socket there, so it refuses a link, a file or someone else's \
                 folder.",
                "Remove it if it's yours to remove, or set XDG_RUNTIME_DIR to a folder of your \
                 own, then run `igris doctor` again.",
            )),
            Err(e) => Outcome::Fail(problem_of(
                format!("The runtime folder {} can't be checked.", dir.display()),
                e.to_string(),
                "Check the permissions of the folders above it, or set XDG_RUNTIME_DIR to a \
                 folder of your own.",
            )),
        }
    };
    // A folder fit for the core can still be too deep for the sandbox's sockets.
    let outcome = match (outcome, h.os, h.paths.srt_sockets_fit(LONGEST_TASK_ID)) {
        (Outcome::Pass(_), Os::Linux, Err(srt_len)) => Outcome::Fail(problem_of(
            format!(
                "The runtime folder {} is too deep for the sandbox's sockets.",
                dir.display()
            ),
            format!(
                "srt puts its sockets in each task's mailbox there; the longest path is \
                 {srt_len} bytes, and the limit is {LINUX_SOCKET_MAX}."
            ),
            "Set XDG_RUNTIME_DIR to a shorter folder of your own (such as /run/user/<your \
             uid>), then run `igris doctor` again.",
        )),
        (outcome, ..) => outcome,
    };
    Check {
        name: "runtime folder",
        outcome,
    }
}

/// A missing `dir` that IGris can make: the nearest folder above it that exists is one you
/// can write to.
fn makeable(dir: &Path) -> Result<(), String> {
    use nix::unistd::{AccessFlags, access};
    let above = dir
        .ancestors()
        .skip(1)
        .find(|a| fs::symlink_metadata(a).is_ok())
        .ok_or_else(|| format!("No folder above {} exists.", dir.display()))?;
    if !above.is_dir() {
        return Err(format!("{} isn't a folder.", above.display()));
    }
    access(above, AccessFlags::W_OK | AccessFlags::X_OK)
        .map_err(|e| format!("{} isn't a folder you can write to ({e}).", above.display()))
}

/// The Claude Code a task would run, found and its version read the way a launch does.
fn claude_code(h: &Host) -> Check {
    let name = "Claude Code";
    if h.os == Os::Macos {
        return Check {
            name,
            outcome: Outcome::NotChecked(
                "on macOS: Claude Code runs only on Linux in this version of IGris".to_owned(),
            ),
        };
    }
    let again = "then run `igris doctor` again.";
    let home = h.home.as_deref().map(PathBuf::from).unwrap_or_default();
    let outcome = match claude::locate(h.igris_claude.as_deref(), &home, h.path.as_deref()) {
        Err(AgentError::NotFound(_)) => Outcome::Fail(problem_of(
            "Claude Code wasn't found.",
            "IGris runs the program IGRIS_CLAUDE names, else ~/.local/bin/claude, else `claude` \
             on your PATH.",
            format!("Install Claude Code, or set IGRIS_CLAUDE to its program, {again}"),
        )),
        Err(e) => Outcome::Fail(problem_of(
            "Claude Code can't run inside the sandbox.",
            clean(&e.to_string()),
            format!("Set IGRIS_CLAUDE to Claude Code's own program, {again}"),
        )),
        Ok(bin) => match program_version(h, &bin, "") {
            Err(why) => Outcome::Fail(problem_of(
                format!(
                    "Claude Code at {} didn't report its version.",
                    bin.display()
                ),
                why,
                format!("Check that `{} --version` works, {again}", bin.display()),
            )),
            Ok(v) => match claude::supported(&v) {
                Err(why) => Outcome::Fail(problem_of(
                    format!("{}.", clean(&why)),
                    format!(
                        "IGris runs Claude Code {} or newer, the version it was tested with.",
                        claude::TESTED_VERSION
                    ),
                    format!("Update Claude Code, {again}"),
                )),
                Ok(()) if v == claude::TESTED_VERSION => {
                    Outcome::Pass(format!("{v} ({})", bin.display()))
                }
                Ok(()) => Outcome::Pass(format!(
                    "{v} ({}); IGris was tested with {}",
                    bin.display(),
                    claude::TESTED_VERSION
                )),
            },
        },
    };
    Check { name, outcome }
}

/// Codex, for those who use it: found, its version read and its sign-in there the way a launch
/// needs them. Nobody has to have it, so what is missing isn't a ✗.
/// Whether Codex holds a ChatGPT sign-in in a file, the only kind a launch takes. Its answer
/// is only compared: for an API key it prints a part of it.
fn chatgpt_sign_in(h: &Host, bin: &Path) -> bool {
    let Some(dir) = &h.codex else {
        return false;
    };
    if !fs::metadata(dir.join(codex::LOGIN)).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut cmd = Command::new(bin);
    cmd.args(["login", "status"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("CODEX_HOME", dir);
    if let Some(home) = &h.home {
        cmd.env("HOME", home);
    }
    matches!(run_briefly(cmd), Ran::Said(out, err)
        if [&out, &err].iter().any(|said| said.lines().any(|l| l == "Logged in using ChatGPT")))
}

fn codex_check(h: &Host) -> Check {
    let ready = || -> Result<String, String> {
        if h.os == Os::Macos {
            return Err("on macOS: Codex runs only on Linux in this version of IGris".into());
        }
        let bin = codex::locate(h.igris_codex.as_deref(), h.path.as_deref()).map_err(|e| {
            let why = match e {
                AgentError::NotFound(_) => "it wasn't found; install it, or set IGRIS_CODEX".into(),
                e => clean(&e.to_string()),
            };
            format!("further: {why}")
        })?;
        let v = program_version(h, &bin, "codex-cli ")
            .map_err(|why| format!("further: {}", why.trim_end_matches('.')))?;
        codex::supported(&v).map_err(|why| format!("further: {}", clean(&why)))?;
        // IGris never opens the file here: Codex says what kind of sign-in it holds.
        if !chatgpt_sign_in(h, &bin) {
            let in_file = (h.codex.as_ref()).is_some_and(|d| d.join(codex::LOGIN).exists());
            let keyring = if in_file {
                ""
            } else {
                ". If Codex keeps it in your keyring, first set cli_auth_credentials_store = \
                 \"file\" in its config.toml"
            };
            return Err(format!(
                "further: Codex {v} isn't signed in with ChatGPT; run `codex login`{keyring}"
            ));
        }
        let tested = if v == codex::TESTED_VERSION {
            String::new()
        } else {
            format!("; IGris was tested with {}", codex::TESTED_VERSION)
        };
        Ok(format!("{v} ({}), signed in{tested}", bin.display()))
    };
    Check {
        name: "Codex",
        outcome: match ready() {
            Ok(found) => Outcome::Pass(found),
            Err(why) => Outcome::NotChecked(format!("{why} (only tasks for Codex need it)")),
        },
    }
}

/// `<agent> --version` as a launch runs it (updates off, a plain `PATH`, `HOME`), but through
/// [`run_briefly`], so nothing it starts outlives the doctor: its first word after `prefix` when
/// that is an `x.y.z` version, or why not.
fn program_version(h: &Host, bin: &Path, prefix: &str) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("DISABLE_UPDATES", "1");
    if let Some(home) = &h.home {
        cmd.env("HOME", home);
    }
    let printed = match run_briefly(cmd) {
        Ran::Said(text, _) => text,
        Ran::Failed(_) => return Err(format!("`{} --version` failed.", bin.display())),
        Ran::NotStarted(why) => return Err(format!("It couldn't start ({}).", clean(&why))),
        Ran::Hung => {
            return Err(format!(
                "It didn't answer `--version` within {} s, so it was stopped.",
                WAIT.as_secs()
            ));
        }
    };
    let rest = printed.trim_start().strip_prefix(prefix).unwrap_or("");
    let word = rest.split_whitespace().next().unwrap_or("");
    let numbers = word.split('.').collect::<Vec<_>>();
    if numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        Ok(word.to_owned())
    } else {
        let shown: String = printed.trim().chars().take(80).collect();
        Err(format!(
            "`{} --version` printed {:?}, not a version.",
            bin.display(),
            clean(&shown)
        ))
    }
}

/// Only whether Claude's login file exists; IGris never opens it.
fn sign_in(h: &Host) -> Check {
    let outcome = match &h.claude {
        None => Outcome::Fail(problem_of(
            "Claude's config folder can't be found.",
            "Neither CLAUDE_CONFIG_DIR nor HOME is set.",
            "Set HOME, or CLAUDE_CONFIG_DIR to the folder Claude uses, then run `igris doctor` \
             again.",
        )),
        Some(dir) if h.os == Os::Macos => Outcome::NotChecked(format!(
            "on macOS, where Claude may keep it in the Keychain; Claude's folder is {}",
            dir.display()
        )),
        // Its kind, from the folder's entry: the file itself is never opened.
        Some(dir) if fs::metadata(dir.join(".credentials.json")).is_ok_and(|m| m.is_file()) => {
            Outcome::Pass(format!("found in {}", dir.display()))
        }
        Some(dir) => Outcome::Fail(problem_of(
            format!("No Claude sign-in in {}.", dir.display()),
            "Claude keeps its login there as .credentials.json; IGris only looks for the file \
             and never reads it.",
            "Run `claude` and sign in through its own /login, then run `igris doctor` again. If \
             your Claude uses another folder, run IGris with CLAUDE_CONFIG_DIR set to it.",
        )),
    };
    Check {
        name: "Claude sign-in",
        outcome,
    }
}

/// The first executable `name` in `PATH`'s absolute folders (a relative one would depend on
/// where igris was started).
fn find(h: &Host, name: &str) -> Option<PathBuf> {
    std::env::split_paths(h.path.as_ref()?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// How long a program the doctor runs may take; one that hangs is a ✗, not a hung doctor.
const WAIT: Duration = Duration::from_secs(5);

/// What a program the doctor ran did.
enum Ran {
    /// It exited 0 within [`WAIT`], printing this to stdout and stderr.
    Said(String, String),
    /// It exited otherwise; what it printed to stderr.
    Failed(String),
    /// It couldn't start, and why.
    NotStarted(String),
    /// It was still running after [`WAIT`] and was stopped.
    Hung,
}

/// Runs `cmd` (stdin closed) for at most [`WAIT`]. Its output is read on threads, so a child
/// that keeps the pipes open can't hold the doctor either. It runs in a process group of its
/// own, stopped as a whole at the end: nothing it started outlives the doctor.
fn run_briefly(mut cmd: Command) -> Ran {
    let mut child = match cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Ran::NotStarted(e.to_string()),
    };
    /// Each chunk as it arrives, so what came before the program exited is kept even when a
    /// child it left behind holds the pipe open.
    fn read(pipe: Option<impl io::Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = mpsc::channel();
        if let Some(mut pipe) = pipe {
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n @ 1..) = pipe.read(&mut buf) {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
        }
        rx
    }
    let out = read(child.stdout.take());
    let err = read(child.stderr.take());
    // The group keeps its id while any member lives, so this reaches only what it started.
    let group = Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
    let stop_group = || {
        let _ = killpg(group, Signal::SIGKILL);
    };
    let deadline = Instant::now() + WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                stop_group();
                let _ = child.kill();
                let _ = child.wait();
                return Ran::Hung;
            }
        }
    };
    // What it printed before it exited: what arrives within a moment, at most 64 KiB (the
    // pipe ends at once unless a child it left behind still holds it, or keeps writing).
    let text = |rx: mpsc::Receiver<Vec<u8>>| {
        let until = Instant::now() + Duration::from_millis(300);
        let mut all = Vec::new();
        while all.len() < 64 * 1024 {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(chunk) => all.extend(chunk),
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    };
    let ran = if status.success() {
        Ran::Said(text(out), text(err))
    } else {
        Ran::Failed(text(err))
    };
    stop_group();
    ran
}

/// `program --version`, run with only `PATH` and `HOME`: the version and the word it was read
/// from, or why there's none.
fn version_of(h: &Host, program: &Path) -> Result<((u32, u32, u32), String), String> {
    let mut cmd = Command::new(program);
    cmd.arg("--version").env_clear();
    for (k, v) in [("PATH", &h.path), ("HOME", &h.home)] {
        if let Some(v) = v {
            cmd.env(k, v);
        }
    }
    let no_version = || {
        format!(
            "`{} --version` printed no version number.",
            program.display()
        )
    };
    match run_briefly(cmd) {
        Ran::Said(text, _) => match (parse_version(&text), version_word(&text)) {
            (Some(v), Some(word)) => Ok((v, word.to_owned())),
            _ => Err(no_version()),
        },
        Ran::Failed(_) => Err(no_version()),
        Ran::NotStarted(why) => Err(format!("It couldn't start ({}).", clean(&why))),
        Ran::Hung => Err(format!(
            "It didn't answer `--version` within {} s, so it was stopped.",
            WAIT.as_secs()
        )),
    }
}

/// The first word that starts with a digit and has a dot, `v` prefix dropped.
fn version_word(text: &str) -> Option<&str> {
    text.split_whitespace()
        .map(|w| w.strip_prefix('v').unwrap_or(w))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.'))
}

/// The first `x.y[.z]` word, `v` prefix allowed: `v22.12.0`, `git version 2.39.3 (Apple Git-145)`.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let word = version_word(text)?;
    let mut parts = word.split('.').map(|p| {
        let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    Some((
        parts.next()??,
        parts.next()??,
        parts.next().flatten().unwrap_or(0),
    ))
}

fn dotted((major, minor, patch): (u32, u32, u32)) -> String {
    format!("{major}.{minor}.{patch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(proc_sys: &Path) -> Host {
        Host {
            os: Os::Linux,
            path: None,
            home: None,
            paths: Paths {
                data: PathBuf::from("/nonexistent/data"),
                runtime: PathBuf::from("/nonexistent/run"),
            },
            claude: None,
            igris_claude: None,
            igris_codex: None,
            codex: None,
            proc_sys: proc_sys.to_owned(),
            interactive: false,
        }
    }

    #[test]
    fn versions_are_read_from_what_programs_print() {
        assert_eq!(parse_version("v22.12.0\n"), Some((22, 12, 0)));
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-145)"),
            Some((2, 39, 3))
        );
        assert_eq!(
            parse_version("git version 2.45.0.windows.1"),
            Some((2, 45, 0))
        );
        assert_eq!(parse_version("v23.0.0-nightly2024"), Some((23, 0, 0)));
        assert_eq!(parse_version("git version 2.38"), Some((2, 38, 0)));
        assert_eq!(parse_version("no version here"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn the_apparmor_limit_is_explained_and_nothing_on_the_host_changes() {
        let d = tempfile::tempdir().unwrap();
        for (rel, v) in [
            ("user/max_user_namespaces", "63413"),
            ("kernel/apparmor_restrict_unprivileged_userns", "1"),
        ] {
            let p = d.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, v).unwrap();
        }
        let Outcome::Fail(p) = userns(&host(d.path())).outcome else {
            panic!("the AppArmor limit passed");
        };
        assert!(p.what.contains("AppArmor"), "{p:?}");
        assert!(p.what.contains("won't launch agents"), "{p:?}");
        assert!(
            p.fix.starts_with("IGris changes nothing on your system."),
            "{p:?}"
        );
        // Relaxing the host's hardening is never offered as IGris's fix.
        assert!(!p.fix.contains("sysctl"), "{p:?}");
        assert_eq!(
            fs::read_to_string(
                d.path()
                    .join("kernel/apparmor_restrict_unprivileged_userns")
            )
            .unwrap(),
            "1"
        );
    }

    /// Writes a program at `p`. `cp` does it, not this process: another test's child could be
    /// holding the file open for writing, and Linux won't run it then ("Text file busy").
    fn script(p: &Path, text: &str) {
        let draft = p.with_extension("draft");
        fs::write(&draft, text).unwrap();
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            Command::new("cp")
                .arg(&draft)
                .arg(p)
                .status()
                .unwrap()
                .success()
        );
    }

    /// A `/proc/sys` with Ubuntu's limit on, and `bwrap` as the only bwrap.
    fn limited_host(d: &Path, bwrap: &str) -> Host {
        for (rel, v) in [
            ("sys/user/max_user_namespaces", "63413"),
            ("sys/kernel/apparmor_restrict_unprivileged_userns", "1"),
        ] {
            let p = d.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, v).unwrap();
        }
        fs::create_dir(d.join("bin")).unwrap();
        script(&d.join("bin/bwrap"), bwrap);
        let mut h = host(&d.join("sys"));
        h.path = Some(d.join("bin").into_os_string());
        h
    }

    #[test]
    fn an_apparmor_profile_that_lets_bwrap_through_the_limit_passes() {
        let d = tempfile::tempdir().unwrap();
        let h = limited_host(d.path(), "#!/bin/sh\nexit 0\n");
        let said = match userns(&h).outcome {
            Outcome::Pass(said) => said,
            Outcome::Fail(p) => panic!("{p:?}"),
            Outcome::NotChecked(why) => panic!("{why}"),
        };
        assert_eq!(said, "allowed for bubblewrap by an AppArmor profile");
    }

    /// Ubuntu's own `bwrap-userns-restrict` profile does this: the first namespace works, and
    /// the one srt makes inside it doesn't.
    #[test]
    fn a_namespace_inside_the_first_one_is_needed_too() {
        let d = tempfile::tempdir().unwrap();
        let h = limited_host(
            d.path(),
            "#!/bin/sh\ncase \"$*\" in *bin/bwrap*)\n\
             echo 'bwrap: No permissions to create a new namespace' >&2; exit 1;;\nesac\n",
        );
        let Outcome::Fail(p) = userns(&h).outcome else {
            panic!("a host without the inner namespace passed");
        };
        assert!(p.what.contains("AppArmor"), "{p:?}");
        assert!(p.why.contains("No permissions to create"), "{p:?}");
        assert!(p.fix.contains("#ubuntu-2404-and-later"), "{p:?}");
    }

    #[test]
    fn user_namespaces_turned_off_are_a_cross_naming_the_setting() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("user")).unwrap();
        fs::write(d.path().join("user/max_user_namespaces"), "0").unwrap();
        let Outcome::Fail(p) = userns(&host(d.path())).outcome else {
            panic!("namespaces turned off passed");
        };
        assert!(p.why.contains("user/max_user_namespaces"), "{p:?}");
    }

    #[test]
    fn namespaces_the_settings_allow_but_bwrap_cant_make_are_a_cross() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("sys/user")).unwrap();
        fs::write(d.path().join("sys/user/max_user_namespaces"), "100").unwrap();
        fs::create_dir(d.path().join("bin")).unwrap();
        let bwrap = d.path().join("bin/bwrap");
        let mut h = host(&d.path().join("sys"));
        h.path = Some(d.path().join("bin").into_os_string());

        script(
            &bwrap,
            "#!/bin/sh\necho 'bwrap: Creating new namespace failed: No space left on device' >&2\nexit 1\n",
        );
        let Outcome::Fail(p) = userns(&h).outcome else {
            panic!("namespaces bwrap can't make passed");
        };
        assert!(p.why.contains("No space left on device"), "{p:?}");
        assert!(
            p.fix.starts_with("IGris changes nothing on your system."),
            "{p:?}"
        );

        script(&bwrap, "#!/bin/sh\nexit 0\n");
        assert!(matches!(userns(&h).outcome, Outcome::Pass(_)));
    }

    #[test]
    fn a_failed_check_is_counted_but_one_not_checked_is_not() {
        let pass = Check {
            name: "a",
            outcome: Outcome::Pass(String::new()),
        };
        let skipped = Check {
            name: "b",
            outcome: Outcome::NotChecked(String::new()),
        };
        let fail = Check {
            name: "c",
            outcome: Outcome::Fail(problem_of("", "", "")),
        };
        assert!(!pass.failed() && !skipped.failed() && fail.failed());
    }
}
