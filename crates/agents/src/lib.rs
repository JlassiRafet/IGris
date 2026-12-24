//! Agent adapters. Each turns one agent's own protocol into `AgentEvent`s and takes
//! `AgentCommand`s; the rest of IGris doesn't care which agent runs.

pub mod claude;
pub mod fake;
