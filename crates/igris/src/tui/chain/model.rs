//! The chain's state and rules, with no drawing and no I/O: what is asked, what the defaults are,
//! what a re-scan does to the answers.
use crate::catalog::{Tool, tool};
use crate::tui::apply::DiffLine;
use crate::tui::connect::{Act, is_local, methods_for};
use crate::tui::input::{Input, InputEvent};
use crate::tui::install::{Offer, install_offer, quote_cmd};
use crate::tui::verify_screen::{chosen_of, has_check};
use igris_detect::{Agent, Login, Snapshot};
use ratatui::crossterm::event::KeyEvent;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Step {
    /// Herdr is missing: nothing to ask until it is installed.
    #[default]
    Workspace,
    Builder,
    Reviewer,
    /// Who judges the task text: the built-in rules, Laya on this machine, or Jev (hosted).
    Decision,
    /// How requests reach IGRIS: a chat assistant, or the command line only.
    Assistant,
    /// How to get the `subject` agent installed (or why IGRIS cannot do it).
    Install,
    /// Make the `subject` agent ready: wait for its install, log in, check it live.
    Connect,
    /// The command that proves the work is done, and the paths that need a human.
    Pipeline,
    /// A live check of every tool chosen so far.
    Verify,
    /// The exact change to `igris.toml`, where it goes, and one write.
    Link,
    /// A sample task on a throwaway repository, and the doctor's checks beside it.
    Test,
    /// Done: the exact next commands. Nothing is asked.
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Ready,
    /// Usable, but not proven (the login could not be read).
    Warn,
    /// The user must do something first (log in).
    Step,
    /// Listed, but cannot be chosen yet (not installed).
    Dim,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub note: String,
    pub mark: Mark,
    pub warn: Option<String>,
    /// The words of the call to action; `None` means `Use <label>`.
    pub cta: Option<String>,
}

/// What a choice asks the app to run. The model never runs anything itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// Refresh detection after a tool is chosen.
    Rescan,
    /// The tool's verified install command, as a background job.
    Install(&'static str),
    /// Put the tool's install command on the clipboard (it needs administrator rights).
    Copy(&'static str),
    /// The tool's live check.
    Check(&'static str),
    /// The live check of every tool that has no result yet.
    CheckAll,
    /// The tool's own login command, on the user's terminal.
    Attach(&'static [&'static str]),
    /// Open the masked field for a tool's fixed store-the-key command.
    EnterKey(&'static str, &'static [&'static str]),
    /// Plan the change to `igris.toml` from the chain's answers again.
    Plan,
    /// Write the planned change; the app plans it once more first, so the file shown is the file written.
    Apply,
    /// Plan the change for the other place (this repository or the user config folder).
    Switch,
    /// Drop an unreadable `igris.toml` and start from the defaults.
    StartFresh,
    /// The file matches: plan once more, and end Link only if it still does.
    Confirm,
    /// Run the sample task on a throwaway repository (one run at a time).
    Sample,
    /// Carry on the blocked sample task after the user answered its agent in the pane.
    Resume,
    /// Leave Test: remove a throwaway repository that a blocked run kept.
    Finish,
}

/// How the Test question ended, for the history and the Done headline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tried {
    #[default]
    Skipped,
    Passed,
    Failed,
}

/// What the Test question shows, read from the engines by `State` (a read model like `work`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TestView {
    /// The doctor's checks have a result.
    pub checked: bool,
    /// The checks that fail, with their own fix text: shown, never a stop.
    pub failing: Vec<(String, String)>,
    pub sample_running: bool,
    /// What the sample task ended with, in words.
    pub sample: Option<Result<String, String>>,
    /// The sample task waits for an answer in an agent's pane (its task is kept).
    pub waiting: bool,
    /// The throwaway folder the sample could not remove: the note to delete it by hand.
    pub left_behind: Option<String>,
}

/// The change the Link question shows, planned by the app from the chain's answers (a read
/// model like `work`: the model never reads or writes a file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkView {
    pub path: String,
    /// The file goes in this repository (else the user's config folder).
    pub in_repo: bool,
    /// The other place in words, `None` when there is no other place.
    pub other: Option<&'static str>,
    /// The file exists already.
    pub existed: bool,
    /// The file already holds exactly this.
    pub same: bool,
    pub diff: Vec<DiffLine>,
    /// Why there is nothing to write yet, in words.
    pub problems: Vec<String>,
    /// The existing file cannot be read as an `igris.toml`.
    pub broken: bool,
    /// The last write: what was written, or why it failed.
    pub outcome: Option<Result<String, String>>,
    /// The file goes to the user config, but this repository has its own `igris.toml`, which is
    /// loaded first: the write would not change how this repository runs.
    pub shadowed: bool,
}

/// What the install and check engines are doing for one agent (built by `State`).
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    Installing { secs: u64 },
    InstallFailed { reason: String, fix: Option<String> },
    InstallDone,
    Checking { secs: u64 },
    Passed { ms: u64 },
    CheckFailed { reason: String, fix: Option<String> },
}

pub type WorkMap = HashMap<String, Work>;

/// A check command the Pipeline question proposes, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub command: String,
    pub why: String,
}

/// What one tool's row on the Verify question says.
#[derive(Debug, Clone, PartialEq)]
pub enum VerifyState {
    Unchecked,
    Running {
        secs: u64,
    },
    Passed {
        ms: u64,
    },
    Failed,
    /// The tool has no live check and is installed.
    Installed,
}

/// One chosen tool on the Verify question.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyRow {
    pub id: &'static str,
    pub name: &'static str,
    pub roles: Vec<&'static str>,
    /// Herdr, the builder and the reviewer: the pipeline cannot run without them.
    pub required: bool,
    pub state: VerifyState,
}

