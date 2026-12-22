//! Claude Code, driven with `-p --output-format stream-json --verbose`. Each line of its output
//! is one JSON event; [`parse_line`] turns it into `AgentEvent`s.
//!
//! - `system`/`init` → `Started` (session id, Claude Code's version, model, permission mode and
//!   where its key came from).
//! - `assistant` messages: `text` → `Text`, `thinking` → `Thought`, `tool_use` → `ToolUse`.
//! - `result` → `Usage`, then `TurnEnded` (`Failed` with Claude's subtype when `is_error`).
//! - Anything else (tool results, partial `stream_event`s, status, rate-limit notes, event
//!   types newer than this adapter) says nothing. Permission requests don't come through here:
//!   they arrive in the task's mailbox from `igris mcp-approve`.

use igris_contracts::{AgentError, AgentEvent, ToolKind, TurnOutcome};
use serde_json::{Value, json};

/// One line of Claude Code's `stream-json` output. An empty line says nothing; a line that
/// isn't a JSON object with a `type` is a protocol error.
pub fn parse_line(line: &str) -> Result<Vec<AgentEvent>, AgentError> {
    if line.trim().is_empty() {
        return Ok(Vec::new());
    }
    let v: Value = serde_json::from_str(line)
        .map_err(|e| AgentError::Protocol(format!("not JSON from Claude Code: {e}")))?;
    let kind = v["type"]
        .as_str()
        .ok_or_else(|| AgentError::Protocol("a Claude Code event without a type".into()))?;
    let s = |key: &str| v[key].as_str().map(str::to_owned);
    Ok(match (kind, v["subtype"].as_str()) {
        ("system", Some("init")) => vec![AgentEvent::Started {
            session_id: s("session_id"),
            version: s("claude_code_version"),
            capabilities: json!({
                "model": v["model"],
                "permission_mode": v["permissionMode"],
                "api_key_source": v["apiKeySource"],
            }),
        }],
        ("assistant", _) => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(block)
            .collect(),
        ("result", _) => {
            let u = &v["usage"];
            let outcome = if v["is_error"].as_bool() == Some(true) {
                TurnOutcome::Failed {
                    message: s("subtype").unwrap_or_else(|| "error".into()),
                }
            } else {
                TurnOutcome::Completed
            };
            vec![
                AgentEvent::Usage {
                    cost_usd: v["total_cost_usd"].as_f64(),
                    estimate: false,
                    input_tokens: u["input_tokens"].as_u64(),
                    output_tokens: u["output_tokens"].as_u64(),
                },
                AgentEvent::TurnEnded { outcome },
            ]
        }
        _ => Vec::new(),
    })
}

fn block(b: &Value) -> Option<AgentEvent> {
    let text = |key: &str| b[key].as_str().unwrap_or_default().to_owned();
    match b["type"].as_str()? {
        "text" => Some(AgentEvent::Text {
            delta: text("text"),
        }),
        "thinking" => Some(AgentEvent::Thought {
            text: text("thinking"),
        }),
        "tool_use" => {
            let name = text("name");
            let input = &b["input"];
            let field = [
                "command",
                "file_path",
                "notebook_path",
                "pattern",
                "url",
                "query",
            ]
            .iter()
            .find_map(|k| input[*k].as_str());
            Some(AgentEvent::ToolUse {
                kind: tool_kind(&name),
                detail: field.map_or_else(|| input.to_string(), str::to_owned),
                title: name,
            })
        }
        _ => None,
    }
}

/// By Claude Code's built-in tool names; anything else (MCP tools, tools added later) is
/// `Other`.
fn tool_kind(name: &str) -> ToolKind {
    match name {
        "Read" => ToolKind::Read,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ToolKind::Edit,
        "Bash" => ToolKind::Execute,
        "Glob" | "Grep" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Fetch,
        _ => ToolKind::Other,
    }
}
