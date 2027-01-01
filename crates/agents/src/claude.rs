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

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use igris_contracts::{
    AgentError, AgentEvent, Capabilities, PermissionRequest, ToolKind, TurnOutcome,
};
use igris_sandbox::paths::Root;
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
                // Claude's own words when it gives them (its subtype can read "success").
                let errors: Vec<&str> = v["errors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let message = s("result")
                    .filter(|r| !r.trim().is_empty())
                    .or_else(|| (!errors.is_empty()).then(|| errors.join("; ")))
                    .or_else(|| s("subtype").filter(|t| t != "success"))
                    .unwrap_or_else(|| "error".into());
                TurnOutcome::Failed {
                    message: message.chars().take(1000).collect(),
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

/// The Claude Code version IGris's own runs were recorded and tested with.
pub const TESTED_VERSION: &str = "2.1.355";

/// Hosts Claude Code needs: its API, and its sign-in and account pages.
pub const HOSTS: &[&str] = &["api.anthropic.com", "claude.ai", "platform.claude.com"];

/// Names in the task's config folder the agent may not create, change or remove: settings,
/// memory, the login, and everything that would run or load code (D81's list).
pub const PROTECTED: &[&str] = &[
    "settings.json",
    "settings.local.json",
    "CLAUDE.md",
    ".credentials.json",
    "hooks",
    "commands",
    "agents",
    "skills",
    "plugins",
    "output-styles",
    "statusline.sh",
];

/// The task's config folder in its home, Claude Code's `CLAUDE_CONFIG_DIR`.
pub const CONFIG: &str = ".claude";

/// What IGris has tested, not what Claude Code claims.
pub fn capabilities() -> Capabilities {
    Capabilities {
        read_only_modes: Vec::new(),
        approvals: true,
        effort: false,
        resume: false,
        tested_version: Some(TESTED_VERSION.into()),
        // The id of Claude's tool call: `igris mcp-approve` leaves it out of the request.
        dropped_from_raw: vec!["tool_use_id".into()],
    }
}

/// Claude Code's arguments: print mode with `stream-json`, the user's own settings only, hooks
/// off, IGris's approval tool as the only MCP server (`mcp_config`, inline JSON) and the only
/// way to ask for a permission. The conversation is saved in the task's private home, and
/// `resume` continues it; its id came from the agent, so only a plain one is taken. `delegate`
/// lets it use the server's tools for child tasks. The prompt is not among them: it goes in on stdin, so no prompt can turn into a flag.
pub fn args(
    model: Option<&str>,
    max_turns: u32,
    mcp_config: &str,
    resume: Option<&str>,
    delegate: bool,
) -> Result<Vec<String>, AgentError> {
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--input-format",
        "stream-json",
        "--setting-sources",
        "user",
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--strict-mcp-config",
        "--mcp-config",
        mcp_config,
        "--permission-prompt-tool",
        "mcp__igris__approve",
        // Claude edits files of its worktree without asking: a copy nobody else uses, whose
        // diff the user reviews before it lands.
        "--permission-mode",
        "acceptEdits",
        // Its commands need no asking: the task's sandbox, not a card, limits what they reach.
        "--allowedTools",
        // A child task runs in a sandbox like this one, so starting one asks for nothing more.
        if delegate {
            "Bash,mcp__igris__delegate,mcp__igris__child_result"
        } else {
            "Bash"
        },
    ]
    .map(String::from)
    .to_vec();
    if let Some(m) = model {
        a.extend(["--model".into(), m.into()]);
    }
    a.extend(["--max-turns".into(), max_turns.to_string()]);
    if let Some(id) = resume {
        if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(AgentError::Protocol(format!(
                "{id:?} isn't a Claude Code conversation id"
            )));
        }
        a.extend(["--resume".into(), id.into()]);
    }
    Ok(a)
}

