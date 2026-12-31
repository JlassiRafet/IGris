//! Mailbox between the Claude `mcp-approve` shim and the core: permission requests, and an
//! agent's requests about child tasks.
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
    #[serde(default, skip_serializing_if = "MailAsk::is_permission")]
    pub ask: MailAsk,
    pub tool_name: String,
    pub input: serde_json::Value,
    pub created_at: String,
}

/// What a request asks for. Only a permission ever reaches the user as a card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailAsk {
    #[default]
    Permission,
    /// Start a child task: `input.task` is its text. The answer's message is the child's id.
    Delegate,
    /// Wait for the child task `input.child`. The answer's message is what came of it.
    ChildResult,
}

impl MailAsk {
    fn is_permission(&self) -> bool {
        *self == MailAsk::Permission
    }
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
