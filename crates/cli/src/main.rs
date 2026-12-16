mod client;
mod out;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use igris_contracts::{AgentKind, ClientMsg, CoreMsg, Mode, Problem, TaskEvent, TaskState};

use crate::client::{Client, connect, gone};
use crate::out::{Steps, Word, finish, problem, problem_of};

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
    /// Run one task up to Ready (temporary until the TUI)
    Run {
        /// What the agent should do
        task: String,
        #[arg(long, value_enum, default_value = "fake")]
        agent: Agent,
        /// The git repository to work in
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Print a task's full record as JSON (temporary until the TUI)
    Export { task: String },
    /// Run the background core
    #[command(hide = true)]
    Core,
}

#[derive(Clone, Copy, ValueEnum)]
enum Agent {
    /// Replays a recording; spends no tokens
    Fake,
}

fn main() -> ExitCode {
    match Cli::parse().command {
        Some(Command::Version) => {
            println!("igris {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some(Command::Core) => match igris_core::main_entry() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("igris core: {e}");
                ExitCode::FAILURE
            }
        },
        Some(Command::Run { task, agent, repo }) => block_on(run(task, agent, repo)),
        Some(Command::Export { task }) => block_on(export(task)),
        // shortcut: no TUI yet, so bare `igris` prints help; the TUI replaces this later.
        None => {
            Cli::command().print_help().expect("write help to stdout");
            ExitCode::SUCCESS
        }
    }
}

fn block_on(f: impl Future<Output = ExitCode>) -> ExitCode {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(f),
        Err(e) => {
            problem(&problem_of(
                "IGris couldn't start.",
                e.to_string(),
                "Check free memory and file descriptors.",
            ));
            finish(Word::Failed)
        }
    }
}

async fn export(task: String) -> ExitCode {
    let res = async {
        let mut c = connect().await?;
        c.call(ClientMsg::Export { task }).await
    }
    .await;
    match res.as_deref() {
        Ok([CoreMsg::Export { record, .. }]) => {
            println!(
                "{}",
                serde_json::to_string_pretty(record).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Ok(_) => fail(&gone("the core sent an unexpected reply".into())),
        Err(p) => fail(p),
    }
}

fn fail(p: &Problem) -> ExitCode {
    problem(p);
    ExitCode::FAILURE
}

/// Steps shown while a task runs, by state.
fn step(s: TaskState) -> Option<(u8, &'static str)> {
    match s {
        TaskState::Queued => Some((1, "Waiting for a free agent slot")),
        TaskState::Preparing => Some((2, "Making the worktree")),
        TaskState::Running => Some((3, "Agent working")),
        TaskState::NeedsYou => Some((
            3,
            "Agent waiting for an answer (answering arrives with the TUI)",
        )),
        _ => None,
    }
}

async fn run(text: String, agent: Agent, repo: PathBuf) -> ExitCode {
    let agent = match agent {
        Agent::Fake => AgentKind::Fake,
    };
    // The core runs elsewhere, so it gets an absolute path.
    let repo = std::path::absolute(&repo).unwrap_or(repo);
    let mut c = match connect().await {
        Ok(c) => c,
        Err(p) => return failed(&p),
    };
    let start = ClientMsg::StartTask {
        repo,
        text,
        mode: Mode::Build,
        agent,
        model: None,
    };
    let id = match c.call(start).await.as_deref() {
        Ok([CoreMsg::Task(s)]) => s.id.clone(),
        Ok(_) => return failed(&gone("the core sent an unexpected reply".into())),
        Err(p) => return failed(p),
    };
    println!("Task {id} started.");
    if let Err(p) = c
        .call(ClientMsg::Subscribe {
            task: Some(id.clone()),
            since_seq: 0,
        })
        .await
    {
        return failed(&p);
    }
    let mut steps = Steps::new(3);
    let mut shown = None;
    let mut last_note = None;
    loop {
        let msg = tokio::select! {
            m = c.recv() => m,
            _ = tokio::signal::ctrl_c() => {
                steps.cut();
                let _ = c.send(ClientMsg::Stop { task: id.clone() }).await;
                println!("Stopping task {id}.");
                return finish(Word::Interrupted);
            }
        };
        let event = match msg {
            Ok(Some(CoreMsg::Event { event, .. })) => event,
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => {
                steps.cut();
                problem(&problem_of(
                    "The IGris core stopped while the task was running.",
                    "It crashed or was killed; the task is marked interrupted.",
                    format!("Run the task again; `igris export {id}` shows what it did."),
                ));
                return finish(Word::Interrupted);
            }
        };
        match event {
            TaskEvent::Note(n) => last_note = Some(n),
            TaskEvent::State(s) => {
                if let Some((n, label)) = step(s) {
                    if shown != Some(n) {
                        steps.start(n, label);
                        shown = Some(n);
                    }
                    continue;
                }
                steps.end();
                return match s {
                    TaskState::Ready => ready(&mut c, &id, last_note).await,
                    TaskState::Failed => failed(&problem_of(
                        format!("Task {id} failed."),
                        last_note.unwrap_or_else(|| "The core didn't say why.".into()),
                        format!("`igris export {id}` shows every step."),
                    )),
                    _ => {
                        println!("Task {id} ended: {s:?}.");
                        finish(Word::Interrupted)
                    }
                };
            }
            _ => {}
        }
    }
}

fn failed(p: &Problem) -> ExitCode {
    problem(p);
    finish(Word::Failed)
}

async fn ready(c: &mut Client, id: &str, note: Option<String>) -> ExitCode {
    // The subscription keeps streaming, so the export sits among other messages.
    let got = c
        .call(ClientMsg::Export {
            task: id.to_owned(),
        })
        .await
        .unwrap_or_default();
    let record = got
        .into_iter()
        .find_map(|m| {
            if let CoreMsg::Export { record, .. } = m {
                Some(record)
            } else {
                None
            }
        })
        .unwrap_or_default();
    let branch = record["branch"].as_str().unwrap_or("?");
    match record["final_commit"].as_str() {
        Some(commit) => println!("Ready: branch {branch} at {commit}."),
        None => println!(
            "Ready: branch {branch}; {}",
            note.unwrap_or_else(|| "no commit.".into())
        ),
    }
    println!("Nothing was merged; landing arrives in a later version.");
    finish(Word::Worked)
}
