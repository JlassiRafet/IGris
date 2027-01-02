//! Codex, driven with `codex exec --json`: one process per turn, and `codex exec resume` for the
//! next one. Each line of its output is one JSON event (`codex-rs/exec/src/exec_events.rs`);
//! [`parse_line`] turns it into `AgentEvent`s.
//!
//! - `thread.started` → `Started` (the conversation's id).
//! - `item.completed`: `agent_message` → `Text`, `reasoning` → `Thought`.
//! - `item.started`: `command_execution`, `file_change`, `mcp_tool_call`, `collab_tool_call`
//!   (its sub-agents) → `ToolUse`.
//! - `turn.completed` → `Usage`, `TurnEnded`; `turn.failed` → `TurnEnded` (`Failed`).
//! - Anything else (warnings, retries, plans, types newer than this adapter) says nothing.
//!   Codex can't ask for a permission this way: the task's sandbox is what limits it.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use igris_contracts::{AgentError, AgentEvent, ToolKind, TurnOutcome};
use serde_json::Value;

/// The Codex version IGris's own runs were recorded and tested with.
pub const TESTED_VERSION: &str = "0.175.0";

/// The host Codex needs with a ChatGPT sign-in.
pub const HOSTS: &[&str] = &["chatgpt.com"];

/// The task's config folder in its home, Codex's `CODEX_HOME`.
pub const CONFIG: &str = ".codex";

/// The sign-in's file name in a config folder.
pub const LOGIN: &str = "auth.json";

/// What of its config folder a reply keeps: Codex's conversations.
pub const SESSIONS: &str = "sessions";

/// One line of `codex exec --json`. An empty line says nothing; a line that isn't a JSON object
/// with a `type` is a protocol error.
pub fn parse_line(line: &str) -> Result<Vec<AgentEvent>, AgentError> {
    if line.trim().is_empty() {
        return Ok(Vec::new());
    }
    let v: Value = serde_json::from_str(line)
        .map_err(|e| AgentError::Protocol(format!("not JSON from Codex: {e}")))?;
    let kind = v["type"]
        .as_str()
        .ok_or_else(|| AgentError::Protocol("a Codex event without a type".into()))?;
    let item = &v["item"];
    let s = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let tool = |kind, title: String, detail: String| AgentEvent::ToolUse {
        kind,
        title,
        detail,
    };
    Ok(match (kind, item["type"].as_str()) {
        ("thread.started", _) => vec![AgentEvent::Started {
            session_id: v["thread_id"].as_str().map(str::to_owned),
            version: None,
            capabilities: Value::Null,
        }],
        // A whole message each time: the line it ends keeps the next one apart in the log.
        ("item.completed", Some("agent_message")) => vec![AgentEvent::Text {
            delta: s(&item["text"]) + "\n",
        }],
        ("item.completed", Some("reasoning")) => vec![AgentEvent::Thought {
            text: s(&item["text"]),
        }],
        ("item.started", Some("command_execution")) => vec![tool(
            ToolKind::Execute,
            "command".into(),
            s(&item["command"]),
        )],
        ("item.started", Some("file_change")) => item["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| tool(ToolKind::Edit, s(&c["kind"]), s(&c["path"])))
            .collect(),
        ("item.started", Some("mcp_tool_call")) => {
            vec![tool(ToolKind::Other, s(&item["server"]), s(&item["tool"]))]
        }
        ("item.started", Some("collab_tool_call")) => {
            vec![tool(ToolKind::Other, "sub-agent".into(), s(&item["tool"]))]
        }
        ("turn.completed", _) => vec![
            AgentEvent::Usage {
                cost_usd: None,
                estimate: false,
                input_tokens: v["usage"]["input_tokens"].as_u64(),
                output_tokens: v["usage"]["output_tokens"].as_u64(),
            },
            AgentEvent::TurnEnded {
                outcome: TurnOutcome::Completed,
            },
        ],
        ("turn.failed", _) => vec![AgentEvent::TurnEnded {
            outcome: TurnOutcome::Failed {
                message: why_failed(&s(&v["error"]["message"])),
            },
        }],
        _ => Vec::new(),
    })
}

/// Codex's reason, and what to do about a sign-in the server refused: Codex then also tries to
/// renew the task's copy, which reads like a network fault. A reason that went through here
/// before stays as it is.
pub fn why_failed(message: &str) -> String {
    const ADVICE: &str = ". Your Codex sign-in was refused; run `codex login`";
    if message.ends_with(ADVICE) && message.chars().count() <= 1000 + ADVICE.len() {
        return message.to_owned();
    }
    let why: String = message.chars().take(1000).collect();
    let said = message.to_lowercase();
    let refused = [
        "unauthorized",
        "auth.openai.com/oauth/token",
        "sign in again",
    ];
    if refused.iter().any(|r| said.contains(r)) && !why.contains("run `codex login`") {
        return why.trim_end_matches('.').to_owned() + ADVICE;
    }
    why
}

/// Codex's arguments for one turn: JSON events, nothing of the user's or the repo's settings,
/// and no limits of its own, since its sandbox can't nest in the task's. `resume` continues a
/// conversation; its id came from the agent, so only a plain one is taken. The prompt is not
/// among them: `-` reads it from stdin, so no prompt can turn into a flag.
pub fn args(model: Option<&str>, resume: Option<&str>) -> Result<Vec<String>, AgentError> {
    let mut a = vec!["exec"];
    if resume.is_some() {
        a.push("resume");
    }
    a.extend([
        "--json",
        "--ignore-user-config",
        "--ignore-rules",
        "--skip-git-repo-check",
        "--dangerously-bypass-approvals-and-sandbox",
        // Both load tools from the user's account, past what the task was given.
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "-c",
        "analytics.enabled=false",
        // A search runs at the provider, past the sandbox's network rules.
        "-c",
        "web_search=\"disabled\"",
        // Codex's own provider, without its WebSocket: srt's proxy doesn't carry it, and Codex
        // would try five times before each turn.
        "-c",
        "model_providers.igris={name=\"OpenAI\",\
         base_url=\"https://chatgpt.com/backend-api/codex\",requires_openai_auth=true,\
         wire_api=\"responses\",supports_websockets=false}",
        "-c",
        "model_provider=\"igris\"",
    ]);
    if let Some(m) = model {
        a.extend(["--model", m]);
    }
    if let Some(id) = resume {
        if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(AgentError::Protocol(format!(
                "{id:?} isn't a Codex conversation id"
            )));
        }
        a.push(id);
    }
    a.push("-");
    Ok(a.into_iter().map(str::to_owned).collect())
}

