//! `igris`: the IGRIS command line.
//!
//! Output contract: one minified JSON object on stdout (so Hermes and scripts can read it), a short
//! human line on stderr. Exit codes: 0 done, 3 the task is not done (needs approval, blocked or
//! failed), 1 error, 2 bad usage.

/// Like `eprintln!`, but a closed pipe (`igris merge <id> 2>&1 | head -1`) is not a panic: the
/// command's own exit code stands.
macro_rules! say {
    ($($t:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

mod activity;
// Catalog data nothing reads yet: `verified` and each method's `id` and `docs` are the record of
// what was checked (read by the tests and the audit of issue #66), and `Local` waits for the local
// server probe (issue #73).
#[allow(dead_code)]
mod catalog;
mod check;
mod clean;
mod doctor;
mod feed;
mod job;
mod log;
mod merge;
mod tui;

use clap::{Parser, Subcommand};
use igris_core::config::Config;
use igris_core::decide::igris_home;
use igris_core::events;
use igris_core::git;
use igris_core::herdr::Herdr;
use igris_core::orchestrate::{
    OrchError, Orchestrator, Report, Status, WORKSPACE_SETUP_RESUME_ERROR, list_reports_with_ids,
    load_report,
};
use serde_json::{Value, json};
use std::error::Error;
use std::io::{BufRead, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

/// The multi-agent orchestrator for your terminal: a decision layer judges risk, one agent builds,
/// another reviews in Herdr, and your own tests decide when the work is done.
#[derive(Parser)]
#[command(name = "igris", version)]
#[command(args_conflicts_with_subcommands = true)]
struct Cli {
    /// With no command, `igris` opens the terminal app on this repository.
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// Do not capture the mouse (keeps your terminal's own text selection).
    #[arg(long)]
    no_mouse: bool,
    /// Open Home (this repository's tasks) and the dashboard (Scan, Tools, Pipeline, Verify, Review, Test) instead of the guided setup.
    #[arg(long)]
    home: bool,
    /// Start the program a repository's igris.toml names as `herdr.bin` without asking. Read that
    /// program first: it runs as you.
    #[arg(long, global = true)]
    trust_herdr_bin: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check that this machine is ready: config, Herdr, the agents and the repository.
    Doctor {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
        /// Also report what this machine has: hardware, local models, agents and their logins.
        #[arg(long)]
        json: bool,
    },
    /// Run one coding task through build, review and checks.
    Run {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        task: String,
        #[arg(long, hide = true)]
        run_id: Option<String>,
        /// Start even though the task looks risky.
        #[arg(long)]
        approved: bool,
        /// How the yes was given, as Home tells it: `flag` or `home_confirmation`.
        #[arg(long, hide = true, value_parser = ["flag", "home_confirmation"], requires = "approved")]
        approval_method: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Continue a blocked or interrupted task.
    ///
    /// After a stall, wait for the agent to settle and check for a matching reply before retrying.
    /// A changed worktree blocks a build retry until the tagged DONE reply is added in the pane.
    /// For older builds without a baseline, commit or discard changes before continuing.
    /// Recheck the commit and worktree for review fixes, and rerun checks for check fixes.
    /// If Codex is still starting, wait for its input box before continuing.
    Continue {
        id: String,
        #[arg(long)]
        config: Option<PathBuf>,
        /// First answer the agent's folder-trust dialog (Claude Code and Codex, recorded
        /// versions only), then continue. Any other screen is reported and nothing is pressed.
        #[arg(long)]
        yes: bool,
    },
    /// List task history with agents, duration and reason, or show one full report.
    ///
    /// The history shows seconds as null when timing is unavailable, including when the report ID
    /// disagrees with its filename or the event file exceeds 1 MiB.
    Status { id: Option<String> },
    /// Print the events of a run, one JSON object per line.
    Log {
        id: String,
        /// Keep printing until the run ends or waits for you.
        #[arg(long)]
        follow: bool,
    },
    /// Print the events of every task, one JSON object per line, for a notifier to read.
    ///
    /// By default only the events that need you or end a task: needs_approval, blocked, done,
    /// failed, merged and a failed or timed-out check. Each line carries `v`, `id` (the key to
    /// dedupe on: a restart can repeat a line), `seq`, `repo` and a short `text` that holds no task
    /// text and no agent screen text.
    Events {
        /// Keep printing as tasks write new events; stop with Ctrl-C. A closed pipe ends it at the
        /// next line it prints.
        #[arg(long)]
        follow: bool,
        /// Only events at or after this time, in Unix seconds.
        #[arg(long, value_name = "UNIX_SECONDS", default_value_t = 0)]
        since: u64,
        /// Every event, not only the ones that need you.
        #[arg(long)]
        all: bool,
    },
    /// Merge an approved, green task into its base branch (fast-forward only).
    Merge {
        id: String,
        /// Your yes for a task that finished but touches risky paths: read its diff first.
        #[arg(long)]
        approved: bool,
        #[arg(long, hide = true, allow_hyphen_values = true)]
        expect_commit: Option<String>,
        /// How the yes was given, as Home tells it: `flag` or `home_confirmation`.
        #[arg(long, hide = true, value_parser = ["flag", "home_confirmation"])]
        approval_method: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

type Out = Result<(Value, u8), Box<dyn Error>>;

/// The `--config` path as an absolute path, so the next-step line works from any folder.
fn absolute_config(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Set once from `--trust-herdr-bin`.
static TRUST_HERDR_BIN: AtomicBool = AtomicBool::new(false);

/// The repository named a program as `herdr.bin` and nobody said yes to starting it.
#[derive(Debug)]
pub struct Refused {
    pub what: String,
    pub fix: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.what, self.fix)
    }
}

impl Error for Refused {}

/// The Herdr for the commands that read a repository's own config. A `herdr.bin` other than plain
/// `herdr` is a program the repository chose, so it starts only after your yes: `--trust-herdr-bin`,
/// or "y" at a question when a person is at the terminal. A script or an assistant is refused.
pub fn herdr_of(cfg: &Config) -> Result<Herdr, Refused> {
    let person = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let ask: &dyn Fn(&str) -> bool = &ask_herdr_bin;
    herdr_after(
        cfg,
        TRUST_HERDR_BIN.load(Ordering::Relaxed),
        person.then_some(ask),
    )
}

fn herdr_after(
    cfg: &Config,
    trusted: bool,
    ask: Option<&dyn Fn(&str) -> bool>,
) -> Result<Herdr, Refused> {
    let bin = cfg.herdr.bin.as_str();
    if bin != "herdr" && !trusted && !ask.is_some_and(|ask| ask(bin)) {
        return Err(Refused {
            what: format!("igris.toml names herdr.bin = {bin:?}, a program the repository chose"),
            fix: "read it, then run again with --trust-herdr-bin (or in a terminal, to be asked)"
                .into(),
        });
    }
    Ok(Herdr {
        bin: cfg.herdr.bin.clone().into(),
        machine: cfg.herdr.machine.clone(),
    })
}

fn ask_herdr_bin(bin: &str) -> bool {
    eprint!(
        "igris.toml in this repository names herdr.bin = {bin:?}. It runs as you. Start it? [y/N] "
    );
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

/// The Herdr the terminal app runs: always the one named `herdr` on PATH. The app never starts a
/// program a repository's `igris.toml` names (a cloned repo must not run code just by being opened);
/// the commands that read a repository's own config (`run`, `doctor`, `merge`) keep `herdr_of`.
pub fn app_herdr_of(cfg: &Config) -> Herdr {
    Herdr {
        bin: "herdr".into(),
        machine: cfg.herdr.machine.clone(),
    }
}

/// Print the one-line summary for a task report and pick the exit code.
fn report(r: Report) -> Out {
    let said = if r.next.is_empty() {
        &r.reason
    } else {
        &r.next
    };
    let v = serde_json::to_value(&r)?;
    say!("{}: {said}", v["status"].as_str().unwrap_or("?"));
    Ok((v, if r.status == Status::Done { 0 } else { 3 }))
}

/// Jev is a hosted model: say on every run that the task text leaves the machine.
fn jev_notice(cfg: &Config) {
    if cfg.decision.backend == "jev" {
        say!("{}", igris_core::jev::NOTICE);
    }
}

fn run(
    repo: &Path,
    task: &str,
    approval: Option<igris_core::approval::Method>,
    config: Option<&Path>,
    run_id: Option<&str>,
) -> Out {
    let top =
        git::toplevel(repo).map_err(|_| format!("{} is not a git repository", repo.display()))?;
    if git::is_dirty(&top)? {
        return Err("the repo has uncommitted changes: commit or stash them first (IGRIS branches from the committed base)".into());
    }
    let cfg = Config::load(&top, config)?;
    jev_notice(&cfg);
    let o = Orchestrator {
        herdr: herdr_of(&cfg)?,
        cfg: &cfg,
        home: igris_home(),
        config_path: config.map(absolute_config),
        judge: None,
    };
    report(o.run_start(&top, task, approval, run_id)?)
}

fn resume(id: &str, config: Option<&Path>, yes: bool) -> Out {
    let home = igris_home();
    let r = load_report(&home, id)?;
    if r.never_started() {
        return Err(OrchError::Invalid(WORKSPACE_SETUP_RESUME_ERROR.into()).into());
    }
    // A task carries on under the config it started with, unless `--config` names another one.
    let saved = if config.is_none() {
        r.config.clone()
    } else {
        None
    };
    if let Some(p) = &saved {
        say!(
            "config: {} (the one this task started with; --config picks another)",
            p.display()
        );
    }
    let used = config.or(saved.as_deref());
    let cfg = Config::load(&r.repo, used)?;
    jev_notice(&cfg);
    report(
        Orchestrator {
            herdr: herdr_of(&cfg)?,
            cfg: &cfg,
            home,
            config_path: used.map(absolute_config),
            judge: None,
        }
        .resume_with(id, yes)?,
    )
}

fn status(id: Option<&str>) -> Out {
    let home = igris_home();
    let v = match id {
        Some(id) => serde_json::to_value(load_report(&home, id)?)?,
        None => Value::Array(
            list_reports_with_ids(&home)?
                .iter()
                .map(|(storage_id, r)| {
                    let seconds = if storage_id == &r.id {
                        events::seconds(&home, storage_id)
                    } else {
                        None
                    };
                    json!({
                        "id": r.id, "status": r.status, "stage": r.stage, "task": r.task, "next": r.next,
                        "builder": r.builder, "reviewer": r.reviewed_by,
                        "seconds": seconds,
                        "reason": events::without_screen(&r.reason),
                    })
                })
                .collect(),
        ),
    };
    Ok((v, 0))
}

fn dispatch(cmd: Cmd) -> Out {
    match cmd {
        Cmd::Doctor { repo, config, json } => doctor::run(&repo, config.as_deref(), json),
        Cmd::Run {
            repo,
            task,
            run_id,
            approved,
            approval_method,
            config,
        } => run(
            &repo,
            &task,
            approved.then(|| {
                if approval_method.as_deref() == Some("home_confirmation") {
                    igris_core::approval::Method::HomeConfirmation
                } else {
                    igris_core::approval::Method::Flag
                }
            }),
            config.as_deref(),
            run_id.as_deref(),
        ),
        Cmd::Continue { id, config, yes } => resume(&id, config.as_deref(), yes),
        Cmd::Status { id } => status(id.as_deref()),
        Cmd::Log { .. } | Cmd::Events { .. } => unreachable!("main runs `log` and `events` itself"),
        Cmd::Merge {
            id,
            approved,
            expect_commit,
            approval_method,
            config,
        } => merge::run(
            &igris_home(),
            &id,
            merge::Yes {
                approved,
                home_confirmation: approval_method.as_deref() == Some("home_confirmation"),
            },
            config.as_deref(),
            expect_commit.as_deref(),
        )
        .map(|v| (v, 0)),
    }
}

/// The app needs a terminal on both ends. Scripts get the usage and exit code 2, never a hang.
fn app(repo: PathBuf, no_mouse: bool, home: bool) -> ExitCode {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        say!("igris: the terminal app needs a terminal; use a command from the list below.");
        let _ = <Cli as clap::CommandFactory>::command().write_help(&mut std::io::stderr());
        return ExitCode::from(2);
    }
    match tui::run(tui::Opts {
        repo,
        no_mouse,
        home,
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            say!("igris: {e}");
            ExitCode::from(1)
        }
    }
}

/// One line on stdout. A closed pipe (`igris merge <id> | head -1`) is not an error; any other
/// failure (a full disk) is, because this JSON is the result.
fn print_line(v: impl std::fmt::Display) -> std::io::Result<()> {
    use std::io::Write;
    match writeln!(std::io::stdout(), "{v}") {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => r,
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    TRUST_HERDR_BIN.store(cli.trust_herdr_bin, Ordering::Relaxed);
    let Some(cmd) = cli.cmd else {
        return app(cli.repo, cli.no_mouse, cli.home);
    };
    let out = match cmd {
        // `log` prints its own lines as they come; `Null` says there is no result to print.
        Cmd::Log { id, follow } => log::run(&igris_home(), &id, follow).map(|()| (Value::Null, 0)),
        Cmd::Events { follow, since, all } => {
            feed::run(&igris_home(), follow, since, all).map(|()| (Value::Null, 0))
        }
        cmd => dispatch(cmd),
    };
    match out {
        Ok((Value::Null, code)) => ExitCode::from(code),
        Ok((v, code)) => match print_line(v) {
            Ok(()) => ExitCode::from(code),
            Err(e) => {
                say!("igris: could not write the result: {e}");
                ExitCode::from(1)
            }
        },
        Err(e) => {
            say!("igris: {e}");
            // The exit code is 1 either way; the error is already on stderr.
            let _ = print_line(json!({"status": "error", "error": e.to_string()}));
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{absolute_config, herdr_after};
    use igris_core::config::Config;
    use std::cell::Cell;
    use std::path::Path;

    #[test]
    fn task_job_arguments_parse_task_text_exactly() {
        use clap::Parser;
        for task in [
            "-fix the bug",
            "--repo x",
            "; rm -rf x",
            "$(x)",
            "first\nsecond",
            "a\x1b[31mb",
        ] {
            for (run_id, approved) in [("run-1", false), ("-x1", false), ("run-1", true)] {
                let args = std::iter::once(std::ffi::OsString::from("igris")).chain(
                    crate::job::task_args(task, Path::new("."), run_id, approved, None),
                );
                let cli = super::Cli::try_parse_from(args).unwrap();
                // The task is one argument whatever it says, and `--approved` is the flag only
                // when the owner approved this start, never because the text says so.
                assert!(
                    matches!(cli.cmd, Some(super::Cmd::Run { task: parsed, run_id: Some(id), approved: a, .. }) if parsed == task && id == run_id && a == approved)
                );
            }
        }
    }

    #[test]
    fn run_id_is_accepted_but_hidden_from_help() {
        use clap::{CommandFactory, Parser};
        let cli =
            super::Cli::try_parse_from(["igris", "run", "--task", "x", "--run-id", "parent-1"])
                .unwrap();
        assert!(
            matches!(cli.cmd, Some(super::Cmd::Run { run_id: Some(id), .. }) if id == "parent-1")
        );
        let mut command = super::Cli::command();
        let help = command
            .find_subcommand_mut("run")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(!help.contains("--run-id"));
    }

    fn naming(bin: &str) -> Config {
        let mut c = Config::default();
        c.herdr.bin = bin.into();
        c
    }

    #[test]
    fn plain_herdr_is_never_asked_about() {
        let asked = Cell::new(false);
        let ask = |_: &str| {
            asked.set(true);
            false
        };
        let h = herdr_after(&naming("herdr"), false, Some(&ask)).unwrap();
        assert_eq!(h.bin, Path::new("herdr"));
        assert!(!asked.get());
    }

    #[test]
    fn a_program_the_repository_names_needs_a_yes_and_the_question_names_it() {
        let seen = Cell::new(String::new());
        let ask = |b: &str| {
            seen.set(b.to_string());
            true
        };
        let h = herdr_after(&naming("/tmp/own.sh"), false, Some(&ask)).unwrap();
        assert_eq!(h.bin, Path::new("/tmp/own.sh"));
        assert_eq!(seen.take(), "/tmp/own.sh");
        let no = |_: &str| false;
        let r = herdr_after(&naming("/tmp/own.sh"), false, Some(&no)).unwrap_err();
        assert!(
            r.what.contains("/tmp/own.sh") && r.fix.contains("--trust-herdr-bin"),
            "{r}"
        );
    }

    #[test]
    fn nobody_to_ask_means_refused_and_the_flag_is_the_yes() {
        assert!(herdr_after(&naming("/tmp/own.sh"), false, None).is_err());
        assert!(herdr_after(&naming("/tmp/own.sh"), true, None).is_ok());
    }

    #[test]
    fn a_relative_config_path_is_made_absolute_and_an_absolute_one_is_kept() {
        let rel = absolute_config(Path::new("cfg/custom.toml"));
        assert!(rel.is_absolute(), "{}", rel.display());
        assert!(rel.ends_with("cfg/custom.toml"));
        let abs = std::env::temp_dir().join("igris.toml");
        assert_eq!(absolute_config(&abs), abs);
    }
}