/// A request `igris mcp-approve` carried from Claude Code: the tool and its input exactly as
/// Claude sent them (`raw`, nothing dropped), with the command, paths and hosts it names
/// pulled out for the card.
pub fn request(id: &str, tool_name: &str, input: &Value, cwd: &Path) -> PermissionRequest {
    let field = |k: &str| input[k].as_str();
    PermissionRequest {
        id: id.into(),
        kind: tool_kind(tool_name),
        command: field("command").map(str::to_owned),
        paths: ["file_path", "notebook_path", "path"]
            .iter()
            .filter_map(|k| field(k))
            .map(PathBuf::from)
            .collect(),
        cwd: cwd.into(),
        network_hosts: field("url").and_then(host).into_iter().collect(),
        raw: json!({"tool_name": tool_name, "input": input}),
    }
}

/// The host a URL goes to, read as a browser reads it (WHATWG URL): the authority ends at the
/// first `/`, `\`, `?` or `#`; the user name ends at its last `@`; an IPv6 address keeps its
/// brackets; the port goes.
fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let host = if hostport.starts_with('[') {
        &hostport[..=hostport.find(']')?]
    } else {
        hostport.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The folder holding the user's Claude Code login, as Claude Code picks it:
/// `$CLAUDE_CONFIG_DIR` when set, otherwise `~/.claude`.
pub fn login_folder(config_dir_var: Option<&OsStr>, home: &Path) -> PathBuf {
    match config_dir_var.filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => home.join(".claude"),
    }
}

