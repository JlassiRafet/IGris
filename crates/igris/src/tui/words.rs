//! Shared plain-language names for the parts of setup.
pub const WORKSPACE: &str = "Workspace: Herdr runs each AI coding agent in its own terminal pane.";
pub const ASSISTANT: &str =
    "Assistant: A chat assistant sends remote requests, or choose Terminal only.";
pub const BUILDER: &str = "Builder: An AI coding tool writes the code.";
pub const REVIEWER: &str =
    "Reviewer: An AI coding tool reads the changes; it can be the builder in a new session.";
pub const DECISION: &str = "Decision: Built-in Rules, Laya (a small model on your machine), or hosted Jev judge risk; Jev sends the task text off your machine.";
pub const CHECKS: &str = "Checks: The command that proves a task is done; IGris proposes one from your repository files.";
pub const ROLES: [&str; 6] = [WORKSPACE, ASSISTANT, DECISION, BUILDER, REVIEWER, CHECKS];

// Reasons shown above setup questions; the role descriptions above remain shared with help.
pub const WHY_WORKSPACE: &str = "Separate panes let you watch each tool and step in.";
pub const WHY_ASSISTANT: &str =
    "A chat assistant lets you send tasks from a chat app; Terminal needs nothing else.";
pub const WHY_BUILDER: &str =
    "The builder works on a separate branch; your own branch changes only when you merge.";
pub const WHY_REVIEWER: &str =
    "A second tool reads the builder's changes, even if it is the same tool in a new session.";
pub const WHY_DECISION: &str =
    "This decides whether a task needs your approval; Jev sends the task text off your machine.";
pub const WHY_CHECKS: &str =
    "Your check command, not the agent's say-so, helps decide when a task is done.";
