//! The fake agent: replays a JSONL recording, so the core, approvals and reports can be tested
//! without spending tokens. Its `AgentSpec::program` is the recording file.
//!
//! Each line is one step: `{"event": <AgentEvent>}`, `{"write": {"path", "content"}}` (applied
//! beneath `cwd` through `paths::Root`, then reported as a `FileChange`) or `{"sleep_ms": n}`.
//!
//! - Replay starts at the first `Prompt`.
//! - A `Permission` event waits for the matching `Answer`. Allow continues; Deny emits a
//!   `Text` saying so and skips the step after the permission (the action it guarded).
//! - A `Delegate` or `AwaitChild` event waits for its `Reply` and says it as `Text`. The `child` of
//!   an `AwaitChild` can be `1`, `2`, …: the children this replay started, in order.
//! - `Stop` during a turn gives `TurnEnded { Interrupted }`, then `Exited`.
//! - A recording that doesn't end its turn gets `TurnEnded { Completed }`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_contracts::{
    Adapter, AgentCommand, AgentError, AgentEvent, AgentHandle, AgentKind, AgentSpec, Answer,
    Capabilities, Mode, TurnOutcome,
};
use igris_sandbox::paths::Root;
use serde::Deserialize;
use tokio::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Event(AgentEvent),
    Write { path: PathBuf, content: String },
    SleepMs(u64),
}

pub struct Fake {
    caps: Capabilities,
}

pub const READ_ONLY_MODES: &[Mode] = &[Mode::Plan, Mode::Ask, Mode::Review];

impl Default for Fake {
    fn default() -> Self {
        Fake {
            caps: Capabilities {
                read_only_modes: READ_ONLY_MODES.to_vec(),
                approvals: true,
                effort: false,
                resume: false,
                tested_version: None,
                dropped_from_raw: Vec::new(),
            },
        }
    }
}

pub fn load(recording: &Path) -> Result<Vec<Step>, AgentError> {
    let text = std::fs::read_to_string(recording)
        .map_err(|_| AgentError::NotFound(recording.to_owned()))?;
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            serde_json::from_str(l).map_err(|e| {
                AgentError::Protocol(format!("{}:{}: {e}", recording.display(), i + 1))
            })
        })
        .collect()
}

impl Adapter for Fake {
    fn kind(&self) -> AgentKind {
        AgentKind::Fake
    }

    fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// Needs a running tokio runtime.
    fn spawn(
        &self,
        spec: AgentSpec,
        events: Sender<AgentEvent>,
    ) -> Result<AgentHandle, AgentError> {
        let steps = load(&spec.program)?;
        let root = Root::open(&spec.cwd).map_err(|e| AgentError::Spawn(e.to_string()))?;
        let (commands, rx) = mpsc::channel(16);
        let read_only = self.caps.read_only_modes.contains(&spec.mode);
        tokio::spawn(run(steps, root, read_only, rx, events));
        Ok(AgentHandle { commands })
    }
}

/// Why the replay ended early.
enum Halt {
    Stopped,
    Exited(Option<i32>),
    /// The core went away (both channels closed).
    Gone,
    Failed(String),
}

async fn run(
    steps: Vec<Step>,
    root: Root,
    read_only: bool,
    mut rx: Receiver<AgentCommand>,
    tx: Sender<AgentEvent>,
) {
    let exit = match wait_prompt(&mut rx).await {
        None => None,
        Some(()) => match replay(&steps, &root, read_only, &mut rx, &tx).await {
            Ok(()) => idle(&mut rx, &tx).await,
            Err(Halt::Stopped) => {
                let _ = tx
                    .send(AgentEvent::TurnEnded {
                        outcome: TurnOutcome::Interrupted,
                    })
                    .await;
                None
            }
            Err(Halt::Failed(message)) => {
                let _ = tx
                    .send(AgentEvent::TurnEnded {
                        outcome: TurnOutcome::Failed { message },
                    })
                    .await;
                Some(1)
            }
            Err(Halt::Gone) => return,
            Err(Halt::Exited(code)) => code,
        },
    };
    let _ = tx.send(AgentEvent::Exited { code: exit }).await;
}

/// Waits for the first prompt; `None` when stopped or abandoned first.
async fn wait_prompt(rx: &mut Receiver<AgentCommand>) -> Option<()> {
    loop {
        match rx.recv().await? {
            AgentCommand::Prompt(_) => return Some(()),
            AgentCommand::Stop => return None,
            AgentCommand::Answer { .. } | AgentCommand::Reply { .. } => {}
        }
    }
}

