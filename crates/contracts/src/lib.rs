//! Shared types for every boundary in IGris: between crates, over the core socket and through
//! the approval mailbox. Types only, no logic. Changing a type here changes a wire format.

mod agent;
mod approval;
mod check;
mod decision;
mod failure;
mod mailbox;
mod protocol;
mod task;
mod workspace;

pub use agent::*;
pub use approval::*;
pub use check::*;
pub use decision::*;
pub use failure::*;
pub use mailbox::*;
pub use protocol::*;
pub use task::*;
pub use workspace::*;