/// A task's own copy of the user's sign-in.
pub struct SignIn {
    /// `auth.json` with the tokens of the run only. Without the one that renews them: two copies
    /// renewing would end each other's sign-in. Without any other credential the file holds.
    pub copy: String,
    /// When its access token ends (Unix time), if it says.
    pub expires: Option<i64>,
}

impl SignIn {
    /// `text` without the values of the copy's tokens, also where one is cut off.
    pub fn hide(&self, text: &str) -> String {
        let copy: Value = serde_json::from_str(&self.copy).unwrap_or_default();
        // Part by part: where a message is cut, the dot behind a piece isn't the token's.
        let values: Vec<&str> = copy["tokens"]
            .as_object()
            .into_iter()
            .flat_map(|t| t.values().filter_map(Value::as_str))
            .flat_map(|v| v.split('.'))
            .collect();
        let in_token = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        let mut shown = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(in_token) {
            let (before, word) = rest.split_at(at);
            let end = word.find(|c| !in_token(c)).unwrap_or(word.len());
            let (word, after) = word.split_at(end);
            // Shorter pieces say nothing, and could be any word.
            let secret = word.split('.').filter(|w| w.len() >= 12).any(|w| {
                values
                    .iter()
                    .any(|v| v.contains(w) || (v.len() >= 12 && w.contains(v)))
            });
            shown.push_str(before);
            shown.push_str(if secret { "[hidden]" } else { word });
            rest = after;
        }
        shown + rest
    }
}

impl fmt::Debug for SignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignIn(<redacted>)")
    }
}

