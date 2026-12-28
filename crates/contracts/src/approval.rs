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
        /// What the card shows. Display only: binding, stale checks and `Land` use the full
        /// ids above, never these.
        view: Box<LandView>,
    },
    /// The separate approval automation changes need before they land (D112). Bound to the
    /// exact task commit and file list: a different commit or list needs a new card. Approving
    /// it lands nothing; `Land` is still its own answer.
    Automation {
        task_commit: String,
        /// The target's commit.
        base_commit: String,
        /// The flagged paths, in the land card's order.
        files: Vec<String>,
        /// What lands in them: `git diff <base_commit> <merge> -- <files>`, cut to `DIFF_MAX`
        /// bytes.
        diff: String,
    },
    /// In place of a land card: the task and the branch it would land on changed the same
    /// things. It takes no answer; a reply to the task has its agent resolve them.
    Conflict {
        target_branch: String,
        files: Vec<String>,
    },
}

/// The most diff text a card carries; a longer one is cut and says where to see it whole.
pub const DIFF_MAX: usize = 512 * 1024;

/// The land card's display: the three commits and the size of the change the land makes to
/// the target (`target_commit..commit`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LandView {
    pub merge: CommitView,
    pub task: CommitView,
    pub target: CommitView,
    pub stat: DiffStat,
    /// `git diff <target> <merge>`, cut to `DIFF_MAX` bytes. Absent in cards stored by 0.2.
    #[serde(default)]
    pub diff: String,
}

/// One commit as git records it. Every text field comes from the repo, so clients print it
/// through a sanitizer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CommitView {
    /// git's own unique abbreviation (`git rev-parse --short`); display only.
    pub short: String,
    pub subject: String,
    /// `Name <email>` as recorded: metadata, not proof of who did the work.
    pub author: String,
    pub author_date: String,
    pub committer: String,
    pub committer_date: String,
    /// Full ids.
    pub parents: Vec<String>,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStat {
    pub files: u32,
    pub insertions: u64,
    pub deletions: u64,
    pub binary: u32,
    pub renamed: u32,
    pub deleted: u32,
    pub mode_changed: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub task: TaskId,
    pub kind: CardKind,
}
