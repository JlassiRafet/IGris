use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{Overall, TaskId, ToolKind};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    pub kind: ToolKind,
    pub command: Option<String>,
    pub paths: Vec<PathBuf>,
    pub cwd: PathBuf,
    pub network_hosts: Vec<String>,
    pub raw: serde_json::Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    AllowOnce,
    AllowForTask,
    Deny,
    DenyAndCancel,
}

/// Exact match key: (kind, command or paths, cwd). A different argument or folder asks again.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalKey(pub String);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CardKind {
    Criteria,
    FirstRepo,
    Uncommitted,
    Risk,
    CommitConfig,
    Permission(PermissionRequest),
    /// Bound to both sides of the merge. `commit` is the merge commit IGris built from
    /// `target_commit` (first parent) and `task_commit`; `Land` must name it. If the task
    /// branch or the target branch moves, the card is replaced.
    Land {
        commit: String,
        task_branch: String,
        task_commit: String,
        target_branch: String,
        target_commit: String,
        overall: Overall,
        flags: Vec<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub task: TaskId,
    pub kind: CardKind,
}
