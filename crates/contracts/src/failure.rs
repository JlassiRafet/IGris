use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StopReason {
    TimeLimit,
    Cancelled { by: String },
    Crashed { detail: String },
    AgentExited { code: Option<i32> },
}

/// What went wrong, why, and what the user can do about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub what: String,
    pub why: String,
    pub fix: String,
}