impl VerifyRow {
    /// Whether this tool no longer holds the chain back.
    pub fn clear(&self) -> bool {
        matches!(
            self.state,
            VerifyState::Passed { .. } | VerifyState::Installed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChainUi {
    pub step: Step,
    /// Tools on `PATH` that the scan has no field for (OpenClaw).
    pub extra: std::collections::BTreeSet<&'static str>,
    pub builder: Option<String>,
    pub reviewer: Option<String>,
    /// `rules`, `laya` or `jev`: the answer of the Decision question.
    pub decision: Option<String>,
    /// `cli` (no assistant) or `hermes`.
    pub assistant: Option<String>,
    /// The question the `Install` question was opened from, so Back returns to it.
    pub from: Step,
    pub cursor: usize,
    /// The agent the `Install` or `Connect` question is about.
    pub subject: Option<String>,
    /// A line shown in the note box (for example where to put an API key, or why nothing was typed).
    pub hint: Option<String>,
    /// The check command answered on the Pipeline question.
    pub check: Option<String>,
    /// The Verify question was answered: every chosen tool is clear.
    pub verified: bool,
    /// The field of "Type my own command", while it is open.
    pub typing: Option<Input>,
    /// What the Pipeline question proposes; `State` sets it from `igris.toml` and the repository.
    pub proposals: Vec<Proposal>,
    /// The paths that need a human first, shown on the Pipeline question; `State` sets it.
    pub risky: Vec<String>,
    /// The change to `igris.toml`; `State` plans it after every key on the Link question.
    pub link: Option<LinkView>,
    /// The Link question was answered: the file is written or already matches.
    pub linked: bool,
    /// The Test question was answered: the sample passed, was skipped, or the user finished without it.
    pub tested: bool,
    /// How Test ended.
    pub tried: Tried,
    /// Link wrote `igris.toml` into this repository in this session: the file stays uncommitted
    /// until the user commits it, however often Link is visited again.
    pub wrote_repo: bool,
    /// The doctor's checks and the sample task; `State` sets it before every key and frame.
    pub test: TestView,
    /// The first diff line shown.
    pub scroll: usize,
    /// How many diff lines the last frame showed (the drawing sets it), so a page never skips one.
    pub window: std::cell::Cell<usize>,
    /// What the engines are doing; `State` sets it before every key, scan result and frame.
    pub work: WorkMap,
}

impl ChainUi {
    pub fn new() -> Self {
        Self::default()
    }
    /// After every scan: skip Workspace once Herdr is found, drop answers whose agent is gone (and
    /// every later one) unless its install is running, route to what still needs attention, and
    /// put the cursor on the default.
    pub fn settle(&mut self, snap: &Snapshot) {
        if !snap.herdr.found {
            let (work, proposals, risky) = (
                std::mem::take(&mut self.work),
                std::mem::take(&mut self.proposals),
                std::mem::take(&mut self.risky),
            );
            *self = Self::default();
            (self.work, self.proposals, self.risky) = (work, proposals, risky);
            return;
        }
        if self.step == Step::Workspace {
            self.step = Step::Assistant;
        }
        let here = |k: &str| {
            snap.agents.iter().any(|a| a.kind == k && a.found)
                || matches!(
                    self.work.get(k),
                    Some(Work::Installing { .. } | Work::InstallDone | Work::InstallFailed { .. })
                )
        };
        if self.assistant.as_deref() == Some("hermes") && !here("hermes") {
            self.assistant = None;
            self.builder = None;
            self.reviewer = None;
            self.step = Step::Assistant;
            self.subject = None;
            self.verified = false;
            self.linked = false;
            self.tested = false;
            self.link = None;
        } else if self.builder.as_deref().is_some_and(|b| !here(b)) {
            self.builder = None;
            self.reviewer = None;
            self.step = Step::Builder;
            self.subject = None;
            self.verified = false;
            self.linked = false;
            self.tested = false;
            self.link = None;
        } else if self.reviewer.as_deref().is_some_and(|r| !here(r)) {
            self.reviewer = None;
            self.step = Step::Reviewer;
            self.subject = None;
            self.verified = false;
            self.linked = false;
            self.tested = false;
            self.link = None;
        }
        let lost = match self.decision.as_deref() {
            Some("laya") => !snap.decision.laya.found,
            Some("jev") => !snap.decision.jev.key,
            _ => false,
        };
        if lost {
            // The chosen backend can no longer run: the question is asked again, and what was
            // answered after it is asked again too.
            self.decision = None;
            self.check = None;
            self.verified = false;
            self.linked = false;
            self.tested = false;
            self.link = None;
        }
        if self.step == Step::Install
            && self.subject.as_deref().is_some_and(|k| {
                snap.agents.iter().any(|a| a.kind == k && a.found)
                    || (k == "laya" && snap.decision.laya.found)
                    || self.extra.contains(k)
            })
        {
            // It was installed by hand and the scan found it: back to the list.
            self.subject = None;
            self.step = self.from;
        }
        self.route(snap);
        // The field belongs to the Pipeline question: a scan that sends the user elsewhere closes it.
        if self.step != Step::Pipeline {
            self.typing = None;
        }
        self.reset_cursor(snap);
    }

    /// When both questions are answered, the first agent that still needs something becomes the
    /// `Connect` question; with none, the chain is at its end.
    fn route(&mut self, snap: &Snapshot) {
        if self.assistant.is_none()
            || self.builder.is_none()
            || self.reviewer.is_none()
            || self.step == Step::Install
        {
            return;
        }
        let ids = [
            self.assistant.clone().filter(|a| a != "cli"),
            self.builder.clone(),
            self.reviewer.clone(),
        ];
        let assistant = self.assistant.as_deref();
        match ids.into_iter().flatten().find(|k| {
            if Some(k.as_str()) == assistant {
                self.assistant_needs_attention(snap, k)
            } else {
                self.needs_attention(snap, k)
            }
        }) {
            Some(k) => {
                self.step = Step::Connect;
                self.subject = Some(k);
            }
            None => {
                self.subject = None;
                // The agents are settled: the question is the first one after them that has no
                // answer, so a scan or a finished check never throws the user back or forward.
                let first = self.first_open();
                if self.step != first {
                    self.step = first;
                    self.hint = None;
                }
            }
        }
    }

    /// The first question after the agents that has no answer yet.
    fn first_open(&self) -> Step {
        if self.decision.is_none() {
            Step::Decision
        } else if self.check.is_none() {
            Step::Pipeline
        } else if !self.verified {
            Step::Verify
        } else if !self.linked {
            Step::Link
        } else if !self.tested {
            Step::Test
        } else {
            Step::End
        }
    }

    /// The chosen chat assistant. Detection never reads Hermes's login (it is always unknown), so
    /// the assistant is ready when it is found and has a model provider, the same test as its row.
    /// Running, failed and passed work counts as for an agent.
    fn assistant_needs_attention(&self, snap: &Snapshot, kind: &str) -> bool {
        match self.work.get(kind) {
            Some(Work::Passed { .. }) => false,
            Some(Work::Checking { .. }) if self.checking_here() => false,
            Some(_) => true,
            // OpenClaw has no live check IGRIS can run: found on PATH is all that can be told,
            // and the row already said to run its onboarding.
            None if kind == "openclaw" => !self.extra.contains("openclaw"),
            None => !(snap.hermes.found && snap.hermes.provider.is_some()),
        }
    }

    /// A live check that runs while the Pipeline or Verify question is open was asked for there:
    /// the question stays and shows the wait. Its failure still opens Connect, where the fixes are.
    fn checking_here(&self) -> bool {
        matches!(self.step, Step::Pipeline | Step::Verify)
    }

    /// An agent needs attention while it installs or failed to, or when it is installed but not
    /// proven and the catalog has a way to prove it (a login method or a live check).
    fn needs_attention(&self, snap: &Snapshot, kind: &str) -> bool {
        match self.work.get(kind) {
            Some(Work::Passed { .. }) => false,
            Some(Work::Checking { .. }) if self.checking_here() => false,
            Some(_) => true,
            None => snap
                .agents
                .iter()
                .find(|a| a.kind == kind)
                .is_some_and(|a| {
                    !is_ready(a)
                        && tool(kind).is_some_and(|t| !a.found || !methods_for(t, snap).is_empty())
                }),
        }
    }

    /// A re-scan: like `settle`, but the cursor stays on the agent the user moved to when the
    /// question is the same and that agent is still installed.
    pub fn resettle(&mut self, snap: &Snapshot, prev: &Snapshot) {
        let step = self.step;
        let under = self.choices(prev).get(self.cursor).map(|c| c.id.clone());
        self.settle(snap);
        if self.step != step {
            return;
        }
        let at = under.and_then(|id| {
            self.choices(snap)
                .iter()
                .position(|c| c.id == id && c.mark != Mark::Dim)
        });
        if let Some(at) = at {
            self.cursor = at;
        }
    }

    /// On the default; with none (nothing is verified) on the first installed agent, and for the
    /// reviewer on one that is not the builder. Never a silent choice: this only places the cursor.
    fn reset_cursor(&mut self, snap: &Snapshot) {
        if self.step == Step::Assistant {
            self.cursor = self.default_index(snap).unwrap_or(0);
            return;
        }
        if !matches!(self.step, Step::Builder | Step::Reviewer) {
            self.cursor = 0;
            return;
        }
        let v = ordered(snap);
        let builder = self.builder.as_deref();
        let other = (self.step == Step::Reviewer)
            .then(|| {
                v.iter()
                    .position(|a| a.found && Some(a.kind.as_str()) != builder)
            })
            .flatten();
        let last = v.len().saturating_sub(1);
        self.cursor = self.default_index(snap).or(other).unwrap_or(0).min(last);
    }

    /// The options of the active question: installed agents first, then the missing ones (dim).
    pub fn choices(&self, snap: &Snapshot) -> Vec<Choice> {
        match self.step {
            Step::Builder | Step::Reviewer => self.agent_choices(snap),
            Step::Workspace if !snap.herdr.found => match self.work.get("herdr") {
                Some(Work::Installing { .. } | Work::InstallDone) => vec![],
                w => tool("herdr").map_or_else(Vec::new, |t| {
                    let mut v = install_choices(t, matches!(w, Some(Work::InstallFailed { .. })));
                    v.retain(|c| c.id != "another");
                    v
                }),
            },
            Step::Install => match self.subject.as_deref().and_then(tool) {
                Some(t) => install_choices(t, false),
                None => vec![],
            },
            Step::Connect => self.connect_choices(snap),
            Step::Assistant => self.assistant_choices(snap),
            Step::Decision => self.decision_choices(snap),
            Step::Pipeline => self.pipeline_choices(),
            Step::Verify => self.verify_choices(snap),
            Step::Link => self.link_choices(),
            Step::Test => self.test_choices(),
            Step::Workspace | Step::End => vec![],
        }
    }

    /// The proposed commands, then the way to type one. While the field is open it is the question.
    fn pipeline_choices(&self) -> Vec<Choice> {
        if self.typing.is_some() {
            return vec![];
        }
        let mut v: Vec<Choice> = self
            .proposals
            .iter()
            .enumerate()
            .map(|(i, p)| {
                pick(
                    &format!("cmd:{i}"),
                    p.command.clone(),
                    p.why.clone(),
                    Some("Check with this command".to_string()),
                )
            })
            .collect();
        v.push(pick(
            "type",
            "Type my own command".to_string(),
            String::new(),
            Some("Type a command".to_string()),
        ));
        v
    }

    /// Write or continue, the other place, and what to do about a plan that failed.
    fn link_choices(&self) -> Vec<Choice> {
        let Some(v) = &self.link else {
            return vec![];
        };
        if v.broken {
            return vec![pick(
                "fresh",
                "Start from the defaults".to_string(),
                "the unreadable file is replaced, after a backup".to_string(),
                Some("Start from the defaults".to_string()),
            )];
        }
        if !v.problems.is_empty() {
            return vec![pick(
                "again",
                "Try again".to_string(),
                String::new(),
                Some("Try again".to_string()),
            )];
        }
        let mut c = vec![if v.same {
            pick(
                "continue",
                "Continue".to_string(),
                "the file already matches".to_string(),
                Some("Continue".to_string()),
            )
        } else {
            pick(
                "write",
                "Write igris.toml".to_string(),
                v.path.clone(),
                Some("Write igris.toml".to_string()),
            )
        }];
        // Right after a write the file is where the user asked: Continue is the way on.
        if let Some(other) = v.other.filter(|_| !(v.same && v.outcome.is_some())) {
            c.push(pick(
                "switch",
                format!("Put it in {other} instead"),
                String::new(),
                Some("Use the other place".to_string()),
            ));
        }
        c
    }

    /// The Test question. The sample is a real model call, so its row says what it uses, and Enter
    /// on it is the yes. Nothing can be picked while a run or the checks are in progress.
    fn test_choices(&self) -> Vec<Choice> {
        let t = &self.test;
        if t.sample_running {
            return vec![];
        }
        match &t.sample {
            // The first question waits for the checks; a result never does.
            None if !t.checked => vec![],
            None => vec![
                pick(
                    "sample",
                    "Run the sample task".to_string(),
                    "throwaway repo; spends your agents' quota".to_string(),
                    Some("Run the sample task".to_string()),
                ),
                pick(
                    "skip",
                    "Skip it".to_string(),
                    "you can start a task yourself any time".to_string(),
                    Some("Skip the sample".to_string()),
                ),
            ],
            Some(Ok(_)) => vec![pick(
                "continue",
                "Continue".to_string(),
                String::new(),
                Some("Continue".to_string()),
            )],
            Some(Err(_)) => {
                let mut c = vec![];
                // A blocked task is carried on in the same repository, once the user answered.
                if t.waiting {
                    c.push(pick(
                        "carry",
                        "Carry on".to_string(),
                        "after you answered it in the Herdr pane".to_string(),
                        Some("Carry on".to_string()),
                    ));
                }
                c.push(pick(
                    "retry",
                    if t.waiting {
                        "Start over"
                    } else {
                        "Try the sample again"
                    }
                    .to_string(),
                    "a new throwaway repository".to_string(),
                    Some("Try again".to_string()),
                ));
                c.push(pick(
                    "finish",
                    "Finish without it".to_string(),
                    "the setup is saved; fix what failed, then try a task".to_string(),
                    Some("Finish".to_string()),
                ));
                c
            }
        }
    }

    /// Done: what to type now, and how to add a chat assistant later. Read from the chain's own
    /// answers, never from the dashboard's Tools screen.
    pub fn done_lines(&self) -> Vec<String> {
        let mut v = vec![];
        // The folder to delete by hand comes first: the last lines are the first cut off. Only the
        // note, not the rest of the sample's message, which is about the throwaway task.
        v.extend(self.test.left_behind.clone());
        if self.wrote_into_repo() {
            v.push(
                "Commit igris.toml before your first task: IGRIS runs from the committed base."
                    .to_string(),
            );
        }
        v.push("Enter opens Home.".to_string());
        v.extend(crate::tui::test_screen::next_steps(
            self.assistant.as_deref(),
        ));
        v.extend(crate::tui::test_screen::instruction_lines(
            self.assistant.as_deref(),
        ));
        v
    }

    /// Link wrote `igris.toml` into this repository, so the repository has an uncommitted file.
    fn wrote_into_repo(&self) -> bool {
        self.wrote_repo
    }

    /// The fix text of a failing check; the dirty-repository check names the file Link wrote.
    fn fix_text(&self, id: &str, fix: &str) -> String {
        if id == "clean" && self.wrote_into_repo() {
            "commit igris.toml before your first task".to_string()
        } else {
            fix.to_string()
        }
    }

    /// The file still matches: Link is answered.
    pub fn confirm_link(&mut self) {
        if self
            .link
            .as_ref()
            .is_some_and(|v| v.in_repo && matches!(v.outcome, Some(Ok(_))))
        {
            self.wrote_repo = true;
        }
        self.linked = true;
        self.step = self.first_open();
        self.cursor = 0;
        self.scroll = 0;
    }

    /// Lines a page key moves: exactly the window the last frame showed, so none is skipped.
    pub fn page(&self) -> usize {
        self.window.get().max(1)
    }

    /// Move the diff window by `by` lines; the last line is the last position.
    pub fn scroll_diff(&mut self, by: isize) {
        let last = self
            .link
            .as_ref()
            .map_or(0, |v| v.diff.len().saturating_sub(1));
        self.scroll = self.scroll.saturating_add_signed(by).min(last);
    }

    /// The chosen tools with what is known of each, in the order Verify lists them.
    pub fn verify_rows(&self, snap: &Snapshot) -> Vec<VerifyRow> {
        let assistant = self.assistant.as_deref().filter(|a| *a != "cli");
        chosen_of(self.builder.as_deref(), self.reviewer.as_deref(), assistant)
            .into_iter()
            .filter_map(|c| {
                let t = tool(c.id)?;
                let installed = match c.id {
                    "herdr" => snap.herdr.found,
                    "hermes" => snap.hermes.found,
                    id => snap.agents.iter().any(|a| a.kind == id && a.found),
                };
                let state = match self.work.get(c.id) {
                    Some(Work::Passed { ms }) => VerifyState::Passed { ms: *ms },
                    Some(Work::Checking { secs }) => VerifyState::Running { secs: *secs },
                    Some(Work::CheckFailed { .. }) => VerifyState::Failed,
                    _ if !has_check(t) && installed => VerifyState::Installed,
                    _ => VerifyState::Unchecked,
                };
                Some(VerifyRow {
                    id: c.id,
                    name: t.name,
                    roles: c.roles,
                    required: c.required,
                    state,
                })
            })
            .collect()
    }

    /// The tools whose live check should start now: those with a check that has not passed and
    /// is not running.
    pub fn due(&self, snap: &Snapshot) -> Vec<&'static str> {
        self.verify_rows(snap)
            .into_iter()
            .filter(|r| {
                tool(r.id).is_some_and(has_check)
                    && !matches!(
                        r.state,
                        VerifyState::Passed { .. } | VerifyState::Running { .. }
                    )
            })
            .map(|r| r.id)
            .collect()
    }

    fn verify_choices(&self, snap: &Snapshot) -> Vec<Choice> {
        let rows = self.verify_rows(snap);
        if rows
            .iter()
            .any(|r| matches!(r.state, VerifyState::Running { .. }))
        {
            return vec![];
        }
        let all_clear = rows.iter().all(VerifyRow::clear);
        let any_failed = rows.iter().any(|r| r.state == VerifyState::Failed);
        let mut v = vec![if all_clear {
            pick(
                "continue",
                "Continue".to_string(),
                String::new(),
                Some("Continue".to_string()),
            )
        } else {
            let (label, cta) = if any_failed {
                ("Check again", "Test the tools again")
            } else {
                ("Test the tools now", "Check all")
            };
            pick(
                "all",
                label.to_string(),
                String::new(),
                Some(cta.to_string()),
            )
        }];
        for r in &rows {
            let (state, mark) = match r.state {
                VerifyState::Passed { ms } => (
                    format!("replied in {:.1} s", ms as f64 / 1000.0),
                    Mark::Ready,
                ),
                VerifyState::Installed => ("installed, no live check".to_string(), Mark::Ready),
                VerifyState::Failed => ("check failed".to_string(), Mark::Step),
                _ => ("not checked yet".to_string(), Mark::Warn),
            };
            let mut c = pick(
                &format!("tool:{}", r.id),
                r.name.to_string(),
                format!("{} · {state}", r.roles.join(" + ")),
                Some(format!("Check {} again", r.name)),
            );
            c.mark = mark;
            v.push(c);
        }
        v
    }

    /// Rules first; Laya and Jev say what they cost before they are chosen. A missing Laya is
    /// installed from here, a Jev without a key says how to set one.
    fn decision_choices(&self, snap: &Snapshot) -> Vec<Choice> {
        let (laya, key) = (snap.decision.laya.found, snap.decision.jev.key);
        let row = |id: &str, label: &str, note: String, ready: bool, cta: &str| Choice {
            id: id.to_string(),
            label: label.to_string(),
            note,
            mark: if ready { Mark::Ready } else { Mark::Dim },
            warn: None,
            cta: Some(cta.to_string()),
        };
        vec![
            row(
                "rules",
                "Rules",
                "built in: your risky paths and words".to_string(),
                true,
                "Use Rules",
            ),
            row(
                "laya",
                "Laya",
                if laya {
                    "this machine, CPU, 15 s a task, 1.8 GB".to_string()
                } else {
                    "not installed: Enter shows how".to_string()
                },
                laya,
                if laya {
                    "Use Laya"
                } else {
                    "Show how to install Laya"
                },
            ),
            row(
                "jev",
                "Jev",
                if key {
                    "hosted: your task text leaves this machine".to_string()
                } else {
                    "needs TYPESAFE_API_KEY; your task text leaves this machine".to_string()
                },
                key,
                "Use Jev",
            ),
        ]
    }

    fn agent_choices(&self, snap: &Snapshot) -> Vec<Choice> {
        ordered(snap)
            .into_iter()
            .map(|a| {
                let (note, mark, mut warn) = status(a);
                let same = self.step == Step::Reviewer && self.builder.as_deref() == Some(&a.kind);
                if same && warn.is_none() {
                    warn = Some("same agent, new session".to_string());
                }
                Choice {
                    id: a.kind.clone(),
                    label: name(&a.kind),
                    note: note.to_string(),
                    mark,
                    warn,
                    cta: (!a.found).then(|| {
                        let n = name(&a.kind);
                        match tool(&a.kind).map(install_offer) {
                            Some(Offer::Run(_) | Offer::Copy(_) | Offer::Script(_)) => {
                                format!("Install {n}")
                            }
                            _ => format!("How to install {n}"),
                        }
                    }),
                }
            })
            .collect()
    }

    /// The chat assistants first (Hermes Agent with how it is set up, OpenClaw installed or not),
    /// then the answer without one, which stays the last row so the chat assistants are seen first.
    fn assistant_choices(&self, snap: &Snapshot) -> Vec<Choice> {
        let hermes = tool("hermes");
        let hermes_name = name("hermes");
        let found = snap.hermes.found;
        let (note, mark) = match (found, snap.hermes.provider.as_deref()) {
            (false, _) => ("not installed".to_string(), Mark::Dim),
            (true, None) => ("needs a step: set a model provider".to_string(), Mark::Step),
            (true, Some(p)) => {
                let kind = if hermes.is_some_and(|t| is_local(t, snap)) {
                    "local"
                } else {
                    "hosted"
                };
                (format!("ready · {kind} model ({p})"), Mark::Ready)
            }
        };
        let cta = (!found).then(|| match hermes.map(install_offer) {
            Some(Offer::Run(_) | Offer::Copy(_) | Offer::Script(_)) => {
                format!("Install {hermes_name}")
            }
            _ => format!("How to install {hermes_name}"),
        });
        vec![
            Choice {
                id: "hermes".into(),
                label: hermes_name,
                note,
                mark,
                warn: None,
                cta,
            },
            {
                // The scan has no field for it: it is on PATH or it is not. Whether it was set up
                // (`openclaw onboard`) cannot be read from outside, so the row does not say ready.
                let found = self.extra.contains("openclaw");
                let t = tool("openclaw");
                Choice {
                    id: "openclaw".into(),
                    label: name("openclaw"),
                    note: if found {
                        "installed · set it up with openclaw onboard".into()
                    } else {
                        "not installed".into()
                    },
                    mark: if found { Mark::Step } else { Mark::Dim },
                    warn: None,
                    cta: (!found).then(|| match t.map(install_offer) {
                        Some(Offer::Run(_) | Offer::Copy(_) | Offer::Script(_)) => {
                            format!("Install {}", name("openclaw"))
                        }
                        _ => format!("How to install {}", name("openclaw")),
                    }),
                }
            },
            Choice {
                id: "cli".into(),
                label: TERMINAL_ONLY.into(),
                note: "no chat app: you start tasks with igris run".into(),
                mark: Mark::Ready,
                warn: None,
                cta: Some("Use the terminal only".into()),
            },
        ]
    }

    /// What can be done for the `Connect` subject: wait, retry a failed install, or choose another.
    fn connect_choices(&self, snap: &Snapshot) -> Vec<Choice> {
        let Some(k) = self.subject.as_deref() else {
            return vec![];
        };
        let Some(t) = tool(k) else {
            return vec![];
        };
        match self.work.get(k) {
            Some(Work::Installing { .. } | Work::InstallDone | Work::Checking { .. }) => vec![],
            Some(Work::InstallFailed { .. }) => install_choices(t, true),
            w => {
                let mut v = Vec::new();
                if matches!(w, Some(Work::CheckFailed { .. })) {
                    v.push(pick(
                        "recheck",
                        "Check again".to_string(),
                        "runs the live check once more".to_string(),
                        Some("Check again".to_string()),
                    ));
                }
                for (i, r) in methods_for(t, snap).iter().enumerate() {
                    let (label, cta) = match r.act {
                        // "Check again" is already the first row after a failed check.
                        Act::Check if matches!(w, Some(Work::CheckFailed { .. })) => continue,
                        Act::Check => (r.label, format!("Check {}", t.name)),
                        Act::Attach(_) => (r.label, r.label.to_string()),
                        Act::Env(_) => (r.label, "Show how".to_string()),
                        Act::Store(_) => ("Store a key", "Store a key".to_string()),
                    };
                    v.push(pick(
                        &format!("method:{i}"),
                        label.to_string(),
                        r.hint.to_string(),
                        Some(cta),
                    ));
                }
                v.push(another());
                v
            }
        }
    }

    /// Builder: Claude Code when it is ready, else the first ready agent. Reviewer: a ready agent
    /// that is not the builder, else the builder. Never an agent that is logged out or unverified.
    pub fn default_index(&self, snap: &Snapshot) -> Option<usize> {
        let v = ordered(snap);
        match self.step {
            Step::Builder => v
                .iter()
                .position(|a| is_ready(a) && a.kind == "claude")
                .or_else(|| v.iter().position(|a| is_ready(a))),
            Step::Reviewer => {
                let b = self.builder.as_deref();
                v.iter()
                    .position(|a| is_ready(a) && Some(a.kind.as_str()) != b)
                    .or_else(|| {
                        v.iter()
                            .position(|a| is_ready(a) && Some(a.kind.as_str()) == b)
                    })
            }
            Step::Assistant => {
                let c = self.assistant_choices(snap);
                c.iter()
                    .position(|c| c.id == "hermes" && c.mark == Mark::Ready)
                    .or_else(|| c.iter().position(|c| c.id == "cli"))
            }
            Step::Decision | Step::Pipeline | Step::Verify | Step::Test => Some(0),
            _ => None,
        }
    }

    /// Answer the active question with the highlighted option. Returns what the app should run.
    pub fn enter(&mut self, snap: &Snapshot) -> Option<Want> {
        match self.step {
            Step::Builder | Step::Reviewer => {
                let v = ordered(snap);
                let a = *v.get(self.cursor)?;
                if a.found || self.installing(&a.kind) {
                    self.answer(&a.kind, snap);
                    return a.found.then_some(Want::Rescan);
                } else {
                    self.from = self.step;
                    self.step = Step::Install;
                    self.subject = Some(a.kind.clone());
                    self.cursor = 0;
                }
                None
            }
            Step::Decision => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                match (c.id.as_str(), c.mark) {
                    ("laya", Mark::Dim) => {
                        self.from = Step::Decision;
                        self.step = Step::Install;
                        self.subject = Some("laya".into());
                        self.cursor = 0;
                    }
                    ("jev", Mark::Dim) => {
                        self.hint = tool("jev").map(|t| env_hint(t, "TYPESAFE_API_KEY"));
                    }
                    (id, _) => self.answer(id, snap),
                }
                None
            }
            Step::Workspace | Step::Install | Step::Connect => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                let id = self.subject.as_deref().or(Some("herdr")).and_then(tool)?.id;
                match c.id.as_str() {
                    "install" => {
                        if self.step == Step::Install {
                            self.answer(id, snap);
                        }
                        Some(Want::Install(id))
                    }
                    "retry" => Some(Want::Install(id)),
                    "copy" => Some(Want::Copy(id)),
                    "recheck" => Some(Want::Check(id)),
                    m if m.starts_with("method:") => {
                        let i: usize = m["method:".len()..].parse().ok()?;
                        match methods_for(tool(id)?, snap).get(i)?.act {
                            Act::Check => Some(Want::Check(id)),
                            Act::Attach(argv) => Some(Want::Attach(argv)),
                            Act::Env(name) => {
                                self.hint = Some(env_hint(tool(id)?, name));
                                None
                            }
                            Act::Store(argv) => Some(Want::EnterKey(id, argv)),
                        }
                    }
                    "another" => {
                        self.back(snap);
                        None
                    }
                    _ => None,
                }
            }
            Step::Assistant => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                match (c.id.as_str(), c.mark) {
                    ("cli", _) => self.answer("cli", snap),
                    ("hermes", Mark::Dim) => {
                        self.from = Step::Assistant;
                        self.step = Step::Install;
                        self.subject = Some("hermes".to_string());
                        self.cursor = 0;
                    }
                    ("hermes" | "openclaw", mark) if mark != Mark::Dim => {
                        self.answer(&c.id, snap);
                        return Some(Want::Rescan);
                    }
                    ("openclaw", Mark::Dim) => {
                        self.from = Step::Assistant;
                        self.step = Step::Install;
                        self.subject = Some("openclaw".to_string());
                        self.cursor = 0;
                    }
                    _ => {}
                }
                None
            }
            Step::Pipeline => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                match c.id.as_str() {
                    "type" => {
                        self.typing = Some(Input::new(""));
                        self.hint = None;
                    }
                    id => {
                        let at: usize = id.strip_prefix("cmd:")?.parse().ok()?;
                        self.check = Some(self.proposals.get(at)?.command.clone());
                        self.hint = None;
                        self.step = self.first_open();
                        self.cursor = 0;
                    }
                }
                None
            }
            Step::Verify => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                self.hint = None;
                match c.id.as_str() {
                    "all" => Some(Want::CheckAll),
                    "continue" => {
                        self.verified = true;
                        self.step = self.first_open();
                        self.cursor = 0;
                        (self.step == Step::Link).then_some(Want::Plan)
                    }
                    id => {
                        let id = id.strip_prefix("tool:")?;
                        let row = self.verify_rows(snap).into_iter().find(|r| r.id == id)?;
                        tool(row.id)
                            .is_some_and(has_check)
                            .then_some(Want::Check(row.id))
                    }
                }
            }
            Step::Link => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                self.hint = None;
                match c.id.as_str() {
                    "write" => Some(Want::Apply),
                    "switch" => {
                        self.scroll = 0;
                        Some(Want::Switch)
                    }
                    "again" => Some(Want::Plan),
                    "fresh" => Some(Want::StartFresh),
                    "continue" => Some(Want::Confirm),
                    _ => None,
                }
            }
            Step::Test => {
                let c = self.choices(snap).get(self.cursor)?.clone();
                self.hint = None;
                match c.id.as_str() {
                    "sample" | "retry" => Some(Want::Sample),
                    "carry" => Some(Want::Resume),
                    "skip" => {
                        self.finish_test(Tried::Skipped);
                        None
                    }
                    "continue" => {
                        self.finish_test(Tried::Passed);
                        None
                    }
                    "finish" => {
                        self.finish_test(Tried::Failed);
                        Some(Want::Finish)
                    }
                    _ => None,
                }
            }
            Step::End => None,
        }
    }

    /// Test is answered: on to Done.
    fn finish_test(&mut self, tried: Tried) {
        self.tested = true;
        self.tried = tried;
        self.step = self.first_open();
        self.cursor = 0;
    }

    /// A key while the field of "Type my own command" is open: Enter confirms it, Esc closes it,
    /// anything else edits it.
    pub fn type_key(&mut self, k: KeyEvent) {
        match self.typing.as_mut().map(|i| i.handle(k)) {
            Some(InputEvent::Commit) => self.submit_typed(),
            Some(InputEvent::Cancel) => {
                self.typing = None;
                self.hint = None;
            }
            // Typing again answers the refusal.
            Some(InputEvent::Changed) => self.hint = None,
            _ => {}
        }
    }

    /// A bracketed paste goes into the open field and nowhere else (one line: breaks become
    /// spaces). Returns whether it was taken.
    pub fn paste(&mut self, text: &str) -> bool {
        let Some(field) = self.typing.as_mut() else {
            return false;
        };
        field.paste(text);
        self.hint = None;
        true
    }

    /// Take the typed command as the answer, or say what is missing.
    pub fn submit_typed(&mut self) {
        let typed = self.typing.as_ref().map(|i| i.value().trim().to_string());
        match typed {
            Some(c) if !c.is_empty() => {
                self.check = Some(c);
                self.typing = None;
                self.hint = None;
                self.step = self.first_open();
                self.cursor = 0;
            }
            Some(_) => {
                self.hint = Some(
                    "Type the command that proves the work is done, for example npm test."
                        .to_string(),
                );
            }
            None => {}
        }
    }

    fn installing(&self, kind: &str) -> bool {
        matches!(
            self.work.get(kind),
            Some(Work::Installing { .. } | Work::InstallDone | Work::InstallFailed { .. })
        )
    }

    /// Record `kind` as the answer of the active question and go to the next one.
    fn answer(&mut self, kind: &str, snap: &Snapshot) {
        let at = if self.step == Step::Install {
            self.from
        } else {
            self.step
        };
        if at == Step::Decision {
            self.decision = Some(kind.to_string());
            self.step = self.first_open();
        } else if at == Step::Assistant {
            self.assistant = Some(kind.to_string());
            self.step = Step::Builder;
        } else if self.builder.is_none() {
            self.builder = Some(kind.to_string());
            self.step = Step::Reviewer;
        } else {
            self.reviewer = Some(kind.to_string());
            self.step = self.first_open();
        }
        self.hint = None;
        self.subject = None;
        self.route(snap);
        self.reset_cursor(snap);
    }

    /// One step back; the answer of the step landed on, and every later one, is cleared. From an
    /// install or connect question it goes back to choose another agent.
    /// A click on the answered line `k` (0 is Workspace): that question is asked again, and its
    /// answer and every answer after it are forgotten. What came before stays.
    pub fn go_to(&mut self, k: usize, snap: &Snapshot) {
        // A running sample is not abandoned: its worker cannot be stopped from here.
        if self.test.sample_running {
            return;
        }
        let Some(label) = self.history(snap).into_iter().nth(k).map(|r| r.0) else {
            return;
        };
        let order = [
            ("Assistant", Step::Assistant),
            ("Builder", Step::Builder),
            ("Reviewer", Step::Reviewer),
            ("Decision", Step::Decision),
            ("Checks", Step::Pipeline),
            ("Test tools", Step::Verify),
            ("Save", Step::Link),
            ("Try it", Step::Test),
        ];
        let Some(at) = order.iter().position(|(l, _)| *l == label) else {
            return; // Workspace has no question to go back to
        };
        if at == 0 {
            self.assistant = None;
        }
        if at <= 1 {
            self.builder = None;
        }
        if at <= 2 {
            self.reviewer = None;
        }
        if at <= 3 {
            self.decision = None;
        }
        if at <= 4 {
            self.check = None;
        }
        if at <= 5 {
            self.verified = false;
        }
        if at <= 6 {
            self.linked = false;
            self.link = None;
            self.scroll = 0;
        }
        self.tested = false;
        self.tried = Tried::Skipped;
        self.step = order[at].1;
        self.subject = None;
        self.typing = None;
        self.hint = None;
        self.reset_cursor(snap);
    }

    pub fn back(&mut self, snap: &Snapshot) {
        // A message belongs to the question it was shown on.
        self.hint = None;
        match self.step {
            Step::Reviewer => {
                self.builder = None;
                self.reviewer = None;
                self.step = Step::Builder;
            }
            Step::Builder => {
                self.assistant = None;
                self.builder = None;
                self.reviewer = None;
                self.step = Step::Assistant;
            }
            Step::End => {
                self.tested = false;
                self.tried = Tried::Skipped;
                self.step = Step::Test;
            }
            // A running sample is not abandoned: its worker cannot be stopped from here.
            Step::Test if self.test.sample_running => {}
            Step::Test => {
                self.linked = false;
                self.link = None;
                self.scroll = 0;
                self.step = Step::Link;
            }
            Step::Link => {
                self.verified = false;
                self.link = None;
                self.scroll = 0;
                self.step = Step::Verify;
            }
            Step::Verify => {
                self.check = None;
                self.verified = false;
                self.step = Step::Pipeline;
            }
            Step::Pipeline => {
                // The open field closes first; with none open the question before is asked again.
                if self.typing.take().is_none() {
                    self.decision = None;
                    self.step = Step::Decision;
                }
                self.hint = None;
            }
            Step::Decision => {
                self.reviewer = None;
                self.step = Step::Reviewer;
            }
            Step::Install => {
                self.step = self.from;
                self.subject = None;
            }
            Step::Connect => {
                let subject = self.subject.take();
                if subject.is_some() && subject.as_deref() == self.assistant.as_deref() {
                    self.assistant = None;
                    self.builder = None;
                    self.reviewer = None;
                    self.step = Step::Assistant;
                } else if subject.is_some() && subject == self.builder {
                    self.builder = None;
                    self.reviewer = None;
                    self.step = Step::Builder;
                } else {
                    self.reviewer = None;
                    self.step = Step::Reviewer;
                }
            }
            Step::Workspace | Step::Assistant => {}
        }
        self.reset_cursor(snap);
    }

    /// The answered questions as (label, answer, status), oldest first.
    pub fn history(&self, snap: &Snapshot) -> Vec<(String, String, String)> {
        let mut h = Vec::new();
        if snap.herdr.found {
            let v = snap.herdr.version.as_deref().unwrap_or("");
            h.push((
                "Workspace".to_string(),
                format!("Herdr {v}").trim_end().to_string(),
                "ready".to_string(),
            ));
        }
        let state_of = |kind: &str| match self.work.get(kind) {
            Some(Work::Installing { secs }) => format!("installing {}", clock(*secs)),
            Some(Work::InstallDone) => "installed, scanning".to_string(),
            Some(Work::InstallFailed { .. }) => "install failed".to_string(),
            Some(Work::Checking { secs }) => format!("checking {}", clock(*secs)),
            Some(Work::Passed { ms }) => format!("replied in {:.1} s", *ms as f64 / 1000.0),
            Some(Work::CheckFailed { .. }) => "check failed".to_string(),
            None => snap
                .agents
                .iter()
                .find(|a| a.kind == kind)
                .map_or("not installed", |a| status(a).0)
                .to_string(),
        };
        match self.assistant.as_deref() {
            Some("cli") => h.push((
                "Assistant".to_string(),
                TERMINAL_ONLY.to_string(),
                "no chat app".to_string(),
            )),
            Some(k) => {
                // Neither assistant is in the agent list: Hermes has its own field, OpenClaw is on PATH.
                let found = match k {
                    "hermes" => Some(snap.hermes.found),
                    "openclaw" => Some(self.extra.contains("openclaw")),
                    _ => None,
                };
                let state = match (found, k) {
                    (Some(true), "hermes") if snap.hermes.provider.is_some() => "ready".to_string(),
                    (Some(true), _) => "installed".to_string(),
                    (Some(false), _) => "not installed".to_string(),
                    (None, _) => state_of(k),
                };
                h.push(("Assistant".to_string(), name(k), state));
            }
            None => {}
        }
        if let Some(b) = &self.builder {
            h.push(("Builder".to_string(), name(b), state_of(b)));
        }
        if let Some(r) = &self.reviewer {
            let s = if self.builder.as_ref() == Some(r) {
                "same agent, new session".to_string()
            } else {
                state_of(r)
            };
            h.push(("Reviewer".to_string(), name(r), s));
        }
        if let Some(d) = &self.decision {
            let (name, status) = match d.as_str() {
                "laya" => ("Laya", "local, on this machine"),
                "jev" => ("Jev", "hosted: your task text leaves this machine"),
                _ => ("Rules", "built in"),
            };
            h.push(("Decision".to_string(), name.to_string(), status.to_string()));
        }
        if let Some(c) = &self.check {
            let n = self.risky.len();
            h.push((
                "Checks".to_string(),
                c.clone(),
                format!("{n} risky path{}", if n == 1 { "" } else { "s" }),
            ));
        }
        if self.verified {
            let n = self.verify_rows(snap).len();
            h.push((
                "Test tools".to_string(),
                format!("{n} tools"),
                "checked".to_string(),
            ));
        }
        if self.linked
            && let Some(v) = &self.link
        {
            h.push((
                "Save".to_string(),
                "igris.toml".to_string(),
                if v.in_repo {
                    "in this repository"
                } else {
                    "in your user config"
                }
                .to_string(),
            ));
        }
        if self.tested {
            h.push((
                "Try it".to_string(),
                "sample task".to_string(),
                match self.tried {
                    Tried::Passed => "passed",
                    Tried::Skipped => "skipped",
                    Tried::Failed => "did not pass",
                }
                .to_string(),
            ));
        }
        h
    }

    /// A dim line for a question with nothing to pick because the app is working: an install or a
    /// live check that is running.
    pub fn wait_line(&self, snap: &Snapshot) -> Option<String> {
        if self.step == Step::Link {
            return Some("Preparing the change to igris.toml.".to_string());
        }
        if self.step == Step::Test {
            return Some(if self.test.sample_running {
                "Running the sample task. A real agent call can take a few minutes.".to_string()
            } else {
                "Checking this machine.".to_string()
            });
        }
        if self.step == Step::Verify {
            let running: Vec<(&str, u64)> = self
                .verify_rows(snap)
                .iter()
                .filter_map(|r| match r.state {
                    VerifyState::Running { secs } => Some((r.name, secs)),
                    _ => None,
                })
                .collect();
            let secs = running.iter().map(|r| r.1).max()?;
            let names: Vec<&str> = running.iter().map(|r| r.0).collect();
            return Some(format!(
                "Checking {}: {}. A live call to an agent can take a minute.",
                names.join(", "),
                clock(secs)
            ));
        }
        let k = self.subject.as_deref().or(match self.step {
            Step::Workspace => Some("herdr"),
            _ => None,
        })?;
        let n = name(k);
        match self.work.get(k)? {
            Work::Installing { secs } => Some(format!(
                "Installing {n}: {}. This moves on by itself when the scan finds it.",
                clock(*secs)
            )),
            Work::Checking { secs } => Some(format!(
                "Checking {n}: {}. A live call to the agent can take a minute.",
                clock(*secs)
            )),
            _ => None,
        }
    }

    /// The three lines of a failed check or install: what happened, what stayed unchanged, the fix.
    fn failure(&self, k: &str) -> Option<String> {
        let (reason, unchanged, fix) = match self.work.get(k)? {
            Work::CheckFailed { reason, fix } => (reason, "no setting was changed.", fix),
            Work::InstallFailed { reason, fix } => (
                reason,
                "IGRIS changed no setting; the installer may have left files.",
                fix,
            ),
            _ => return None,
        };
        let mut text = format!("{}: {}\nUnchanged: {unchanged}", name(k), sentence(reason));
        if let Some(f) = fix {
            text.push_str(&format!("\nFix: {f}"));
        }
        Some(text)
    }

    /// An explanation of the current step.
    pub fn explanation(&self) -> Vec<String> {
        let explanation = match self.step {
            Step::Workspace => Some(super::super::words::WHY_WORKSPACE),
            Step::Assistant => Some(super::super::words::WHY_ASSISTANT),
            Step::Builder => Some(super::super::words::WHY_BUILDER),
            Step::Reviewer => Some(super::super::words::WHY_REVIEWER),
            Step::Decision => Some(super::super::words::WHY_DECISION),
            Step::Pipeline => Some(super::super::words::WHY_CHECKS),
            Step::Install => Some("Install puts the selected tool on your machine."),
            Step::Connect => {
                Some("Connect prepares the selected tool; you may need to sign in or check it.")
            }
            Step::Verify => Some("Checking tools now can reveal problems before a task starts."),
            Step::Link => Some("Tasks use these choices when they run."),
            Step::Test => Some("The sample uses its own repository and can be skipped."),
            Step::End => None,
        };
        explanation.into_iter().map(str::to_string).collect()
    }

    /// The dim lines under the options: what the question assumes and where to change it.
    pub fn note(&self) -> Vec<String> {
        match (self.step, &self.typing) {
            (Step::Pipeline, None) if !self.risky.is_empty() => vec![
                "These paths need your approval before a merge:".to_string(),
                format!("{} · edit them in igris.toml", self.risky.join(", ")),
            ],
            (Step::Test, _) if self.test.sample.is_none() && !self.test.failing.is_empty() => {
                // Shown, never a stop: the sample runs in its own repository.
                let n = self.test.failing.len();
                let mut v = vec![format!(
                    "{n} check{} fail; the sample task does not need {}:",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "it" } else { "them" }
                )];
                v.extend(
                    self.test
                        .failing
                        .iter()
                        .take(2)
                        .map(|(id, fix)| format!("{id}: {}", self.fix_text(id, fix))),
                );
                if n > 2 {
                    v.push(format!("and {} more: igris doctor lists them all", n - 2));
                }
                v
            }
            (Step::Test, _) => match &self.test.sample {
                Some(Ok(done)) => vec![done.clone()],
                _ => vec![],
            },
            (Step::Link, _) => match self.link.as_ref() {
                Some(v) => {
                    let mut notes = match &v.outcome {
                        Some(Ok(done)) => vec![done.clone()],
                        None if v.existed && !v.same => {
                            vec!["The old file is kept as a backup next to it.".to_string()]
                        }
                        _ => vec![],
                    };
                    if v.shadowed {
                        notes.push(
                            "The repository's igris.toml takes precedence: this will not apply here."
                                .to_string(),
                        );
                    }
                    notes
                }
                None => vec![],
            },
            _ => vec![],
        }
    }

    /// What stops the chain on this step, in words, with the tool's documented install command.
    pub fn blocker(&self, snap: &Snapshot) -> Option<String> {
        match self.step {
            // A command that can run is on the option row, so no box repeats it; a failed run is
            // the exception, because the row cannot say why it failed.
            Step::Workspace
                if tool("herdr").is_some_and(|t| matches!(install_offer(t), Offer::Run(_))) =>
            {
                self.failure("herdr")
            }
            Step::Workspace => Some(format!(
                "Herdr is not installed. Install it, then press r to re-scan. {}",
                install_line("herdr")
            )),
            Step::Connect => {
                let failure = self.failure(self.subject.as_deref()?);
                match (failure, &self.hint) {
                    (Some(f), Some(h)) => Some(format!("{f}\n{h}")),
                    (Some(f), None) => Some(f),
                    (None, h) => h.clone(),
                }
            }
            Step::Install => {
                let t = self.subject.as_deref().and_then(tool)?;
                match install_offer(t) {
                    Offer::None => Some(format!(
                        "{} has no install command IGRIS can verify{}{} Install it yourself, then press r to re-scan.",
                        t.name,
                        t.no_install_reason
                            .map_or(".".to_string(), |why| format!(": {why}.")),
                        if t.docs.is_empty() {
                            String::new()
                        } else {
                            format!(" See {}.", t.docs)
                        }
                    )),
                    Offer::Copy(cmd) => Some(format!(
                        "{} needs administrator rights: run this yourself, then press r to re-scan. {cmd}",
                        t.name
                    )),
                    Offer::Script(line) => Some(format!(
                        "{} installs with a script from its vendor: run this yourself, then press r to re-scan. {line}",
                        t.name
                    )),
                    Offer::Run(_) => None,
                }
            }
            Step::Pipeline | Step::Decision => self.hint.clone(),
            Step::Test => {
                let Some(Err(why)) = &self.test.sample else {
                    return None;
                };
                let mut text = if self.test.waiting {
                    format!("The sample task is waiting for you: {why}")
                } else {
                    format!("The sample task did not pass: {why}")
                };
                for (id, fix) in &self.test.failing {
                    text.push_str(&format!("\nCheck {id} fails: {}", self.fix_text(id, fix)));
                }
                Some(text)
            }
            Step::Link => {
                let v = self.link.as_ref()?;
                let mut lines = v.problems.clone();
                if let Some(Err(e)) = &v.outcome {
                    lines.push(format!("Could not write: {e}. Nothing was changed."));
                }
                lines.extend(self.hint.clone());
                (!lines.is_empty()).then(|| lines.join("\n"))
            }
            Step::Verify => self
                .verify_rows(snap)
                .iter()
                .find_map(|r| self.failure(r.id))
                .or_else(|| self.hint.clone()),
            Step::Builder | Step::Reviewer if !snap.agents.iter().any(|a| a.found) => {
                Some(format!(
                    "No coding agent is installed. Install one, then press r to re-scan. {}",
                    install_line("claude")
                ))
            }
            _ => None,
        }
    }
}

