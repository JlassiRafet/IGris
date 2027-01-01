//! Core socket: one JSON object per line. The client sends `hello` first; a `proto` mismatch
//! gets `error` and the connection closes.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    AgentEvent, AgentKind, Answer, Card, CheckResult, Criterion, Mode, Overall, Problem, TaskId,
    TaskState,
};

/// 4 since 0.5.0: the `Conflict` card; child tasks (`TaskSummary.parent`).
/// 3 (0.3.0): the `Automation` card, the land card's diff and `TaskSummary.final_commit`.
/// 2 (0.2.0): the `Land` card names both sides of the merge.
pub const PROTO: u32 = 4;

/// On the wire the `id` sits beside the message's own fields: `{"id":1,"type":"hello",...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub msg: ClientMsg,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        proto: u32,
        client: String,
    },
    StartTask {
        repo: PathBuf,
        text: String,
        mode: Mode,
        agent: AgentKind,
        model: Option<String>,
    },
    Subscribe {
        task: Option<TaskId>,
        since_seq: u64,
    },
    Message {
        task: TaskId,
        text: String,
    },
    Answer {
        card: String,
        answer: Answer,
        from: String,
    },
    /// `commit` must match the open land card.
    Land {
        task: TaskId,
        commit: String,
        anyway: bool,
    },
    Drop {
        task: TaskId,
    },
    Stop {
        task: TaskId,
    },
    ListTasks,
    Export {
        task: TaskId,
    },
    CleanupScan,
    CleanupRun {
        items: Vec<PathBuf>,
    },
    Shutdown {
        keep_tasks: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CoreMsg {
    Welcome {
        proto: u32,
        core_version: String,
    },
    Ok {
        id: u64,
    },
    Error {
        id: Option<u64>,
        code: String,
        problem: Problem,
    },
    Task(TaskSummary),
    Event {
        task: TaskId,
        seq: u64,
        at: String,
        event: TaskEvent,
    },
    Card(Card),
    CardClosed {
        card: String,
    },
    Export {
        task: TaskId,
        record: serde_json::Value,
    },
    CleanupList {
        items: Vec<CleanupItem>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupItem {
    pub path: PathBuf,
    pub kind: String,
    pub bytes: u64,
    pub age_days: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum TaskEvent {
    State(TaskState),
    Agent(AgentEvent),
    Criteria(Vec<Criterion>),
    Check { phase: String, result: CheckResult },
    Report(Report),
    Progress { step: u8, of: u8, label: String },
    Note(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskSummary {
    pub id: TaskId,
    /// What the task is about, on one line: the start of its text, or its id. Empty when the
    /// sender doesn't know titles; show the id then.
    #[serde(default)]
    pub title: String,
    pub repo: PathBuf,
    pub mode: Mode,
    pub agent: AgentKind,
    pub state: TaskState,
    pub overall: Option<Overall>,
    pub cost_usd: Option<f64>,
    pub cost_estimate: bool,
    pub elapsed_ms: u64,
    pub needs_you: bool,
    /// The task's commit once it has one; a Ready task without one has nothing to land.
    pub final_commit: Option<String>,
    /// The task whose agent started this one. Its change goes to that agent and never lands by
    /// itself; it ends when its parent does.
    #[serde(default)]
    pub parent: Option<TaskId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub summary: String,
    pub overall: Overall,
    pub checks: Vec<CheckResult>,
    pub criteria: Vec<Criterion>,
    pub flags: Vec<String>,
    pub review: Option<String>,
    pub base_commit: String,
    pub final_commit: Option<String>,
    pub failed_step: Option<String>,
}