/// Reads the user's `auth.json`. No error quotes any of it.
pub fn sign_in(auth: &str) -> Result<SignIn, String> {
    let v: Value = serde_json::from_str(auth)
        .map_err(|_| "Codex's sign-in can't be read. Run `codex login`".to_owned())?;
    // Older Codex versions wrote no mode and meant ChatGPT, unless there is an API key.
    let chatgpt = match v["auth_mode"].as_str() {
        Some(mode) => mode == "chatgpt",
        None => v["OPENAI_API_KEY"].is_null(),
    };
    if !chatgpt {
        return Err(
            "IGris runs Codex only with a ChatGPT sign-in in this version. Run `codex login`"
                .into(),
        );
    }
    let expires = match v["tokens"]["access_token"].as_str() {
        Some(token) => expiry(token),
        None => return Err("Codex isn't signed in. Run `codex login`".into()),
    };
    // Built from what Codex needs and nothing else: the file also holds the API key a ChatGPT
    // login makes, and may hold other credentials.
    let tokens = &v["tokens"];
    let mut copy = serde_json::json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {"refresh_token": ""},
    });
    for name in ["id_token", "access_token", "account_id"] {
        if let Some(value) = tokens[name].as_str() {
            copy["tokens"][name] = value.into();
        }
    }
    if let Some(at) = v["last_refresh"].as_str() {
        copy["last_refresh"] = at.into();
    }
    Ok(SignIn {
        copy: copy.to_string(),
        expires,
    })
}

/// The `exp` of a JSON Web Token (RFC 7519), whose second part is base64url without padding.
fn expiry(token: &str) -> Option<i64> {
    let (mut bits, mut have, mut out) = (0u32, 0, Vec::new());
    for b in token.split('.').nth(1)?.bytes() {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6 | u32::from(six)) & 0xffff;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    serde_json::from_slice::<Value>(&out).ok()?["exp"].as_i64()
}

/// Codex's own program, as an absolute path with every link resolved: `explicit` when given,
/// else the first on `path_var`. npm and Arch put a script there that starts the program from a
/// folder nearby; the sandbox runs that program itself.
pub fn locate(explicit: Option<&Path>, path_var: Option<&OsStr>) -> Result<PathBuf, AgentError> {
    let candidates: Vec<PathBuf> = match explicit {
        Some(p) => vec![p.to_owned()],
        None => path_var
            .into_iter()
            .flat_map(std::env::split_paths)
            // A relative entry would be looked up in the repo IGris is in.
            .filter(|d| d.is_absolute())
            .map(|d| d.join("codex"))
            .collect(),
    };
    let runs = |p: &PathBuf| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let mut wrapper = None;
    for found in candidates.iter().filter_map(|c| c.canonicalize().ok()) {
        if !runs(&found) {
            continue;
        }
        // Named explicitly, any program is the user's choice.
        if explicit.is_some() {
            return Ok(found);
        }
        if crate::is_script(&found) {
            if let Some(program) = behind(&found).filter(runs) {
                return Ok(program);
            }
        } else if found
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"codex"))
        {
            return Ok(found);
        }
        // A script of another kind, or the link of a version manager (mise, asdf), whose one
        // program runs as Codex only under that link's name.
        wrapper.get_or_insert(found);
    }
    Err(match wrapper {
        Some(w) => AgentError::Spawn(format!(
            "{} is a script or shim that starts Codex, or has another name than Codex's own \
             program, so IGris doesn't run it in the sandbox; set IGRIS_CODEX to that program",
            w.display()
        )),
        None => AgentError::NotFound(explicit.map_or_else(|| "codex".into(), Path::to_owned)),
    })
}

/// The program behind a `codex` script: in npm's package for this system (`<package>/bin/codex.js`
/// starts `<package>/node_modules/@openai/codex-<os>-<arch>/vendor/<target>/bin/codex`), or in
/// Arch's `<prefix>/lib/openai-codex/bin/codex`.
fn behind(script: &Path) -> Option<PathBuf> {
    let root = script.parent()?.parent()?;
    let arch = root.join("lib/openai-codex/bin/codex");
    let npm = fs::read_dir(root.join("node_modules/@openai"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|platform| fs::read_dir(platform.path().join("vendor")).ok())
        .flatten()
        .flatten()
        .map(|target| target.path().join("bin/codex"))
        .find(|p| p.is_file());
    npm.or_else(|| arch.is_file().then_some(arch))?
        .canonicalize()
        .ok()
}

/// What the sandbox must show for `program` to run: its package (it starts helpers that lie
/// beside it), or the program alone when it has none.
pub fn install(program: &Path) -> PathBuf {
    program
        .ancestors()
        .nth(2)
        .filter(|p| p.join("codex-package.json").is_file())
        .unwrap_or(program)
        .to_owned()
}

/// Codex `version` can run: [`TESTED_VERSION`] or newer. Otherwise why, as a sentence without
/// its full stop.
pub fn supported(version: &str) -> Result<(), String> {
    crate::tested_or_newer("Codex", version, TESTED_VERSION)
}
