mod client;
mod out;

use std::collections::VecDeque;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use igris_contracts::{
    AgentKind, Answer, Card, CardKind, ClientMsg, CommitView, CoreMsg, DiffStat, LandView, Mode,
    PermissionRequest, Problem, TaskEvent, TaskState, ToolKind,
};
use igris_core::text::{clean, clean_clip};
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};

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
    /// Run one task, answer its cards, then land, keep or drop it (temporary until the TUI)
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
            Ok(_) => {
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
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    // Messages that arrived while waiting for a reply; handled before reading more.
    let mut pending = VecDeque::new();
    let mut steps = Steps::new(3);
    let mut shown = None;
    let mut last_note = None;
    let mut land = None;
    loop {
        let msg = match pending.pop_front() {
            Some(m) => m,
            None => {
                let m = tokio::select! {
                    m = c.recv() => m,
                    _ = tokio::signal::ctrl_c() => {
                        steps.cut();
                        return stop(&mut c, &id, "").await;
                    }
                };
                match m {
                    Ok(Some(m)) => m,
                    Ok(None) | Err(_) => {
                        steps.cut();
                        problem(&problem_of(
                            "The IGris core stopped while the task was running.",
                            "It crashed or was killed; the task is marked interrupted.",
                            format!("Run the task again; `igris export {id}` shows what it did."),
                        ));
                        return finish(Word::Interrupted);
                    }
                }
            }
        };
        let event = match msg {
            CoreMsg::Card(card) if card.task == id => {
                match &card.kind {
                    CardKind::Permission(req) => {
                        steps.cut();
                        shown = None;
                        if let Some(code) =
                            permission(&mut c, &id, &card, req, &mut input, &mut pending).await
                        {
                            return code;
                        }
                    }
                    CardKind::Land { .. } => land = Some(card),
                    _ => {}
                }
                continue;
            }
            CoreMsg::Event { event, .. } => event,
            _ => continue,
        };
        match event {
            TaskEvent::Note(n) => {
                if n.starts_with(igris_core::REMEMBERED) {
                    steps.cut();
                    shown = None;
                    println!(
                        "Allowed again without asking: you answered \"task\" to this exact request earlier in this task."
                    );
                }
                last_note = Some(n);
            }
            TaskEvent::State(TaskState::NeedsYou) => {}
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
                    TaskState::Ready => {
                        ready(&mut c, &id, land, last_note, &mut input, &mut pending).await
                    }
                    TaskState::Failed => failed(&problem_of(
                        format!("Task {id} failed."),
                        last_note.map_or_else(|| "The core didn't say why.".into(), |n| clean(&n)),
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

/// Asks the core to stop the task and ends the run as interrupted.
async fn stop(c: &mut Client, id: &str, why: &str) -> ExitCode {
    let _ = c
        .send(ClientMsg::Stop {
            task: id.to_owned(),
        })
        .await;
    println!("{why}Stopping task {id}.");
    finish(Word::Interrupted)
}

enum Asked {
    Word(&'static str),
    /// stdin closed: no answer will ever come.
    Closed,
    CtrlC,
}

/// Reads one of `words` as a whole line. An empty line or another word asks again: there is
/// no default, so a stray Enter or a closed pipe never answers.
async fn ask(input: &mut Lines<BufReader<Stdin>>, words: &[&'static str]) -> Asked {
    let piped = !std::io::stdin().is_terminal();
    loop {
        print!("Type {}, then Enter: ", words.join(", "));
        let _ = std::io::stdout().flush();
        let line = tokio::select! {
            l = input.next_line() => l,
            _ = tokio::signal::ctrl_c() => {
                println!();
                return Asked::CtrlC;
            }
        };
        if piped {
            println!();
        }
        let Ok(Some(line)) = line else {
            return Asked::Closed;
        };
        let w = line.trim();
        if let Some(word) = words.iter().find(|x| **x == w) {
            return Asked::Word(word);
        }
        if w.is_empty() {
            println!("Nothing was typed, and there is no default.");
        } else {
            println!("\"{}\" isn't one of the answers.", clean(w));
        }
    }
}

fn what(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read files",
        ToolKind::Edit => "edit files",
        ToolKind::Delete => "delete files",
        ToolKind::Move => "move files",
        ToolKind::Search => "search",
        ToolKind::Execute => "run a command",
        ToolKind::Fetch => "fetch from the network",
        ToolKind::Other => "do something",
    }
}

/// Shows a permission card whole and sends the typed answer. `Some` ends the run.
async fn permission(
    c: &mut Client,
    id: &str,
    card: &Card,
    req: &PermissionRequest,
    input: &mut Lines<BufReader<Stdin>>,
    pending: &mut VecDeque<CoreMsg>,
) -> Option<ExitCode> {
    println!("Task {id} wants to {}:", what(req.kind));
    if let Some(cmd) = &req.command {
        println!("  command  {}", clean(cmd));
    }
    for p in &req.paths {
        println!("  path     {}", clean(&p.to_string_lossy()));
    }
    println!("  in       {}", clean(&req.cwd.to_string_lossy()));
    for h in &req.network_hosts {
        println!("  network  {}", clean(h));
    }
    if !(req.raw.is_null() || req.raw.as_object().is_some_and(|o| o.is_empty())) {
        println!("  details  {}", clean(&req.raw.to_string()));
    }
    println!(
        "  once = allow this time · task = allow this exact request for the rest of this task\n  \
         deny = refuse it · cancel = refuse it and stop the task"
    );
    let answer = match ask(input, &["once", "task", "deny", "cancel"]).await {
        Asked::Word("once") => Answer::AllowOnce,
        Asked::Word("task") => Answer::AllowForTask,
        Asked::Word("deny") => Answer::Deny,
        Asked::Word(_) => Answer::DenyAndCancel,
        Asked::Closed => {
            return Some(
                stop(
                    c,
                    id,
                    "No answer: input is closed, and the card stays unanswered. ",
                )
                .await,
            );
        }
        Asked::CtrlC => return Some(stop(c, id, "").await),
    };
    let msg = ClientMsg::Answer {
        card: card.id.clone(),
        answer,
        from: "cli".into(),
    };
    if let Err(p) = c.call_into(msg, pending).await {
        return Some(failed(&p));
    }
    let said = match answer {
        Answer::AllowOnce => "allowed once",
        Answer::AllowForTask => "allowed for this task",
        Answer::Deny => "denied",
        Answer::DenyAndCancel => "denied; the task stops",
    };
    println!("Answered: {said}.");
    None
}

/// At Ready: shows the land card and lands, keeps or drops the task.
async fn ready(
    c: &mut Client,
    id: &str,
    land: Option<Card>,
    note: Option<String>,
    input: &mut Lines<BufReader<Stdin>>,
    pending: &mut VecDeque<CoreMsg>,
) -> ExitCode {
    let Some(mut card) = land else {
        return ready_without_card(c, id, note).await;
    };
    loop {
        let CardKind::Land {
            commit,
            task_branch,
            task_commit,
            target_branch,
            target_commit,
            flags,
            view,
            ..
        } = &card.kind
        else {
            unreachable!("only land cards are kept");
        };
        let (target, branch) = (clean(target_branch), clean(task_branch));
        let (merge, task_short) = (&view.merge.short, &view.task.short);
        println!("Ready: branch {branch} at {task_short}.");
        println!("Land card for task {id}:");
        entry("Proposed merge, not landed yet", &view.merge);
        entry(&format!("Task commit, branch {branch}"), &view.task);
        entry(
            &format!("Target commit, branch {target} (current)"),
            &view.target,
        );
        println!("  Changes: {}", size(&view.stat));
        for f in flags {
            println!("  Flag: {}", clean(f));
        }
        println!(
            "  See exactly what lands in {target}: git diff {} {merge}",
            view.target.short
        );
        println!(
            "  land = move {target} to the proposed merge · keep = decide later · drop = drop the task"
        );
        println!("  details = authors, committers, dates, parents and full messages");
        let word = loop {
            match ask(input, &["land", "keep", "drop", "details"]).await {
                Asked::Word("details") => {
                    details(view, [commit, task_commit, target_commit], &branch, &target)
                }
                Asked::Word(w) => break w,
                Asked::Closed => {
                    println!("No answer: input is closed. Task {id} stays Ready; nothing landed.");
                    return finish(Word::Worked);
                }
                Asked::CtrlC => {
                    println!("Task {id} stays Ready; nothing landed.");
                    return finish(Word::Interrupted);
                }
            }
        };
        let task = id.to_owned();
        let res: Result<(), (String, Problem)> = match word {
            "keep" => {
                println!("Kept: task {id} stays Ready on branch {branch} at {task_short}.");
                return finish(Word::Worked);
            }
            "drop" => c.call_coded(ClientMsg::Drop { task }, pending).await,
            _ => {
                let msg = ClientMsg::Land {
                    task,
                    commit: commit.clone(),
                    anyway: false,
                };
                c.call_coded(msg, pending).await
            }
        };
        match (word, res) {
            ("drop", Ok(())) => {
                println!("Dropped task {id}; branch {branch} stays.");
                return finish(Word::Worked);
            }
            (_, Ok(())) => {
                println!("Landed: {target} is now at {merge}.");
                return finish(Word::Worked);
            }
            (_, Err((code, p))) => {
                problem(&clean_problem(&p));
                // A stale land replaces the card. The new card comes on the subscription and
                // can arrive after the refusal, so wait for it rather than show the old one.
                if let Some(newer) = newer_card(c, id, &card.id, code == "stale", pending).await {
                    card = newer;
                }
            }
        }
    }
}

/// Subjects longer than this are cut on the card; the details view has them whole.
const SUBJECT_MAX: usize = 64;

/// One commit on the land card: its label, then git's short id and the subject.
fn entry(label: &str, c: &CommitView) {
    println!("  {label}");
    println!("    {}  {}", c.short, clean_clip(&c.subject, SUBJECT_MAX));
}

/// "3 files changed, 10 insertions(+), 2 deletions(-); also 1 binary file, 1 renamed".
fn size(s: &DiffStat) -> String {
    let n = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut line = [
        n(s.files.into(), "file changed", "files changed"),
        n(s.insertions, "insertion(+)", "insertions(+)"),
        n(s.deletions, "deletion(-)", "deletions(-)"),
    ]
    .join(", ");
    let other: Vec<String> = [
        (s.binary, "binary file", "binary files"),
        (s.renamed, "renamed", "renamed"),
        (s.deleted, "deleted", "deleted"),
        (s.mode_changed, "mode change", "mode changes"),
    ]
    .into_iter()
    .filter(|(count, ..)| *count > 0)
    .map(|(count, one, many)| n(count.into(), one, many))
    .collect();
    if !other.is_empty() {
        line += &format!("; also {}", other.join(", "));
    }
    line
}

/// Everything git recorded about the three commits, with full ids. Answers nothing.
fn details(view: &LandView, ids: [&String; 3], branch: &str, target: &str) {
    println!(
        "Details. Author and committer are what git recorded; they don't prove who did the work."
    );
    let labels = [
        "Proposed merge, not landed yet".to_owned(),
        format!("Task commit, branch {branch}"),
        format!("Target commit, branch {target} (current)"),
    ];
    for ((label, id), c) in labels
        .iter()
        .zip(ids)
        .zip([&view.merge, &view.task, &view.target])
    {
        let parents = if c.parents.is_empty() {
            "(none)".to_owned()
        } else {
            clean(&c.parents.join(" "))
        };
        println!("  {label}");
        println!("    commit     {}", clean(id));
        println!("    parents    {parents}");
        println!(
            "    author     {}, {}",
            clean(&c.author),
            clean(&c.author_date)
        );
        println!(
            "    committer  {}, {}",
            clean(&c.committer),
            clean(&c.committer_date)
        );
        println!("    message");
        for l in c.message.lines() {
            match l {
                "" => println!(),
                l => println!("      {}", clean(l)),
            }
        }
    }
}

/// A land card for `task` other than `current`: from `pending`, or, when `wait`, the next one
/// the core sends within a few seconds.
async fn newer_card(
    c: &mut Client,
    task: &str,
    current: &str,
    wait: bool,
    pending: &mut VecDeque<CoreMsg>,
) -> Option<Card> {
    let newer = |m: &CoreMsg| match m {
        CoreMsg::Card(k)
            if k.task == task && k.id != current && matches!(k.kind, CardKind::Land { .. }) =>
        {
            Some(k.clone())
        }
        _ => None,
    };
    if let Some(k) = pending.iter().rev().find_map(newer) {
        return Some(k);
    }
    if !wait {
        return None;
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while let Ok(Ok(Some(m))) = tokio::time::timeout_at(deadline, c.recv()).await {
        if let Some(k) = newer(&m) {
            return Some(k);
        }
        pending.push_back(m);
    }
    None
}

/// Cleans each line on its own, so a multi-line reason (git's own message) prints as lines
/// rather than `\u{a}` escapes.
fn clean_problem(p: &Problem) -> Problem {
    let lines = |s: &str| {
        s.lines()
            .map(|l| clean(l.trim()))
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n       ")
    };
    problem_of(lines(&p.what), lines(&p.why), lines(&p.fix))
}

async fn ready_without_card(c: &mut Client, id: &str, note: Option<String>) -> ExitCode {
    let mut got = VecDeque::new();
    let _ = c
        .call_into(
            ClientMsg::Export {
                task: id.to_owned(),
            },
            &mut got,
        )
        .await;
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
        Some(_) => println!("Ready: branch {branch} has the task's commit (git log -1 {branch})."),
        None => println!("Ready: branch {branch}; no commit."),
    }
    let why = note.map_or_else(|| "nothing to land.".into(), |n| clean(&n));
    let why = why.strip_prefix("No land card yet: ").unwrap_or(&why);
    println!("No land card: {why}");
    finish(Word::Worked)
}