/// Rebuilds the task's config folder (`<home>/.claude`) before a launch: everything the agent
/// left there goes except `projects/`; then an empty `settings.json` and `.claude.json`, a copy
/// of the user's `CLAUDE.md` from `login`, and a link to the login file there (the real file,
/// which the sandbox lets the agent read but not change; IGris never reads it). A link's own
/// name isn't protected by the sandbox the way a file is, so the link is checked after each
/// run ([`login_link_intact`]). A link or file in the folder's place is removed, never
/// followed. Returns the folder.
pub fn rebuild_config(home: &Root, login: &Path) -> io::Result<PathBuf> {
    let at = home.path().join(CONFIG);
    match fs::symlink_metadata(&at) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => home.remove_file(Path::new(CONFIG))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    home.create_private_dir_all(Path::new(CONFIG))?;
    let cfg = home.open_dir(Path::new(CONFIG))?;
    for name in cfg.entries(Path::new(""))? {
        if name != "projects" {
            cfg.remove_dir_all(Path::new(&name))?;
        }
    }
    for name in ["settings.json", ".claude.json"] {
        cfg.write(Path::new(name))?.write_all(b"{}\n")?;
    }
    match fs::read(login.join("CLAUDE.md")) {
        Ok(memory) => cfg.write(Path::new("CLAUDE.md"))?.write_all(&memory)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    match login_file(login) {
        Ok(real) => cfg.symlink(&real, Path::new(LOGIN))?,
        // The login may live elsewhere (macOS keeps it in the Keychain).
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(at)
}

/// The login file's name in a config folder.
const LOGIN: &str = ".credentials.json";

/// The real path of the login file in `login`.
pub fn login_file(login: &Path) -> io::Result<PathBuf> {
    login.join(LOGIN).canonicalize()
}

/// Whether the task's config folder `cfg` still has the login link IGris made: pointing at
/// `login`'s file, or absent when there is none.
pub fn login_link_intact(cfg: &Path, login: &Path) -> bool {
    let link = cfg.join(LOGIN);
    match (fs::symlink_metadata(&link), login_file(login)) {
        (Ok(m), Ok(real)) => m.is_symlink() && fs::read_link(&link).is_ok_and(|t| t == real),
        (Err(e), Err(_)) => e.kind() == io::ErrorKind::NotFound,
        _ => false,
    }
}

/// Settings files the agent added to its config folder (`cfg`): any name that reads as
/// `settings*.json` in any case, but the two IGris protects. The sandbox can't stop a new name
/// being made (it guards paths that exist), so IGris looks after each run. An unreadable folder
/// is an error.
pub fn stray_settings(cfg: &Path) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    for e in fs::read_dir(cfg)? {
        let name = e?.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        let ours = name == "settings.json" || name == "settings.local.json";
        if !ours && lower.starts_with("settings") && lower.ends_with(".json") {
            found.push(name);
        }
    }
    found.sort();
    Ok(found)
}

/// The real Claude Code binary, as an absolute path with every link resolved: `explicit` when
/// given, else the native installer's `~/.local/bin/claude`, else `claude` on `path_var`.
pub fn locate(
    explicit: Option<&Path>,
    home: &Path,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, AgentError> {
    let on_path = path_var
        .into_iter()
        .flat_map(std::env::split_paths)
        // A relative entry would be looked up in the repo IGris is in.
        .filter(|d| d.is_absolute())
        .map(|d| d.join("claude"));
    let candidates: Vec<PathBuf> = match explicit {
        Some(p) => vec![p.to_owned()],
        None => std::iter::once(home.join(".local/bin/claude"))
            .chain(on_path)
            .collect(),
    };
    let found: Vec<PathBuf> = candidates
        .iter()
        .filter_map(|c| c.canonicalize().ok())
        .filter(|c| {
            fs::metadata(c).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .collect();
    // Named explicitly, any program is the user's choice. Found on its own, a script is a
    // wrapper that starts Claude Code from somewhere the sandbox can't see: take the real
    // program further along, or say so.
    if explicit.is_some() {
        return found
            .into_iter()
            .next()
            .ok_or_else(|| AgentError::NotFound(candidates[0].clone()));
    }
    match found.iter().find(|c| !is_script(c)) {
        Some(program) => Ok(program.clone()),
        None => match found.first() {
            Some(wrapper) => Err(AgentError::Spawn(format!(
                "{} is a script that starts Claude Code, not Claude Code's own program, so it \
                 can't run inside the sandbox; set IGRIS_CLAUDE to the program it starts",
                wrapper.display()
            ))),
            None => Err(AgentError::NotFound(
                candidates.first().cloned().unwrap_or_default(),
            )),
        },
    }
}

/// A file that starts with `#!`.
fn is_script(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| &head == b"#!")
}

/// How long `claude --version` may take before it's stopped.
const VERSION_WAIT: Duration = Duration::from_secs(10);

/// The version `bin --version` reports (`2.1.355 (Claude Code)` → `2.1.355`), with updates
/// off and nothing from IGris's environment but `HOME` and a plain `PATH`. A program still
/// running after [`VERSION_WAIT`] is stopped; what it printed before it exited counts even
/// when a child it left behind holds the pipe.
pub fn version(bin: &Path) -> Result<String, AgentError> {
    use std::io::Read;
    use std::process::Stdio;
    let mut c = Command::new(bin);
    c.arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("DISABLE_UPDATES", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(h) = std::env::var_os("HOME") {
        c.env("HOME", h);
    }
    let mut child = c
        .spawn()
        .map_err(|e| AgentError::Spawn(format!("{}: {e}", bin.display())))?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    let deadline = Instant::now() + VERSION_WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AgentError::Spawn(format!(
                    "{} didn't answer `--version` within {} s, so it was stopped",
                    bin.display(),
                    VERSION_WAIT.as_secs()
                )));
            }
        }
    };
    let until = Instant::now() + Duration::from_millis(300);
    let mut bytes = Vec::new();
    while bytes.len() < 64 * 1024 {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(chunk) => bytes.extend(chunk),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    text.split_whitespace()
        .next()
        .filter(|v| status.success() && is_version(v))
        .map(str::to_owned)
        .ok_or_else(|| AgentError::Protocol(format!("unexpected `--version` output: {text:?}")))
}

/// Claude Code `version` can run: [`TESTED_VERSION`] or newer. Otherwise why, as a sentence
/// without its full stop.
pub fn supported(version: &str) -> Result<(), String> {
    let triple = |v: &str| -> Option<(u32, u32, u32)> {
        let mut p = v.split('.').map(|n| n.parse::<u32>().ok());
        let t = (p.next()??, p.next()??, p.next()??);
        p.next().is_none().then_some(t)
    };
    match (triple(version), triple(TESTED_VERSION)) {
        (Some(have), Some(tested)) if have >= tested => Ok(()),
        (Some(_), _) => Err(format!(
            "Claude Code {version} is older than the tested {TESTED_VERSION}; update Claude Code"
        )),
        (None, _) => Err(format!(
            "Claude Code reported its version as {version:?}, which IGris can't read"
        )),
    }
}

fn is_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}
