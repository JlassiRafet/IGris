//! Process groups, stopping and time limits for every child IGris starts, and `paths`, the
//! only way IGris writes or deletes files; `srt` runs a child inside the per-task sandbox.

pub mod paths;
pub mod probe;
pub mod process;
pub mod srt;
