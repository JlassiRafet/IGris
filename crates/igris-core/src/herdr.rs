//! Thin wrapper over the `herdr` CLI. Every Herdr call in IGRIS goes through here.
//!
//! Shapes below come from recordings of Herdr 0.9.1 (`tests/fixtures/herdr`):
//! success is `{"id":..,"result":{..}}` on stdout, errors are `{"error":{"code","message"}}` on
//! stderr with exit 1, `pane run` prints nothing, and the `read` commands print plain text.
//! Nothing here retries: a failed call may still have changed Herdr's state.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("herdr {code}: {message} ({hint})")]
pub struct HerdrError {
    pub code: String,
    pub message: String,
    pub hint: String,
}

impl HerdrError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        let hint = match code {
            "agent_not_ready" | "agent_blocked" => {
                "the agent is waiting for input (a folder-trust prompt, an update prompt or a \
                 question): resolve it in Herdr with key presses in its pane, then run \
                 `igris continue <id>`. Each agent keeps its own trust list"
            }
            "timeout" => {
                "the command timed out but may still be running: check the pane before retrying"
            }
            "pane_not_found" | "agent_not_found" => {
                "the pane or agent was closed: check `herdr pane list`"
            }
            "server_unavailable" => "start herdr, or check `herdr status`",
            "not_installed" => "install herdr (https://herdr.dev) and make sure it is on PATH",
            _ => "see `herdr status`; calls that change state are never retried automatically",
        };
        Self {
            code: code.into(),
            message: message.into(),
            hint: hint.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

impl AgentState {
    fn parse(s: &str) -> Self {
        match s {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub workspace_id: String,
    pub root_pane: String,
    pub path: PathBuf,
}

/// What Herdr says about one agent (`herdr agent get`): its kind, its folder and its pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub kind: String,
    pub cwd: PathBuf,
    pub pane_id: String,
}

#[derive(Debug, Clone)]
pub struct Herdr {
    pub bin: PathBuf,
    /// A saved SSH machine label; every call is prefixed with `--machine <label>`.
    pub machine: Option<String>,
}

/// Quote `s` as one POSIX shell word (`'` becomes `'\''`).
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn unique() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!(
        "{:x}{:x}{:x}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

fn text_at(v: &Value, path: &[&str]) -> Result<String, HerdrError> {
    let mut cur = v;
    for key in path {
        cur = &cur[*key];
    }
    cur.as_str().map(str::to_owned).ok_or_else(|| {
        HerdrError::new(
            "bad_output",
            format!("herdr output has no {}", path.join(".")),
        )
    })
}

fn state_of(v: &Value) -> AgentState {
    AgentState::parse(v["agent"]["agent_status"].as_str().unwrap_or(""))
}

impl Herdr {
    pub fn local() -> Self {
        Self {
            bin: "herdr".into(),
            machine: None,
        }
    }

    fn exec(&self, args: &[&str]) -> Result<String, HerdrError> {
        let mut cmd = Command::new(&self.bin);
        if let Some(m) = &self.machine {
            cmd.arg("--machine").arg(m);
        }
        let out = cmd.args(args).output().map_err(|e| {
            HerdrError::new(
                "not_installed",
                format!("cannot run {}: {e}", self.bin.display()),
            )
        })?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if out.status.success() {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        for text in [&stderr, &stdout] {
            if let Ok(v) = serde_json::from_str::<Value>(text.trim())
                && let Some(code) = v["error"]["code"].as_str()
            {
                return Err(HerdrError::new(
                    code,
                    v["error"]["message"].as_str().unwrap_or(""),
                ));
            }
        }
        let msg = stderr.trim();
        let msg = if msg.is_empty() {
            format!("herdr exited with {}", out.status)
        } else {
            msg.to_owned()
        };
        Err(HerdrError::new("server_unavailable", msg))
    }

    /// Run `herdr <args>` and return the `result` object (`Null` when Herdr prints nothing).
    pub fn call(&self, args: &[&str]) -> Result<Value, HerdrError> {
        let out = self.exec(args)?;
        if out.trim().is_empty() {
            return Ok(Value::Null);
        }
        let v: Value = serde_json::from_str(&out).map_err(|e| {
            HerdrError::new("bad_output", format!("herdr printed invalid JSON: {e}"))
        })?;
        Ok(v.get("result").cloned().unwrap_or(v))
    }

    /// Like `call`, for the `read` commands, which print plain text.
    pub fn call_text(&self, args: &[&str]) -> Result<String, HerdrError> {
        self.exec(args)
    }

    pub fn worktree_create(
        &self,
        repo: &Path,
        branch: &str,
        base: &str,
    ) -> Result<Worktree, HerdrError> {
        let repo = repo.to_string_lossy();
        let v = self.call(&[
            "worktree",
            "create",
            "--cwd",
            &repo,
            "--branch",
            branch,
            "--base",
            base,
            "--no-focus",
        ])?;
        Ok(Worktree {
            workspace_id: text_at(&v, &["workspace", "workspace_id"])?,
            root_pane: text_at(&v, &["root_pane", "pane_id"])?,
            path: text_at(&v, &["worktree", "path"])?.into(),
        })
    }

    pub fn split(&self, pane: &str, cwd: &Path, direction: &str) -> Result<String, HerdrError> {
        let cwd = cwd.to_string_lossy();
        let v = self.call(&[
            "pane",
            "split",
            pane,
            "--direction",
            direction,
            "--cwd",
            &cwd,
            "--no-focus",
        ])?;
        text_at(&v, &["pane", "pane_id"])
    }

    /// Start `kind` in `pane`. A blocked start (for example Claude Code's folder-trust prompt)
    /// is an `agent_not_ready` error; the agent stays registered so it can be read.
    pub fn start_agent(
        &self,
        name: &str,
        kind: &str,
        pane: &str,
        args: &[String],
    ) -> Result<AgentState, HerdrError> {
        let mut a = vec!["agent", "start", name, "--kind", kind, "--pane", pane];
        if !args.is_empty() {
            a.push("--");
            a.extend(args.iter().map(String::as_str));
        }
        Ok(state_of(&self.call(&a)?))
    }

    /// Send `text` and wait until the agent settles; returns the state it settled in.
    pub fn prompt(
        &self,
        name: &str,
        text: &str,
        timeout_ms: u64,
    ) -> Result<AgentState, HerdrError> {
        let t = timeout_ms.to_string();
        Ok(state_of(&self.call(&[
            "agent",
            "prompt",
            name,
            text,
            "--wait",
            "--timeout",
            &t,
        ])?))
    }

    /// Wait until the agent settles (idle, done or blocked), for example after the user has answered
    /// a prompt in Herdr. Used to resume without sending the same prompt twice.
    pub fn wait(&self, name: &str, timeout_ms: u64) -> Result<AgentState, HerdrError> {
        let t = timeout_ms.to_string();
        Ok(state_of(&self.call(&[
            "agent",
            "wait",
            name,
            "--timeout",
            &t,
        ])?))
    }

    /// The agent's kind, folder and pane as Herdr reports them.
    pub fn agent_info(&self, name: &str) -> Result<AgentInfo, HerdrError> {
        let v = self.call(&["agent", "get", name])?;
        Ok(AgentInfo {
            kind: text_at(&v, &["agent", "agent"])?,
            cwd: text_at(&v, &["agent", "cwd"])?.into(),
            pane_id: text_at(&v, &["agent", "pane_id"])?,
        })
    }

    /// What is on the screen now (no scrollback): the text a dialog is matched against.
    pub fn read_visible(&self, name: &str, lines: u32) -> Result<String, HerdrError> {
        let n = lines.to_string();
        self.call_text(&["agent", "read", name, "--source", "visible", "--lines", &n])
    }

    /// Press one key in the agent's pane (`herdr agent send-keys`), by Herdr's key name.
    pub fn send_key(&self, name: &str, key: &str) -> Result<(), HerdrError> {
        self.call(&["agent", "send-keys", name, key]).map(|_| ())
    }

    pub fn read(&self, name: &str, lines: u32) -> Result<String, HerdrError> {
        let n = lines.to_string();
        self.call_text(&[
            "agent",
            "read",
            name,
            "--source",
            "recent-unwrapped",
            "--lines",
            &n,
        ])
    }

    /// Run `cmd` in `pane` under `sh -c` (`cmd.exe /s /c` on Windows) (so the user's login shell does not matter) and wait for
    /// its exit code. The marker carries a per-run nonce because `wait-output` also matches output
    /// already on screen, and a re-run in the same pane must not match the previous run's marker.
    /// Returns `(None, tail)` on timeout; the pane is left open.
    pub fn run_check(
        &self,
        pane: &str,
        cmd: &str,
        timeout_ms: u64,
    ) -> Result<(Option<i32>, String), HerdrError> {
        let marker = format!("IGRIS_EXIT_{}=", unique());
        let line = pane_line(cfg!(windows), cmd, &marker);
        self.call(&["pane", "run", pane, &line])?;
        let tail = || {
            self.call_text(&[
                "pane",
                "read",
                pane,
                "--source",
                "recent-unwrapped",
                "--lines",
                "200",
            ])
            .map(|t| readable_tail(&t, &line, cmd))
        };
        let t = timeout_ms.to_string();
        match self.call(&[
            "pane",
            "wait-output",
            pane,
            "--regex",
            &format!(r"{marker}-?\d+"),
            "--timeout",
            &t,
        ]) {
            Ok(v) => {
                let code = text_at(&v, &["matched_line"])?
                    .rsplit('=')
                    .next()
                    .and_then(|d| d.trim().parse().ok())
                    .ok_or_else(|| HerdrError::new("bad_output", "could not read the exit code"))?;
                Ok((Some(code), tail()?))
            }
            // The timeout is the outcome. A pane that cannot be read afterwards must not hide it.
            Err(e) if e.code == "timeout" => Ok((None, tail().unwrap_or_default())),
            Err(e) => Err(e),
        }
    }

    /// Remove the task's worktree and its workspace. On Windows Herdr's removal fails while the
    /// workspace's shells sit in the folder, after git has removed the checkout: then the workspace
    /// is closed and the empty folder removed. A folder that still holds files is left, open.
    pub fn remove_worktree(&self, workspace_id: &str, path: &Path) -> Result<(), HerdrError> {
        let removed = self
            .call(&["worktree", "remove", "--workspace", workspace_id])
            .map(|_| ());
        match removed {
            Err(e)
                if cfg!(windows)
                    && e.code == "worktree_remove_failed"
                    && path.read_dir().is_ok_and(|mut d| d.next().is_none()) =>
            {
                self.call(&["workspace", "close", workspace_id])?;
                // The closed shells and agents take a few seconds to let go of the folder.
                for _ in 0..100 {
                    if std::fs::remove_dir(path).is_ok() {
                        return Ok(());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e)
            }
            other => other,
        }
    }
}

/// The line typed into a Herdr pane to run `cmd` and then print `<marker><exit code>`. On Windows
/// the pane's shell is PowerShell, which would expand `$` and backticks and break inner quotes, so
/// the line is an encoded PowerShell command (only base64, read alike by PowerShell, pwsh and
/// cmd.exe) that runs `cmd.exe /s /c "<cmd>"` verbatim and prints its exit code even when the check
/// ends its own shell (`exit 3`). A crash exit code is negative there.
pub fn pane_line(windows: bool, cmd: &str, marker: &str) -> String {
    if windows {
        // PowerShell reads all four single-quote characters as quotes; doubling escapes each.
        let quoted: String = cmd
            .chars()
            .flat_map(|c| {
                let n = if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
                    2
                } else {
                    1
                };
                std::iter::repeat_n(c, n)
            })
            .collect();
        let script = format!(
            "$i=New-Object Diagnostics.ProcessStartInfo 'cmd.exe','/s /c \"{quoted}\"';$i.UseShellExecute=$false;$p=[Diagnostics.Process]::Start($i);$p.WaitForExit();'{marker}'+$p.ExitCode"
        );
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        format!(
            "powershell -NoProfile -NonInteractive -EncodedCommand {}",
            base64(&utf16)
        )
    } else {
        format!("sh -c {}", sh_quote(&format!("{cmd}; echo {marker}$?")))
    }
}

/// The pane output with the encoded Windows line shown as the command it runs.
fn readable_tail(tail: &str, line: &str, cmd: &str) -> String {
    if line.starts_with("powershell ") {
        tail.replace(line, &format!("cmd.exe /s /c \"{cmd}\""))
    } else {
        tail.to_string()
    }
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in bytes.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            s.push(if i <= c.len() {
                T[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_windows_pane_line_is_one_encoded_command_every_shell_reads_alike() {
        let line = pane_line(true, r#"echo "a b" $5 `x 'q'"#, "IGRIS_EXIT_ab=");
        let b64 = line
            .strip_prefix("powershell -NoProfile -NonInteractive -EncodedCommand ")
            .expect(&line);
        assert!(
            b64.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)),
            "{line}"
        );
        assert!(
            !line.contains("IGRIS_EXIT_ab="),
            "a stale echo must not match"
        );
        let enc = |s: &str| base64(s.as_bytes());
        assert_eq!(
            [enc("Man"), enc("Ma"), enc("M"), enc("")],
            ["TWFu", "TWE=", "TQ==", ""]
        );
    }

    #[test]
    fn the_check_tail_shows_the_command_instead_of_the_encoded_line() {
        let line = pane_line(true, "npm test", "M=");
        let tail = format!(
            "PS C:\r> {line}
ok
M=0
"
        );
        assert_eq!(
            readable_tail(&tail, &line, "npm test"),
            "PS C:\r> cmd.exe /s /c \"npm test\"
ok
M=0
"
        );
        let unix = pane_line(false, "npm test", "M=");
        assert_eq!(readable_tail(&unix, &unix, "npm test"), unix);
    }

    /// Typed into a PowerShell pane, `$5`, backticks and inner quotes used to change, a check that
    /// ended the shell printed no marker, and a crash code was negative so `\d+` never matched.
    #[cfg(windows)]
    #[test]
    fn the_windows_pane_line_runs_the_check_verbatim_and_prints_any_exit_code() {
        let run = |cmd: &str| {
            let line = pane_line(true, cmd, "M=");
            let out = std::process::Command::new("powershell")
                .args(line.split(' ').skip(1))
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let out = run(r#"echo "a b" $5 `x 'q' !PATH! & exit 3"#);
        assert!(out.contains(r#""a b" $5 `x 'q' !PATH!"#), "{out}");
        assert!(out.contains("M=3"), "{out}");
        let out = run("cmd /c exit -1073741819");
        assert!(out.contains("M=-1073741819"), "{out}");
    }
}
