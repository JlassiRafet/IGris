//! Approval mailbox between the Claude `mcp-approve` shim and the core.
//!
//! Folder `<mailbox>/<task>/`: inside the sandbox only `req/` is writable, `ans/` is read-only.
//! Files are written as `<id>.json.tmp`, fsynced, then renamed to `<id>.json`. The shim denies
//! when `request_bytes` differs from what it wrote; no answer means wait, never allow. The core
//! accepts only ids matching `[A-Za-z0-9-]{1,64}`, only regular files in the task's own folder,
//! and answers each id once.

use serde::{Deserialize, Serialize};

/// Written by the shim, which runs inside the sandbox: untrusted input to the core.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailRequest {
    pub id: String,
    pub tool_name: String,
    pub input: serde_json::Value,
    pub created_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailAnswer {
    pub id: String,
    /// The exact request file the core showed the user.
    pub request_bytes: String,
    pub allow: bool,
    pub message: Option<String>,
}