fn pick(id: &str, label: String, note: String, cta: Option<String>) -> Choice {
    Choice {
        id: id.to_string(),
        label,
        note,
        mark: Mark::Warn,
        warn: None,
        cta,
    }
}

fn another() -> Choice {
    pick(
        "another",
        "Choose another agent".to_string(),
        String::new(),
        Some("Choose another agent".to_string()),
    )
}

/// What can be done about installing `t`: run its verified command in the background, copy it when
/// it needs administrator rights, or neither when IGRIS has no verified command (then only
/// "Choose another agent"). After a failure the run is offered again as "Try again".
pub fn install_choices(t: &Tool, failed: bool) -> Vec<Choice> {
    let mut v = Vec::new();
    match install_offer(t) {
        Offer::Run(argv) if failed => v.push(pick(
            "retry",
            "Try again".to_string(),
            quote_cmd(argv),
            Some("Try again".to_string()),
        )),
        Offer::Run(argv) => v.push(pick(
            "install",
            format!("Install {} in the background", t.name),
            quote_cmd(argv),
            Some(format!("Install {}", t.name)),
        )),
        Offer::Copy(cmd) => v.push(pick(
            "copy",
            "Copy the command".to_string(),
            format!("needs administrator rights: {cmd}"),
            Some("Copy the command".to_string()),
        )),
        Offer::Script(_) => v.push(pick(
            "copy",
            "Copy the command".to_string(),
            "the vendor's script: you run it, the line is below".to_string(),
            Some("Copy the command".to_string()),
        )),
        Offer::None => {}
    }
    v.push(another());
    v
}

