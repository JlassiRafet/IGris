mod approve;
mod client;
mod doctor;
mod out;

use std::io::IsTerminal;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use igris_contracts::Problem;

use crate::client::connect;
use crate::out::{problem, problem_of};

/// Local-first command center that runs, watches and reviews coding agents.
#[derive(Parser)]
#[command(name = "igris", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Print the version
    Version,
    /// Check what IGris needs to run agents; offers to install the pinned srt
    Doctor,
    /// Run the background core
    #[command(hide = true)]
    Core,
    /// Attack the given canaries from inside a sandbox and check what must still work
    #[command(hide = true, name = "sandbox-probe")]
    SandboxProbe { canaries: Vec<std::path::PathBuf> },
    /// Answer Claude's permission prompts through a task's mailbox (an MCP stdio server)
    #[command(hide = true)]
    McpApprove {
        /// The task's mailbox folder, holding req/ and ans/
        #[arg(long)]
        mailbox: std::path::PathBuf,
        /// Also offer the tools that start child tasks and wait for them
        #[arg(long)]
        delegate: bool,
    },
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Some(Command::Version) => {
            println!("igris {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(Command::Doctor) => doctor::main(),
        Some(Command::Core) => match igris_core::main_entry() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("igris core: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Command::SandboxProbe { canaries }) => {
            print!(
                "{}{}",
                igris_sandbox::probe::attack(&canaries),
                igris_sandbox::probe::controls()
            );
            ExitCode::SUCCESS
        }
        Some(Command::McpApprove { mailbox, delegate }) => approve::main(&mailbox, delegate),
        None => tui(),
    }
}

/// Bare `igris`: starts the core if needed, then opens the screens. Quitting them leaves the
/// core and its tasks running.
fn tui() -> ExitCode {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        return fail(&problem_of(
            "IGris's screen needs a terminal.",
            "Standard input or output isn't a terminal.",
            "Run `igris` in a terminal; `igris --help` lists the commands that work without one.",
        ));
    }
    // Before the screen opens, so a problem starting the core prints on the normal screen.
    let mut started = false;
    let code = block_on(async {
        match connect().await {
            Ok(()) => {
                started = true;
                ExitCode::SUCCESS
            }
            Err(p) => fail(&p),
        }
    });
    if !started {
        return code;
    }
    match igris_tui::run(env!("CARGO_PKG_VERSION")) {
        Ok(igris_tui::Exit::Quit) => ExitCode::SUCCESS,
        Ok(igris_tui::Exit::Signal(n)) => ExitCode::from(128 + n),
        Ok(igris_tui::Exit::InputLost) => fail(&problem_of(
            "IGris's screen lost its terminal.",
            "Reading the terminal failed.",
            "Run `igris` again; tasks keep running in the core.",
        )),
        Err(e) => fail(&problem_of(
            "IGris's screen couldn't start.",
            e.to_string(),
            "Check that TERM names your terminal, then run `igris` again.",
        )),
    }
}

fn block_on(f: impl Future<Output = ExitCode>) -> ExitCode {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => {
            let code = rt.block_on(f);
            // A stdin read can't be cancelled (tokio docs); don't wait for one at exit.
            rt.shutdown_background();
            code
        }
        Err(e) => fail(&problem_of(
            "IGris couldn't start.",
            e.to_string(),
            "Check free memory and file descriptors.",
        )),
    }
}

fn fail(p: &Problem) -> ExitCode {
    problem(p);
    ExitCode::FAILURE
}
