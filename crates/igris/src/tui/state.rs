//! The whole app state, and the one function that changes it.
use super::action::Action;
use super::apply::Change;
use super::check::CheckUi;
use super::connect::Connect;
use super::detect_worker::Msg;
use super::fix::{Fix, INSTALL_HERDR_ARGV};
use super::pipeline_screen::PipelineUi;
use super::review::ReviewUi;
use super::test_screen::TestUi;
use super::tools_screen::ToolsUi;
use super::verify_screen::VerifyUi;
use igris_detect::Snapshot;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Home,
    /// Titled "Scan": the variant keeps its first name.
    Check,
    Tools,
    Pipeline,
    Verify,
    Review,
    Test,
}

impl Screen {
    pub const ALL: [Screen; 6] = [
        Screen::Check,
        Screen::Tools,
        Screen::Pipeline,
        Screen::Verify,
        Screen::Review,
        Screen::Test,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Screen::Home => "Home",
            Screen::Check => "Scan",
            Screen::Tools => "Tools",
            Screen::Pipeline => "Pipeline",
            Screen::Verify => "Verify",
            Screen::Review => "Review",
            Screen::Test => "Test",
        }
    }

    fn step(self, by: usize) -> Screen {
        if self == Screen::Home {
            return if by == 1 { Screen::Check } else { Screen::Test };
        }
        let i = Screen::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Screen::ALL[(i + by) % Screen::ALL.len()]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    Discard,
    Install,
    SampleTask,
    ApproveTask(super::home::Approval),
    /// Approve starting a task that was held before it started (the exact text is in the box).
    ApproveStart(super::home::StartApproval),
    /// Install this tool from the Tools step, in the background.
    InstallTool(&'static str),
    /// Pull this model (a place in the fit table) with Ollama, in the background.
    Pull(usize),
}

/// What a row that needs a step offers, kept whole so a rescan cannot change it under the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixDialog {
    pub title: String,
    pub detail: String,
    pub fixes: Vec<Fix>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Overlay {
    Help,
    Palette,
    Fix(FixDialog),
    Confirm(Confirm),
    /// The methods of one tool, then the hint or the key entry of the chosen one.
    Connect(Connect),
    /// A failed live check of this tool: why, what was left alone, the command that fixes it.
    Failure(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub screen: Screen,
    pub home_view: super::home::HomeUi,
    #[cfg(test)]
    pub task_home: Option<PathBuf>,
    pub overlay: Option<Overlay>,
    /// Unsaved changes: quitting asks first.
    pub dirty: bool,
    pub detecting: bool,
    pub size: (u16, u16),
    /// What blocks running tasks, in words, from the Check screen (None when nothing does).
    pub blocker: Option<String>,
    /// `checks.command` is set in the form.
    pub command_set: bool,
    /// An `igris.toml` that matches the form exists on disk.
    pub applied: bool,
    pub tested: bool,
    /// What is typed in the help filter or the palette.
    pub query: String,
    /// The palette's chosen row, or the help's scroll offset.
    pub cursor: usize,
    pub check: CheckUi,
    pub tools: ToolsUi,
    pub verify: VerifyUi,
    pub pipeline: PipelineUi,
    pub review: ReviewUi,
    pub test: TestUi,
    /// The user's home directory, for the user-level config target.
    pub home: Option<PathBuf>,
    /// The last scan, kept for screens that need it (Pipeline's agent list).
    pub snapshot: Option<Snapshot>,
    /// The repository the app was opened on.
    pub repo: PathBuf,
    /// The first scan, while it runs: probes done, total, and the one that is next.
    pub scan: Option<(usize, usize, &'static str)>,
    /// Where the pointer last was (a mouse-move event), for the hover highlight.
    pub hover: Option<(u16, u16)>,
    /// The result of the last action, in words.
    pub toast: Option<String>,
    /// Counts loop turns, for the spinner.
    pub tick: usize,
    /// A scan was requested. Coalesce requests while another scan is running.
    pub rescan_wanted: bool,
    /// The guided chain; `None` is the dashboard (`igris --home`).
    pub chain: Option<super::chain::model::ChainUi>,
}

impl State {
    pub fn open_home(&mut self) {
        #[cfg(test)]
        let home = self
            .task_home
            .clone()
            .unwrap_or_else(igris_core::decide::igris_home);
        #[cfg(not(test))]
        let home = igris_core::decide::igris_home();
        self.home_view.reload(&home, &self.repo);
        self.screen = Screen::Home;
    }

    pub fn start_scan(&mut self) -> Effect {
        if self.detecting {
            return Effect::None;
        }
        self.rescan_wanted = false;
        self.detecting = true;
        Effect::Rescan
    }

    pub fn start_requested_scan(&mut self) -> Effect {
        if self.rescan_wanted {
            return self.start_scan();
        }
        Effect::None
    }

    pub fn finish_attached(
        &mut self,
        program: &str,
        result: std::io::Result<std::process::ExitStatus>,
    ) {
        self.rescan_wanted |= result.is_ok();
        self.toast = Some(match result {
            Ok(status) if status.success() => format!("{program} finished. Scanning again."),
            Ok(status) => format!("{program} ended with {status}. Scanning again."),
            Err(e) => format!("Could not start {program}: {e}"),
        });
    }

    /// Take in a message from a background worker.
    pub fn apply(&mut self, m: Msg) {
        let snap = match m {
            Msg::Progress(done, total, what) => {
                self.scan = Some((done, total, what));
                return;
            }
            Msg::Detected(snap) => snap,
            Msg::Checked(list) => {
                self.test.checks = Some(list);
                self.test.running = false;
                return;
            }
            Msg::Found(ids) => {
                self.tools.found = ids.into_iter().collect();
                super::chain::feed(self);
                return;
            }
            Msg::Sampled(r) => {
                self.test.sample_running = false;
                self.test.blocked = None;
                self.tested = r.is_ok();
                let (Ok(text) | Err(text)) = &r;
                self.test.left_behind = super::sample::leftover_note(text);
                self.test.sample = Some(r);
                return;
            }
            Msg::SampleBlocked(id, words) => {
                self.test.sample_running = false;
                self.test.blocked = Some(id);
                self.tested = false;
                self.test.left_behind = super::sample::leftover_note(&words);
                self.test.sample = Some(Err(words));
                return;
            }
            Msg::Fit(report) => {
                self.tools.fit = Some(*report);
                self.show_fit();
                return;
            }
            Msg::StoreWaiting(timed_out) => {
                super::connect::store_waiting(self, timed_out);
                return;
            }
            Msg::Job(id, end) => {
                if id.0 >= 0x8000_0000 && id != super::connect::STORE_JOB {
                    #[cfg(test)]
                    let home = self
                        .task_home
                        .clone()
                        .unwrap_or_else(igris_core::decide::igris_home);
                    #[cfg(not(test))]
                    let home = igris_core::decide::igris_home();
                    self.home_view.refresh_launches(&home, &self.repo);
                    self.home_view.finish_job(id, &end);
                    self.home_view.reload(&home, &self.repo);
                    return;
                }
                if id == super::connect::STORE_JOB {
                    super::connect::on_store(self, end);
                } else {
                    super::install::dispatch(self, id, end);
                }
                super::chain::sync(self);
                return;
            }
        };
        self.scan = None;
        self.check.set(&snap);
        self.show_fit();
        if self.pipeline.form.is_none() && self.pipeline.broken.is_none() {
            // The form starts once, from the first scan; later scans never overwrite edits.
            self.applied = self.pipeline.load(&self.repo, &snap);
            super::pipeline_screen::refresh(self);
        }
        // The saved copy is rebuilt too, so a scan alone never makes the form look edited.
        let could_run = |s: &State| {
            s.pipeline
                .form
                .as_ref()
                .map(|f| f.backend_problem().is_none())
        };
        let before = could_run(self);
        for f in [self.pipeline.form.as_mut(), self.pipeline.saved.as_mut()]
            .into_iter()
            .flatten()
        {
            f.rescan(&snap);
        }
        // The chosen backend started or stopped running: Review plans again, so Apply never holds a stale plan.
        if before.is_some() && before != could_run(self) {
            super::review::refresh(self);
        }
        let prev = self.snapshot.replace(*snap);
        super::install::after_scan(self);
        // After the install bookkeeping, so the chain sees an install that this scan settled.
        super::chain::feed(self);
        let work = super::chain::work_of(self);
        if let (Some(c), Some(s)) = (self.chain.as_mut(), self.snapshot.as_ref()) {
            c.work = work;
            match prev.as_ref() {
                Some(p) => c.resettle(s, p),
                None => c.settle(s),
            }
        }
        super::verify_screen::after_scan(self);
        if !self.rescan_wanted {
            if let Some((_, scanned)) = &mut self.tools.store_check {
                *scanned = true;
            }
            super::connect::queue_store_check(self);
        }
        self.blocker = self.check.view.as_ref().and_then(super::check::blocker);
        self.detecting = false;
    }

    /// Put the fit line under "Your machine" (the view is rebuilt by every scan).
    fn show_fit(&mut self) {
        let line = self.tools.fit.as_ref().map(super::install::fit_line);
        self.check.set_fit(line);
    }

    pub fn new(size: (u16, u16)) -> State {
        State {
            screen: Screen::Check,
            home_view: super::home::HomeUi::default(),
            #[cfg(test)]
            task_home: None,
            overlay: None,
            dirty: false,
            detecting: false,
            size,
            blocker: None,
            command_set: false,
            applied: false,
            tested: false,
            query: String::new(),
            cursor: 0,
            check: CheckUi::default(),
            tools: ToolsUi::default(),
            verify: VerifyUi::default(),
            pipeline: PipelineUi::default(),
            review: ReviewUi::default(),
            test: TestUi::default(),
            home: None,
            snapshot: None,
            repo: PathBuf::from("."),
            scan: None,
            hover: None,
            toast: None,
            tick: 0,
            rescan_wanted: false,
            chain: None,
        }
    }
}

/// What the loop must do after an update.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Quit,
    SubmitTask(String),
    /// Start the held task with `igris run --approved`, as a new run, with exactly this text.
    StartApproved(super::home::StartApproval),
    MergeTask(String, String),
    OpenAgent(String),
    Rescan,
    /// Run this fixed command on the user's terminal, then rescan.
    RunAttached(&'static [&'static str]),
    /// Put this text on the clipboard; the second part is what to do next, shown before the text.
    Copy(String, Option<&'static str>),
    /// Write this change to disk (the loop does the I/O and reports back).
    Write(Change),
    /// Run the doctor's checks on a worker thread.
    RunChecks,
    /// Run the sample task on a worker thread.
    RunSample,
    /// Carry on the blocked sample task with this id.
    ResumeSample(String),
    /// Run the live check of this tool as a background job.
    Check(&'static str),
    /// Hand the typed key to the stdin of this fixed command (the loop takes it from the input).
    StoreKey(&'static [&'static str]),
    /// Cancel the pending key store.
    CancelStore,
    /// Run the install command of this tool as a background job.
    Install(&'static str),
    /// Pull this model (a place in the fit table) as a background job.
    Pull(usize),
}

pub fn update(s: &mut State, a: Action) -> Effect {
    if (s.size.0 < super::MIN_WIDTH || s.size.1 < super::MIN_HEIGHT)
        && (matches!(a, Action::Yes | Action::ChainConfirm)
            || (a == Action::Quit && s.overlay == Some(Overlay::Confirm(Confirm::Discard))))
    {
        return Effect::None;
    }

    let before = s.screen;
    s.review.show_lock_notice = false;
    let mut effect = update_inner(s, a);
    // Gate every way into Review here so they all wait for Verify's rescan and checks.
    if s.screen == Screen::Review
        && before != Screen::Review
        && !super::verify_screen::verify_ready(s)
    {
        s.screen = before;
        s.review.show_lock_notice = true;
    }
    if s.screen == Screen::Review {
        super::review::refresh(s);
    }
    // Opening the Test screen runs the checks, so what it shows is always fresh.
    if s.screen == Screen::Test && before != Screen::Test && effect == Effect::None {
        effect = super::test_screen::rerun(s);
    }
    // Opening Verify checks the tools that have no result yet.
    if s.screen == Screen::Verify && before != Screen::Verify {
        super::verify_screen::enter(s);
    }
    effect
}

fn update_inner(s: &mut State, a: Action) -> Effect {
    let discard = Some(Overlay::Confirm(Confirm::Discard));
    match a {
        Action::ApproveTask
            if s.screen == Screen::Home
                && s.overlay.is_none()
                && !s.home_view.focused
                && s.home_view.selected_held() =>
        {
            // A task held before it started: the box shows its whole text, and a yes starts
            // exactly that text. Text that cannot be shown whole, or a window too small for it,
            // gets a notice instead of a box.
            match s.home_view.start_approval() {
                Ok(approval) => {
                    let inner =
                        usize::from(super::approval_overlay_width(s.size.0).saturating_sub(4));
                    if super::home::start_approval_fits(&approval, inner, s.size.1) {
                        s.cursor = 0;
                        s.overlay = Some(Overlay::Confirm(Confirm::ApproveStart(approval)));
                    } else {
                        s.home_view.open_notice("Make the terminal bigger to see the whole task before approving, or read it with igris status and start it from a shell.");
                    }
                }
                Err(reason) => s.home_view.open_notice(reason),
            }
            Effect::None
        }
        Action::ApproveTask
            if s.screen == Screen::Home && s.overlay.is_none() && !s.home_view.focused =>
        {
            match s.home_view.approval() {
                Ok(approval) => {
                    const COMMIT_WIDTH: u16 = 8 + 40 + 2;
                    if super::approval_overlay_width(s.size.0) < COMMIT_WIDTH {
                        s.home_view.open_notice(&format!("Make the terminal at least {COMMIT_WIDTH} columns wide to see the full commit before approving."));
                        return Effect::None;
                    }
                    s.cursor = 0;
                    s.overlay = Some(Overlay::Confirm(Confirm::ApproveTask(approval)));
                }
                Err(reason) => s.home_view.open_notice(reason),
            }
            Effect::None
        }
        Action::Up | Action::Down
            if matches!(
                s.overlay,
                Some(Overlay::Confirm(
                    Confirm::ApproveTask(_) | Confirm::ApproveStart(_)
                ))
            ) =>
        {
            s.cursor = 1 - s.cursor.min(1);
            Effect::None
        }
        Action::Yes if matches!(s.overlay, Some(Overlay::Confirm(Confirm::ApproveTask(_)))) => {
            if let Some(Overlay::Confirm(Confirm::ApproveTask(a))) = s.overlay.take() {
                Effect::MergeTask(a.id, a.sha)
            } else {
                Effect::None
            }
        }
        Action::Yes if matches!(s.overlay, Some(Overlay::Confirm(Confirm::ApproveStart(_)))) => {
            // The window may have shrunk since the box opened: the whole text must still show.
            let inner = usize::from(super::approval_overlay_width(s.size.0).saturating_sub(4));
            let fits = matches!(&s.overlay, Some(Overlay::Confirm(Confirm::ApproveStart(a)))
                if super::home::start_approval_fits(a, inner, s.size.1));
            if !fits {
                s.home_view.open_notice(
                    "Make the terminal bigger to see the whole task before approving.",
                );
                return Effect::None;
            }
            if let Some(Overlay::Confirm(Confirm::ApproveStart(a))) = s.overlay.take() {
                Effect::StartApproved(a)
            } else {
                Effect::None
            }
        }
        Action::OpenAgent
            if s.screen == Screen::Home && s.overlay.is_none() && !s.home_view.focused =>
        {
            match s.home_view.open_agent_name() {
                Ok(name) => Effect::OpenAgent(name),
                Err(reason) => {
                    s.home_view.open_notice(reason);
                    Effect::None
                }
            }
        }
        Action::FocusTask if s.screen == Screen::Home && s.overlay.is_none() => {
            s.home_view.focused = true;
            Effect::None
        }
        Action::SubmitTask if s.screen == Screen::Home && s.overlay.is_none() => {
            let text = s.home_view.input.value();
            if text.trim().is_empty() {
                s.home_view.notice = Some("Enter a task first.".into());
                Effect::None
            } else if text.contains('\0') {
                s.home_view.notice = Some("Task contains a NUL byte.".into());
                Effect::None
            } else {
                let text = text.to_owned();
                s.home_view.input = Default::default();
                s.home_view.notice = igris_core::config::Config::load(&s.repo, None)
                    .ok()
                    .filter(|cfg| cfg.decision.backend == "jev")
                    .map(|_| igris_core::jev::NOTICE.to_owned());
                s.home_view.focused = false;
                Effect::SubmitTask(text)
            }
        }
        Action::Chain(w) => super::chain::run(s, w),
        Action::ChainPick(_) | Action::ChainConfirm | Action::ChainTo(_) => {
            super::chain::click(s, a)
        }
        Action::Quit if s.overlay == discard => Effect::Quit,
        Action::Quit if s.dirty => {
            if super::connect::entering(s) {
                drop(s.tools.key.take_secret());
            }
            s.overlay = discard;
            Effect::None
        }
        Action::Quit => Effect::Quit,
        Action::Yes if s.overlay == discard => Effect::Quit,
        Action::Cancel | Action::No if s.overlay == discard && s.tools.storing.is_some() => {
            s.overlay = s.tools.storing.clone().map(Overlay::Connect);
            Effect::None
        }
        Action::Yes if s.overlay == Some(Overlay::Confirm(Confirm::SampleTask)) => {
            s.overlay = None;
            super::test_screen::start_sample(s)
        }
        Action::Yes if matches!(s.overlay, Some(Overlay::Confirm(Confirm::InstallTool(_)))) => {
            super::install::start_install(s)
        }
        Action::Yes if matches!(s.overlay, Some(Overlay::Confirm(Confirm::Pull(_)))) => {
            super::install::start_pull(s)
        }
        Action::Yes if s.overlay == Some(Overlay::Confirm(Confirm::Install)) => {
            s.overlay = None;
            Effect::RunAttached(INSTALL_HERDR_ARGV)
        }
        // Before the generic close below: Esc here goes back a step, and r and s are answers.
        _ if matches!(s.overlay, Some(Overlay::Connect(_) | Overlay::Failure(_))) => {
            super::connect::update(s, a)
        }
        Action::No | Action::Cancel if s.overlay.is_some() => {
            s.overlay = None;
            Effect::None
        }
        Action::Up | Action::Down if matches!(s.overlay, Some(Overlay::Fix(_))) => {
            let Some(Overlay::Fix(d)) = &s.overlay else {
                return Effect::None;
            };
            let last = d.fixes.len().saturating_sub(1);
            s.cursor = if a == Action::Up {
                s.cursor.saturating_sub(1)
            } else {
                (s.cursor + 1).min(last)
            };
            Effect::None
        }
        Action::Activate if matches!(s.overlay, Some(Overlay::Fix(_))) => choose(s, s.cursor),
        Action::Select(i) if matches!(s.overlay, Some(Overlay::Fix(_))) => choose(s, i),
        // An open overlay is modal: only the answers above and Quit get through.
        _ if s.overlay.is_some() => Effect::None,
        Action::Goto(Screen::Home) => {
            if s.chain
                .as_ref()
                .is_none_or(|c| c.step == super::chain::model::Step::End)
            {
                s.chain = None;
                s.open_home();
            }
            Effect::None
        }
        Action::Help => open(s, Overlay::Help),
        Action::Palette => open(s, Overlay::Palette),
        Action::Goto(screen) => {
            s.screen = screen;
            Effect::None
        }
        Action::NextScreen => {
            s.screen = s.screen.step(1);
            Effect::None
        }
        Action::PrevScreen => {
            s.screen = s.screen.step(Screen::ALL.len() - 1);
            Effect::None
        }
        Action::Up
        | Action::Down
        | Action::Home
        | Action::End
        | Action::PageUp
        | Action::PageDown
        | Action::Select(_)
            if s.screen == Screen::Home =>
        {
            s.home_view.update(a);
            Effect::None
        }
        // On Verify, `r` requests a fresh scan, followed by all live checks.
        Action::Rescan if s.screen == Screen::Verify => super::verify_screen::recheck_all(s),
        Action::Rescan => s.start_scan(),
        Action::Up
        | Action::Down
        | Action::PageUp
        | Action::PageDown
        | Action::Home
        | Action::End
        | Action::Toggle
        | Action::Activate
        | Action::Select(_)
            if s.screen == Screen::Check =>
        {
            super::check::update(s, a)
        }
        Action::Up
        | Action::Down
        | Action::PageUp
        | Action::PageDown
        | Action::Home
        | Action::End
        | Action::NextField
        | Action::PrevField
        | Action::Toggle
        | Action::Activate
        | Action::Cancel
        | Action::Filter
        | Action::Connect
        | Action::Select(_)
            if s.screen == Screen::Tools =>
        {
            super::tools_screen::update(s, a)
        }
        Action::Up
        | Action::Down
        | Action::PageUp
        | Action::PageDown
        | Action::Home
        | Action::End
        | Action::NextField
        | Action::PrevField
        | Action::Toggle
        | Action::Activate
        | Action::Cancel
        | Action::Select(_)
            if s.screen == Screen::Pipeline =>
        {
            super::pipeline_screen::update(s, a)
        }
        Action::Up
        | Action::Down
        | Action::PageUp
        | Action::PageDown
        | Action::Home
        | Action::End
        | Action::NextField
        | Action::PrevField
        | Action::Toggle
        | Action::Activate
        | Action::Select(_)
            if s.screen == Screen::Review =>
        {
            super::review::update(s, a)
        }
        Action::Up
        | Action::Down
        | Action::Home
        | Action::End
        | Action::Toggle
        | Action::Activate
        | Action::Skip
        | Action::Select(_)
            if s.screen == Screen::Verify =>
        {
            super::verify_screen::update(s, a)
        }
        Action::Up
        | Action::Down
        | Action::Home
        | Action::End
        | Action::NextField
        | Action::PrevField
        | Action::Toggle
        | Action::Activate
        | Action::Select(_)
            if s.screen == Screen::Test =>
        {
            super::test_screen::update(s, a)
        }
        _ => Effect::None,
    }
}

/// Do the chosen fix of the open fix dialog.
fn choose(s: &mut State, i: usize) -> Effect {
    let Some(Overlay::Fix(d)) = s.overlay.clone() else {
        return Effect::None;
    };
    let Some(fix) = d.fixes.get(i).cloned() else {
        return Effect::None;
    };
    match fix {
        Fix::Login(argv) => {
            s.overlay = None;
            Effect::RunAttached(argv)
        }
        // Never run on the first press: show the command and ask.
        Fix::Install { .. } => {
            s.overlay = Some(Overlay::Confirm(Confirm::Install));
            Effect::None
        }
        Fix::Docs(url) => {
            s.overlay = None;
            s.toast = Some(format!("Docs: {url}"));
            Effect::None
        }
        Fix::Copy(text) => {
            s.overlay = None;
            Effect::Copy(text, None)
        }
    }
}

fn open(s: &mut State, o: Overlay) -> Effect {
    s.overlay = Some(o);
    s.query.clear();
    s.cursor = 0;
    Effect::None
}

/// Keys typed into the help filter or the palette. Returns an action when one is chosen.
pub fn type_key(s: &mut State, key: KeyEvent) -> Option<Action> {
    if super::connect::entering(s) {
        return super::connect::entry_key(s, key);
    }
    let palette = match s.overlay {
        Some(Overlay::Palette) => true,
        Some(Overlay::Help) => false,
        _ => return None,
    };
    let last = if palette {
        super::palette::entries(&s.query).len().saturating_sub(1)
    } else {
        super::help::lines(&s.query).len().saturating_sub(1)
    };
    match key.code {
        KeyCode::Esc => return Some(Action::Cancel),
        KeyCode::Backspace => {
            s.query.pop();
            s.cursor = 0;
        }
        KeyCode::Up => s.cursor = s.cursor.saturating_sub(1),
        KeyCode::Down => s.cursor = (s.cursor + 1).min(last),
        KeyCode::PageUp => s.cursor = s.cursor.saturating_sub(10),
        KeyCode::PageDown => s.cursor = (s.cursor + 10).min(last),
        KeyCode::Home => s.cursor = 0,
        KeyCode::End => s.cursor = last,
        KeyCode::Enter if palette => {
            let chosen = super::palette::entries(&s.query).get(s.cursor).map(|e| e.0);
            if chosen.is_some() {
                s.overlay = None;
            }
            return chosen;
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            s.query.push(c);
            s.cursor = 0;
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> State {
        State::new((100, 30))
    }

    #[test]
    fn quit_asks_first_when_there_are_unsaved_changes() {
        let mut s = state();
        s.dirty = true;
        assert_eq!(update(&mut s, Action::Quit), Effect::None);
        assert_eq!(s.overlay, Some(Overlay::Confirm(Confirm::Discard)));
        assert_eq!(
            update(&mut s, Action::Quit),
            Effect::Quit,
            "a second press quits"
        );
    }

    #[test]
    fn quit_is_immediate_when_clean() {
        let mut s = state();
        assert_eq!(update(&mut s, Action::Quit), Effect::Quit);
    }

    #[test]
    fn the_discard_dialog_answers() {
        let mut s = state();
        s.dirty = true;
        update(&mut s, Action::Quit);
        assert_eq!(update(&mut s, Action::No), Effect::None);
        assert_eq!(s.overlay, None);
        update(&mut s, Action::Quit);
        assert_eq!(update(&mut s, Action::Yes), Effect::Quit);
    }

    #[test]
    fn discard_waits_until_the_confirmation_fits_after_resize() {
        let mut s = state();
        s.dirty = true;
        assert_eq!(update(&mut s, Action::Quit), Effect::None);
        assert_eq!(s.overlay, Some(Overlay::Confirm(Confirm::Discard)));
        s.size = (79, 23);
        s.review.show_lock_notice = true;
        let before = s.clone();
        assert_eq!(update(&mut s, Action::Yes), Effect::None);
        assert_eq!(s, before);
        assert_eq!(update(&mut s, Action::Quit), Effect::None);
        assert_eq!(s, before);

        s.size = (80, 24);
        assert_eq!(update(&mut s, Action::Yes), Effect::Quit);
    }

    #[test]
    fn cancel_closes_an_overlay() {
        let mut s = state();
        update(&mut s, Action::Help);
        assert_eq!(s.overlay, Some(Overlay::Help));
        update(&mut s, Action::Cancel);
        assert_eq!(s.overlay, None);
        update(&mut s, Action::Palette);
        assert_eq!(s.overlay, Some(Overlay::Palette));
    }

    #[test]
    fn screens_wrap_and_jump() {
        let mut s = state();
        update(&mut s, Action::Goto(Screen::Test));
        assert_eq!(s.screen, Screen::Test);
        update(&mut s, Action::NextScreen);
        assert_eq!(s.screen, Screen::Check, "Test wraps to Check");
        update(&mut s, Action::PrevScreen);
        assert_eq!(s.screen, Screen::Test, "Check wraps back to Test");
    }

    #[test]
    fn an_open_overlay_blocks_navigation_but_not_closing() {
        let mut s = state();
        update(&mut s, Action::Help);
        assert_eq!(update(&mut s, Action::Goto(Screen::Review)), Effect::None);
        assert_eq!(s.screen, Screen::Check);
        assert_eq!(update(&mut s, Action::Rescan), Effect::None);
        assert_eq!(update(&mut s, Action::Quit), Effect::Quit);
    }

    #[test]
    fn rescan_does_not_stack() {
        let mut s = state();
        assert_eq!(update(&mut s, Action::Rescan), Effect::Rescan);
        assert!(s.detecting);
        assert_eq!(update(&mut s, Action::Rescan), Effect::None);
    }

    #[test]
    fn opening_help_or_the_palette_starts_with_an_empty_filter() {
        let mut s = state();
        update(&mut s, Action::Palette);
        type_key(
            &mut s,
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        );
        assert_eq!(s.query, "r");
        update(&mut s, Action::Cancel);
        update(&mut s, Action::Help);
        assert_eq!((s.query.as_str(), s.cursor), ("", 0));
    }

    #[test]
    fn a_click_inside_an_overlay_keeps_it_open() {
        let mut s = state();
        update(&mut s, Action::Help);
        assert_eq!(update(&mut s, Action::Stay), Effect::None);
        assert_eq!(s.overlay, Some(Overlay::Help));
    }

    #[test]
    fn the_palette_runs_the_chosen_action() {
        let mut s = state();
        update(&mut s, Action::Palette);
        for c in "rescan".chars() {
            assert_eq!(
                type_key(&mut s, KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
                None
            );
        }
        let chosen = type_key(&mut s, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(chosen, Some(Action::Rescan));
        assert_eq!(s.overlay, None, "closed before the action runs");
        assert_eq!(update(&mut s, Action::Rescan), Effect::Rescan);
    }

    #[test]
    fn enter_with_no_match_keeps_the_palette_open_and_esc_closes_it() {
        let mut s = state();
        update(&mut s, Action::Palette);
        type_key(
            &mut s,
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE),
        );
        assert_eq!(
            type_key(&mut s, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None
        );
        assert_eq!(s.overlay, Some(Overlay::Palette));
        assert_eq!(
            type_key(&mut s, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(Action::Cancel)
        );
    }

    #[test]
    fn the_help_scroll_stays_inside_the_text() {
        let mut s = state();
        update(&mut s, Action::Help);
        for _ in 0..500 {
            type_key(&mut s, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(s.cursor, crate::tui::help::lines("").len() - 1);
    }
}