/// Where an API key goes: the agent reads it from the environment IGRIS starts in, so the user
/// sets it, opens a new terminal, starts igris there and re-scans.
fn env_hint(t: &Tool, name: &str) -> String {
    let line = if cfg!(windows) {
        format!("setx {name} \"<your key>\"")
    } else {
        format!("export {name}=<your key>")
    };
    format!(
        "{} reads its key from {name}. Add `{line}` to your shell profile, open a new terminal, start igris there and press r to re-scan.",
        t.name
    )
}

/// `reason` as a sentence: one trailing full stop.
fn sentence(reason: &str) -> String {
    format!("{}.", reason.trim_end_matches('.'))
}

fn clock(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

pub fn name(kind: &str) -> String {
    tool(kind).map_or_else(|| kind.to_string(), |t| t.name.to_string())
}

/// The documented install command (shown, never run here), the vendor's script line for this
/// platform, or the docs page when there is none: the same offer the Enter key leads to.
fn install_line(id: &str) -> String {
    let Some(t) = tool(id) else {
        return String::new();
    };
    match install_offer(t) {
        Offer::Run(argv) => format!("Install command: {}", quote_cmd(argv)),
        Offer::Copy(cmd) => format!("Needs administrator rights, run it yourself: {cmd}"),
        Offer::Script(line) => format!("Install with the vendor's script, run it yourself: {line}"),
        Offer::None => format!("See {}", t.docs),
    }
}

/// How many agents that are not installed are listed: the recommended ones (the rest come with
/// the install step, as "More...").
const MISSING_LISTED: usize = 3;

/// The assistant answer for a user who starts tasks themselves: no chat app.
const TERMINAL_ONLY: &str = "Terminal only";

/// Installed agents first, then up to three missing ones; the recommended kinds lead each group
/// (Claude Code, Codex, Gemini), the others keep the scan's order.
fn ordered(snap: &Snapshot) -> Vec<&Agent> {
    // Installed agents first and the one most likely to work at the top: ready, then login not
    // verified, then needs a login. Inside each the recommended three lead, then the agents IGRIS
    // can help install, then the rest in catalog order. Missing agents keep only the last two keys.
    let rank = |a: &Agent| match a.kind.as_str() {
        "claude" => 0,
        "codex" => 1,
        "gemini" => 2,
        k if tool(k).is_some_and(|t| install_offer(t) != Offer::None) => 3,
        _ => 4,
    };
    let state = |a: &Agent| {
        if !a.found {
            return 0;
        }
        match a.login {
            Login::LoggedIn => 0,
            Login::Unknown => 1,
            Login::LoggedOut => 2,
        }
    };
    let mut v: Vec<&Agent> = snap.agents.iter().collect();
    v.sort_by_key(|a| (!a.found, state(a), rank(a)));
    let installed = v.iter().filter(|a| a.found).count();
    v.truncate(installed + MISSING_LISTED);
    v
}

fn is_ready(a: &Agent) -> bool {
    a.found && a.login == Login::LoggedIn
}

/// Status words (setup flow v2), the row's mark and the warning a chosen row carries.
fn status(a: &Agent) -> (&'static str, Mark, Option<String>) {
    if !a.found {
        return ("not installed", Mark::Dim, None);
    }
    match a.login {
        Login::LoggedIn => ("ready", Mark::Ready, None),
        Login::Unknown => ("installed · login unverified", Mark::Warn, None),
        Login::LoggedOut => (
            "needs a step: log in",
            Mark::Step,
            Some("log in before the first task: the tool test fails until you do".to_string()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::tools_screen::tests::snap;
    use igris_detect::Login::{LoggedIn, LoggedOut, Unknown};
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};

    fn ready() -> Snapshot {
        snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)])
    }

    #[test]
    fn setup_explanations_use_the_reasons_not_the_role_descriptions() {
        use crate::tui::words;
        let mut ui = ChainUi::new();
        for (step, why) in [
            (Step::Workspace, words::WHY_WORKSPACE),
            (Step::Assistant, words::WHY_ASSISTANT),
            (Step::Builder, words::WHY_BUILDER),
            (Step::Reviewer, words::WHY_REVIEWER),
            (Step::Decision, words::WHY_DECISION),
            (Step::Pipeline, words::WHY_CHECKS),
        ] {
            ui.step = step;
            assert_eq!(ui.explanation(), vec![why]);
            assert!(!words::ROLES.contains(&why));
        }
    }

    /// The chain on its first question, the Assistant.
    fn at_assistant(s: &Snapshot) -> ChainUi {
        let mut u = ChainUi::new();
        u.settle(s);
        u
    }

    /// The chain on the Builder question: the Assistant question answered with its default.
    fn started(s: &Snapshot) -> ChainUi {
        let mut u = at_assistant(s);
        assert_eq!(u.step, Step::Assistant);
        u.enter(s);
        u
    }

    fn with_hermes(mut s: Snapshot, provider: Option<&str>) -> Snapshot {
        s.hermes.found = true;
        s.hermes.provider = provider.map(str::to_string);
        s
    }

    fn hermes_machine(provider: Option<&str>, login: Login) -> Snapshot {
        with_hermes(
            snap(&[
                ("claude", true, LoggedIn),
                ("codex", true, LoggedIn),
                ("hermes", true, login),
            ]),
            provider,
        )
    }

    /// Answer the Builder, Reviewer and Decision questions with their defaults (Rules).
    fn finish_agents(u: &mut ChainUi, s: &Snapshot) {
        u.enter(s);
        u.enter(s);
        if u.step == Step::Decision {
            u.enter(s);
        }
    }

    #[test]
    fn the_assistant_is_the_first_question_after_the_workspace() {
        let s = ready();
        let u = at_assistant(&s);
        assert_eq!(u.step, Step::Assistant);
        assert_eq!(
            labels(&u, &s),
            ["Hermes Agent", "OpenClaw", "Terminal only"],
            "the chat assistants lead; answering without one is the last row"
        );
        let h = u.history(&s);
        assert_eq!(h.len(), 1, "only the workspace is answered: {h:?}");
    }

    fn with_decision(mut s: Snapshot, laya: bool, key: bool) -> Snapshot {
        s.decision.laya.found = laya;
        s.decision.jev.key = key;
        s
    }

    /// The chain on the Decision question: Builder and Reviewer answered with their defaults.
    fn at_decision(s: &Snapshot) -> ChainUi {
        let mut u = started(s);
        u.enter(s);
        u.enter(s);
        assert_eq!(u.step, Step::Decision);
        u
    }

    #[test]
    fn decision_is_a_question_after_the_reviewer_with_rules_first() {
        let s = ready();
        let mut u = started(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Reviewer);
        assert!(u.history(&s).iter().all(|(q, _, _)| q != "Decision"));
        u.enter(&s);
        assert_eq!(u.step, Step::Decision);
        assert_eq!(ids(&u, &s), ["rules", "laya", "jev"]);
        assert_eq!(u.cursor, 0, "Rules is the highlighted default");
        assert!(u.history(&s).iter().all(|(q, _, _)| q != "Decision"));
        assert_eq!(u.enter(&s), None);
        assert_eq!(u.step, Step::Pipeline);
        let h = u.history(&s);
        let order: Vec<&str> = h.iter().map(|(q, _, _)| q.as_str()).collect();
        assert_eq!(
            order,
            ["Workspace", "Assistant", "Builder", "Reviewer", "Decision"]
        );
        let d = h.iter().find(|(q, _, _)| q == "Decision").unwrap();
        assert_eq!((d.1.as_str(), d.2.as_str()), ("Rules", "built in"));
        assert_eq!(u.decision.as_deref(), Some("rules"));
    }

    #[test]
    fn the_decision_rows_say_what_each_one_costs_before_it_is_chosen() {
        let s = with_decision(ready(), false, false);
        let u = at_decision(&s);
        let c = u.choices(&s);
        let note = |id: &str| c.iter().find(|c| c.id == id).unwrap().note.clone();
        assert!(note("rules").contains("built in"), "{}", note("rules"));
        let laya = note("laya");
        assert!(laya.contains("not installed"), "{laya}");
        let s2 = with_decision(ready(), true, false);
        let ready_note = u
            .choices(&s2)
            .into_iter()
            .find(|c| c.id == "laya")
            .unwrap()
            .note;
        for want in ["CPU", "15 s", "1.8 GB"] {
            assert!(ready_note.contains(want), "{want} in {ready_note}");
        }
        let jev = note("jev");
        assert!(jev.contains("your task text leaves this machine"), "{jev}");
    }

    #[test]
    fn laya_not_installed_opens_its_install_and_installed_answers() {
        let s = with_decision(ready(), false, false);
        let mut u = at_decision(&s);
        u.cursor = 1;
        assert_eq!(u.enter(&s), None);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Install, Some("laya"))
        );
        assert_eq!(u.decision, None, "nothing is answered while it is missing");
        u.back(&s);
        assert_eq!(u.step, Step::Decision);

        let s = with_decision(ready(), true, false);
        let mut u = at_decision(&s);
        u.cursor = 1;
        assert_eq!(u.enter(&s), None);
        assert_eq!(
            (u.step, u.decision.as_deref()),
            (Step::Pipeline, Some("laya"))
        );
        let h = u.history(&s);
        let d = h.iter().find(|(q, _, _)| q == "Decision").unwrap();
        assert_eq!(
            (d.1.as_str(), d.2.as_str()),
            ("Laya", "local, on this machine")
        );
    }

    #[test]
    fn laya_is_installed_by_the_users_own_copy_and_run_and_the_question_waits() {
        let s = with_decision(ready(), false, false);
        let mut u = at_decision(&s);
        u.cursor = 1;
        u.enter(&s);
        assert_eq!(u.step, Step::Install);
        // A vendor-style script is copied and run by the user, never run by IGRIS (Windows has
        // no line at all).
        let ids = ids(&u, &s);
        assert!(!ids.iter().any(|i| i == "install"), "{ids:?}");
        if ids.iter().any(|i| i == "copy") {
            let at = ids.iter().position(|i| i == "copy").unwrap();
            u.cursor = at;
            assert_eq!(u.enter(&s), Some(Want::Copy("laya")));
        }
        assert_eq!((u.step, u.decision.clone()), (Step::Install, None));
    }

    #[test]
    fn laya_installed_by_hand_while_the_install_is_open_returns_to_the_question() {
        let s = with_decision(ready(), false, false);
        let mut u = at_decision(&s);
        u.cursor = 1;
        u.enter(&s);
        assert_eq!(u.step, Step::Install);
        u.settle(&with_decision(ready(), true, false));
        assert_eq!((u.step, u.subject.as_deref()), (Step::Decision, None));
        assert_eq!(
            u.decision, None,
            "found is not chosen: the question is asked again"
        );
    }

    #[test]
    fn jev_without_a_key_says_how_to_set_it_and_with_one_answers() {
        let s = with_decision(ready(), false, false);
        let mut u = at_decision(&s);
        u.cursor = 2;
        assert_eq!(u.enter(&s), None);
        assert_eq!((u.step, u.decision.clone()), (Step::Decision, None));
        let hint = u.hint.clone().expect("a hint");
        assert!(hint.contains("TYPESAFE_API_KEY"), "{hint}");
        let shown = u.blocker(&s).expect("the screen shows the hint");
        assert!(shown.contains("TYPESAFE_API_KEY"), "{shown}");

        let s = with_decision(ready(), false, true);
        let mut u = at_decision(&s);
        u.cursor = 2;
        u.enter(&s);
        assert_eq!(
            (u.step, u.decision.as_deref()),
            (Step::Pipeline, Some("jev"))
        );
        let h = u.history(&s);
        let d = h.iter().find(|(q, _, _)| q == "Decision").unwrap();
        assert_eq!(
            (d.1.as_str(), d.2.as_str()),
            ("Jev", "hosted: your task text leaves this machine")
        );
    }

    #[test]
    fn back_from_the_pipeline_and_from_the_decision_clear_one_answer_each() {
        let s = ready();
        let mut u = at_decision(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Pipeline);
        u.back(&s);
        assert_eq!((u.step, u.decision.clone()), (Step::Decision, None));
        u.back(&s);
        assert_eq!((u.step, u.reviewer.clone()), (Step::Reviewer, None));
    }

    #[test]
    fn a_scan_that_loses_the_chosen_backend_asks_the_question_again() {
        for (laya, key, pick) in [(true, false, 1), (false, true, 2)] {
            let s = with_decision(ready(), laya, key);
            let mut u = at_decision(&s);
            u.cursor = pick;
            u.enter(&s);
            assert_eq!(u.step, Step::Pipeline);
            u.check = Some("cargo test".into());
            u.settle(&with_decision(ready(), false, false));
            assert_eq!((u.step, u.decision.clone()), (Step::Decision, None));
            assert_eq!(u.check, None);
        }
    }

    #[test]
    fn cli_only_is_the_default_without_hermes_and_leads_to_the_builder() {
        let s = ready();
        let mut u = at_assistant(&s);
        let d = u.default_index(&s).expect("a default");
        assert_eq!(u.choices(&s)[d].id, "cli");
        assert_eq!(u.cursor, d);
        assert_eq!(u.enter(&s), None);
        assert_eq!(
            (u.step, u.assistant.as_deref()),
            (Step::Builder, Some("cli"))
        );
        let h = u.history(&s);
        let a = h.iter().find(|(q, _, _)| q == "Assistant").unwrap();
        assert_eq!(
            (a.1.as_str(), a.2.as_str()),
            ("Terminal only", "no chat app")
        );
    }

    #[test]
    fn a_hosted_hermes_is_the_default_and_the_chain_goes_on_to_the_builder() {
        let s = hermes_machine(Some("anthropic"), LoggedIn);
        let mut u = at_assistant(&s);
        let c = u.choices(&s);
        let d = u.default_index(&s).unwrap();
        assert_eq!(c[d].id, "hermes");
        assert_eq!(c[d].mark, Mark::Ready);
        assert!(
            c[d].note.contains("hosted") && c[d].note.contains("anthropic"),
            "{:?}",
            c[d].note
        );
        u.enter(&s);
        assert_eq!(
            (u.step, u.assistant.as_deref()),
            (Step::Builder, Some("hermes"))
        );
        finish_agents(&mut u, &s);
        assert_eq!(u.step, Step::Pipeline, "a ready Hermes needs nothing more");
    }

    #[test]
    fn a_configured_hermes_is_ready_when_its_login_cannot_be_read() {
        // Production detection never reads Hermes's login: it is always `Unknown`.
        let s = hermes_machine(Some("anthropic"), Login::Unknown);
        let mut u = at_assistant(&s);
        let d = u.default_index(&s).unwrap();
        assert_eq!(u.choices(&s)[d].id, "hermes");
        u.enter(&s);
        finish_agents(&mut u, &s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Pipeline, None),
            "a Hermes the row marks ready must not open Connect"
        );
    }

    #[test]
    fn a_failed_check_of_a_configured_hermes_still_opens_connect() {
        let s = hermes_machine(Some("anthropic"), Login::Unknown);
        let mut u = at_assistant(&s);
        u.enter(&s);
        u.work.insert(
            "hermes".into(),
            Work::CheckFailed {
                reason: "no reply".into(),
                fix: None,
            },
        );
        finish_agents(&mut u, &s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("hermes")),
            "failed work is kept whatever the provider says"
        );
    }

    #[test]
    fn a_local_hermes_says_which_local_provider() {
        let s = hermes_machine(Some("ollama"), LoggedIn);
        let u = at_assistant(&s);
        let c = u.choices(&s);
        let h = c.iter().find(|c| c.id == "hermes").unwrap();
        assert!(
            h.note.contains("local") && h.note.contains("ollama"),
            "{:?}",
            h.note
        );
    }

    #[test]
    fn hermes_without_a_provider_is_connected_after_the_agents_and_is_never_the_default() {
        let s = hermes_machine(None, Login::Unknown);
        let mut u = at_assistant(&s);
        let c = u.choices(&s);
        let h = c.iter().position(|c| c.id == "hermes").unwrap();
        assert_eq!(c[h].mark, Mark::Step);
        assert_ne!(u.default_index(&s), Some(h));
        u.cursor = h;
        u.enter(&s);
        assert_eq!(
            u.step,
            Step::Builder,
            "the connect question queues behind the agents"
        );
        finish_agents(&mut u, &s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("hermes"))
        );
        u.back(&s);
        assert_eq!(
            (
                u.step,
                u.assistant.clone(),
                u.builder.clone(),
                u.reviewer.clone()
            ),
            (Step::Assistant, None, None, None),
            "going back to the first question clears everything after it"
        );
    }

    #[test]
    fn a_missing_hermes_opens_its_install_question_and_back_returns_to_the_assistant() {
        let s = ready();
        let mut u = at_assistant(&s);
        let h = u.choices(&s).iter().position(|c| c.id == "hermes").unwrap();
        assert_eq!(u.choices(&s)[h].mark, Mark::Dim);
        u.cursor = h;
        u.enter(&s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Install, Some("hermes"))
        );
        u.back(&s);
        assert_eq!((u.step, u.assistant.clone()), (Step::Assistant, None));
    }

    #[test]
    fn openclaw_not_found_opens_its_install_question_and_found_it_is_chosen() {
        let s = ready();
        let mut u = at_assistant(&s);
        let o = u
            .choices(&s)
            .iter()
            .position(|c| c.id == "openclaw")
            .unwrap();
        assert_eq!(u.choices(&s)[o].mark, Mark::Dim);
        assert_eq!(u.choices(&s)[o].note, "not installed");
        u.cursor = o;
        assert_eq!(u.enter(&s), None);
        assert_eq!(
            (u.step, u.subject.as_deref(), u.from),
            (Step::Install, Some("openclaw"), Step::Assistant)
        );
        // Installed by hand: the next scan finds it on PATH and the question comes back.
        u.extra.insert("openclaw");
        u.settle(&s);
        assert_eq!((u.step, u.subject.clone()), (Step::Assistant, None));
        let c = &u.choices(&s)[o];
        assert!(c.note.starts_with("installed"), "{}", c.note);
        u.cursor = o;
        assert_eq!(u.enter(&s), Some(Want::Rescan));
        assert_eq!(
            (u.step, u.assistant.as_deref()),
            (Step::Builder, Some("openclaw"))
        );
    }

    #[test]
    fn going_to_an_answered_line_asks_that_question_again_and_forgets_what_followed() {
        let s = ready();
        let mut u = at_assistant(&s);
        u.enter(&s);
        finish_agents(&mut u, &s);
        assert_eq!(u.step, Step::Pipeline);
        u.go_to(2, &s);
        assert_eq!(
            (
                u.step,
                u.builder.clone(),
                u.reviewer.clone(),
                u.decision.clone()
            ),
            (Step::Builder, None, None, None)
        );
        assert_eq!(
            u.assistant.as_deref(),
            Some("cli"),
            "what came before stays"
        );
        u.go_to(1, &s);
        assert_eq!((u.step, u.assistant.clone()), (Step::Assistant, None));
        // The last answered line is the question just before the open one: one step back.
        let mut u = at_assistant(&s);
        u.enter(&s);
        u.go_to(1, &s);
        assert_eq!((u.step, u.assistant.clone()), (Step::Assistant, None));
        // The first line (Workspace) has no question to go back to.
        u.go_to(0, &s);
        assert_eq!((u.step, u.assistant.clone()), (Step::Assistant, None));
    }

    #[test]
    fn a_click_on_an_answered_line_while_connect_is_open_asks_that_question() {
        // Claude is installed but logged out: after both agents are answered, Connect opens for it.
        let s = snap(&[("claude", true, LoggedOut), ("codex", true, LoggedIn)]);
        let mut u = at_assistant(&s);
        u.enter(&s);
        u.cursor = ordered(&s).iter().position(|a| a.kind == "claude").unwrap();
        u.enter(&s);
        u.cursor = ordered(&s).iter().position(|a| a.kind == "codex").unwrap();
        u.enter(&s);
        assert_eq!(u.step, Step::Connect, "builder {:?}", u.builder);
        let rows: Vec<String> = u.history(&s).into_iter().map(|r| r.0).collect();
        assert_eq!(rows, ["Workspace", "Assistant", "Builder", "Reviewer"]);
        u.go_to(3, &s);
        assert_eq!(
            (
                u.step,
                u.builder.is_some(),
                u.reviewer.clone(),
                u.subject.clone()
            ),
            (Step::Reviewer, true, None, None),
            "the clicked question, not the one before it"
        );
        u.go_to(2, &s);
        assert_eq!((u.step, u.builder.clone()), (Step::Builder, None));
    }

    #[test]
    fn a_chosen_openclaw_without_hermes_does_not_stop_the_chain_at_connect() {
        let s = ready();
        let mut u = at_assistant(&s);
        u.extra.insert("openclaw");
        u.settle(&s);
        u.cursor = u
            .choices(&s)
            .iter()
            .position(|c| c.id == "openclaw")
            .unwrap();
        u.enter(&s);
        finish_agents(&mut u, &s);
        assert_eq!(
            (u.step, u.assistant.as_deref()),
            (Step::Pipeline, Some("openclaw")),
            "no live check exists for it, so found is as far as the chain can tell"
        );
    }

    #[test]
    fn the_history_says_the_chosen_assistant_is_installed_not_missing() {
        let mut s = hermes_machine(Some("anthropic"), LoggedIn);
        let mut u = at_assistant(&s);
        u.extra.insert("openclaw");
        for (id, want) in [("hermes", "ready"), ("openclaw", "installed")] {
            u.assistant = Some(id.into());
            let h = u.history(&s);
            let a = h.iter().find(|(q, _, _)| q == "Assistant").unwrap();
            assert_eq!(a.2, want, "{id}: {a:?}");
        }
        s.hermes.provider = None;
        u.assistant = Some("hermes".into());
        let h = u.history(&s);
        assert_eq!(
            h.iter().find(|(q, _, _)| q == "Assistant").unwrap().2,
            "installed"
        );
    }

    #[test]
    fn one_agent_only_is_builder_and_reviewer_after_the_assistant() {
        let s = snap(&[("claude", true, LoggedIn)]);
        let mut u = at_assistant(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Builder);
        finish_agents(&mut u, &s);
        assert_eq!(u.step, Step::Pipeline);
        assert_eq!(u.builder, u.reviewer);
    }

    #[test]
    fn back_walks_pipeline_reviewer_builder_assistant_clearing_each_answer() {
        let s = ready();
        let mut u = started(&s);
        finish_agents(&mut u, &s);
        assert_eq!(u.step, Step::Pipeline);
        u.back(&s);
        assert_eq!((u.step, u.decision.clone()), (Step::Decision, None));
        u.back(&s);
        assert_eq!((u.step, u.reviewer.clone()), (Step::Reviewer, None));
        u.back(&s);
        assert_eq!((u.step, u.builder.clone()), (Step::Builder, None));
        assert_eq!(u.assistant.as_deref(), Some("cli"));
        u.back(&s);
        assert_eq!((u.step, u.assistant.clone()), (Step::Assistant, None));
    }

    #[test]
    fn a_rescan_that_loses_hermes_reopens_the_assistant_question_and_clears_the_rest() {
        let s = hermes_machine(Some("anthropic"), LoggedIn);
        let mut u = at_assistant(&s);
        u.enter(&s);
        finish_agents(&mut u, &s);
        assert_eq!(u.assistant.as_deref(), Some("hermes"));
        let gone = ready();
        u.settle(&gone);
        assert_eq!(
            (
                u.step,
                u.assistant.clone(),
                u.builder.clone(),
                u.reviewer.clone()
            ),
            (Step::Assistant, None, None, None)
        );
    }

    #[test]
    fn b1_three_questions_finish_on_three_enters() {
        let s = ready();
        let mut u = started(&s);
        assert_eq!(u.step, Step::Builder);
        let d = u.default_index(&s).unwrap();
        assert_eq!(u.choices(&s)[d].id, "claude");
        assert_eq!(u.cursor, d);
        u.enter(&s);
        assert_eq!(
            (u.step, u.builder.as_deref()),
            (Step::Reviewer, Some("claude"))
        );
        let d = u.default_index(&s).unwrap();
        assert_eq!(u.choices(&s)[d].id, "codex");
        assert_eq!(u.cursor, d);
        u.enter(&s);
        assert_eq!(
            (u.step, u.reviewer.as_deref()),
            (Step::Decision, Some("codex"))
        );
        u.enter(&s);
        assert_eq!(u.step, Step::Pipeline);
        assert_eq!(u.assistant.as_deref(), Some("cli"));
        assert_eq!(
            u.history(&s).len(),
            5,
            "workspace, assistant, builder, reviewer, decision"
        );
    }

    #[test]
    fn b2_one_agent_is_both_builder_and_reviewer_with_a_neutral_note() {
        let s = snap(&[("claude", true, LoggedIn)]);
        let mut u = started(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Reviewer);
        let c = u.choices(&s);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].warn.as_deref(), Some("same agent, new session"));
        assert_ne!(c[0].mark, Mark::Warn);
        u.enter(&s);
        assert_eq!(u.step, Step::Decision);
        u.enter(&s);
        assert_eq!(u.step, Step::Pipeline);
    }

    #[test]
    fn w4_none_installed_has_no_default_and_a_blocker() {
        let s = snap(&[("claude", false, LoggedOut), ("codex", false, LoggedOut)]);
        let mut u = started(&s);
        assert_eq!(u.step, Step::Builder);
        assert!(u.choices(&s).iter().all(|c| c.mark == Mark::Dim));
        assert_eq!(u.default_index(&s), None);
        let b = u.blocker(&s).unwrap();
        assert!(b.contains("No coding agent is installed"), "{b}");
        let t = tool("claude").unwrap();
        let line = crate::tui::install::script_line(t, cfg!(windows)).unwrap();
        assert!(
            b.contains(line),
            "the box shows the same line Enter will offer: {b}"
        );
        assert!(
            !b.contains(t.docs),
            "no docs link when a script line exists: {b}"
        );
        u.enter(&s);
        assert_eq!(u.builder, None, "a missing agent is never chosen as it is");
        assert_eq!(
            u.step,
            Step::Install,
            "it opens its install question instead"
        );
    }

    #[test]
    fn w3_logged_out_agent_is_never_the_default() {
        let s = snap(&[("claude", true, LoggedOut), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        let c = u.choices(&s);
        assert_eq!(c[u.default_index(&s).unwrap()].id, "codex");
        let at = c.iter().position(|c| c.id == "claude").unwrap();
        assert_eq!(c[at].note, "needs a step: log in");
        assert!(c[at].warn.is_some());
        assert_eq!(c[at].mark, Mark::Step);
        u.cursor = at;
        u.enter(&s);
        assert_eq!(u.builder.as_deref(), Some("claude"));
    }

    #[test]
    fn a_missing_herdr_keeps_the_chain_on_workspace() {
        let mut s = ready();
        s.herdr.found = false;
        s.herdr.version = None;
        let mut u = ChainUi::new();
        u.settle(&s);
        assert_eq!(u.step, Step::Workspace);
        assert!(
            u.choices(&s)[0].label.contains("Herdr"),
            "the question offers Herdr's install"
        );
        s.herdr.found = true;
        s.herdr.version = Some("0.9.1".into());
        u.settle(&s);
        assert_eq!(u.step, Step::Assistant);
    }

    #[test]
    fn a_rescan_that_removes_the_answered_agent_clears_it_and_the_later_answers() {
        let s = ready();
        let mut u = started(&s);
        u.enter(&s);
        let s2 = snap(&[("claude", false, LoggedOut), ("codex", true, LoggedIn)]);
        u.settle(&s2);
        assert_eq!((u.builder.clone(), u.reviewer.clone()), (None, None));
        assert_eq!(u.step, Step::Builder);
        assert!(u.cursor < u.choices(&s2).len());
    }

    fn on(u: &ChainUi, s: &Snapshot) -> String {
        u.choices(s)[u.cursor].id.clone()
    }

    #[test]
    fn a_rescan_keeps_the_cursor_on_the_agent_the_user_moved_to() {
        let before = snap(&[
            ("claude", true, LoggedIn),
            ("codex", true, LoggedIn),
            ("pi", true, Unknown),
        ]);
        let mut u = started(&before);
        u.cursor = u
            .choices(&before)
            .iter()
            .position(|c| c.id == "pi")
            .unwrap();
        // The scan no longer finds Codex, so Pi moves from index 2 to index 1: a cursor that kept
        // only its number would now sit on the missing Codex.
        let after = snap(&[
            ("claude", true, LoggedIn),
            ("codex", false, LoggedIn),
            ("pi", true, Unknown),
        ]);
        assert_eq!(u.cursor, 2, "before: Pi is third");
        u.resettle(&after, &before);
        assert_eq!(u.cursor, 1, "after: Pi is second");
        assert_eq!(on(&u, &after), "pi");
    }

    #[test]
    fn a_rescan_that_removes_the_agent_under_the_cursor_goes_back_to_the_default() {
        let before = ready();
        let mut u = started(&before);
        u.cursor = u
            .choices(&before)
            .iter()
            .position(|c| c.id == "codex")
            .unwrap();
        let after = snap(&[("claude", true, LoggedIn), ("codex", false, LoggedIn)]);
        u.resettle(&after, &before);
        assert_eq!(on(&u, &after), "claude");
    }

    #[test]
    fn a_rescan_that_changes_the_step_puts_the_cursor_on_the_new_default() {
        let before = ready();
        let mut u = started(&before);
        u.enter(&before);
        u.cursor = u
            .choices(&before)
            .iter()
            .position(|c| c.id == "claude")
            .unwrap();
        // Claude, the answered builder, is gone: back to the Builder question, on its default.
        let after = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        u.resettle(&after, &before);
        assert_eq!(u.step, Step::Builder);
        assert_eq!(on(&u, &after), "codex");
    }

    fn moved_to(u: &mut ChainUi, s: &Snapshot, id: &str) {
        u.cursor = u.choices(s).iter().position(|c| c.id == id).unwrap();
    }

    fn labels(u: &ChainUi, s: &Snapshot) -> Vec<String> {
        u.choices(s).into_iter().map(|c| c.label).collect()
    }

    static ADMIN: crate::catalog::Tool = crate::catalog::Tool {
        id: "fake-admin",
        name: "Fake Admin",
        groups: &[],
        install: Some(&["apt-get", "install", "fake admin"]),
        install_line: None,
        install_line_windows: None,
        install_source: None,
        install_needs_admin: true,
        no_install_reason: None,
        check: None,
        methods: &[],
        docs: "",
        connects: "",
        selectable: true,
        verified: None,
    };

    #[test]
    fn herdr_missing_offers_its_verified_install_in_the_workspace_question() {
        let mut s = snap(&[("claude", true, LoggedIn)]);
        s.herdr.found = false;
        let mut u = ChainUi::new();
        u.settle(&s);
        assert_eq!(u.step, Step::Workspace);
        let cmd = quote_cmd(tool("herdr").unwrap().install.unwrap());
        let c = u.choices(&s);
        assert_eq!(c[0].label, "Install Herdr in the background");
        assert!(c[0].note.contains(&cmd), "{c:?}");
        assert_eq!(u.enter(&s), Some(Want::Install("herdr")));
        u.work.insert("herdr".into(), Work::Installing { secs: 3 });
        assert!(
            u.choices(&s).is_empty(),
            "while it installs there is nothing to pick"
        );
        assert_eq!(u.step, Step::Workspace, "the chain waits for Herdr");
    }

    #[test]
    fn an_agent_without_a_verified_command_gets_guidance_not_an_install() {
        let s = snap(&[("qodercli", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        moved_to(&mut u, &s, "qodercli");
        assert_eq!(u.enter(&s), None, "nothing is run");
        assert_eq!(u.step, Step::Install);
        assert_eq!(u.subject.as_deref(), Some("qodercli"));
        assert_eq!(labels(&u, &s), ["Choose another agent"]);
        let b = u.blocker(&s).unwrap();
        assert!(b.contains("press r"), "{b}");
        assert!(
            b.contains("decides the program name"),
            "the box says why there is no command: {b}"
        );
        assert!(
            b.contains("See https://docs.qoder.com/cli/installation"),
            "{b}"
        );
    }

    #[test]
    fn a_vendor_script_is_offered_as_a_copy_and_never_run() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        moved_to(&mut u, &s, "claude");
        assert_eq!(u.enter(&s), None, "nothing is run");
        assert_eq!(u.step, Step::Install);
        assert_eq!(labels(&u, &s), ["Copy the command", "Choose another agent"]);
        let b = u.blocker(&s).unwrap();
        assert!(
            b.contains(
                crate::tui::install::script_line(tool("claude").unwrap(), cfg!(windows)).unwrap()
            ) && b.contains("press r"),
            "{b}"
        );
    }

    #[test]
    fn an_install_that_needs_admin_rights_offers_to_copy_never_to_run() {
        let c = install_choices(&ADMIN, false);
        let ids: Vec<_> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["copy", "another"]);
        assert!(c[0].note.contains("apt-get install 'fake admin'"), "{c:?}");
    }

    #[test]
    fn installing_in_the_background_answers_the_question_and_moves_on() {
        let mut s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        s.herdr.found = true;
        // Give the catalog tool a runnable install the way Herdr has one: use herdr as the agent.
        let mut u = started(&s);
        u.step = Step::Install;
        u.subject = Some("herdr".into());
        assert_eq!(u.choices(&s)[0].id, "install");
        assert_eq!(u.enter(&s), Some(Want::Install("herdr")));
    }

    #[test]
    fn a_missing_answered_agent_survives_a_scan_while_its_install_runs() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        u.builder = Some("claude".into());
        u.step = Step::Reviewer;
        u.work.insert("claude".into(), Work::Installing { secs: 9 });
        u.settle(&s);
        assert_eq!(
            u.builder.as_deref(),
            Some("claude"),
            "the answer stays while it installs"
        );
        u.work.clear();
        u.settle(&s);
        assert_eq!(u.builder, None, "no install running: the stale answer goes");
    }

    #[test]
    fn the_same_missing_agent_as_builder_and_reviewer_is_installed_once() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        u.builder = Some("claude".into());
        u.step = Step::Reviewer;
        u.work.insert("claude".into(), Work::Installing { secs: 2 });
        moved_to(&mut u, &s, "claude");
        assert_eq!(u.enter(&s), None, "its install already runs");
        assert_eq!(u.reviewer.as_deref(), Some("claude"));
    }

    #[test]
    fn a_finished_install_that_is_not_logged_in_becomes_a_connect_question() {
        let before = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&before);
        u.builder = Some("claude".into());
        u.reviewer = Some("codex".into());
        u.decision = Some("rules".into());
        u.step = Step::End;
        u.work
            .insert("claude".into(), Work::Installing { secs: 30 });
        u.settle(&before);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("claude"))
        );
        let after = snap(&[("claude", true, Unknown), ("codex", true, LoggedIn)]);
        u.work.clear();
        u.settle(&after);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("claude"))
        );
    }

    #[test]
    fn ready_agents_go_straight_to_the_pipeline_question_after_the_agent_questions() {
        let s = ready();
        let mut u = started(&s);
        u.enter(&s);
        u.enter(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Pipeline);
    }

    #[test]
    fn a_failed_install_keeps_the_subject_and_offers_retry_and_another_agent() {
        let s = snap(&[("qodercli", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = started(&s);
        u.builder = Some("qodercli".into());
        u.reviewer = Some("codex".into());
        u.decision = Some("rules".into());
        u.step = Step::End;
        u.work.insert(
            "qodercli".into(),
            Work::InstallFailed {
                reason: "did not finish".into(),
                fix: None,
            },
        );
        u.settle(&s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("qodercli"))
        );
        assert_eq!(
            labels(&u, &s),
            ["Choose another agent"],
            "no verified command, no retry"
        );
    }

    /// Claude Code (or any agent) installed and not logged in, the other one ready, both answered.
    fn connecting(kind: &str) -> (Snapshot, ChainUi) {
        let other = if kind == "qodercli" {
            "codex"
        } else {
            "qodercli"
        };
        let s = snap(&[(kind, true, LoggedOut), (other, true, LoggedIn)]);
        let mut u = started(&s);
        u.builder = Some(kind.into());
        u.reviewer = Some(other.into());
        u.decision = Some("rules".into());
        u.step = Step::End;
        u.settle(&s);
        assert_eq!((u.step, u.subject.as_deref()), (Step::Connect, Some(kind)));
        (s, u)
    }

    fn row_of(u: &mut ChainUi, s: &Snapshot, label: &str) {
        u.cursor = u
            .choices(s)
            .iter()
            .position(|c| c.label == label)
            .unwrap_or_else(|| panic!("no row {label}: {:?}", labels(u, s)));
    }

    #[test]
    fn connect_lists_the_catalogs_methods_including_masked_key_entry() {
        let (s, u) = connecting("codex");
        let rows = methods_for(tool("codex").unwrap(), &s);
        assert_eq!(u.choices(&s).len(), rows.len() + 1, "{:?}", labels(&u, &s));
        assert_eq!(
            labels(&u, &s).last().map(String::as_str),
            Some("Choose another agent")
        );
    }

    #[test]
    fn w3_logged_out_agent_offers_log_in_first() {
        let (s, u) = connecting("claude");
        assert_eq!(labels(&u, &s)[0], "Log in");
    }

    #[test]
    fn log_in_returns_the_tools_own_login_command_and_the_next_scan_decides() {
        let (s, mut u) = connecting("claude");
        row_of(&mut u, &s, "Log in");
        assert_eq!(
            u.enter(&s),
            Some(Want::Attach(&["claude", "auth", "login"]))
        );
        assert_eq!(
            u.step,
            Step::Connect,
            "nothing is assumed: the scan decides"
        );
    }

    #[test]
    fn an_api_key_method_shows_where_to_put_it_and_runs_nothing() {
        let (s, mut u) = connecting("claude");
        row_of(&mut u, &s, "API key");
        assert_eq!(u.enter(&s), None);
        let h = u.hint.clone().unwrap();
        assert!(
            h.contains("ANTHROPIC_API_KEY") && h.contains("press r"),
            "{h}"
        );
    }

    #[test]
    fn check_now_returns_the_live_check() {
        let (s, mut u) = connecting("claude");
        row_of(&mut u, &s, "Check now");
        assert_eq!(u.enter(&s), Some(Want::Check("claude")));
    }

    #[test]
    fn a_passed_check_collapses_to_a_history_line_with_the_latency() {
        let (s, mut u) = connecting("claude");
        u.work.insert("claude".into(), Work::Passed { ms: 6800 });
        u.settle(&s);
        assert_eq!(
            u.step,
            Step::Pipeline,
            "the reviewer is answered: nothing is left to ask"
        );
        assert!(
            u.history(&s)
                .iter()
                .any(|h| h.0 == "Builder" && h.2 == "replied in 6.8 s"),
            "{:?}",
            u.history(&s)
        );
    }

    #[test]
    fn a_failed_check_keeps_the_question_and_never_picks_another_agent() {
        let (s, mut u) = connecting("claude");
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.settle(&s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("claude"))
        );
        assert_eq!(
            u.builder.as_deref(),
            Some("claude"),
            "the choice is unchanged"
        );
        assert_eq!(labels(&u, &s)[0], "Check again");
        u.cursor = 0;
        assert_eq!(u.enter(&s), Some(Want::Check("claude")));
    }

    #[test]
    fn while_a_check_runs_there_is_nothing_to_pick() {
        let (s, mut u) = connecting("claude");
        u.work.insert("claude".into(), Work::Checking { secs: 2 });
        assert!(u.choices(&s).is_empty());
    }

    #[test]
    fn choosing_another_agent_from_connect_clears_that_answer() {
        let (s, mut u) = connecting("claude");
        row_of(&mut u, &s, "Choose another agent");
        assert_eq!(u.enter(&s), None);
        assert_eq!(
            (u.step, u.builder.clone(), u.reviewer.clone()),
            (Step::Builder, None, None)
        );
    }

    #[test]
    fn a_missing_agent_says_how_to_install_when_nothing_can_be_run() {
        let s = snap(&[("qodercli", false, LoggedIn), ("codex", true, LoggedIn)]);
        let u = started(&s);
        let c = u
            .choices(&s)
            .into_iter()
            .find(|c| c.id == "qodercli")
            .unwrap();
        assert_eq!(c.cta.as_deref(), Some("How to install Qoder CLI"));
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let c = started(&s)
            .choices(&s)
            .into_iter()
            .find(|c| c.id == "claude")
            .unwrap();
        assert_eq!(
            c.cta.as_deref(),
            Some("Install Claude Code"),
            "a script is shown to copy"
        );
    }

    #[test]
    fn a_running_install_and_a_running_check_have_a_wait_line_with_the_clock() {
        let (s, mut u) = connecting("claude");
        assert_eq!(u.wait_line(&s), None, "nothing runs yet");
        u.work.insert("claude".into(), Work::Checking { secs: 42 });
        assert!(u.wait_line(&s).unwrap().contains("00:42"));
        u.work
            .insert("claude".into(), Work::Installing { secs: 75 });
        let w = u.wait_line(&s).unwrap();
        assert!(w.contains("01:15") && w.contains("Claude Code"), "{w}");
    }

    #[test]
    fn a_failure_is_three_lines_with_the_exact_fix_and_a_hint_is_one_line() {
        let (s, mut u) = connecting("claude");
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.settle(&s);
        let b = u.blocker(&s).unwrap();
        let lines: Vec<_> = b.lines().collect();
        assert_eq!(lines.len(), 3, "{b}");
        assert!(lines[0].starts_with("Claude Code: not logged in"), "{b}");
        assert!(lines[1].starts_with("Unchanged:"), "{b}");
        assert_eq!(lines[2], "Fix: claude auth login");
        u.work.clear();
        u.settle(&s);
        row_of(&mut u, &s, "API key");
        u.enter(&s);
        assert!(u.blocker(&s).unwrap().contains("ANTHROPIC_API_KEY"));
    }

    #[test]
    fn herdr_needs_no_box_because_its_install_row_already_shows_the_command() {
        let mut s = snap(&[("claude", true, LoggedIn)]);
        s.herdr.found = false;
        let mut u = ChainUi::new();
        u.settle(&s);
        assert_eq!(u.blocker(&s), None, "the command is on the row");
        u.work.insert("herdr".into(), Work::Installing { secs: 1 });
        assert_eq!(
            u.blocker(&s),
            None,
            "and a box must not contradict a running install"
        );
    }

    #[test]
    fn a_failed_herdr_install_shows_its_reason_and_fix_where_the_running_one_shows_nothing() {
        let mut s = snap(&[("claude", true, LoggedIn)]);
        s.herdr.found = false;
        let mut u = ChainUi::new();
        u.settle(&s);
        u.work.insert(
            "herdr".into(),
            Work::InstallFailed {
                reason: "download failed".into(),
                fix: Some("check the network, then retry".into()),
            },
        );
        let b = u.blocker(&s).expect("the failure is shown");
        assert!(b.contains("Herdr: download failed."), "{b}");
        assert!(b.contains("Fix: check the network, then retry"), "{b}");
    }

    #[test]
    fn a_hint_chosen_after_a_failed_check_is_shown_below_the_failure() {
        let (s, mut u) = connecting("claude");
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.settle(&s);
        row_of(&mut u, &s, "API key");
        u.enter(&s);
        let b = u.blocker(&s).unwrap();
        assert!(
            b.contains("Fix: claude auth login"),
            "the failure stays: {b}"
        );
        assert!(b.contains("ANTHROPIC_API_KEY"), "and the hint follows: {b}");
    }

    #[test]
    fn a_failed_check_offers_check_again_once_not_check_now_as_well() {
        let (s, mut u) = connecting("claude");
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "not logged in".into(),
                fix: None,
            },
        );
        u.settle(&s);
        let l = labels(&u, &s);
        assert!(
            l.contains(&"Check again".to_string()) && !l.contains(&"Check now".to_string()),
            "{l:?}"
        );
    }

    #[test]
    fn choose_another_agent_has_no_note_to_crowd_its_label() {
        let (s, u) = connecting("claude");
        let c = u.choices(&s).pop().unwrap();
        assert_eq!(
            (c.label.as_str(), c.note.as_str()),
            ("Choose another agent", "")
        );
    }

    #[test]
    fn the_recommended_agents_come_first_among_the_installed() {
        let s = snap(&[
            ("pi", true, Unknown),
            ("codex", true, LoggedIn),
            ("claude", true, LoggedIn),
        ]);
        let ids: Vec<_> = started(&s).choices(&s).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["claude", "codex", "pi"]);
    }

    #[test]
    fn the_reviewer_cursor_avoids_the_builder_when_nothing_is_verified() {
        let s = snap(&[("claude", true, Unknown), ("codex", true, Unknown)]);
        let mut u = started(&s);
        assert_eq!(u.default_index(&s), None, "never a silent default");
        u.enter(&s);
        assert_eq!(u.builder.as_deref(), Some("claude"));
        assert_eq!(u.choices(&s)[u.cursor].id, "codex");
    }

    #[test]
    fn only_the_three_recommended_missing_agents_are_listed() {
        let s = snap(&[
            ("pi", false, Unknown),
            ("amp", false, Unknown),
            ("gemini", false, Unknown),
            ("cursor", false, Unknown),
            ("codex", false, Unknown),
            ("claude", false, Unknown),
        ]);
        let ids: Vec<_> = started(&s).choices(&s).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["claude", "codex", "gemini"]);
    }

    #[test]
    fn installed_agents_are_listed_ready_first_then_unverified_then_logged_out() {
        let s = snap(&[
            ("claude", true, LoggedOut),
            ("pi", true, Unknown),
            ("amp", true, LoggedIn),
            ("codex", true, LoggedOut),
        ]);
        let ids: Vec<_> = started(&s).choices(&s).into_iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            ["amp", "pi", "claude", "codex"],
            "a ready agent is never below one that still needs a step"
        );
    }

    #[test]
    fn missing_agents_with_a_verified_install_come_before_names_with_none() {
        // Copilot installs with npm on every platform; Qoder has no command. Qoder comes first in the
        // scan, so only the ranking can put Copilot above it. (OpenCode has a command on Linux and
        // macOS only, which would make this test depend on the platform.)
        let s = snap(&[
            ("qodercli", false, Unknown),
            ("qodercli", false, Unknown),
            ("copilot", false, Unknown),
            ("claude", false, Unknown),
        ]);
        let ids: Vec<_> = started(&s).choices(&s).into_iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            ["claude", "copilot", "qodercli"],
            "the agents IGRIS can help install lead the short list of missing ones"
        );
    }

    #[test]
    fn the_hermes_row_uses_the_vendors_product_name() {
        let s = ready();
        let u = at_assistant(&s);
        assert_eq!(labels(&u, &s)[0], "Hermes Agent");
        assert_eq!(
            u.choices(&s)[0].cta.as_deref(),
            Some("Install Hermes Agent"),
            "Hermes Agent installs with the vendor's script, which the install question offers to copy"
        );
    }

    #[test]
    fn back_goes_one_step_and_clears_that_answer_and_the_later_ones() {
        let s = ready();
        let mut u = started(&s);
        u.enter(&s);
        u.back(&s);
        assert_eq!(
            (u.step, u.builder.clone(), u.reviewer.clone()),
            (Step::Builder, None, None)
        );
        u.enter(&s);
        u.enter(&s);
        u.enter(&s);
        assert_eq!(u.step, Step::Pipeline);
        u.back(&s);
        assert_eq!(u.step, Step::Decision);
        u.back(&s);
        assert_eq!(u.step, Step::Reviewer);
        assert_eq!(
            (u.builder.as_deref(), u.reviewer.clone()),
            (Some("claude"), None)
        );
    }

    // ---- Pipeline and Verify (slice 4a) ----

    fn proposal(command: &str, why: &str) -> Proposal {
        Proposal {
            command: command.into(),
            why: why.into(),
        }
    }

    /// Builder and reviewer answered with their defaults: the chain is on the Pipeline question.
    fn at_pipeline(s: &Snapshot, proposals: Vec<Proposal>) -> ChainUi {
        let mut u = at_assistant(s);
        u.proposals = proposals;
        u.risky = vec![".env*".into(), "**/auth/**".into()];
        u.enter(s);
        finish_agents(&mut u, s);
        u
    }

    fn passed(u: &mut ChainUi, ids: &[&str]) {
        for id in ids {
            u.work.insert((*id).to_string(), Work::Passed { ms: 900 });
        }
    }

    /// On the Verify question with every row still unchecked.
    fn at_verify(s: &Snapshot) -> ChainUi {
        let mut u = at_pipeline(s, vec![proposal("cargo test", "found Cargo.toml")]);
        u.enter(s);
        assert_eq!(u.step, Step::Verify);
        u
    }

    /// On the Link question, the engines not asked yet: no view, nothing planned.
    fn at_link(s: &Snapshot) -> ChainUi {
        let mut u = at_verify(s);
        passed(&mut u, &["herdr", "claude", "codex"]);
        assert_eq!(u.enter(s), Some(Want::Plan));
        u
    }

    fn view(diff: Vec<DiffLine>, same: bool) -> LinkView {
        LinkView {
            path: "/repo/igris.toml".into(),
            in_repo: true,
            other: Some("your user config folder"),
            existed: !diff.iter().all(|l| matches!(l, DiffLine::Add(_))),
            same,
            diff,
            ..LinkView::default()
        }
    }

    fn added(n: usize) -> Vec<DiffLine> {
        (0..n).map(|i| DiffLine::Add(format!("line {i}"))).collect()
    }

    fn ids(u: &ChainUi, s: &Snapshot) -> Vec<String> {
        u.choices(s).into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn continue_on_verify_opens_link_and_asks_the_app_to_plan_the_change() {
        let s = ready();
        let u = at_link(&s);
        assert_eq!((u.step, u.verified, u.linked), (Step::Link, true, false));
        assert!(u.link.is_none(), "the model plans nothing itself");
    }

    #[test]
    fn link_waits_while_the_app_has_not_planned_the_change() {
        let s = ready();
        let u = at_link(&s);
        assert!(u.choices(&s).is_empty());
        assert!(u.wait_line(&s).is_some_and(|w| w.contains("igris.toml")));
    }

    #[test]
    fn a_change_to_write_leads_with_write_then_offers_the_other_place() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(added(3), false));
        assert_eq!(ids(&u, &s), ["write", "switch"]);
        assert_eq!(u.enter(&s), Some(Want::Apply));
        assert_eq!(
            (u.step, u.linked),
            (Step::Link, false),
            "asking to write answers nothing"
        );
        u.cursor = 1;
        assert_eq!(u.enter(&s), Some(Want::Switch));
    }

    #[test]
    fn the_switch_row_names_the_other_place_and_is_absent_without_one() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(added(3), false));
        let switch = u.choices(&s).remove(1);
        assert!(
            switch.label.contains("your user config folder"),
            "{switch:?}"
        );
        u.link.as_mut().unwrap().other = None;
        assert_eq!(ids(&u, &s), ["write"]);
    }

    #[test]
    fn a_file_that_already_matches_offers_continue_and_continue_ends_link() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(vec![DiffLine::Same("a".into())], true));
        assert_eq!(ids(&u, &s)[0], "continue");
        assert_eq!(
            u.enter(&s),
            Some(Want::Confirm),
            "the app checks the file once more before Save ends"
        );
        assert_eq!((u.step, u.linked), (Step::Link, false));
        u.confirm_link();
        assert_eq!((u.step, u.linked), (Step::Test, true));
    }

    #[test]
    fn problems_offer_to_try_again_and_a_broken_file_offers_the_defaults() {
        let s = ready();
        let mut u = at_link(&s);
        let mut v = view(vec![], false);
        v.problems = vec!["Cannot read /repo/igris.toml: denied".into()];
        u.link = Some(v.clone());
        assert_eq!(ids(&u, &s), ["again"]);
        assert_eq!(u.enter(&s), Some(Want::Plan));
        v.broken = true;
        u.link = Some(v);
        assert_eq!(ids(&u, &s), ["fresh"]);
        assert_eq!(u.enter(&s), Some(Want::StartFresh));
        assert!(u.blocker(&s).is_some_and(|b| b.contains("denied")));
    }

    #[test]
    fn a_failed_write_is_said_in_words_and_changes_nothing_here() {
        let s = ready();
        let mut u = at_link(&s);
        let mut v = view(added(2), false);
        v.outcome = Some(Err("Permission denied".into()));
        u.link = Some(v);
        let b = u.blocker(&s).unwrap();
        assert!(
            b.contains("Permission denied") && b.contains("Nothing was changed"),
            "{b}"
        );
        assert_eq!(ids(&u, &s)[0], "write", "the user can try again");
    }

    #[test]
    fn a_written_file_says_where_and_continue_leads() {
        let s = ready();
        let mut u = at_link(&s);
        let mut v = view(vec![DiffLine::Same("a".into())], true);
        v.outcome = Some(Ok(
            "Wrote /repo/igris.toml. Commit it before you run a task.".into(),
        ));
        u.link = Some(v);
        assert_eq!(ids(&u, &s)[0], "continue");
        let n = u.note().join(" ");
        assert!(n.contains("Wrote /repo/igris.toml"), "{n}");
    }

    #[test]
    fn after_a_write_the_other_place_is_not_offered_but_before_it_is() {
        let s = ready();
        let mut u = at_link(&s);
        let mut v = view(vec![DiffLine::Same("a".into())], true);
        u.link = Some(v.clone());
        assert_eq!(
            ids(&u, &s),
            ["continue", "switch"],
            "a file that matches may still go elsewhere"
        );
        v.outcome = Some(Ok("Wrote /repo/igris.toml.".into()));
        u.link = Some(v);
        assert_eq!(
            ids(&u, &s),
            ["continue"],
            "it was just written: Continue is the way on"
        );
    }

    #[test]
    fn going_back_drops_a_hint_that_belonged_to_the_question_left() {
        let s = ready();
        let mut u = at_verify(&s);
        u.hint = Some("Nothing to test: every tool with a live check has passed.".into());
        u.back(&s);
        assert_eq!(u.step, Step::Pipeline);
        assert_eq!(
            u.blocker(&s),
            None,
            "the Checks question shows no stale Test tools message"
        );
    }

    #[test]
    fn back_from_link_returns_to_verify_and_forgets_the_plan() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(added(3), false));
        u.back(&s);
        assert_eq!(u.step, Step::Verify);
        assert!(u.link.is_none() && !u.verified && !u.linked);
    }

    #[test]
    fn back_from_the_end_returns_to_link_and_unanswers_it() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(vec![DiffLine::Same("a".into())], true));
        u.enter(&s);
        u.confirm_link();
        assert_eq!(u.step, Step::Test);
        u.back(&s);
        assert_eq!((u.step, u.linked, u.verified), (Step::Link, false, true));
        assert!(u.link.is_none(), "the app plans it again");
    }

    #[test]
    fn a_scan_never_moves_the_chain_off_link() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(added(3), false));
        u.settle(&s);
        assert_eq!((u.step, u.linked), (Step::Link, false));
        let mut gone = ready();
        gone.agents.retain(|a| a.kind != "codex");
        u.settle(&gone);
        assert_eq!(
            u.step,
            Step::Reviewer,
            "a lost agent still reopens its question"
        );
        assert!(u.link.is_none() && !u.linked);
    }

    #[test]
    fn the_diff_scrolls_by_pages_and_stops_at_its_ends() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(added(30), false));
        u.scroll_diff(10);
        assert_eq!(u.scroll, 10);
        u.scroll_diff(100);
        assert_eq!(u.scroll, 29, "the last line is the last position");
        u.scroll_diff(-100);
        assert_eq!(u.scroll, 0);
    }

    #[test]
    fn history_names_the_file_after_link_is_answered() {
        let s = ready();
        let mut u = at_link(&s);
        u.link = Some(view(vec![DiffLine::Same("a".into())], true));
        assert!(u.history(&s).iter().all(|h| h.0 != "Save"));
        u.enter(&s);
        u.confirm_link();
        let h = u.history(&s);
        let link = h.iter().find(|h| h.0 == "Save").unwrap();
        assert_eq!(
            (link.1.as_str(), link.2.as_str()),
            ("igris.toml", "in this repository")
        );
    }

    #[test]
    fn the_pipeline_question_follows_the_reviewer_and_lists_the_proposals_then_the_typing_row() {
        let s = ready();
        let u = at_pipeline(
            &s,
            vec![
                proposal("make check", "in igris.toml"),
                proposal("cargo test", "found Cargo.toml"),
            ],
        );
        assert_eq!(u.step, Step::Pipeline);
        assert_eq!(
            labels(&u, &s),
            ["make check", "cargo test", "Type my own command"]
        );
        assert_eq!(u.choices(&s)[0].note, "in igris.toml");
        assert_eq!(u.default_index(&s), Some(0));
        assert_eq!(u.cursor, 0, "the first proposal is preselected");
    }

    #[test]
    fn with_no_proposal_the_only_row_is_typing_one() {
        let s = ready();
        let u = at_pipeline(&s, vec![]);
        assert_eq!(labels(&u, &s), ["Type my own command"]);
    }

    #[test]
    fn choosing_a_proposal_answers_the_question_and_goes_to_verify() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![proposal("cargo test", "found Cargo.toml")]);
        assert_eq!(u.enter(&s), None, "nothing is run here");
        assert_eq!(u.check.as_deref(), Some("cargo test"));
        assert_eq!(u.step, Step::Verify);
        let h = u.history(&s);
        let line = h.iter().find(|(q, _, _)| q == "Checks").unwrap();
        assert_eq!(line.1, "cargo test");
        assert!(line.2.contains("2 risky paths"), "{line:?}");
    }

    #[test]
    fn the_typing_row_opens_a_field_and_an_empty_value_is_refused_in_words() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        assert!(u.typing.is_some());
        assert!(u.choices(&s).is_empty(), "the field is the question now");
        u.submit_typed();
        assert_eq!((u.step, u.check.clone()), (Step::Pipeline, None));
        assert!(
            u.hint.as_deref().is_some_and(|h| h.contains("npm test")),
            "{:?}",
            u.hint
        );
    }

    #[test]
    fn a_typed_command_is_trimmed_stored_and_the_chain_moves_on() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        u.typing = Some(Input::new("  make verify  "));
        u.submit_typed();
        assert_eq!(u.check.as_deref(), Some("make verify"));
        assert_eq!(
            (u.step, u.typing.is_none(), u.hint.is_none()),
            (Step::Verify, true, true)
        );
    }

    #[test]
    fn back_closes_the_field_first_then_returns_to_the_decision() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        u.back(&s);
        assert_eq!((u.step, u.typing.is_none()), (Step::Pipeline, true));
        u.back(&s);
        assert_eq!((u.step, u.decision.clone()), (Step::Decision, None));
    }

    #[test]
    fn back_from_verify_clears_the_check_command() {
        let s = ready();
        let mut u = at_verify(&s);
        u.back(&s);
        assert_eq!(
            (u.step, u.check.clone(), u.verified),
            (Step::Pipeline, None, false)
        );
    }

    #[test]
    fn a_rescan_keeps_the_pipeline_question_and_the_typed_text() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        u.typing = Some(Input::new("make ver"));
        u.resettle(&s, &s);
        assert_eq!(u.step, Step::Pipeline);
        assert_eq!(u.typing.as_ref().map(Input::value), Some("make ver"));
    }

    #[test]
    fn a_rescan_keeps_verify_and_the_answers_before_it() {
        let s = ready();
        let mut u = at_verify(&s);
        u.resettle(&s, &s);
        assert_eq!(
            (u.step, u.check.as_deref()),
            (Step::Verify, Some("cargo test"))
        );
    }

    #[test]
    fn a_missing_herdr_resets_the_answers_but_keeps_what_the_state_fed() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![proposal("cargo test", "found Cargo.toml")]);
        let mut gone = ready();
        gone.herdr.found = false;
        u.settle(&gone);
        assert_eq!(u.step, Step::Workspace);
        assert_eq!(u.proposals.len(), 1);
        assert_eq!(u.risky.len(), 2);
        assert!(u.check.is_none() && u.builder.is_none());
    }

    #[test]
    fn verify_lists_herdr_the_builder_and_the_reviewer_once_each_with_their_roles() {
        let s = ready();
        let u = at_verify(&s);
        let rows = u.verify_rows(&s);
        let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, ["herdr", "claude", "codex"]);
        assert_eq!(rows[1].roles, ["Builder"]);
        assert!(rows.iter().all(|r| r.required));
    }

    #[test]
    fn one_agent_as_builder_and_reviewer_is_one_row_with_both_roles() {
        let s = snap(&[("claude", true, LoggedIn)]);
        let mut u = at_assistant(&s);
        u.proposals = vec![proposal("cargo test", "found Cargo.toml")];
        u.enter(&s);
        finish_agents(&mut u, &s);
        u.enter(&s);
        let rows = u.verify_rows(&s);
        let claude: Vec<_> = rows.iter().filter(|r| r.id == "claude").collect();
        assert_eq!(claude.len(), 1);
        assert_eq!(claude[0].roles, ["Builder", "Reviewer"]);
    }

    #[test]
    fn a_hermes_assistant_is_an_optional_row() {
        let s = hermes_machine(Some("gemini"), LoggedIn);
        let mut u = at_assistant(&s);
        u.proposals = vec![proposal("cargo test", "found Cargo.toml")];
        u.enter(&s);
        finish_agents(&mut u, &s);
        u.enter(&s);
        let hermes = u
            .verify_rows(&s)
            .into_iter()
            .find(|r| r.id == "hermes")
            .unwrap();
        assert_eq!((hermes.required, hermes.roles), (false, vec!["Assistant"]));
    }

    #[test]
    fn check_all_leads_until_every_tool_passed_then_continue_replaces_it() {
        let s = ready();
        let mut u = at_verify(&s);
        let c = u.choices(&s);
        assert_eq!(c[0].id, "all");
        assert_eq!(u.enter(&s), Some(Want::CheckAll));
        assert_eq!(
            u.step,
            Step::Verify,
            "asking for the checks answers nothing"
        );
        passed(&mut u, &["herdr", "claude"]);
        assert_eq!(u.choices(&s)[0].id, "all", "codex is still unchecked");
        passed(&mut u, &["codex"]);
        assert_eq!(u.choices(&s)[0].id, "continue");
        assert_eq!(
            u.enter(&s),
            Some(Want::Plan),
            "Save is next, and it is planned"
        );
        assert_eq!((u.step, u.verified), (Step::Link, true));
    }

    #[test]
    fn continue_is_never_offered_while_a_required_tool_is_unchecked() {
        let s = ready();
        let mut u = at_verify(&s);
        passed(&mut u, &["herdr", "claude"]);
        assert!(u.choices(&s).iter().all(|c| c.id != "continue"));
    }

    #[test]
    fn due_names_the_tools_with_a_live_check_that_have_no_result_yet() {
        let s = ready();
        let mut u = at_verify(&s);
        assert_eq!(u.due(&s), ["herdr", "claude", "codex"]);
        passed(&mut u, &["claude"]);
        u.work.insert("codex".into(), Work::Checking { secs: 1 });
        assert_eq!(u.due(&s), ["herdr"], "a running check is not started twice");
    }

    #[test]
    fn a_running_check_leaves_nothing_to_pick_and_stays_on_verify() {
        let s = ready();
        let mut u = at_verify(&s);
        u.work.insert("claude".into(), Work::Checking { secs: 4 });
        u.resettle(&s, &s);
        assert_eq!(
            u.step,
            Step::Verify,
            "a check started here is not a Connect question"
        );
        assert!(u.choices(&s).is_empty());
        let w = u.wait_line(&s).expect("a wait line");
        assert!(w.contains("Claude Code") && w.contains("00:04"), "{w}");
    }

    #[test]
    fn a_failed_agent_check_opens_connect_and_a_pass_returns_to_verify() {
        let s = ready();
        let mut u = at_verify(&s);
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "Not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.resettle(&s, &s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("claude"))
        );
        passed(&mut u, &["claude"]);
        u.resettle(&s, &s);
        assert_eq!(
            u.step,
            Step::Verify,
            "not the Checks question again: it is answered"
        );
    }

    #[test]
    fn an_agent_that_fails_while_test_is_open_is_fixed_and_the_chain_returns_to_test() {
        let s = ready();
        let mut u = at_verify(&s);
        u.verified = true;
        u.linked = true;
        u.step = Step::Test;
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "Not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.resettle(&s, &s);
        assert_eq!(
            (u.step, u.subject.as_deref()),
            (Step::Connect, Some("claude"))
        );
        passed(&mut u, &["claude"]);
        u.resettle(&s, &s);
        assert_eq!(
            u.step,
            Step::Test,
            "not Checks, Test tools or Save: all answered"
        );
    }

    #[test]
    fn a_failed_herdr_check_stays_on_verify_with_the_failure_in_the_box() {
        let s = ready();
        let mut u = at_verify(&s);
        u.work.insert(
            "herdr".into(),
            Work::CheckFailed {
                reason: "herdr did not answer".into(),
                fix: Some("herdr --version".into()),
            },
        );
        u.resettle(&s, &s);
        assert_eq!(u.step, Step::Verify);
        let b = u.blocker(&s).expect("a box");
        assert!(
            b.contains("Herdr") && b.contains("Fix: herdr --version"),
            "{b}"
        );
        assert_eq!(u.choices(&s)[0].id, "all", "check again, never continue");
    }

    #[test]
    fn a_tool_row_checks_that_tool_again() {
        let s = ready();
        let mut u = at_verify(&s);
        passed(&mut u, &["herdr", "claude", "codex"]);
        let at = u
            .choices(&s)
            .iter()
            .position(|c| c.id == "tool:codex")
            .unwrap();
        u.cursor = at;
        assert_eq!(u.enter(&s), Some(Want::Check("codex")));
    }

    #[test]
    fn the_verify_notes_say_the_role_and_the_result() {
        let s = ready();
        let mut u = at_verify(&s);
        passed(&mut u, &["claude"]);
        let notes: Vec<_> = u.choices(&s).iter().map(|c| c.note.clone()).collect();
        assert!(
            notes.iter().any(|n| n == "Builder · replied in 0.9 s"),
            "{notes:?}"
        );
        assert!(
            notes.iter().any(|n| n == "Reviewer · not checked yet"),
            "{notes:?}"
        );
    }

    #[test]
    fn link_follows_verify_and_back_from_it_returns_to_verify() {
        let s = ready();
        let mut u = at_verify(&s);
        passed(&mut u, &["herdr", "claude", "codex"]);
        u.enter(&s);
        assert_eq!(u.step, Step::Link);
        u.back(&s);
        assert_eq!((u.step, u.verified), (Step::Verify, false));
    }

    #[test]
    fn an_agent_without_a_live_check_is_clear_once_the_scan_finds_it() {
        // Most catalog agents have no live check: they must not hold Verify back for good.
        let s = snap(&[("claude", true, LoggedIn), ("gemini", true, LoggedIn)]);
        let mut u = ChainUi::new();
        u.assistant = Some("cli".into());
        u.builder = Some("gemini".into());
        u.reviewer = Some("claude".into());
        u.decision = Some("rules".into());
        u.check = Some("cargo test".into());
        u.settle(&s);
        assert_eq!(u.step, Step::Verify);
        let g = u
            .verify_rows(&s)
            .into_iter()
            .find(|r| r.id == "gemini")
            .unwrap();
        assert_eq!(g.state, VerifyState::Installed);
        assert!(g.clear());
        assert!(
            !u.due(&s).contains(&"gemini"),
            "there is nothing to run for it"
        );
        assert!(
            u.choices(&s)
                .iter()
                .any(|c| c.note == "Builder · installed, no live check"),
            "{:?}",
            u.choices(&s)
        );
        passed(&mut u, &["herdr", "claude"]);
        assert_eq!(u.choices(&s)[0].id, "continue");
    }

    #[test]
    fn closing_the_field_or_editing_it_clears_the_refusal() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        u.submit_typed();
        assert!(u.hint.is_some(), "an empty command is refused");
        u.type_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            u.typing.is_none() && u.hint.is_none(),
            "Esc closes the field and the box"
        );
        u.enter(&s);
        u.submit_typed();
        assert!(u.hint.is_some());
        u.type_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(u.hint.is_none(), "typing again answers the refusal");
    }

    #[test]
    fn a_paste_goes_into_the_open_field_only() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![proposal("cargo test", "found Cargo.toml")]);
        assert!(
            !u.paste("npm test"),
            "no field is open: the paste is not taken"
        );
        assert!(u.typing.is_none() && u.check.is_none());
        u.cursor = 1;
        u.enter(&s);
        assert!(u.paste("cargo test --workspace\n-- --nocapture"));
        assert_eq!(
            u.typing.as_ref().map(Input::value),
            Some("cargo test --workspace -- --nocapture"),
            "a line break becomes a space"
        );
        assert_eq!(u.step, Step::Pipeline, "a paste never answers the question");
    }

    #[test]
    fn a_scan_that_reopens_the_builder_closes_the_command_field() {
        let s = ready();
        let mut u = at_pipeline(&s, vec![]);
        u.enter(&s);
        u.typing = Some(Input::new("make ver"));
        // The scan lost the builder: the chain asks the Builder again.
        let gone = snap(&[("codex", true, LoggedIn)]);
        u.resettle(&gone, &s);
        assert_eq!(u.step, Step::Builder);
        assert!(
            u.typing.is_none(),
            "Enter must not answer Checks without a builder"
        );
    }

    #[test]
    fn verify_starts_on_its_first_row_whatever_row_opened_it() {
        let s = ready();
        let proposals = vec![
            proposal("make check", "in igris.toml"),
            proposal("cargo test", "found Cargo.toml"),
            proposal("npm test", "found package.json"),
            proposal("pytest", "found pyproject.toml"),
        ];
        let mut u = at_pipeline(&s, proposals.clone());
        u.cursor = 3;
        u.enter(&s);
        assert_eq!((u.step, u.cursor), (Step::Verify, 0), "a proposal row");
        let mut u = at_pipeline(&s, proposals);
        u.cursor = 4;
        u.enter(&s);
        u.typing = Some(Input::new("make verify"));
        u.submit_typed();
        assert_eq!((u.step, u.cursor), (Step::Verify, 0), "the typing row");
        assert_eq!(u.choices(&s)[u.cursor].id, "all");
    }
}
