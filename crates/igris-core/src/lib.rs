//! IGRIS core. Modules are added task by task (see docs/plans/2026-11-17-m1-orchestrator.md).
pub mod approval;
pub mod config;
pub mod decide;
pub mod digest;
pub mod events;
pub mod git;
pub mod herdr;
pub mod jev;
pub mod judge;
pub mod laya;
pub mod orchestrate;
pub mod platform;
pub mod private;
pub mod proc;
pub mod secret;
pub mod store;
#[doc(hidden)]
pub mod testdir;
pub mod trust;