async fn replay(
    steps: &[Step],
    root: &Root,
    read_only: bool,
    rx: &mut Receiver<AgentCommand>,
    tx: &Sender<AgentEvent>,
) -> Result<(), Halt> {
    let mut pending = 0;
    let send = |e: AgentEvent| async { tx.send(e).await.map_err(|_| Halt::Gone) };
    let mut ended = false;
    let mut skip_next = false;
    let mut children = Vec::new();
    for step in steps {
        if let Ok(cmd) = rx.try_recv() {
            during_replay(Some(cmd), &mut pending)?;
        }
        if std::mem::take(&mut skip_next) {
            continue;
        }
        match step {
            Step::SleepMs(ms) => {
                let sleep = tokio::time::sleep(Duration::from_millis(*ms));
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        () = &mut sleep => break,
                        cmd = rx.recv() => during_replay(cmd, &mut pending)?,
                    }
                }
            }
            Step::Write { .. } if read_only => {}
            Step::Write { path, content } => {
                let (added, removed) = write(root, path, content).map_err(Halt::Failed)?;
                send(AgentEvent::FileChange {
                    path: path.clone(),
                    added,
                    removed,
                })
                .await?;
            }
            Step::Event(AgentEvent::Permission(req)) => {
                send(AgentEvent::Permission(req.clone())).await?;
                match wait_answer(rx, &req.id, &mut pending).await? {
                    Answer::AllowOnce | Answer::AllowForTask => {}
                    Answer::Deny | Answer::DenyAndCancel => {
                        send(AgentEvent::Text {
                            delta: format!("Permission {} was denied.\n", req.id),
                        })
                        .await?;
                        skip_next = true;
                    }
                }
            }
            Step::Event(AgentEvent::Delegate { request_id, text }) => {
                send(AgentEvent::Delegate {
                    request_id: request_id.clone(),
                    text: text.clone(),
                })
                .await?;
                let (ok, delta) = wait_reply(rx, request_id, &mut pending).await?;
                if ok {
                    children.push(delta.clone());
                }
                send(AgentEvent::Text { delta }).await?;
            }
            Step::Event(AgentEvent::AwaitChild { request_id, child }) => {
                let nth = child.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
                let child = nth.and_then(|n| children.get(n)).unwrap_or(child);
                send(AgentEvent::AwaitChild {
                    request_id: request_id.clone(),
                    child: child.clone(),
                })
                .await?;
                let (_, delta) = wait_reply(rx, request_id, &mut pending).await?;
                send(AgentEvent::Text { delta }).await?;
            }
            Step::Event(AgentEvent::Exited { code }) => return Err(Halt::Exited(*code)),
            Step::Event(e) => {
                ended |= matches!(e, AgentEvent::TurnEnded { .. });
                send(e.clone()).await?;
            }
        }
    }
    if !ended {
        send(AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed,
        })
        .await?;
    }
    // A recorded result can precede the last step. Prompts accepted in that interval
    // get the same immediate demo turn as prompts received while idle.
    for _ in 0..pending {
        send(AgentEvent::TurnEnded {
            outcome: TurnOutcome::Completed,
        })
        .await?;
    }
    Ok(())
}

fn during_replay(cmd: Option<AgentCommand>, pending: &mut usize) -> Result<(), Halt> {
    match cmd {
        Some(AgentCommand::Stop) | None => return Err(Halt::Stopped),
        Some(AgentCommand::Prompt(_)) => *pending += 1,
        Some(AgentCommand::Answer { .. } | AgentCommand::Reply { .. }) => {}
    }
    Ok(())
}

async fn wait_reply(
    rx: &mut Receiver<AgentCommand>,
    id: &str,
    pending: &mut usize,
) -> Result<(bool, String), Halt> {
    loop {
        match rx.recv().await {
            Some(AgentCommand::Reply {
                request_id,
                ok,
                text,
            }) if request_id == id => return Ok((ok, text)),
            cmd => during_replay(cmd, pending)?,
        }
    }
}

async fn wait_answer(
    rx: &mut Receiver<AgentCommand>,
    id: &str,
    pending: &mut usize,
) -> Result<Answer, Halt> {
    loop {
        match rx.recv().await {
            Some(AgentCommand::Answer { request_id, answer }) if request_id == id => {
                return Ok(answer);
            }
            cmd => during_replay(cmd, pending)?,
        }
    }
}

/// After the recording: later prompts end at once; returns the exit code on Stop.
async fn idle(rx: &mut Receiver<AgentCommand>, tx: &Sender<AgentEvent>) -> Option<i32> {
    loop {
        match rx.recv().await {
            Some(AgentCommand::Prompt(_)) => {
                let _ = tx
                    .send(AgentEvent::TurnEnded {
                        outcome: TurnOutcome::Completed,
                    })
                    .await;
            }
            Some(AgentCommand::Answer { .. } | AgentCommand::Reply { .. }) => {}
            Some(AgentCommand::Stop) | None => return Some(0),
        }
    }
}

/// Writes `content` beneath the worktree; returns (lines added, lines removed) as whole-file
/// counts, which is all a fake needs.
fn write(root: &Root, path: &Path, content: &str) -> Result<(u32, u32), String> {
    let fail = |e: std::io::Error| format!("write {}: {e}", path.display());
    let old = match root.read(path) {
        Ok(mut f) => std::io::read_to_string(&mut f).map_err(fail)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(fail(e)),
    };
    if let Some(parent) = path.parent() {
        root.create_dir_all(parent).map_err(fail)?;
    }
    std::io::Write::write_all(&mut root.write(path).map_err(fail)?, content.as_bytes())
        .map_err(fail)?;
    let lines = |s: &str| u32::try_from(s.lines().count()).unwrap_or(u32::MAX);
    Ok((lines(content), lines(&old)))
}
