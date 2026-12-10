//! Laya as the decision model: one batched call of its own `laya` command per task. The command
//! is fixed; the task text goes on stdin, never into the argument list; the question file lives in
//! a private folder that is removed afterwards. The call needs no network: weights are loaded from
//! the local cache (`HF_HUB_OFFLINE=1`), so a run never downloads anything on its own.
use crate::judge::{Judge, JudgeError, Judgment, answers_from, check, one_line, questions_map};
use crate::proc::{PrivateDir, RunError, run_with};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The fixed part of the command, after `--questions <file>`. The checkpoint is pinned to
/// `english`: Laya's language router sends some plain English tasks to the `multilingual`
/// checkpoint, which is not installed, and an offline call for it fails.
pub const FIXED_ARGS: [&str; 8] = [
    "--model",
    "english",
    "--batch",
    "-",
    "--predict",
    "--json",
    "--device",
    "cpu",
];
pub struct LayaJudge {
    pub program: PathBuf,
    /// Where Laya keeps its weights (`HF_HOME`); `None` leaves the user's own default.
    pub hf_home: Option<PathBuf>,
    pub timeout: Duration,
}

impl LayaJudge {
    pub fn new(program: PathBuf) -> Self {
        Self {
            program,
            hf_home: None,
            timeout: Duration::from_secs(180),
        }
    }

    /// Find Laya: on `PATH`, else in IGRIS's own folder (`<home>/laya`, where the Tools screen
    /// installs it).
    pub fn locate(home: &Path) -> Result<Self, JudgeError> {
        let own = home.join("laya");
        let dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        let pathext = std::env::var("PATHEXT").ok();
        let from_path = on_path(
            crate::platform::Os::current(),
            &dirs,
            pathext.as_deref(),
            Path::is_file,
        );
        let bin = if cfg!(windows) {
            own.join("venv").join("Scripts").join("laya.exe")
        } else {
            own.join("venv").join("bin").join("laya")
        };
        let program = from_path.or_else(|| bin.is_file().then_some(bin));
        let Some(program) = program else {
            return Err(not_installed());
        };
        let hf = own.join("hf");
        Ok(Self {
            hf_home: hf.is_dir().then_some(hf),
            ..Self::new(program)
        })
    }
}

/// `laya` on PATH. On Windows only a file `Command` can start (`platform::program`), never the
/// extensionless script pip or npm can leave beside the `.exe`.
fn on_path(
    os: crate::platform::Os,
    dirs: &[PathBuf],
    pathext: Option<&str>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    match os {
        crate::platform::Os::Windows => {
            let p = crate::platform::program(os, "laya", dirs, pathext, &exists);
            (p != Path::new("laya")).then_some(p)
        }
        crate::platform::Os::Unix => dirs.iter().map(|d| d.join("laya")).find(|p| exists(p)),
    }
}

fn not_installed() -> JudgeError {
    JudgeError {
        what: "Laya is not installed".into(),
        fix: "install it from the Tools screen, or set decision.backend = \"rules\"".into(),
    }
}

/// The question file Laya reads: the four questions under the state key `task`.
pub fn questions_file() -> String {
    json!({"state_key": "task", "questions": questions_map()}).to_string()
}

fn fail(what: impl Into<String>, fix: &str) -> JudgeError {
    JudgeError {
        what: what.into(),
        fix: fix.into(),
    }
}

const RULES_FIX: &str = "run igris doctor, or set decision.backend = \"rules\"";

/// The last non-empty line of the command's stderr, cut short.
fn last_words(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().rev().find(|l| !l.trim().is_empty());
    line.map_or(String::new(), |l| l.trim().chars().take(200).collect())
}

impl Judge for LayaJudge {
    fn name(&self) -> &'static str {
        "laya"
    }

    fn judge(&self, task: &str) -> Result<Vec<Judgment>, JudgeError> {
        let text = one_line(task)?;
        let scratch = PrivateDir::new()
            .map_err(|e| fail(format!("cannot make a private folder: {e}"), RULES_FIX))?;
        let file = scratch.path().join("questions.json");
        std::fs::write(&file, questions_file())
            .map_err(|e| fail(format!("cannot write the question file: {e}"), RULES_FIX))?;
        let mut cmd = Command::new(&self.program);
        cmd.arg("--questions")
            .arg(&file)
            .args(FIXED_ARGS)
            .env("HF_HUB_OFFLINE", "1");
        if let Some(h) = &self.hf_home {
            cmd.env("HF_HOME", h);
        }
        let ran = run_with(&mut cmd, format!("{text}\n").as_bytes(), self.timeout).map_err(
            |e| match e {
                RunError::NotFound => not_installed(),
                RunError::TimedOut => fail(
                    format!(
                        "laya did not answer within {} seconds",
                        self.timeout.as_secs().max(1)
                    ),
                    RULES_FIX,
                ),
                RunError::Io(e) => fail(format!("cannot run laya: {e}"), RULES_FIX),
            },
        )?;
        let (status, out, err) = (ran.status, ran.out, ran.err);
        if !status.success() {
            return Err(fail(
                format!("laya failed ({status}): {}", last_words(&err)),
                RULES_FIX,
            ));
        }
        let answers = parse(&out)?;
        check(&answers)?;
        Ok(answers)
    }
}

/// The answers from the first line of output (one JSON object per task).
fn parse(out: &[u8]) -> Result<Vec<Judgment>, JudgeError> {
    let text = String::from_utf8_lossy(out);
    parse_line(text.lines().find(|l| !l.trim().is_empty()).unwrap_or(""))
}

/// One line of Laya's JSON output (one task) as answers; a missing answer is left out.
pub fn parse_line(line: &str) -> Result<Vec<Judgment>, JudgeError> {
    let v: Value = serde_json::from_str(line)
        .map_err(|e| fail(format!("laya's answer is not JSON: {e}"), RULES_FIX))?;
    Ok(answers_from(&v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Os;

    #[test]
    fn on_windows_laya_on_path_is_a_file_windows_can_start() {
        let dirs = [PathBuf::from("a"), PathBuf::from("b")];
        let has = |files: &'static [&'static str]| {
            move |p: &Path| files.iter().any(|f| p == Path::new(f))
        };
        // pip or npm can leave an extensionless script beside the .exe; Windows cannot start it.
        let both: &[&str] = &["a/laya", "a/laya.exe"];
        assert_eq!(
            on_path(Os::Windows, &dirs, None, has(both)),
            Some(Path::new("a").join("laya.exe"))
        );
        let script: &[&str] = &["a/laya"];
        assert_eq!(on_path(Os::Windows, &dirs, None, has(script)), None);
        assert_eq!(
            on_path(Os::Unix, &dirs, None, has(script)),
            Some(Path::new("a").join("laya"))
        );
    }
}
