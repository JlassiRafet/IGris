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
