use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use crate::{Answer, Mode, PermissionRequest, Role, TaskId};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentKind {
    Fake,
    Claude,
    Codex,
    Acp { name: String },
}

/// How to start one agent process. `env` is never serialized.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentSpec {
    pub kind: AgentKind,
    pub program: PathBuf,
    /// Passed as separate arguments, never through a shell.
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub mode: Mode,
    pub role: Role,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub resume: Option<String>,
    /// Usually [`DEFAULT_MAX_TURNS`].
    pub max_turns: u32,
    #[serde(skip)]
    pub env: Secrets,
}

pub const DEFAULT_MAX_TURNS: u32 = 50;

/// Environment variables holding secrets, for the child's env only. Has no `Serialize` impl on
/// purpose, its values are zeroed on drop, and `Debug` prints no names or values.
#[derive(Clone, Default, PartialEq)]
pub struct Secrets(pub Vec<(String, Zeroizing<String>)>);

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secrets(<redacted>)")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Started {
        session_id: Option<String>,
        version: Option<String>,
        capabilities: serde_json::Value,
    },
    Text {
        delta: String,
    },
    Thought {
        text: String,
    },
    ToolUse {
        kind: ToolKind,
        title: String,
        detail: String,
    },
    FileChange {
        path: PathBuf,
        added: u32,
        removed: u32,
    },
    Usage {
        cost_usd: Option<f64>,
        estimate: bool,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
    },
    Permission(PermissionRequest),
    /// The agent hands a part of its task to a new child task; answered by a `Reply` with the
    /// child's id.
    Delegate {
        request_id: String,
        text: String,
    },
    /// The agent waits for a child task of its own; answered by a `Reply` once it is done.
    AwaitChild {
        request_id: String,
        child: TaskId,
    },
    TurnEnded {
        outcome: TurnOutcome,
    },
    Exited {
        code: Option<i32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Interrupted,
    Failed { message: String },
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("agent program not found: {}", .0.display())]
    NotFound(PathBuf),
    #[error("could not start the agent: {0}")]
    Spawn(String),
    #[error("agent protocol error: {0}")]
    Protocol(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Fetch,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentCommand {
    Prompt(String),
    Answer {
        request_id: String,
        answer: Answer,
    },
    /// The answer to a `Delegate` or `AwaitChild`; not `ok` when it couldn't be done.
    Reply {
        request_id: String,
        ok: bool,
        text: String,
    },
    Stop,
}

pub struct AgentHandle {
    pub commands: mpsc::Sender<AgentCommand>,
}

pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    /// From IGris's own testing of the agent, not from what the agent claims.
    fn capabilities(&self) -> &Capabilities;
    fn spawn(
        &self,
        spec: AgentSpec,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<AgentHandle, AgentError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub read_only_modes: Vec<Mode>,
    pub approvals: bool,
    pub effort: bool,
    pub resume: bool,
    pub tested_version: Option<String>,
    /// Fields of the agent's permission request left out of `PermissionRequest::raw` (D108):
    /// only ids, timestamps or display text that can't change what the operation does.
    #[serde(default)]
    pub dropped_from_raw: Vec<String>,
}
