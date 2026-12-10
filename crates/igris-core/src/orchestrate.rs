//! The loop: decide, build, review, check, report.
//!
//! Every step is saved to `<home>/tasks/<id>.json` before and after it runs, so a blocked or
//! interrupted run can be continued with `resume` in the same worktree. It waits for pending
//! prompts and checks for matching replies to stalled requests before retrying. A task is `Done`
//! once the reviewer approves and the check command exits 0.

use crate::approval::{self, Method};
use crate::config::Config;
use crate::decide::{self, Decision};
use crate::herdr::{AgentState, Herdr, HerdrError};
use crate::jev::JevJudge;
use crate::judge::{Judge, JudgeError, Judged, Verdict as Answer, check, verdict};
use crate::laya::LayaJudge;
use crate::trust;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, thiserror::Error)]
pub enum OrchError {
    #[error(transparent)]
    Herdr(#[from] HerdrError),
    #[error("{0}")]
    Git(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("no task '{0}' (see `igris status`)")]
    NoTask(String),
    #[error("{0}")]
    Invalid(String),
    /// The decision model could not answer: the run stops before anything starts.
    #[error(transparent)]
    Judge(#[from] JudgeError),
}

/// `ib-` or `ir-` and the run id's last part. Herdr takes 1-32 lowercase letters, digits, `-` and
/// `_`, so a long or uppercase `--run-id` keeps the end of its last part, in lowercase.
fn agent_name_for(id: &str, who: &str) -> String {
    let suffix = id.rsplit('-').next().unwrap_or("x").to_ascii_lowercase();
    let suffix = &suffix[suffix.len().saturating_sub(29)..];
    format!("{}-{suffix}", if who == "builder" { "ib" } else { "ir" })
}

#[cfg(test)]
mod agent_name_tests {
    use super::agent_name_for;

    /// Herdr: a lowercase letter first, then lowercase letters, digits, `-` or `_`, 1-32 in all.
    fn herdr_accepts(name: &str) -> bool {
        name.len() <= 32
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    }

    #[test]
    fn every_valid_run_id_gives_names_herdr_accepts() {
        assert_eq!(agent_name_for("t1796861798-3290", "builder"), "ib-3290");
        assert_eq!(agent_name_for("t1796861798-3290", "reviewer"), "ir-3290");
        for id in [
            "t1796864263-000094f4000000000000000000e0b49c",
            "parent-RUN_ABC",
            &"x".repeat(80),
        ] {
            let name = agent_name_for(id, "builder");
            assert!(herdr_accepts(&name), "{id} -> {name}");
        }
    }
}

#[cfg(test)]
mod finish_tests {
    use super::*;
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        crate::git::run(dir, args).unwrap()
    }

    fn finish_with_reviewed_sha(unreadable: bool) -> Report {
        finish_with(unreadable, false)
    }

    fn finish_with(unreadable: bool, approved: bool) -> Report {
        let root = crate::testdir::make("finish-reviewed");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("README"), "base").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        fs::create_dir_all(repo.join("db/migrations")).unwrap();
        fs::write(repo.join("db/migrations/reviewed.sql"), "reviewed").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "reviewed"]);
        let reviewed = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        fs::write(repo.join("db/migrations/later.sql"), "later").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "later"]);

        let cfg = Config::default();
        let orch = Orchestrator {
            herdr: Herdr {
                bin: "herdr".into(),
                machine: None,
            },
            cfg: &cfg,
            home: root.join("home"),
            config_path: None,
            judge: None,
        };
        let mut report = orch.run(&repo, "run the db migration", false).unwrap();
        report.task = "speed up the user list".into();
        report.worktree = repo;
        report.base = base;
        report.approved = approved;
        report.reviewed_sha = Some(if unreadable {
            "invalid-commit".into()
        } else {
            reviewed
        });
        orch.finish(&mut report).unwrap();
        report
    }

    #[test]
    fn risky_paths_describe_reviewed_commit_when_head_moves() {
        let report = finish_with_reviewed_sha(false);
        assert_eq!(report.risky_paths, ["db/migrations/reviewed.sql"]);
        assert_eq!(
            report.files_changed,
            ["db/migrations/later.sql", "db/migrations/reviewed.sql"]
        );
        assert!(report.reason.contains("db/migrations/later.sql"));
    }

    #[test]
    fn a_start_approved_task_is_held_for_the_risky_paths_of_the_reviewed_commit() {
        let report = finish_with(false, true);
        assert_eq!(report.status, Status::NeedsApproval, "{}", report.reason);
        assert_eq!(report.risky_paths, ["db/migrations/reviewed.sql"]);
        assert!(
            report.reason.contains("not these risky paths"),
            "{}",
            report.reason
        );
    }

    #[test]
    fn a_start_approved_task_whose_final_commit_cannot_be_read_is_held() {
        let report = finish_with(true, true);
        assert_eq!(report.status, Status::NeedsApproval, "{}", report.reason);
        assert!(report.risky_paths.is_empty());
    }

    #[test]
    fn risky_paths_are_empty_when_reviewed_commit_cannot_be_read() {
        let report = finish_with_reviewed_sha(true);
        assert!(report.risky_paths.is_empty());
        assert!(report.reason.contains("db/migrations/later.sql"));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Done,
    Merged,
    Blocked,
    Failed,
    NeedsApproval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Build,
    Review,
    Checks,
    Report,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Panes {
    pub builder: Option<String>,
    pub reviewer: Option<String>,
    pub checks: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rounds {
    pub review: u32,
    pub fix: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub exit: Option<i32>,
    pub tail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub task: String,
    pub status: Status,
    pub stage: Stage,
    pub repo: PathBuf,
    pub base: String,
    pub branch: String,
    pub workspace: String,
    pub worktree: PathBuf,
    pub panes: Panes,
    pub files_changed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub risky_paths: Vec<String>,
    pub checks: CheckResult,
    pub verdict: Option<String>,
    pub findings: String,
    pub rounds: Rounds,
    pub decisions: Vec<Decision>,
    pub reason: String,
    pub next: String,
    // Resume bookkeeping.
    pub builder_started: bool,
    pub reviewer_started: bool,
    /// The agent (`builder` or `reviewer`) we sent a prompt to and have not seen settle yet.
    pub pending: Option<String>,
    /// Herdr took the prompt for the agent in `waiting` but reported it as stalled.
    #[serde(default)]
    pub prompt_stalled: bool,
    /// The initial build request's completion marker.
    #[serde(default)]
    pub build_tag: Option<String>,
    /// Worktree HEAD when the build was first requested, for safe stall recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_head: Option<String>,
    /// An outstanding reminder to commit dirty work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_tag: Option<String>,
    /// A review or check fix to deliver or wait for before resuming that stage.
    #[serde(default)]
    pub fix_prompt: Option<String>,
    /// The queued fix request's completion marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_tag: Option<String>,
    pub review_tag: Option<String>,
    /// The `--config` file the run was started with, so the printed next step can repeat it.
    #[serde(default)]
    pub config: Option<PathBuf>,
    /// Who the run is waiting for when it is `blocked`: `builder` or `reviewer`.
    #[serde(default)]
    pub waiting: Option<String>,
    /// Who gave the verdict: the reviewer's kind, with a note when it is the builder's own kind
    /// (a new session of the same agent is not an independent review).
    #[serde(default)]
    pub reviewed_by: Option<String>,
    /// What the decision model answered about the task text, kept so the after-work decision
    /// reuses it. `None` with the rules backend.
    #[serde(default)]
    pub judged: Option<Judged>,
    /// The commit the reviewer approved. Checks that pass on another commit send the work back to
    /// the reviewer, so what is checked is what was reviewed.
    #[serde(default)]
    pub reviewed_sha: Option<String>,
    /// The commit the reviewer was asked to read, noted when the review prompt is first sent. An
    /// approval counts only while the branch is still there; a resumed review keeps this value.
    #[serde(default)]
    pub review_head: Option<String>,
    /// The run was started with `--approved`: the owner accepted the risk before the work.
    #[serde(default)]
    pub approved: bool,
    /// The commit the task ended on when it was done: `igris merge` lands this one or nothing.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// The builder agent's kind, as configured when the task started (`reviewed_by` is the
    /// reviewer's).
    #[serde(default)]
    pub builder: Option<String>,
    /// The tip of the base branch when the task's workspace was created: `igris merge` refuses a
    /// base that no longer has it in its history (it was rewound). `None` in an older report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// Approval records (`approval`): added to, never rewritten. None in a report from before they
    /// existed, which reads as `legacy_unknown`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<crate::approval::Record>,
}

impl Report {
    /// The run has saved its startup report but has no workspace yet.
    pub fn never_started(&self) -> bool {
        self.status == Status::Running
            && self.workspace.is_empty()
            && self.worktree.as_os_str().is_empty()
    }
}

pub const WORKSPACE_SETUP_RESUME_ERROR: &str = "Task workspace setup did not complete. If the original run has stopped, start a new `igris run`.";

/// Agent screen text made safe to put in a report: terminal escape sequences and other control
/// characters removed, the last five non-empty lines, each cut at 160 characters, joined by ` / `.
pub fn sanitize(text: &str) -> String {
    // Strip over the whole text first: an escape sequence can stay open across a line break.
    let clean = strip_controls(text);
    let lines: Vec<String> = clean
        .lines()
        .map(|l| l.trim().chars().take(160).collect::<String>())
        .filter(|l| !l.is_empty())
        .collect();
    lines[lines.len().saturating_sub(5)..].join(" / ")
}

fn strip_controls(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: up to a final byte in `@`..=`~`.
                Some('[') => {
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC `\`.
                Some(']') => {
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' || (n == '\u{1b}' && chars.next() == Some('\\')) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\n' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// The command that continues task `r`, as it can be pasted into a shell: the `--config` the run
/// was given is repeated, quoted.
fn continue_command(r: &Report) -> String {
    let mut c = format!("igris continue {}", r.id);
    if let Some(p) = &r.config {
        c.push_str(&format!(
            " --config {}",
            crate::herdr::sh_quote(&p.to_string_lossy())
        ));
    }
    c
}

/// A Codex menu (folder trust, update, hooks review, ...): its last line is the key hint
/// `enter <verb> · esc <verb>`. Herdr reports Codex idle under one, and a prompt sent then starts
/// with Esc, which leaves the menu for Codex's Agent Command Center or skips the question.
fn shows_codex_menu(screen: &str) -> bool {
    strip_controls(screen)
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .is_some_and(|line| line.starts_with("enter ") && line.contains("· esc "))
}

fn shows_codex_update(screen: &str) -> bool {
    let clean = strip_controls(screen);
    let text = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines = clean.lines();
    let last_option = lines.find(|line| {
        line.trim().trim_start_matches('›').trim_start() == "3. Skip until next version"
    });
    ["Update available", "Update now", "Skip until next version"]
        .iter()
        .all(|label| text.contains(label))
        && clean.lines().any(|line| {
            let line = line.trim().trim_start_matches('›').trim_start();
            matches!(line, "2. Skip" | "Skip")
        })
        && last_option.is_some()
        && lines.all(|line| {
            let line = line.trim();
            line.is_empty() || line == "enter continue · esc skip"
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Changes,
    /// The reviewer could not read the work at all (a limit, a missing folder, a denied command).
    /// It says nothing about the code, so it is never stored as the task's verdict.
    Cannot,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Changes => "changes",
            Self::Cannot => "cannot",
        }
    }
}

/// A line of the agent's own screen, not of its answer: its tip line, the "Worked for 18s" line,
/// the prompt box (`›`, `❯`) and the footer hints (`←`). The pane capture holds them after the
/// last reply, and they would reach the builder as "findings".
fn is_screen_chrome(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with(['›', '❯', '←']) || t.starts_with("└ Tip:") {
        return true;
    }
    // "✻ Churned for 7m 50s" or "Worked for 18s • 9:54 AM": a glyph, a word, `for`, a duration and
    // maybe a timestamp. A leading ASCII bullet ("- Blocks for 5s") makes it a finding instead.
    let mut words = t
        .trim_start_matches(|c: char| !c.is_ascii())
        .split_whitespace();
    let (Some(verb), Some("for"), Some(first)) = (words.next(), words.next(), words.next()) else {
        return false;
    };
    let duration = |w: &str| {
        w.strip_suffix(['h', 'm', 's'])
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    verb.bytes().all(|b| b.is_ascii_alphabetic())
        && duration(first)
        && words
            .find(|w| !duration(w))
            .is_none_or(|w| w.starts_with(['•', '·']))
}

/// Codex's report of a failing hook from the user's own settings (#159): the `• Hook failed`
/// header with its `└` detail line under it. The header alone could be a reviewer's finding.
fn is_failed_hook(line: &str, next: Option<&str>) -> bool {
    line.trim() == "• Hook failed"
        && next.is_some_and(|n| n.trim_start().starts_with('└') && !is_screen_chrome(n))
}

/// Find the reviewer's verdict: the last line that starts with `<tag>:` followed by APPROVE,
/// CHANGES or CANNOT, ignoring leading terminal bullets. The tag is unique per request, so neither the
/// echoed instruction (the tag sits mid-sentence there) nor an earlier round's verdict can match.
/// Returns the verdict and everything after it (the findings).
pub fn parse_verdict(text: &str, tag: &str) -> (Option<Verdict>, String) {
    let lines: Vec<&str> = text.lines().collect();
    let mut found: Option<(usize, Verdict, String)> = None;
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start_matches(|c: char| !c.is_alphanumeric());
        let Some(rest) = t.strip_prefix(tag).and_then(|r| r.strip_prefix(':')) else {
            continue;
        };
        let rest = rest.trim();
        let verdict = if rest.starts_with("APPROVE") {
            Verdict::Approve
        } else if rest.starts_with("CHANGES") {
            Verdict::Changes
        } else if rest.starts_with("CANNOT") {
            Verdict::Cannot
        } else {
            continue;
        };
        let after = rest
            .trim_start_matches(|c: char| c.is_alphabetic())
            .trim()
            .to_string();
        found = Some((i, verdict, after));
    }
    match found {
        None => (None, String::new()),
        Some((i, v, same_line)) => {
            let mut out = vec![same_line];
            let mut rest = lines[i + 1..].iter().peekable();
            while let Some(line) = rest.next() {
                if is_screen_chrome(line) {
                    break;
                }
                // Skip the hook pair but keep reading: findings can follow it.
                if is_failed_hook(line, rest.peek().map(|n| **n)) {
                    rest.next();
                    continue;
                }
                out.push(line.to_string());
            }
            (Some(v), out.join("\n").trim().to_string())
        }
    }
}

fn hex4() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let n = nanos ^ COUNTER.fetch_add(1, Ordering::SeqCst).wrapping_mul(7919) ^ std::process::id();
    format!("{:04x}", n & 0xffff)
}

fn git_head(dir: &Path) -> Result<String, OrchError> {
    crate::git::head(dir).map_err(OrchError::Git)
}

fn dirty_files(dir: &Path) -> Result<Vec<String>, OrchError> {
    crate::git::dirty_files(dir).map_err(OrchError::Git)
}

/// Up to ten leftover files, as git names them, then `and N more`.
fn leftovers(files: &[String]) -> String {
    let mut s = files
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > 10 {
        s.push_str(&format!(" and {} more", files.len() - 10));
    }
    s
}

fn changed_files(dir: &Path, base: &str) -> Result<Vec<String>, OrchError> {
    crate::git::changed_files(dir, base).map_err(OrchError::Git)
}

/// Time for an agent to redraw between two key presses.
const KEY_GAP: Duration = Duration::from_millis(300);

/// Time for an agent to become ready for input after its trust dialog is answered. Measured live
/// (Claude Code 2.1.332): a task prompt sent right after the keys was typed but not submitted.
const TRUST_SETTLE: Duration = Duration::from_secs(3);

fn stalled_reason(who: &str) -> String {
    format!("the {who} did not start working within 5 s of the task prompt")
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

pub(crate) fn task_path(home: &Path, id: &str) -> PathBuf {
    home.join("tasks").join(format!("{id}.json"))
}

pub use crate::store::{save_report, update_report};

/// What a start approval is bound to besides the task text: which agents, the check command and the
/// risk policy the run starts under, as one string for `approval::start_subject`. The agents'
/// arguments are left out on purpose: they can hold a secret, and a digest of a low-entropy secret
/// can be guessed from the report.
pub fn start_policy(cfg: &Config) -> String {
    json!({
        "agents": {"builder": cfg.agents.builder, "reviewer": cfg.agents.reviewer},
        "checks": cfg.checks,
        "policy": cfg.policy,
    })
    .to_string()
}

/// Whether an ID can safely identify a report.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Ids are checked so a crafted id cannot leave the tasks folder.
pub fn load_report(home: &Path, id: &str) -> Result<Report, OrchError> {
    let text = if valid_id(id) {
        crate::events::open_regular(&task_path(home, id))
            .and_then(|mut file| {
                let mut text = String::new();
                file.read_to_string(&mut text)?;
                Ok(text)
            })
            .ok()
    } else {
        None
    };
    let text = text.ok_or_else(|| OrchError::NoTask(id.into()))?;
    Ok(serde_json::from_str(&text)?)
}

/// Every saved report, oldest first (ids start with the start time).
pub fn list_reports(home: &Path) -> Result<Vec<Report>, OrchError> {
    Ok(list_reports_with_ids(home)?
        .into_iter()
        .map(|(_, report)| report)
        .collect())
}

/// Every saved report with its validated filename stem, oldest first.
pub fn list_reports_with_ids(home: &Path) -> Result<Vec<(String, Report)>, OrchError> {
    let dir = home.join("tasks");
    let mut ids: Vec<String> = match std::fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| {
                e.ok()?
                    .file_name()
                    .to_str()?
                    .strip_suffix(".json")
                    .map(String::from)
            })
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    ids.sort();
    ids.into_iter()
        .map(|id| load_report(home, &id).map(|report| (id, report)))
        .collect()
}

pub struct Orchestrator<'a> {
    pub herdr: Herdr,
    pub cfg: &'a Config,
    /// Where tasks and the decision log live (`IGRIS_HOME`).
    pub home: PathBuf,
    /// The `--config` file given on the command line, if any (repeated in the next-step line).
    pub config_path: Option<PathBuf>,
    /// A decision model to use instead of the one `decision.backend` names (tests); `None` takes
    /// it from the config.
    pub judge: Option<&'a dyn Judge>,
}

impl Orchestrator<'_> {
    /// The decision model's answers about the task text, or `None` with the rules backend. A model
    /// that cannot answer is an error: it is never read as a "no".
    fn judged(&self, task: &str) -> Result<Option<Judged>, OrchError> {
        let owned: Box<dyn Judge>;
        let judge: &dyn Judge = match self.judge {
            Some(j) => j,
            None => match self.cfg.decision.backend.as_str() {
                "laya" => {
                    owned = Box::new(LayaJudge::locate(&self.home)?);
                    owned.as_ref()
                }
                "jev" => {
                    owned = Box::new(JevJudge::from_env()?);
                    owned.as_ref()
                }
                _ => return Ok(None),
            },
        };
        let answers = judge.judge(task)?;
        check(&answers)?;
        Ok(Some(Judged::new(judge.name(), &answers)))
    }

    /// Why the risk is high, by cause: a word the rules know, a model that said yes, or a model
    /// that was not sure (it asks then too, and "high" would say more than it knew).
    fn risk_reason(&self, task: &str, paths: &[String], judged: Option<&Judged>) -> String {
        let rules_high = self
            .decisions_for(task, paths, None)
            .iter()
            .any(|d| d.question == "risk" && d.answer == "high");
        if rules_high {
            return "the task mentions a risky word from policy.risky_words".into();
        }
        let Some(j) = judged else {
            return "the rules judged the task risky".into();
        };
        let of = |v: Answer| -> String {
            j.judgments()
                .iter()
                .filter(|x| verdict(x.p_yes) == v)
                .map(|x| format!("{} {:.2}", x.question, x.p_yes))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let yes = of(Answer::Yes);
        if yes.is_empty() {
            format!(
                "the decision model ({}) was unsure, so it asks: {}",
                j.backend,
                of(Answer::Unsettled)
            )
        } else {
            format!(
                "the decision model ({}) judged the task risky: {yes}",
                j.backend
            )
        }
    }

    fn decisions_for(
        &self,
        task: &str,
        paths: &[String],
        judged: Option<&Judged>,
    ) -> Vec<Decision> {
        let js = judged.map(|j| (j.backend.as_str(), j.judgments()));
        decide::decide_with(
            task,
            self.cfg,
            paths,
            js.as_ref().map(|(b, v)| (*b, v.as_slice())),
        )
    }

    fn log_path(&self) -> PathBuf {
        self.home.join("decisions.jsonl")
    }

    fn save(&self, r: &Report) -> Result<(), OrchError> {
        save_report(&self.home, r)
    }

    pub fn load(&self, id: &str) -> Result<Report, OrchError> {
        load_report(&self.home, id)
    }

    pub fn agent_name(r: &Report, who: &str) -> String {
        agent_name_for(&r.id, who)
    }

    pub fn run(&self, repo: &Path, task: &str, approved: bool) -> Result<Report, OrchError> {
        self.run_with_id(repo, task, approved, None)
    }

    pub fn run_with_id(
        &self,
        repo: &Path,
        task: &str,
        approved: bool,
        run_id: Option<&str>,
    ) -> Result<Report, OrchError> {
        self.run_start(repo, task, approved.then_some(Method::Flag), run_id)
    }

    /// Start a task. `approval` is how the owner's yes to start was given (`None`: no yes was
    /// given, and a risky task is held). The method is what was observed, not who the person is.
    pub fn run_start(
        &self,
        repo: &Path,
        task: &str,
        approval: Option<Method>,
        run_id: Option<&str>,
    ) -> Result<Report, OrchError> {
        // Only a yes a person gave starts a risky task: `none_required` and `legacy_unknown` are
        // never a yes, and `signed` is for the remote design, which can verify one; nothing here can.
        if matches!(
            approval,
            Some(Method::NoneRequired | Method::Signed | Method::LegacyUnknown)
        ) {
            return Err(OrchError::Invalid(
                "a start can be approved by a flag or by Home's box only".into(),
            ));
        }
        let approved = approval.is_some();
        if let Some(id) = run_id {
            if !valid_id(id) {
                return Err(OrchError::Invalid("invalid run id".into()));
            }
            match std::fs::symlink_metadata(task_path(&self.home, id)) {
                Ok(_) => {
                    return Err(OrchError::Invalid(format!(
                        "report for run id '{id}' already exists"
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let id = run_id.map(str::to_owned).unwrap_or_else(|| {
            format!(
                "t{}-{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
                hex4()
            )
        });
        let judged = self.judged(task)?;
        let decisions = self.decisions_for(task, &[], judged.as_ref());
        for d in &decisions {
            decide::log_decision(&self.log_path(), &id, d)?;
        }
        let answer = |q: &str| {
            decisions
                .iter()
                .find(|d| d.question == q)
                .map_or(String::new(), |d| d.answer.clone())
        };
        let needs_approval = answer("needs_approval");
        let mut r = Report {
            id: id.clone(),
            task: task.into(),
            status: Status::Running,
            stage: Stage::Build,
            repo: repo.to_path_buf(),
            base: self.cfg.policy.base.clone(),
            branch: format!("igris/{id}"),
            workspace: String::new(),
            worktree: PathBuf::new(),
            panes: Panes::default(),
            files_changed: vec![],
            risky_paths: vec![],
            checks: CheckResult::default(),
            verdict: None,
            findings: String::new(),
            rounds: Rounds::default(),
            decisions,
            reason: String::new(),
            next: String::new(),
            builder_started: false,
            reviewer_started: false,
            pending: None,
            prompt_stalled: false,
            build_tag: None,
            build_head: None,
            commit_tag: None,
            fix_prompt: None,
            fix_tag: None,
            review_tag: None,
            config: self.config_path.clone(),
            waiting: None,
            reviewed_by: None,
            judged,
            reviewed_sha: None,
            review_head: None,
            approved,
            head_sha: None,
            builder: Some(self.cfg.agents.builder.clone()),
            base_sha: None,
            approvals: vec![],
        };
        if needs_approval == "yes" && !approved {
            r.status = Status::NeedsApproval;
            r.reason = self.risk_reason(&r.task, &r.files_changed, r.judged.as_ref());
            let again = r.config.as_ref().map_or(String::new(), |p| {
                format!(" --config {}", crate::herdr::sh_quote(&p.to_string_lossy()))
            });
            r.next = format!(
                "this task looks risky; run it again with --approved{again} to start it ({})",
                r.reason
            );
            self.save(&r)?;
            return Ok(r);
        }
        r.reason = "Workspace setup incomplete".into();
        r.next = "If the run has stopped, start a new igris run.".into();
        self.save(&r)?;
        let wt = match self.herdr.worktree_create(repo, &r.branch, &r.base) {
            Ok(wt) => wt,
            Err(e) => {
                r.status = Status::Failed;
                r.reason = sanitize(&e.to_string());
                r.next = format!(
                    "Workspace setup failed and may have left a worktree or branch {0}; start a new igris run. To clean up, remove any leftover worktree first (`git worktree list`), then run `git branch -D {0}`.",
                    r.branch
                );
                // Preserve the Herdr error even if saving the failure also fails.
                let _ = self.save(&r);
                return Err(e.into());
            }
        };
        r.workspace = wt.workspace_id;
        r.panes.builder = Some(wt.root_pane);
        r.worktree = wt.path;
        r.base_sha = crate::git::run(repo, &["rev-parse", &format!("refs/heads/{}", r.base)])
            .ok()
            .map(|t| t.trim().to_string());
        r.reason.clear();
        r.next.clear();
        // The task starts now: record what was approved to start, and that it was used. A task that
        // needed no yes says so instead of a made-up one. Not before the workspace exists: a setup
        // that failed started nothing.
        self.record_start(&mut r, repo, approval)?;
        self.save(&r)?;
        self.drive(&mut r)?;
        Ok(r)
    }

    fn record_start(
        &self,
        r: &mut Report,
        repo: &Path,
        approval: Option<Method>,
    ) -> Result<(), OrchError> {
        let method = approval.unwrap_or(Method::NoneRequired);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let facts = approval::Facts {
            task: r.id.clone(),
            repo: crate::git::repo_id(repo, &format!("refs/heads/{}", self.cfg.policy.base)),
            target_ref: String::new(),
            base: String::new(),
            commit: String::new(),
            subject: approval::start_subject(&r.task, &start_policy(self.cfg)),
            review_approved: false,
            checks_pass_for_commit: false,
            task_live: true,
        };
        let id = "start-1".to_string();
        let invalid = |e: String| OrchError::Invalid(e);
        approval::append(
            &mut r.approvals,
            approval::Record::Approval(approval::Approval {
                id: id.clone(),
                kind: approval::Kind::Start,
                task: facts.task.clone(),
                repo: facts.repo.clone(),
                target_ref: None,
                base: None,
                commit: None,
                subject: facts.subject.clone(),
                method,
                binding: approval::Binding::Checked,
                issued_at: now,
                expires_at: now + approval::ttl(approval::Kind::Start, method),
            }),
        )
        .map_err(|e| invalid(e.to_string()))?;
        approval::claim(
            &mut r.approvals,
            &id,
            approval::Kind::Start,
            &facts,
            now,
            None,
        )
        .map_err(|e| match e {
            approval::ClaimError::Refused(why) => invalid(format!("start approval: {why}")),
            approval::ClaimError::Invalid(why) => invalid(why.to_string()),
        })?;
        approval::append(
            &mut r.approvals,
            approval::Record::Transition(approval::Transition {
                approval: id,
                phase: approval::Phase::Succeeded,
                at: now,
                intent: None,
                note: Some("run started".into()),
            }),
        )
        .map_err(|e| invalid(e.to_string()))
    }

    /// Continue a blocked or interrupted task from where it stopped.
    pub fn resume(&self, id: &str) -> Result<Report, OrchError> {
        let mut r = self.load(id)?;
        if r.never_started() {
            return Err(OrchError::Invalid(WORKSPACE_SETUP_RESUME_ERROR.into()));
        }
        match r.status {
            Status::Done | Status::Merged => return Ok(r),
            Status::NeedsApproval if r.head_sha.is_some() => {
                return Err(OrchError::Invalid(format!(
                    "task {id} is finished and waits for your yes: read the diff, then run `igris merge {id} --approved`"
                )));
            }
            Status::NeedsApproval => {
                return Err(OrchError::Invalid(format!(
                    "task {id} has not started: run it again with --approved"
                )));
            }
            Status::Failed if r.pending.is_none() => {
                return Err(OrchError::Invalid(format!(
                    "task {id} failed ({}): start a new task",
                    r.reason
                )));
            }
            _ => {}
        }
        // Earlier reports only recorded the stall in the reason.
        if r.status == Status::Blocked
            && !r.prompt_stalled
            && let Some(who) = &r.waiting
            && r.reason.starts_with(&stalled_reason(who))
        {
            r.prompt_stalled = true;
        }
        self.drive(&mut r)?;
        Ok(r)
    }

    /// Like `resume`; with `yes`, first answer the blocked agent's folder-trust dialog, but only
    /// when it is a recorded one (see `trust`) in this task's own worktree. Every other case is
    /// reported as it is, with no key pressed.
    pub fn resume_with(&self, id: &str, yes: bool) -> Result<Report, OrchError> {
        if !yes {
            return self.resume(id);
        }
        let mut r = self.load(id)?;
        if r.never_started() {
            return Err(OrchError::Invalid(WORKSPACE_SETUP_RESUME_ERROR.into()));
        }
        if r.status != Status::Blocked {
            return Err(OrchError::Invalid(format!(
                "task {id} is not blocked: --yes only answers the folder-trust dialog of a blocked task"
            )));
        }
        if let Some(why) = self.press_trust_keys(&r)? {
            r.reason = format!("--yes: {why}");
            r.next = format!(
                "answer it with key presses in the Herdr pane (not a shell command), then run `{}`",
                continue_command(&r)
            );
            self.save(&r)?;
            return Ok(r);
        }
        self.resume(id)
    }

    /// `None` when the keys were pressed and the dialog is gone; otherwise why nothing (more) was
    /// sent.
    fn press_trust_keys(&self, r: &Report) -> Result<Option<String>, OrchError> {
        let Some(who) = r.waiting.as_deref() else {
            return Ok(Some(
                "the report does not say which agent is waiting".into(),
            ));
        };
        let name = Self::agent_name(r, who);
        let info = match self.herdr.agent_info(&name) {
            Ok(i) => i,
            Err(e) => return Ok(Some(format!("cannot ask Herdr about the {who}: {e}"))),
        };
        if !same_dir(&info.cwd, &r.worktree) {
            return Ok(Some(format!(
                "the {who}'s pane is in {}, which is not the task's worktree {}",
                info.cwd.display(),
                r.worktree.display()
            )));
        }
        let screen = match self.herdr.read_visible(&name, 40) {
            Ok(s) => s,
            Err(e) => return Ok(Some(format!("cannot read the {who}'s screen: {e}"))),
        };
        let update = info.kind == "codex" && shows_codex_update(&screen);
        let update_screen = strip_controls(&screen);
        let keys: &[&str] = if update
            && update_screen
                .lines()
                .any(|line| line.trim_start().starts_with("› 1. Update now"))
        {
            &["down", "enter"]
        } else if update
            && update_screen
                .lines()
                .any(|line| line.trim_start() == "› 2. Skip")
        {
            &["enter"]
        } else if let Some(dialog) = trust::match_dialog(&info.kind, &screen) {
            dialog.keys
        } else {
            return Ok(Some(format!(
                "what the {who} ({}) shows is not a recorded folder-trust dialog; on screen: {}",
                info.kind,
                sanitize(&screen)
            )));
        };
        for key in keys {
            if let Err(e) = self.herdr.send_key(&name, key) {
                return Ok(Some(format!(
                    "pressing {key} in the {who}'s pane failed ({e}); check the pane before retrying"
                )));
            }
            std::thread::sleep(KEY_GAP);
        }
        std::thread::sleep(TRUST_SETTLE);
        let still = self.herdr.read_visible(&name, 40).is_ok_and(|s| {
            trust::match_dialog(&info.kind, &s).is_some() || (update && shows_codex_update(&s))
        });
        Ok(still.then(|| {
            format!(
                "the {} dialog is still on screen after pressing {}; nothing more was sent",
                if update {
                    "Codex update"
                } else {
                    "folder-trust"
                },
                keys.join(", ")
            )
        }))
    }

    fn drive(&self, r: &mut Report) -> Result<(), OrchError> {
        r.status = Status::Running;
        r.reason.clear();
        self.save(r)?;
        let resuming_build_commit = r.stage == Stage::Build && r.commit_tag.is_some();
        if r.commit_tag.is_some()
            && self
                .ensure_committed(r, self.cfg.policy.build_timeout_s)?
                .is_some()
        {
            return Ok(());
        }
        if resuming_build_commit {
            r.files_changed = changed_files(&r.worktree, &r.base)?;
            if r.files_changed.is_empty() {
                self.fail(r, "the builder made no changes".into())?;
                return Ok(());
            }
            r.stage = Stage::Review;
            r.commit_tag = None;
            self.save(r)?;
        }
        if r.stage != Stage::Build && !self.resume_fix(r)? {
            return Ok(());
        }
        loop {
            let advanced = match r.stage {
                Stage::Build => self.build(r)?,
                Stage::Review => self.review(r)?,
                Stage::Checks => self.checks(r)?,
                Stage::Report => {
                    // Done means the reviewed commit is the one that was checked, and it is the
                    // tip. A commit that landed since (a check fix, a resumed run) goes to the
                    // reviewer first.
                    if r.reviewed_sha.as_deref() != Some(git_head(&r.worktree)?.as_str()) {
                        r.verdict = None;
                        r.stage = Stage::Review;
                        self.save(r)?;
                        true
                    } else {
                        return self.finish(r);
                    }
                }
            };
            if !advanced {
                return Ok(());
            }
        }
    }

    /// Send `text` to `who` and wait for it to settle. `Ok(false)` means the run stopped and the
    /// report already says why (blocked, failed). When `who` still has an unanswered prompt from a
    /// previous run, wait for that one instead of sending another.
    fn ask(
        &self,
        r: &mut Report,
        who: &'static str,
        text: &str,
        timeout_s: u64,
    ) -> Result<bool, OrchError> {
        self.ask_after_readiness(r, who, text, timeout_s, false)
    }

    fn ask_after_readiness(
        &self,
        r: &mut Report,
        who: &'static str,
        text: &str,
        timeout_s: u64,
        already_ready: bool,
    ) -> Result<bool, OrchError> {
        let name = Self::agent_name(r, who);
        let ms = timeout_s * 1000;
        let resuming = r.pending.as_deref() == Some(who);
        // Review checks startup before choosing a tag or checking for a late verdict.
        if !already_ready && !resuming && who == "builder" && !self.ready_to_prompt(r, who)? {
            return Ok(false);
        }
        if !resuming
            && who == "builder"
            && r.fix_prompt.is_some()
            && r.stage == Stage::Review
            && (r.review_head.as_deref() != Some(git_head(&r.worktree)?.as_str())
                || !dirty_files(&r.worktree)?.is_empty())
        {
            self.discard_fix(r)?;
            return Ok(true);
        }
        let stalled = r.prompt_stalled && r.waiting.as_deref() == Some(who);
        let res = if resuming {
            self.herdr.wait(&name, ms)
        } else {
            if who == "builder"
                && r.stage == Stage::Build
                && r.commit_tag.is_none()
                && (!stalled || r.build_head.is_none())
            {
                r.build_head = Some(git_head(&r.worktree)?);
            }
            if stalled {
                r.prompt_stalled = false;
            }
            r.pending = Some(who.into());
            self.save(r)?;
            self.herdr.prompt(&name, text, ms)
        };
        match res {
            Ok(AgentState::Blocked) => self.blocked(r, who, false),
            Ok(AgentState::Working | AgentState::Unknown) if resuming => {
                r.status = Status::Blocked;
                r.reason = format!("Herdr has not reported the {who} settled");
                r.next = format!("check the pane, then run `{}`", continue_command(r));
                self.save(r)?;
                Ok(false)
            }
            Ok(_) => {
                r.pending = None;
                if who == "builder" {
                    r.fix_prompt = None;
                    r.fix_tag = None;
                    if r.stage == Stage::Build {
                        r.commit_tag
                            .get_or_insert_with(|| format!("COMMIT-{}", hex4()));
                    }
                }
                self.save(r)?;
                Ok(true)
            }
            // Refused before any input was sent, so the prompt is still to be delivered.
            Err(e)
                if !resuming && matches!(e.code.as_str(), "agent_blocked" | "agent_not_ready") =>
            {
                r.pending = None;
                self.blocked(r, who, false)
            }
            // Herdr took the prompt but saw no work within 5 s. It may still produce an answer.
            Err(e) if !resuming && e.code == "agent_prompt_stalled" => {
                r.pending = None;
                self.blocked(r, who, true)
            }
            Err(e) if e.code == "timeout" => {
                let why = format!(
                    "timed out waiting for the {who}; it may still be working: `{}` waits for it",
                    continue_command(r)
                );
                self.fail(r, why)?;
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn wait_for_stalled(&self, r: &mut Report, who: &str) -> Result<bool, OrchError> {
        let name = Self::agent_name(r, who);
        match self
            .herdr
            .wait(&name, self.cfg.policy.build_timeout_s * 1000)
        {
            Ok(AgentState::Idle | AgentState::Done) => return Ok(true),
            Ok(AgentState::Blocked) => return self.blocked(r, who, false),
            Ok(AgentState::Working | AgentState::Unknown) => {}
            Err(e) if e.code == "timeout" => {}
            Err(e) => return Err(e.into()),
        }
        r.status = Status::Blocked;
        r.reason = format!("Herdr has not reported the {who} settled after the prompt stalled");
        r.next = format!("check the pane, then run `{}`", continue_command(r));
        self.save(r)?;
        Ok(false)
    }

    fn ready_to_prompt(&self, r: &mut Report, who: &str) -> Result<bool, OrchError> {
        if self.agent_kind(r, who) != "codex" {
            return Ok(true);
        }
        let name = Self::agent_name(r, who);
        let starting = |screen: &str| {
            screen.lines().any(|line| {
                line.trim_start_matches(|c: char| !c.is_alphanumeric())
                    .strip_prefix("Waiting for startup")
                    .is_some_and(|tail| {
                        tail.trim().is_empty() || tail.trim_start().starts_with("· esc cancel")
                    })
            })
        };
        // Herdr reports Codex idle under its menus (`shows_codex_menu`), so the review prompt is
        // not sent then. Seen for the reviewer; a Codex builder keeps the startup check only.
        let dialog = |screen: &str| {
            who == "reviewer"
                && (trust::match_dialog("codex", screen).is_some()
                    || shows_codex_update(screen)
                    || shows_codex_menu(screen))
        };
        let screen = self.herdr.read_visible(&name, 40).unwrap_or_default();
        if dialog(&screen) {
            return self.blocked(r, who, false);
        }
        if !starting(&screen) {
            return Ok(true);
        }
        std::thread::sleep(TRUST_SETTLE);
        if let Ok(screen) = self.herdr.read_visible(&name, 40) {
            if dialog(&screen) {
                return self.blocked(r, who, false);
            }
            if !starting(&screen) {
                return Ok(true);
            }
        }
        self.blocked_with_startup(r, who, true)
    }

    fn agent_kind(&self, r: &Report, who: &str) -> String {
        let configured = if who == "builder" {
            &self.cfg.agents.builder
        } else {
            &self.cfg.agents.reviewer
        };
        // Herdr knows which agent is in the pane; the configured kind is the fallback.
        self.herdr
            .agent_info(&Self::agent_name(r, who))
            .map(|i| i.kind)
            .ok()
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| configured.clone())
    }

    fn blocked(&self, r: &mut Report, who: &str, prompt_stalled: bool) -> Result<bool, OrchError> {
        self.blocked_with_state(r, who, false, prompt_stalled)
    }

    fn blocked_with_startup(
        &self,
        r: &mut Report,
        who: &str,
        startup: bool,
    ) -> Result<bool, OrchError> {
        self.blocked_with_state(r, who, startup, false)
    }

    fn blocked_with_state(
        &self,
        r: &mut Report,
        who: &str,
        startup: bool,
        prompt_stalled: bool,
    ) -> Result<bool, OrchError> {
        let name = Self::agent_name(r, who);
        let pane = if who == "builder" {
            r.panes.builder.as_deref()
        } else {
            r.panes.reviewer.as_deref()
        };
        let recent = self
            .herdr
            .read(&name, 40)
            .ok()
            .filter(|s| !s.trim().is_empty());
        let mut visible = self.herdr.read_visible(&name, 40).unwrap_or_default();
        if recent.is_none() && visible.trim().is_empty() {
            visible = pane
                .and_then(|pane| {
                    self.herdr
                        .call_text(&["pane", "read", pane, "--source", "visible", "--lines", "40"])
                        .ok()
                })
                .unwrap_or_default();
        }
        let screen = recent.unwrap_or_else(|| visible.clone());
        let kind = self.agent_kind(r, who);
        let seen = sanitize(&screen);
        let seen = if seen.is_empty() {
            "pane contents unavailable"
        } else {
            &seen
        };
        let command = continue_command(r);
        r.status = Status::Blocked;
        if r.waiting.as_deref() != Some(who) {
            r.prompt_stalled = false;
        }
        if prompt_stalled {
            r.prompt_stalled = true;
        }
        r.waiting = Some(who.into());
        let reason = if kind == "codex" && shows_codex_update(&visible) {
            r.next = format!(
                "Codex asks to update; pick Skip in its pane, or update it yourself, then run `{command}`"
            );
            format!("the {who} ({kind}) is waiting for input: Codex asks to update")
        } else if prompt_stalled {
            r.next = format!("look at the pane in Herdr, then run `{command}`");
            if who == "reviewer" || r.build_tag.is_some() || r.fix_tag.is_some() {
                r.next.push_str(": it checks for a reply before retrying");
            }
            stalled_reason(who)
        } else {
            r.next = match trust::match_dialog(&kind, &visible) {
                // Built from fixed fields, never from the screen text.
                Some(d) => {
                    let target = if trust::names_repo_root(&visible) {
                        format!("the repository root {}", r.repo.display())
                    } else {
                        r.worktree.display().to_string()
                    };
                    format!(
                        "{} asks to trust {target}. Answer it in the Herdr pane, or, if the user agrees, run `{command} --yes`",
                        d.label
                    )
                }
                None => format!(
                    "answer it with key presses in the Herdr pane (not a shell command), then run `{command}`"
                ),
            };
            format!("the {who} ({kind}) is waiting for input")
        };
        if startup {
            r.next = format!("wait for the input box, then run `{}`", continue_command(r));
        }
        r.reason = if startup {
            format!("the {who} (Codex) showed Waiting for startup")
        } else {
            format!("{reason}; on screen: {seen}")
        };
        r.checks.tail = screen;
        self.save(r)?;
        Ok(false)
    }

    fn fail(&self, r: &mut Report, reason: String) -> Result<bool, OrchError> {
        r.status = Status::Failed;
        r.reason = reason;
        r.next = format!(
            "see `igris status {}`; the worktree and panes are left open",
            r.id
        );
        self.save(r)?;
        self.outcome(r)?;
        Ok(false)
    }

    fn outcome(&self, r: &Report) -> Result<(), OrchError> {
        let o = json!({"status": r.status, "stage": r.stage, "checks_exit": r.checks.exit,
                       "verdict": r.verdict, "rounds": r.rounds, "reason": r.reason});
        Ok(decide::log_outcome(&self.log_path(), &r.id, &o)?)
    }

    fn reviewed_by(&self) -> String {
        let (b, v) = (&self.cfg.agents.builder, &self.cfg.agents.reviewer);
        if b == v {
            format!("{v} (same agent, new session)")
        } else {
            v.clone()
        }
    }

    /// Start `who`'s agent in its pane. `Ok(false)`: blocked at startup (folder trust, most often).
    fn start(&self, r: &mut Report, who: &'static str) -> Result<bool, OrchError> {
        let (kind, args, pane) = if who == "builder" {
            (
                &self.cfg.agents.builder,
                self.cfg.agents.builder_args.clone(),
                r.panes.builder.clone(),
            )
        } else {
            (
                &self.cfg.agents.reviewer,
                self.cfg.agents.reviewer_args(),
                r.panes.reviewer.clone(),
            )
        };
        let pane = pane.expect("pane is created before its agent starts");
        match self
            .herdr
            .start_agent(&Self::agent_name(r, who), kind, &pane, &args)
        {
            Ok(_) => {}
            // The agent is registered but waiting for input; once the user answers, it is ready.
            Err(e) if e.code == "agent_not_ready" => {
                self.mark_started(r, who);
                return self.blocked(r, who, false);
            }
            Err(e) => return Err(e.into()),
        }
        self.mark_started(r, who);
        self.save(r)?;
        Ok(true)
    }

    fn mark_started(&self, r: &mut Report, who: &str) {
        if who == "builder" {
            r.builder_started = true;
        } else {
            r.reviewer_started = true;
            // Record who is reviewing now: a later `continue` may run with a changed config.
            r.reviewed_by.get_or_insert_with(|| self.reviewed_by());
        }
    }

    fn build(&self, r: &mut Report) -> Result<bool, OrchError> {
        let timeout = self.cfg.policy.build_timeout_s;
        if !r.builder_started && !self.start(r, "builder")? {
            return Ok(false);
        }
        let stalled = r.prompt_stalled && r.waiting.as_deref() == Some("builder");
        if stalled && !self.wait_for_stalled(r, "builder")? {
            return Ok(false);
        }
        let legacy = stalled && r.build_tag.is_none();
        let base_head = if legacy {
            Some(
                crate::git::run(&r.worktree, &["rev-parse", "--verify", &r.base])
                    .map_err(OrchError::Git)?
                    .trim()
                    .to_string(),
            )
        } else {
            None
        };
        let head = git_head(&r.worktree)?;
        let legacy_committed = legacy
            && r.build_head.is_some()
            && dirty_files(&r.worktree)?.is_empty()
            && r.build_head.as_ref() != Some(&head);
        let late_done = legacy_committed
            || stalled
                && r.build_tag
                    .as_deref()
                    .is_some_and(|tag| self.builder_replied_done(r, tag));
        let expected_head = if legacy && r.build_head.is_none() {
            base_head.clone()
        } else {
            r.build_head.clone()
        };
        if stalled
            && !late_done
            && !self.build_fresh(r, expected_head, legacy, base_head.as_deref())?
        {
            return Ok(false);
        }
        if !late_done {
            if legacy {
                if r.build_head.is_none() {
                    r.build_head = Some(head.clone());
                    self.save(r)?;
                }
                // Twice: a failed screen read looks ready, so the second read is the last startup wait
                // before the freshness check; `ask` then skips its own wait.
                if !self.ready_to_prompt(r, "builder")? || !self.ready_to_prompt(r, "builder")? {
                    return Ok(false);
                }
            }
            if legacy && !self.build_fresh(r, Some(head), true, base_head.as_deref())? {
                return Ok(false);
            }
            let tag = r
                .build_tag
                .get_or_insert_with(|| format!("BUILD-{}", hex4()));
            let card = format!(
                "Task: {}\n\nWork only in this worktree (branch {}). Make the change and commit it on this branch (do not push). Finish your reply with a line that starts with {tag}: and then the word DONE.",
                r.task, r.branch
            );
            if !self.ask_after_readiness(r, "builder", &card, timeout, legacy)? {
                if legacy && r.reason.contains("showed Waiting for startup") {
                    r.build_tag = None;
                    self.save(r)?;
                }
                return Ok(false);
            }
        }
        r.build_tag = None;
        r.build_head = None;
        r.prompt_stalled = false;
        r.commit_tag
            .get_or_insert_with(|| format!("COMMIT-{}", hex4()));
        self.save(r)?;
        if let Some(stop) = self.ensure_committed(r, timeout)? {
            return Ok(stop);
        }
        r.files_changed = changed_files(&r.worktree, &r.base)?;
        if r.files_changed.is_empty() {
            return self.fail(r, "the builder made no changes".into());
        }
        r.stage = Stage::Review;
        r.commit_tag = None;
        self.save(r)?;
        Ok(true)
    }

    fn build_fresh(
        &self,
        r: &mut Report,
        expected_head: Option<String>,
        legacy: bool,
        base_head: Option<&str>,
    ) -> Result<bool, OrchError> {
        if expected_head.as_deref() == Some(git_head(&r.worktree)?.as_str())
            && dirty_files(&r.worktree)?.is_empty()
        {
            return Ok(true);
        }
        if legacy && r.build_head.is_none() {
            r.build_head = base_head.map(str::to_owned);
        }
        r.status = Status::Blocked;
        r.reason =
            "the worktree changed or its original state is unavailable, and the build completion reply is missing"
                .into();
        r.next = if legacy {
            format!(
                "commit or discard the worktree changes, then run `{}`",
                continue_command(r)
            )
        } else {
            format!(
                "check the builder's work and add its completion reply in Herdr, then run `{}`",
                continue_command(r)
            )
        };
        self.save(r)?;
        Ok(false)
    }

    fn builder_replied_done(&self, r: &Report, tag: &str) -> bool {
        let prefix = format!("{tag}:");
        self.herdr
            .read(&Self::agent_name(r, "builder"), 300)
            .is_ok_and(|out| {
                out.lines().any(|line| {
                    let line = line
                        .trim_start()
                        .trim_start_matches(['●', '•', '⏺'])
                        .trim_start();
                    line.strip_prefix(&prefix)
                        .and_then(|tail| {
                            let trimmed = tail.trim_start();
                            (trimmed.len() < tail.len()).then_some(trimmed)
                        })
                        .and_then(|tail| tail.strip_prefix("DONE"))
                        .is_some_and(|tail| {
                            tail.chars()
                                .next()
                                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
                        })
                })
            })
    }

    /// The builder's work must be committed before anything reads it: one reminder, then the task
    /// fails. `Some(v)` is the answer the caller returns (blocked or failed); `None` means clean.
    /// Run before every review and every check, so a fix round cannot slip past it.
    fn ensure_committed(&self, r: &mut Report, timeout: u64) -> Result<Option<bool>, OrchError> {
        let mut reminder_done = false;
        if r.commit_tag.is_some() && r.pending.as_deref() == Some("builder") {
            if !self.ask(r, "builder", "", timeout)? {
                return Ok(Some(false));
            }
            if r.stage != Stage::Build {
                r.commit_tag = None;
            }
        } else if r.commit_tag.is_some()
            && r.prompt_stalled
            && r.waiting.as_deref() == Some("builder")
        {
            if !self.wait_for_stalled(r, "builder")? {
                return Ok(Some(false));
            }
            let replied = r
                .commit_tag
                .as_deref()
                .is_some_and(|tag| self.builder_replied_done(r, tag));
            reminder_done = replied;
            if replied && r.stage != Stage::Build {
                r.commit_tag = None;
            }
            r.prompt_stalled = false;
        }
        let dirty = dirty_files(&r.worktree)?;
        if dirty.is_empty() {
            if r.stage != Stage::Build {
                r.commit_tag = None;
            }
            self.save(r)?;
            return Ok(None);
        }
        if reminder_done {
            let why = format!(
                "the builder left uncommitted changes: {}",
                leftovers(&dirty)
            );
            return self.fail(r, why).map(Some);
        }
        let tag = r
            .commit_tag
            .get_or_insert_with(|| format!("COMMIT-{}", hex4()));
        let nudge = format!(
            "You left uncommitted changes: {}. Commit your work with git commit (do not push), or add generated files to .gitignore. Finish your reply with a line that starts with {tag}: and then the word DONE.",
            leftovers(&dirty)
        );
        if !self.ask(r, "builder", &nudge, timeout)? {
            return Ok(Some(false));
        }
        if r.stage != Stage::Build {
            r.commit_tag = None;
        }
        let still = dirty_files(&r.worktree)?;
        if still.is_empty() {
            return Ok(None);
        }
        let why = format!(
            "the builder left uncommitted changes: {}",
            leftovers(&still)
        );
        self.fail(r, why).map(Some)
    }

    fn verdict(&self, r: &Report, tag: &str) -> Result<(Option<Verdict>, String), OrchError> {
        let out = self.herdr.read(&Self::agent_name(r, "reviewer"), 300)?;
        Ok(parse_verdict(&out, tag))
    }

    fn review(&self, r: &mut Report) -> Result<bool, OrchError> {
        let timeout = self.cfg.policy.build_timeout_s;
        if r.panes.reviewer.is_none() {
            let from = r.panes.builder.clone().expect("builder pane exists");
            r.panes.reviewer = Some(self.herdr.split(&from, &r.worktree, "right")?);
            self.save(r)?;
        }
        if !r.reviewer_started && !self.start(r, "reviewer")? {
            return Ok(false);
        }
        loop {
            if r.prompt_stalled
                && r.waiting.as_deref() == Some("reviewer")
                && !self.wait_for_stalled(r, "reviewer")?
            {
                return Ok(false);
            }
            // A fix round may have left work uncommitted: the reviewer reads what is committed.
            if r.pending.as_deref() != Some("reviewer")
                && let Some(stop) = self.ensure_committed(r, timeout)?
            {
                return Ok(stop);
            }
            if r.pending.as_deref() != Some("reviewer") && !self.ready_to_prompt(r, "reviewer")? {
                return Ok(false);
            }
            // Keep the tag and commit from the stalled request when that review arrived late.
            let (mut verdict, mut findings) = (None, String::new());
            if r.prompt_stalled
                && r.waiting.as_deref() == Some("reviewer")
                && let (Some(tag), Some(head)) = (&r.review_tag, &r.review_head)
                && *head == git_head(&r.worktree)?
            {
                (verdict, findings) = self.verdict(r, tag).unwrap_or_default();
            }
            if verdict.is_none() {
                let tag = match (r.pending.as_deref(), &r.review_tag) {
                    (Some("reviewer"), Some(t)) => t.clone(),
                    _ => {
                        let t = format!("VERDICT-{}", hex4());
                        r.review_tag = Some(t.clone());
                        r.review_head = Some(git_head(&r.worktree)?);
                        t
                    }
                };
                let prompt = format!(
                    "Review the changes on this branch: run `git diff {} --` and read the changed files. This is a read-only review: do not edit, create or delete anything.\n\nFinish your reply with one line that starts with {tag}: and then the word APPROVE or the word CHANGES. If you ask for changes, list each finding on the lines after it. If you cannot read or review the work at all (a usage limit, a folder that does not exist, commands that are denied), use the word CANNOT instead and say why after it.",
                    r.base
                );
                if !self.ask(r, "reviewer", &prompt, timeout)? {
                    return Ok(false);
                }
                (verdict, findings) = self.verdict(r, &tag)?;
                if verdict.is_none() {
                    let again = format!(
                        "Reply with only your verdict: one line that starts with {tag}: and then the word APPROVE, the word CHANGES or the word CANNOT, followed by your findings or your reason."
                    );
                    if !self.ask(r, "reviewer", &again, timeout)? {
                        return Ok(false);
                    }
                    (verdict, findings) = self.verdict(r, &tag)?;
                }
            } else {
                r.prompt_stalled = false;
            }
            let Some(verdict) = verdict else {
                // Say what the pane shows (a usage limit, an update prompt) without guessing which.
                let seen = sanitize(
                    &self
                        .herdr
                        .read(&Self::agent_name(r, "reviewer"), 40)
                        .unwrap_or_default(),
                );
                let why = if seen.is_empty() {
                    "the reviewer gave no verdict".to_string()
                } else {
                    format!("the reviewer gave no verdict; on screen: {seen}")
                };
                return self.fail(r, why);
            };
            if verdict == Verdict::Cannot {
                return self.reviewer_cannot(r, &findings);
            }
            r.verdict = Some(verdict.as_str().into());
            // Normally set when the reviewer started; a task started before this field existed gets
            // it here.
            r.reviewed_by.get_or_insert_with(|| self.reviewed_by());
            r.findings = findings;
            if verdict == Verdict::Approve {
                let head = git_head(&r.worktree)?;
                if r.review_head.as_deref() != Some(head.as_str()) {
                    // The branch moved while the reviewer was reading: the approval is for a
                    // commit that is no longer the tip. Read it again.
                    r.verdict = None;
                    if r.rounds.review >= self.cfg.policy.max_review_rounds {
                        return self.fail(
                            r,
                            "the branch kept moving while the reviewer read it".into(),
                        );
                    }
                    r.rounds.review += 1;
                    self.save(r)?;
                    continue;
                }
                r.reviewed_sha = Some(head);
                r.stage = Stage::Checks;
                self.save(r)?;
                return Ok(true);
            }
            if r.rounds.review >= self.cfg.policy.max_review_rounds {
                let why = format!(
                    "the reviewer still asks for changes after {} fix rounds",
                    r.rounds.review
                );
                return self.fail(r, why);
            }
            r.rounds.review += 1;
            r.fix_prompt = Some(format!(
                "A reviewer asked for changes. Fix these findings and commit your work.\n\n{}",
                r.findings
            ));
            self.save(r)?;
            if !self.send_fix(r)? {
                return Ok(false);
            }
            r.files_changed = changed_files(&r.worktree, &r.base)?;
            self.save(r)?;
        }
    }

    /// The reviewer said it cannot review. That is not a request for changes: it spends no fix
    /// round and never reaches the builder. The task waits, and `continue` asks the reviewer again.
    fn reviewer_cannot(&self, r: &mut Report, why: &str) -> Result<bool, OrchError> {
        let seen = sanitize(why);
        r.status = Status::Blocked;
        r.waiting = Some("reviewer".into());
        r.prompt_stalled = false;
        r.verdict = None;
        r.findings = String::new();
        r.reason = if seen.is_empty() {
            "the reviewer said it cannot review, and gave no reason".into()
        } else {
            format!("the reviewer cannot review: {seen}")
        };
        r.next = format!(
            "fix what the reviewer names (a limit, a folder, a denied command), then run `{}`: it asks the reviewer again",
            continue_command(r)
        );
        self.save(r)?;
        Ok(false)
    }

    fn checks(&self, r: &mut Report) -> Result<bool, OrchError> {
        if r.panes.checks.is_none() {
            let from = r
                .panes
                .reviewer
                .clone()
                .or_else(|| r.panes.builder.clone())
                .expect("a pane exists");
            r.panes.checks = Some(self.herdr.split(&from, &r.worktree, "down")?);
            self.save(r)?;
        }
        let pane = r.panes.checks.clone().expect("just created");
        let secs = self.cfg.checks.timeout_s;
        loop {
            if let Some(stop) = self.ensure_committed(r, self.cfg.policy.build_timeout_s)? {
                return Ok(stop);
            }
            let (code, tail) =
                self.herdr
                    .run_check(&pane, &self.cfg.checks.command, secs * 1000)?;
            r.checks = CheckResult {
                exit: code,
                tail: tail.clone(),
            };
            self.save(r)?;
            match code {
                Some(0) => {
                    // A check that rewrites tracked files passed on code the branch does not hold.
                    let changed: Vec<String> = dirty_files(&r.worktree)?
                        .into_iter()
                        .filter(|e| !e.starts_with("??"))
                        .collect();
                    if !changed.is_empty() {
                        let why =
                            format!("the check changed tracked files: {}", leftovers(&changed));
                        return self.fail(r, why);
                    }
                    r.stage = Stage::Report;
                    self.save(r)?;
                    return Ok(true);
                }
                None => {
                    return self.fail(
                        r,
                        format!("the check timed out after {secs}s; its pane is left open"),
                    );
                }
                Some(n) => {
                    if r.rounds.fix >= self.cfg.policy.max_fix_rounds {
                        let why = format!(
                            "the checks still fail (exit {n}) after {} fix rounds",
                            r.rounds.fix
                        );
                        return self.fail(r, why);
                    }
                    r.rounds.fix += 1;
                    r.fix_prompt = Some(format!(
                        "The check `{}` failed with exit {n}. Last output:\n{}\n\nFix it and commit your work.",
                        self.cfg.checks.command,
                        last_lines(&tail, 60)
                    ));
                    self.save(r)?;
                    if !self.send_fix(r)? {
                        return Ok(false);
                    }
                }
            }
        }
    }

    fn resume_fix(&self, r: &mut Report) -> Result<bool, OrchError> {
        if r.pending.as_deref() == Some("builder") {
            return self.ask(r, "builder", "", self.cfg.policy.build_timeout_s);
        }
        if r.fix_prompt.is_none() {
            return Ok(true);
        }
        if r.prompt_stalled && r.waiting.as_deref() == Some("builder") {
            if !self.wait_for_stalled(r, "builder")? {
                return Ok(false);
            }
            if let Some(tag) = &r.fix_tag
                && self.builder_replied_done(r, tag)
            {
                r.fix_prompt = None;
                r.fix_tag = None;
                r.prompt_stalled = false;
                self.save(r)?;
                return Ok(true);
            }
            // A missing reply (including a failed read or an older untagged fix) needs fresh evidence.
        }
        if r.stage == Stage::Review
            && r.review_head.as_deref() == Some(git_head(&r.worktree)?.as_str())
            && dirty_files(&r.worktree)?.is_empty()
        {
            return self.send_fix(r);
        }

        // The check result can change even at the same HEAD. Run the stage again to get fresh
        // findings or check output, and release the round reserved for the discarded prompt.
        self.discard_fix(r)?;
        Ok(true)
    }

    fn discard_fix(&self, r: &mut Report) -> Result<(), OrchError> {
        if r.stage == Stage::Review {
            r.rounds.review = r.rounds.review.saturating_sub(1);
            r.verdict = None;
            r.findings.clear();
        } else {
            r.rounds.fix = r.rounds.fix.saturating_sub(1);
        }
        r.fix_prompt = None;
        r.fix_tag = None;
        r.prompt_stalled = false;
        self.save(r)?;
        Ok(())
    }

    fn send_fix(&self, r: &mut Report) -> Result<bool, OrchError> {
        let body = r.fix_prompt.as_deref().expect("a fix is queued");
        let tag = r.fix_tag.get_or_insert_with(|| format!("FIX-{}", hex4()));
        let prompt = format!(
            "{body}\n\nFinish your reply with a line that starts with {tag}: and then the word DONE."
        );
        self.ask(r, "builder", &prompt, self.cfg.policy.build_timeout_s)
    }

    fn finish(&self, r: &mut Report) -> Result<(), OrchError> {
        r.files_changed = changed_files(&r.worktree, &r.base)?;
        r.decisions = self.decisions_for(&r.task, &r.files_changed, r.judged.as_ref());
        // The model's raw answers were logged once, at the start.
        for d in r.decisions.iter().filter(|d| d.source.starts_with("rules")) {
            decide::log_decision(&self.log_path(), &r.id, d)?;
        }
        let high = r
            .decisions
            .iter()
            .any(|d| d.question == "risk" && d.answer == "high");
        // The commit that was reviewed and checked, not whatever HEAD is by now.
        r.head_sha = Some(match &r.reviewed_sha {
            Some(reviewed) => reviewed.clone(),
            None => git_head(&r.worktree)?,
        });
        // The paths are only known now. A yes given before the work (`--approved`) covered the
        // task, never these paths, so risky paths hold the work for a second yes either way.
        // They are read twice, from the worktree as it is and from the commit being recorded, and
        // a path risky in either holds the work; a commit that cannot be read holds it too.
        let files = decide::risky_files(self.cfg, &r.files_changed);
        let at_head: Option<Vec<String>> = r.head_sha.as_deref().and_then(|sha| {
            let base = crate::git::run(&r.worktree, &["merge-base", &r.base, sha]).ok()?;
            let changed = crate::git::changed_files_at(&r.worktree, base.trim(), sha).ok()?;
            Some(decide::risky_files(self.cfg, &changed))
        });
        let hold = if r.approved {
            !files.is_empty() || at_head.as_ref().is_none_or(|v| !v.is_empty())
        } else {
            high
        };
        if hold {
            // The work is finished and checked, but the owner has not said yes to this commit:
            // the yes is the merge flag.
            r.risky_paths = at_head.clone().unwrap_or_default();
            let shown = if files.is_empty() {
                at_head.clone().unwrap_or_default()
            } else {
                files
            };
            r.reason = if r.approved && at_head.is_none() && shown.is_empty() {
                "you approved starting this task, but the paths of its final commit could not be checked".into()
            } else if shown.is_empty() {
                self.risk_reason(&r.task, &r.files_changed, r.judged.as_ref())
            } else if r.approved {
                format!(
                    "you approved starting this task, not these risky paths: {}",
                    leftovers(&shown)
                )
            } else {
                format!("the work touches risky paths: {}", leftovers(&shown))
            };
            r.status = Status::NeedsApproval;
            r.next = format!(
                "read the diff, then run `igris merge {} --approved` to land it ({})",
                r.id, r.reason
            );
        } else {
            r.status = Status::Done;
            r.next = format!(
                "igris merge {}{}",
                r.id,
                if high {
                    " (high risk: read the diff before you merge)"
                } else {
                    ""
                }
            );
        }
        self.save(r)?;
        self.outcome(r)
    }
}

#[cfg(test)]
mod codex_menu_tests {
    use super::shows_codex_menu;

    #[test]
    fn codex_menus_are_seen_and_its_input_box_is_not() {
        for menu in [
            include_str!("../tests/fixtures/herdr/codex-trust-root.txt"),
            include_str!("../tests/fixtures/herdr/codex-update.txt"),
            include_str!("../tests/fixtures/herdr/codex-hooks.txt"),
        ] {
            assert!(shows_codex_menu(menu), "{menu}");
        }
        for ready in [
            "\u{203a} Ask Codex to do anything\n\n  GPT-6-Astra default\n  \u{2190} for agents \u{b7} ? for shortcuts\n",
            "GPT-6-Astra default\nWaiting for startup  \u{b7} esc cancel\n",
            "",
        ] {
            assert!(!shows_codex_menu(ready), "{ready}");
        }
    }
}
