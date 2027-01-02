//! The Elm loop's pure parts: the model, its messages and `update`, which does no I/O and
//! returns commands for the loop to run. `view` lives in `view.rs`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use igris_contracts::{AgentKind, Card, ClientMsg, CoreMsg, Mode, TaskId, TaskState, TaskSummary};
use igris_core::Offer;
use igris_core::text::clean;
use ratatui::style::Style;
use ratatui_textarea::TextArea;

use crate::cards::{self, Button};
use crate::diff::Diff;
use crate::log::Log;
use crate::pane::{self, Tab};
use crate::view;

pub enum Msg {
    Term(Event),
    /// SIGTERM, SIGHUP or SIGINT, by number.
    Signal(u8),
    /// Reading the terminal failed; nothing more can arrive.
    InputLost,
    /// The clock, once a second, so elapsed times move.
    Tick(Instant),
    /// The core's answer to `ListTasks`.
    Tasks(Vec<TaskSummary>),
    Core(Box<CoreMsg>),
    /// The connection to the core ended, and why.
    CoreGone(String),
    /// The agents this machine can run (`igris_core::agent_offers`).
    Offers(Vec<Offer>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Quit,
    Signal(u8),
    InputLost,
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Exit(Exit),
    Send(ClientMsg),
}

impl From<CoreMsg> for Msg {
    fn from(m: CoreMsg) -> Msg {
        Msg::Core(Box::new(m))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    QuitAgain,
    NoSuspend,
    StopAgain,
}

/// One focus at a time (T§12.3): the input, Home's task list, or a card by id. Esc always
/// returns to the input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    Input,
    Tasks,
    Card(String),
}

/// The quit dialog's buttons. "Quit and stop the core" is offered only with nothing running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitButton {
    Quit,
    Stay,
    StopCore,
}

impl QuitButton {
    pub fn label(self) -> &'static str {
        match self {
            QuitButton::Quit => "Quit",
            QuitButton::Stay => "Stay",
            QuitButton::StopCore => "Quit and stop the core",
        }
    }

    pub fn key(self) -> char {
        match self {
            QuitButton::Quit => 'q',
            QuitButton::Stay => 's',
            QuitButton::StopCore => 'x',
        }
    }
}

/// Asked on Ctrl+C twice; nothing is preselected.
pub struct QuitDialog {
    pub pick: Option<QuitButton>,
}

/// A scrolling text box over the screen (View diff, a card's log); Esc closes it.
pub struct Overlay {
    pub title: String,
    /// Cleaned lines.
    pub lines: Vec<String>,
    pub top: usize,
    /// The task whose live log this is; its lines are then kept up to date.
    pub log: Option<TaskId>,
    /// The diff this is, if it is one: what each line is, and its files.
    pub diff: Option<Diff>,
}

impl Overlay {
    /// Scrolls to this line, or as far as a page this high goes. The file then at the top is
    /// the one being read; at the very end, the last one.
    pub fn scroll_to(&mut self, top: usize, page: usize) {
        let last = self.lines.len().saturating_sub(page);
        let top = top.min(last);
        if top == self.top {
            return;
        }
        self.top = top;
        if let Some(d) = &mut self.diff {
            d.read(if top == last {
                self.lines.len() - 1
            } else {
                top
            });
        }
    }

    /// Goes to a file of the diff. Near the end it may not reach the top, but it is marked.
    pub fn jump_to(&mut self, i: usize, page: usize) {
        if let Some(row) = self.diff.as_mut().and_then(|d| d.jump(i)) {
            self.top = row.min(self.lines.len().saturating_sub(page));
        }
    }

    /// Lays the diff out again, at the same line and file.
    pub fn lay_again(&mut self, page: usize, lay: impl FnOnce(&mut Diff) -> Vec<String>) {
        let Some(d) = &mut self.diff else { return };
        let line = d.line_at(self.top);
        self.lines = lay(d);
        self.top = d.row_of(line).min(self.lines.len().saturating_sub(page));
    }
}

/// `/model`'s list of offers; `at` is the highlighted one, always one that can be picked.
pub struct Picker {
    pub at: usize,
}

pub struct Task {
    pub s: TaskSummary,
    /// When the summary arrived, so a working task's time can count on.
    pub seen: Instant,
}

pub struct Model {
    pub version: &'static str,
    /// Where Enter starts a task: the folder `igris` was opened in.
    pub repo: PathBuf,
    /// The core's words for where tasks run (`igris_core::runs_where`).
    pub runs_where: fn(&AgentKind) -> &'static str,
    pub input: TextArea<'static>,
    pub mode: Mode,
    /// The agent new tasks start with.
    pub agent: AgentKind,
    /// What `/model` lists; empty until this machine has been checked.
    pub offers: Vec<Offer>,
    pub picker: Option<Picker>,
    pub hint: Option<Hint>,
    /// The last problem, cleaned, shown above the input.
    pub notice: Option<String>,
    pub tasks: Vec<Task>,
    /// Open task tabs, after Home.
    pub tabs: Vec<TaskId>,
    /// The tab shown; `None` is Home.
    pub active: Option<TaskId>,
    /// The task chosen in Home's list; see `selected_task`.
    pub selected: Option<TaskId>,
    /// The first task on the screen in Home's list, so a selection moves it only when it must.
    pub list_top: usize,
    /// What the selected task's pane shows, on a wide Home.
    pub tab: Tab,
    /// The diffs the pane has shown, by their land card.
    pub diffs: HashMap<String, pane::Shown>,
    /// Each task's log, from its events.
    pub logs: HashMap<TaskId, Log>,
    /// Open cards from the core, oldest first.
    pub cards: Vec<Card>,
    pub focus: Focus,
    /// The button picked on the focused card; nothing until the user picks.
    pub pick: Option<Button>,
    /// The first row shown of the focused card's text, when it is too long to show whole.
    pub card_top: usize,
    /// The letters just typed on the focused card: answers so far, or the start of a message.
    letters: String,
    pub overlay: Option<Overlay>,
    pub quit: Option<QuitDialog>,
    /// "Quit and stop the core" was sent; the TUI quits when the core hangs up.
    pub stopping: bool,
    /// False once the connection to the core has broken.
    pub linked: bool,
    /// The terminal's size, for paging the log.
    pub size: (u16, u16),
    pub now: Instant,
}

pub fn new_input(placeholder: &str) -> TextArea<'static> {
    let mut t = TextArea::default();
    t.set_placeholder_text(placeholder);
    t.set_cursor_line_style(Style::default());
    t
}

impl Model {
    pub fn new(
        version: &'static str,
        repo: PathBuf,
        runs_where: fn(&AgentKind) -> &'static str,
        now: Instant,
    ) -> Model {
        Model {
            version,
            repo,
            runs_where,
            input: new_input(HOME_PLACEHOLDER),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            offers: Vec::new(),
            picker: None,
            hint: None,
            notice: None,
            tasks: Vec::new(),
            tabs: Vec::new(),
            active: None,
            selected: None,
            list_top: 0,
            tab: Tab::Activity,
            diffs: HashMap::new(),
            logs: HashMap::new(),
            cards: Vec::new(),
            focus: Focus::Input,
            pick: None,
            card_top: 0,
            letters: String::new(),
            overlay: None,
            quit: None,
            stopping: false,
            linked: true,
            size: (80, 24),
            now,
        }
    }

    fn placeholder(&self) -> &'static str {
        match self.active {
            Some(_) if self.can_message() => match self.active_state() {
                Some(TaskState::Running | TaskState::NeedsYou) => "Message this task…",
                _ => "Reply to continue this task…",
            },
            Some(_) => "This task isn't running.",
            None => HOME_PLACEHOLDER,
        }
    }

    fn select_agent(&mut self, agent: AgentKind) {
        self.agent = agent;
        if !igris_core::read_only_modes(&self.agent).contains(&self.mode) {
            self.mode = Mode::Build;
        }
    }

    /// Lines the diff view shows: the screen less the hint line and the view's border.
    pub fn overlay_rows(&self) -> usize {
        usize::from(self.size.1.saturating_sub(3)).max(1)
    }

    /// Rows of log a page key moves: the screen less its chrome.
    fn page(&self) -> usize {
        usize::from(self.size.1.saturating_sub(10)).max(1)
    }

    /// Home's selected task: the one chosen, else the first that needs you, else the first.
    pub fn selected_task(&self) -> Option<&Task> {
        let chosen = self.selected.as_ref();
        chosen
            .and_then(|id| self.tasks.iter().find(|t| t.s.id == *id))
            .or_else(|| self.tasks.iter().find(|t| t.s.needs_you))
            .or_else(|| self.tasks.first())
    }

    /// The task whose log is on the screen, and the rows a page key moves in it: the shown
    /// tab's, or on a wide Home the selected one's.
    fn shown_log(&self) -> Option<(TaskId, usize)> {
        match &self.active {
            Some(id) => Some((id.clone(), self.page())),
            None => {
                let rows = view::pane_areas(self).filter(|_| self.tab == Tab::Activity)?;
                // The last row may say that there is more below.
                let page = usize::from(rows.text.height).saturating_sub(1).max(1);
                Some((self.selected.clone()?, page))
            }
        }
    }

    pub fn needs_you(&self) -> usize {
        self.tasks.iter().filter(|t| t.s.needs_you).count()
    }

    /// Tasks the core is still working on, waiting to start, or waiting on a card.
    pub fn running(&self) -> usize {
        self.tasks.iter().filter(|t| going(t.s.state)).count()
    }

    /// The shown task tab's state, if it is a task tab.
    fn active_state(&self) -> Option<TaskState> {
        let a = self.active.as_ref()?;
        self.tasks.iter().find(|t| t.s.id == *a).map(|t| t.s.state)
    }

    /// Esc twice can stop the shown task: only offered when it works (D120).
    pub fn can_stop(&self) -> bool {
        self.active_state().is_some_and(going)
    }

    /// Enter can message the shown task: a running agent, or a task it continues, Ready or
    /// ended early. A child that is done takes none: its parent has its work.
    pub fn can_message(&self) -> bool {
        let shown = self.active.as_ref();
        shown
            .and_then(|a| self.tasks.iter().find(|t| t.s.id == *a))
            .is_some_and(|t| match t.s.state {
                TaskState::Running | TaskState::NeedsYou => true,
                TaskState::Ready
                | TaskState::Stopped
                | TaskState::Failed
                | TaskState::Interrupted => t.s.parent.is_none(),
                _ => false,
            })
    }

    pub fn quit_buttons(&self) -> Vec<QuitButton> {
        let mut b = vec![QuitButton::Quit, QuitButton::Stay];
        if self.running() == 0 {
            b.push(QuitButton::StopCore);
        }
        b
    }
}

const HOME_PLACEHOLDER: &str = "Describe a task…";

/// Still going: waiting to start, working, being checked, or waiting on a card.
pub(crate) fn going(s: TaskState) -> bool {
    matches!(
        s,
        TaskState::Queued | TaskState::Running | TaskState::NeedsYou | TaskState::Checking
    )
}

/// Landed and dropped tasks close their tab; they stay in the Home list.
pub(crate) fn closes_tab(s: TaskState) -> bool {
    matches!(s, TaskState::Landed | TaskState::Dropped)
}

/// Opening `igris` gives a tab to each task that is still going.
fn finished(s: TaskState) -> bool {
    closes_tab(s)
        || matches!(
            s,
            TaskState::Failed | TaskState::Stopped | TaskState::Interrupted
        )
}

pub fn update(m: &mut Model, msg: Msg) -> Option<Cmd> {
    let before = m.focus.clone();
    let mut cmd = step(m, msg);
    // A focused card can go without a CardClosed (IGris's own "nothing to land" card goes with
    // its task): focus and hints then return to the input.
    if let Focus::Card(id) = &m.focus
        && !cards::visible(m).iter().any(|c| c.id() == *id)
    {
        m.focus = Focus::Input;
        m.pick = None;
    }
    if m.focus == Focus::Tasks && m.tasks.is_empty() {
        m.focus = Focus::Input;
    }
    // Each card is read from its first line.
    if m.focus != before {
        m.card_top = 0;
        m.letters.clear();
    }
    // Reviewing a request on Home should show the requesting task's log, also when that task
    // is listed only after its card came.
    if m.active.is_none()
        && let Focus::Card(id) = &m.focus
        && let Some(task) = cards::visible(m)
            .iter()
            .find(|c| c.id() == *id)
            .map(|c| c.task().to_owned())
        && m.tasks.iter().any(|t| t.s.id == task)
    {
        m.selected = Some(task.clone());
        cmd = cmd.or_else(|| subscribe(m, &task));
    }
    pane::fit(m);
    if let Some((_, from, _)) = view::list_rows(m) {
        m.list_top = from;
    }
    cmd
}

fn step(m: &mut Model, msg: Msg) -> Option<Cmd> {
    match msg {
        Msg::Signal(n) => return Some(Cmd::Exit(Exit::Signal(n))),
        Msg::InputLost => return Some(Cmd::Exit(Exit::InputLost)),
        // Nothing of the screen shows, so nothing on it is answered or typed: Ctrl+C leaves.
        Msg::Term(Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            ..
        })) if view::too_small(m.size) => return Some(Cmd::Exit(Exit::Quit)),
        Msg::Term(Event::Key(_) | Event::Mouse(_) | Event::Paste(_)) if view::too_small(m.size) => {
        }
        Msg::Term(Event::Key(k)) if k.kind == KeyEventKind::Press => return key(m, k),
        Msg::Term(Event::Paste(s)) => {
            // Pasted text is typed text, never keys; control characters don't reach the screen.
            let s = s.replace("\r\n", "\n").replace('\r', "\n");
            let s: String = s
                .chars()
                .filter(|c| *c == '\n' || !c.is_control())
                .collect();
            m.input.insert_str(s);
            m.hint = None;
            if m.focus != Focus::Input {
                m.focus = Focus::Input;
                m.pick = None;
            }
        }
        Msg::Term(Event::Resize(w, h)) => {
            let at_end = m.card_top > 0
                && view::card_rows(m).is_some_and(|(rows, total)| m.card_top + rows >= total);
            m.size = (w, h);
            // The text is cut anew for the width, so a card read to its end stays at its end.
            if at_end && let Some((rows, total)) = view::card_rows(m) {
                m.card_top = total - rows;
            }
            fill_log(m);
            fit_diff(m);
        }
        Msg::Term(Event::Mouse(e)) => match e.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = e.kind == MouseEventKind::ScrollUp;
                // Over the list it moves the selection, but never takes focus from a card.
                if !matches!(m.focus, Focus::Card(_)) && view::task_at(m, e.column, e.row).is_some()
                {
                    m.hint = None;
                    return move_selection(m, if up { KeyCode::Up } else { KeyCode::Down });
                }
                let by = if up { -3 } else { 3 };
                // Over the log or diff it scrolls that, even while the card below has focus.
                if pane::over(m, e.column, e.row) {
                    scroll_text(m, by);
                } else {
                    scroll(m, by);
                }
            }
            // A click focuses a card or selects a task; like a letter, it never answers.
            MouseEventKind::Down(MouseButton::Left) => {
                let page = m.overlay_rows();
                if let Some(i) = view::file_at(m, e.column, e.row)
                    && let Some(o) = &mut m.overlay
                {
                    o.jump_to(i, page);
                } else if let Some(id) = view::card_at(m, e.column, e.row) {
                    m.focus = Focus::Card(id);
                    m.pick = None;
                } else if let Some(tab) = pane::tab_at(m, e.column, e.row) {
                    m.tab = tab;
                    m.hint = None;
                    let id = m.selected_task()?.s.id.clone();
                    m.selected = Some(id.clone());
                    return subscribe(m, &id);
                } else if pane::jump(m, e.column, e.row) {
                    m.hint = None;
                } else if let Some(at) = view::task_at(m, e.column, e.row)
                    && let Some(t) = m.tasks.get(at)
                {
                    let id = t.s.id.clone();
                    m.hint = None;
                    return select(m, id);
                }
            }
            _ => {}
        },
        Msg::Term(_) => {}
        Msg::Tick(now) => m.now = now,
        Msg::Offers(list) => {
            // The core lists Claude Code first: it is the default wherever it can run. A
            // read-only mode the user already chose keeps an agent that has it.
            let suits = |a: &AgentKind| {
                m.mode == Mode::Build || igris_core::read_only_modes(a).contains(&m.mode)
            };
            let agent = list
                .iter()
                .find(|o| o.why_not.is_none() && suits(&o.agent))
                .map_or(AgentKind::Fake, |o| o.agent.clone());
            m.select_agent(agent);
            m.offers = list;
            if m.picker.is_some() {
                m.picker = Some(Picker { at: picker_at(m) });
            }
        }
        Msg::Tasks(list) => {
            m.tabs = list
                .iter()
                .filter(|s| !finished(s.state))
                .map(|s| s.id.clone())
                .collect();
            m.tasks = list.into_iter().map(|s| Task { s, seen: m.now }).collect();
        }
        Msg::Core(c) => match *c {
            CoreMsg::Task(s) => {
                if let Some(l) = m.logs.get_mut(&s.id) {
                    l.ready_as(&s);
                }
                task(m, s)
            }
            CoreMsg::Event {
                task, seq, event, ..
            } => {
                let shown = m.tasks.iter().find(|t| t.s.id == task);
                let log = m.logs.entry(task).or_default();
                log.event(seq, &event);
                if let Some(t) = shown {
                    log.ready_as(&t.s);
                }
                fill_log(m);
            }
            // Both subscriptions can send the same open card; it shows once.
            CoreMsg::Card(c) => {
                if !m.cards.iter().any(|k| k.id == c.id) {
                    m.cards.push(c);
                }
            }
            CoreMsg::CardClosed { card } => {
                m.cards.retain(|c| c.id != card);
                if m.focus == Focus::Card(card) {
                    m.focus = Focus::Input;
                    m.pick = None;
                }
            }
            CoreMsg::Error { problem, .. } => {
                m.notice = Some(lines(&format!("{}\n{}", problem.what, problem.fix)));
            }
            // Cards and the log arrive in their own screens; letters keep going to the input.
            _ => {}
        },
        // "Quit and stop the core": the core hanging up is the answer.
        Msg::CoreGone(_) if m.stopping => return Some(Cmd::Exit(Exit::Quit)),
        // The link ends quietly when the TUI itself is closing.
        Msg::CoreGone(why) if why.is_empty() => {}
        Msg::CoreGone(why) => {
            m.linked = false;
            m.notice = Some(clean(&format!(
                "The connection to the IGris core broke ({why}). Quit and run `igris` again."
            )));
        }
    }
    None
}

/// Text for the notice: each line cleaned on its own (a git refusal lists files one per line),
/// tabs as spaces, blank lines dropped.
fn lines(text: &str) -> String {
    text.replace('\t', "    ")
        .lines()
        .map(|l| clean(l.trim_end()))
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn task(m: &mut Model, s: TaskSummary) {
    let id = s.id.clone();
    let state = s.state;
    match m.tasks.iter_mut().find(|t| t.s.id == id) {
        Some(t) => {
            t.s = s;
            t.seen = m.now;
        }
        None => m.tasks.push(Task { s, seen: m.now }),
    }
    if m.active.as_ref() == Some(&id) {
        m.input.set_placeholder_text(m.placeholder());
    }
    if closes_tab(state) {
        m.tabs.retain(|t| *t != id);
        if m.active.as_ref() == Some(&id) {
            show(m, None);
        }
    } else if !m.tabs.contains(&id) {
        m.tabs.push(id);
    }
}

fn key(m: &mut Model, k: KeyEvent) -> Option<Cmd> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    if m.quit.is_some() {
        return quit_key(m, k);
    }
    if m.overlay.is_some() {
        overlay_key(m, k);
        return None;
    }
    if m.picker.is_some() {
        picker_key(m, k);
        return None;
    }
    if let Focus::Card(id) = m.focus.clone()
        && !(ctrl && matches!(k.code, KeyCode::Char('c' | 'n' | 'z')))
    {
        m.hint = None;
        return card_key(m, &id, k);
    }
    // In the list, plain keys move and open; anything else typed is a new task's text.
    if m.focus == Focus::Tasks && !ctrl && !alt {
        match k.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                m.hint = None;
                return move_selection(m, k.code);
            }
            KeyCode::Enter => {
                m.hint = None;
                let id = m.selected_task().map(|t| t.s.id.clone());
                return show(m, id);
            }
            KeyCode::Esc | KeyCode::Tab => {
                m.hint = None;
                m.focus = Focus::Input;
                return None;
            }
            KeyCode::Left | KeyCode::Right if view::pane_areas(m).is_some() => {
                m.hint = None;
                m.tab = if k.code == KeyCode::Left {
                    Tab::Activity
                } else {
                    Tab::Diff
                };
                return None;
            }
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::BackTab => {}
            _ => m.focus = Focus::Input,
        }
    }
    let prev = m.hint.take();
    match k.code {
        // Ctrl+N: focus the next card; letters typed in the input never answer one.
        KeyCode::Char('n') if ctrl => return next_card(m),
        KeyCode::Char('c') if ctrl => {
            if !m.input.is_empty() {
                m.input = new_input(m.placeholder());
            } else if prev == Some(Hint::QuitAgain) {
                // Always asked, even idle, so the core can be stopped from the screen.
                m.quit = Some(QuitDialog { pick: None });
            } else {
                m.hint = Some(Hint::QuitAgain);
            }
        }
        // Raw mode turns off the terminal's own suspend, so Ctrl+Z arrives here as a key.
        KeyCode::Char('z') if ctrl => m.hint = Some(Hint::NoSuspend),
        KeyCode::Enter if alt || k.modifiers.contains(KeyModifiers::SHIFT) => {
            m.input.insert_newline();
        }
        KeyCode::Enter => return send(m),
        // Esc twice from the input stops the task (D33): the protocol has no interrupt yet.
        KeyCode::Esc => {
            if let Some(task) = m.active.clone().filter(|_| m.can_stop()) {
                if prev == Some(Hint::StopAgain) {
                    return Some(Cmd::Send(ClientMsg::Stop { task }));
                }
                m.hint = Some(Hint::StopAgain);
            }
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            page_text(m, k.code == KeyCode::PageUp);
        }
        KeyCode::End if ctrl && m.active.is_none() && m.tab == Tab::Diff => {
            pane::scroll(m, isize::MAX);
        }
        KeyCode::End if ctrl => {
            if let Some(l) = m.shown_log().and_then(|(t, _)| m.logs.get_mut(&t)) {
                l.top = None;
            }
        }
        KeyCode::BackTab => {
            m.mode = std::iter::once(Mode::Build)
                .chain(igris_core::read_only_modes(&m.agent).iter().copied())
                .skip_while(|&mode| mode != m.mode)
                .nth(1)
                .unwrap_or(Mode::Build);
        }
        // Shift+Tab belongs to the mode; Tab goes to the task list, if there is one.
        KeyCode::Tab => return to_list(m),
        KeyCode::Left | KeyCode::Right if ctrl => {
            let n = m.tabs.len() + 1;
            let at = m
                .active
                .as_ref()
                .and_then(|a| m.tabs.iter().position(|t| t == a))
                .map_or(0, |i| i + 1);
            let to = if k.code == KeyCode::Right {
                (at + 1) % n
            } else {
                (at + n - 1) % n
            };
            let to = to.checked_sub(1).map(|i| m.tabs[i].clone());
            return show(m, to);
        }
        KeyCode::Char(d @ '1'..='9') if alt => {
            let i = d as usize - '1' as usize;
            if i == 0 {
                return show(m, None);
            } else if let Some(t) = m.tabs.get(i - 1) {
                return show(m, Some(t.clone()));
            }
        }
        _ => {
            m.input.input(k);
        }
    }
    None
}

/// Keys in the quit dialog: arrows or a letter pick, Enter confirms, Esc stays.
fn quit_key(m: &mut Model, k: KeyEvent) -> Option<Cmd> {
    let buttons = m.quit_buttons();
    let pick = m.quit.as_ref().and_then(|q| q.pick);
    let pos = pick.and_then(|p| buttons.iter().position(|b| *b == p));
    let n = buttons.len();
    let chosen = match k.code {
        KeyCode::Esc => Some(QuitButton::Stay),
        KeyCode::Right | KeyCode::Left => {
            let i = match (pos, k.code) {
                (None, KeyCode::Right) => 0,
                (None, _) => n - 1,
                (Some(i), KeyCode::Right) => (i + 1) % n,
                (Some(i), _) => (i + n - 1) % n,
            };
            m.quit = Some(QuitDialog {
                pick: Some(buttons[i]),
            });
            None
        }
        KeyCode::Char(c) if !k.modifiers.intersects(KeyModifiers::CONTROL) => {
            if let Some(b) = buttons.iter().find(|b| b.key() == c) {
                m.quit = Some(QuitDialog { pick: Some(*b) });
            }
            None
        }
        // A pick made while nothing ran may have gone: only what is offered now counts.
        KeyCode::Enter => pick.filter(|p| buttons.contains(p)),
        _ => None,
    };
    match chosen? {
        QuitButton::Stay => {
            m.quit = None;
            None
        }
        QuitButton::Quit => Some(Cmd::Exit(Exit::Quit)),
        QuitButton::StopCore if !m.linked => Some(Cmd::Exit(Exit::Quit)),
        QuitButton::StopCore => {
            m.quit = None;
            m.stopping = true;
            Some(Cmd::Send(ClientMsg::Shutdown { keep_tasks: false }))
        }
    }
}

fn overlay_key(m: &mut Model, k: KeyEvent) {
    let page = m.overlay_rows();
    let Some(o) = &mut m.overlay else { return };
    let to = match k.code {
        KeyCode::Esc => {
            m.overlay = None;
            return;
        }
        KeyCode::Up => o.top.saturating_sub(1),
        KeyCode::Down => o.top + 1,
        KeyCode::PageUp => o.top.saturating_sub(page),
        KeyCode::PageDown => o.top + page,
        KeyCode::Home => 0,
        KeyCode::End => o.lines.len(),
        KeyCode::Char(c @ ('n' | 'p')) if k.modifiers.is_empty() => {
            if let Some(i) = o.diff.as_ref().and_then(|d| d.step(c == 'n')) {
                o.jump_to(i, page);
            }
            return;
        }
        _ => return,
    };
    o.scroll_to(to, page);
}

/// The picker opens on the agent in use.
fn picker_at(m: &Model) -> usize {
    m.offers
        .iter()
        .position(|o| o.agent == m.agent && o.why_not.is_none())
        .unwrap_or(0)
}

/// Keys in the picker: ↑/↓ move between agents that can be picked, Enter picks the highlighted
/// one for new tasks, Esc closes.
fn picker_key(m: &mut Model, k: KeyEvent) {
    let Some(at) = m.picker.as_ref().map(|p| p.at) else {
        return;
    };
    let can = |i: &usize| m.offers[*i].why_not.is_none();
    let to = match k.code {
        KeyCode::Up => (0..at).rev().find(can),
        KeyCode::Down => (at + 1..m.offers.len()).find(can),
        KeyCode::Enter => {
            if let Some(o) = m.offers.get(at).filter(|o| o.why_not.is_none()) {
                m.select_agent(o.agent.clone());
            }
            m.picker = None;
            None
        }
        KeyCode::Esc => {
            m.picker = None;
            None
        }
        _ => None,
    };
    if let Some(at) = to {
        m.picker = Some(Picker { at });
    }
}

/// Keys while a card has focus: arrows or a letter only pick; Enter confirms the pick once.
fn card_key(m: &mut Model, id: &str, k: KeyEvent) -> Option<Cmd> {
    let shown = cards::visible(m);
    let ids: Vec<String> = shown.iter().map(|s| s.id()).collect();
    let Some(at) = ids.iter().position(|s| s == id) else {
        m.focus = Focus::Input;
        m.pick = None;
        return None;
    };
    let buttons = cards::buttons(m, &shown[at]);
    let target = shown[at].owned();
    let task = shown[at].task().to_owned();
    let pos = m.pick.and_then(|p| buttons.iter().position(|b| *b == p));
    let letters = std::mem::take(&mut m.letters);
    match k.code {
        KeyCode::Esc => {
            m.focus = Focus::Input;
            m.pick = None;
        }
        KeyCode::Right | KeyCode::Left if !buttons.is_empty() => {
            let n = buttons.len();
            let i = match (pos, k.code) {
                (None, KeyCode::Right) => 0,
                (None, _) => n - 1,
                (Some(i), KeyCode::Right) => (i + 1) % n,
                (Some(i), _) => (i + n - 1) % n,
            };
            m.pick = Some(buttons[i]);
        }
        KeyCode::Up | KeyCode::Down => {
            let to = if k.code == KeyCode::Up {
                at.checked_sub(1)
            } else {
                Some(at + 1).filter(|i| *i < ids.len())
            };
            if let Some(i) = to {
                m.focus = Focus::Card(ids[i].clone());
                m.pick = None;
            }
        }
        KeyCode::PageUp | KeyCode::PageDown => {
            let page = view::card_rows(m).map_or(1, |(rows, _)| rows.max(1)) as isize;
            let up = k.code == KeyCode::PageUp;
            // A card shown whole leaves the keys to the log or diff above it.
            if !scroll_card(m, if up { -page } else { page }) && view::pane_areas(m).is_some() {
                page_text(m, up);
            }
        }
        KeyCode::Home => {
            scroll_card(m, isize::MIN);
        }
        KeyCode::End => {
            scroll_card(m, isize::MAX);
        }
        // The task's log over the screen; the card keeps its focus and stays open.
        KeyCode::Tab => {
            m.overlay = Some(Overlay {
                // Drawn from the task: its title may still come.
                title: String::new(),
                lines: vec![],
                top: 0,
                log: Some(task.clone()),
                diff: None,
            });
            fill_log(m);
            return subscribe(m, &task);
        }
        KeyCode::Char(c)
            if !k
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            if Button::KEYS.contains(c) && letters.len() < 2 {
                m.pick = buttons.iter().find(|b| b.key() == c).copied();
                m.letters = letters + c.encode_utf8(&mut [0; 4]);
            } else {
                // No card's answer, or a third letter in a row: they are a message's.
                m.focus = Focus::Input;
                m.pick = None;
                m.input.insert_str(letters);
                return key(m, k);
            }
        }
        KeyCode::Enter => {
            let b = m.pick.take()?;
            if m.linked {
                m.notice = None;
            }
            return cards::act(m, target, b);
        }
        _ => {}
    }
    None
}

/// Shows a tab. A task's first showing asks the core for its events since the last one seen.
fn show(m: &mut Model, tab: Option<TaskId>) -> Option<Cmd> {
    // A notice belongs to the tab it came up in; a broken link is said everywhere.
    if m.linked {
        m.notice = None;
    }
    m.active = tab;
    m.focus = Focus::Input;
    m.pick = None;
    m.input.set_placeholder_text(m.placeholder());
    let task = m.active.clone()?;
    subscribe(m, &task)
}

/// Asks the core for a task's events since the last one seen; once per task.
fn subscribe(m: &mut Model, task: &str) -> Option<Cmd> {
    let log = m.logs.entry(task.to_owned()).or_default();
    if log.subscribed {
        return None;
    }
    log.subscribed = true;
    Some(Cmd::Send(ClientMsg::Subscribe {
        task: Some(task.to_owned()),
        since_seq: log.last_seq,
    }))
}

/// Focuses Home's task list: from a task's tab, on that task.
fn to_list(m: &mut Model) -> Option<Cmd> {
    if let Some(id) = m.active.clone() {
        show(m, None);
        m.selected = Some(id);
    }
    let id = m.selected_task()?.s.id.clone();
    select(m, id)
}

/// Selects a task in Home's list, which takes focus (a pick on a card is let go), and loads
/// its log.
fn select(m: &mut Model, id: TaskId) -> Option<Cmd> {
    m.focus = Focus::Tasks;
    m.pick = None;
    m.selected = Some(id.clone());
    subscribe(m, &id)
}

/// Moves the list's selection and loads the log of the task it lands on.
fn move_selection(m: &mut Model, code: KeyCode) -> Option<Cmd> {
    let now = m.selected_task()?.s.id.clone();
    let at = m.tasks.iter().position(|t| t.s.id == now)?;
    let last = m.tasks.len() - 1;
    let to = match code {
        KeyCode::Up => at.saturating_sub(1),
        KeyCode::Down => (at + 1).min(last),
        KeyCode::Home => 0,
        _ => last,
    };
    let id = m.tasks[to].s.id.clone();
    select(m, id)
}

/// Redraws the open log overlay's lines, if there is one; at its end, it follows new lines.
fn fill_log(m: &mut Model) {
    let page = m.overlay_rows();
    let Some(o) = &m.overlay else { return };
    let Some(task) = &o.log else { return };
    let at_end = o.top + page >= o.lines.len();
    let lines = view::log_text(m, task);
    let last = lines.len().saturating_sub(page);
    let top = if at_end { last } else { o.top.min(last) };
    if let Some(o) = &mut m.overlay {
        o.lines = lines;
        o.top = top;
    }
}

/// Lays the open diff out for the window's new size, at the same line and file.
fn fit_diff(m: &mut Model) {
    let (width, page) = (m.size.0, m.overlay_rows());
    let Some(o) = &mut m.overlay else { return };
    o.lay_again(page, |d| d.lay(width));
}

/// The next tab after the shown task's, going round, whose task has a card open.
pub fn next_waiting_tab(m: &Model) -> Option<TaskId> {
    let active = m.active.as_ref()?;
    let at = m.tabs.iter().position(|t| t == active)?;
    let (before, after) = m.tabs.split_at(at);
    after
        .iter()
        .skip(1)
        .chain(before)
        .find(|t| cards::waiting(m, t))
        .cloned()
}

/// Focuses the shown tab's next card. After a task's last one it goes on to the next task that
/// has a card, and with none elsewhere back to the first. An agent that waits comes before finished
/// work. It picks nothing.
fn next_card(m: &mut Model) -> Option<Cmd> {
    let shown = cards::visible(m);
    let lead = cards::lead(m, &shown);
    let ids: Vec<String> = shown.iter().map(|c| c.id()).collect();
    let next = match &m.focus {
        Focus::Card(id) => ids.iter().position(|i| i == id).map_or(0, |i| i + 1),
        Focus::Input | Focus::Tasks if shown.get(lead).is_some_and(|c| !c.holds_an_agent()) => {
            shown
                .iter()
                .position(|c| c.holds_an_agent())
                .unwrap_or(lead)
        }
        Focus::Input | Focus::Tasks => lead,
    };
    let (to, cmd) = match (ids.get(next), next_waiting_tab(m)) {
        (Some(id), _) => (Some(id.clone()), None),
        (None, Some(task)) => {
            let cmd = show(m, Some(task));
            (cards::visible(m).first().map(|c| c.id()), cmd)
        }
        (None, None) => (ids.first().cloned(), None),
    };
    if let Some(id) = to {
        m.focus = Focus::Card(id);
        m.pick = None;
    }
    cmd
}

/// Moves the focused card's text, if it has more than fits; says whether it does.
fn scroll_card(m: &mut Model, by: isize) -> bool {
    let (rows, total) = view::card_rows(m).unwrap_or_default();
    let last = total.saturating_sub(rows);
    m.card_top = m.card_top.min(last).saturating_add_signed(by).min(last);
    last > 0
}

fn scroll(m: &mut Model, by: isize) {
    let page = m.overlay_rows();
    if let Some(o) = &mut m.overlay {
        return o.scroll_to(o.top.saturating_add_signed(by), page);
    }
    if matches!(m.focus, Focus::Card(_)) && scroll_card(m, by) {
        return;
    }
    scroll_text(m, by);
}

/// Moves the log or diff on the screen by a page.
fn page_text(m: &mut Model, up: bool) {
    let log = m.shown_log().map(|(_, page)| page);
    let diff = || view::pane_areas(m).map(|a| usize::from(a.text.height).max(1));
    let page = log.or_else(diff).unwrap_or(0) as isize;
    scroll_text(m, if up { -page } else { page });
}

/// Moves the log of the shown tab, or what the selected task's pane shows.
fn scroll_text(m: &mut Model, by: isize) {
    if m.active.is_none() && m.tab == Tab::Diff {
        return pane::scroll(m, by);
    }
    if let Some((task, page)) = m.shown_log()
        && let Some(l) = m.logs.get_mut(&task)
    {
        l.scroll(by, page);
    }
}

/// Enter: `/model` opens the picker anywhere; otherwise on Home the text becomes a task in the
/// folder `igris` was opened in, and in a task tab a message to that task's agent.
fn send(m: &mut Model) -> Option<Cmd> {
    let text = m.input.lines().join("\n");
    if text.trim() == "/model" {
        m.input = new_input(m.placeholder());
        m.picker = Some(Picker { at: picker_at(m) });
        return None;
    }
    if text.trim().is_empty() || (m.active.is_some() && !m.can_message()) {
        return None;
    }
    m.input = new_input(m.placeholder());
    m.notice = None;
    if let Some(task) = m.active.clone() {
        m.logs.entry(task.clone()).or_default().you(&text);
        return Some(Cmd::Send(ClientMsg::Message { task, text }));
    }
    Some(Cmd::Send(ClientMsg::StartTask {
        repo: m.repo.clone(),
        text,
        mode: m.mode,
        agent: m.agent.clone(),
        model: None,
    }))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use igris_contracts::{Answer, CardKind, Problem};

    pub fn model() -> Model {
        Model::new(
            "0.x",
            PathBuf::from("/home/me/code/app"),
            |_| "host, no isolation",
            Instant::now(),
        )
    }

    pub fn summary(id: &str, state: TaskState, cost: Option<f64>, ms: u64) -> TaskSummary {
        TaskSummary {
            id: id.into(),
            title: String::new(),
            repo: PathBuf::from("/home/me/code/app"),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            state,
            overall: None,
            cost_usd: cost,
            cost_estimate: false,
            elapsed_ms: ms,
            needs_you: state == TaskState::NeedsYou,
            final_commit: (state == TaskState::Ready).then(|| "c0ffee1234567890".into()),
            parent: None,
        }
    }

    pub fn titled(id: &str, title: &str, state: TaskState) -> TaskSummary {
        TaskSummary {
            title: title.into(),
            ..summary(id, state, None, 0)
        }
    }

    pub fn press(m: &mut Model, code: KeyCode, mods: KeyModifiers) -> Option<Cmd> {
        update(m, Msg::Term(Event::Key(KeyEvent::new(code, mods))))
    }

    fn ctrl(m: &mut Model, c: char) -> Option<Cmd> {
        press(m, KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    pub fn typed(m: &mut Model, s: &str) {
        for c in s.chars() {
            assert_eq!(press(m, KeyCode::Char(c), KeyModifiers::NONE), None);
        }
    }

    fn text(m: &Model) -> String {
        m.input.lines().join("\n")
    }

    #[test]
    fn ctrl_c_clears_text_then_quits_only_on_a_second_press_on_an_empty_input() {
        let mut m = model();
        typed(&mut m, "fix it");
        assert_eq!(text(&m), "fix it");
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(text(&m), "");
        assert_eq!(m.hint, None);
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(m.hint, Some(Hint::QuitAgain));
        assert_eq!(ctrl(&mut m, 'c'), None, "the second press asks");
        assert!(m.quit.is_some());
        key(&mut m, KeyCode::Char('q'));
        assert_eq!(key(&mut m, KeyCode::Enter), Some(Cmd::Exit(Exit::Quit)));
    }

    #[test]
    fn an_idle_screen_offers_to_stop_the_core_too() {
        let mut m = model();
        assert_eq!(ctrl_c_twice(&mut m), None);
        assert_eq!(
            m.quit_buttons(),
            [QuitButton::Quit, QuitButton::Stay, QuitButton::StopCore]
        );
        key(&mut m, KeyCode::Char('x'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Shutdown { keep_tasks: false }))
        );
        assert_eq!(
            update(&mut m, Msg::CoreGone("closed".into())),
            Some(Cmd::Exit(Exit::Quit))
        );
    }

    #[test]
    fn another_key_between_the_two_ctrl_c_cancels_the_quit() {
        let mut m = model();
        ctrl(&mut m, 'c');
        press(&mut m, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(m.hint, None);
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(m.hint, Some(Hint::QuitAgain));
    }

    #[test]
    fn ctrl_z_changes_nothing_but_the_hint() {
        let mut m = model();
        typed(&mut m, "abc");
        assert_eq!(ctrl(&mut m, 'z'), None);
        assert_eq!(text(&m), "abc");
        assert_eq!(m.hint, Some(Hint::NoSuspend));
    }

    #[test]
    fn a_paste_is_text_without_control_characters_and_keeps_its_lines() {
        let mut m = model();
        update(&mut m, Msg::Term(Event::Paste("a\x1b[31mb\r\nc".into())));
        assert_eq!(text(&m), "a[31mb\nc");
    }

    #[test]
    fn signals_and_a_lost_terminal_exit() {
        let mut m = model();
        assert_eq!(
            update(&mut m, Msg::Signal(15)),
            Some(Cmd::Exit(Exit::Signal(15)))
        );
        assert_eq!(
            update(&mut m, Msg::InputLost),
            Some(Cmd::Exit(Exit::InputLost))
        );
    }

    #[test]
    fn letters_go_to_the_input_even_while_a_card_is_open() {
        let mut m = model();
        let card = Card {
            id: "t-1:1".into(),
            task: "t-1".into(),
            kind: CardKind::Criteria,
        };
        update(&mut m, Msg::from(CoreMsg::Card(card)));
        typed(&mut m, "yes");
        assert_eq!(text(&m), "yes");
    }

    #[test]
    fn enter_on_an_empty_input_does_nothing() {
        let mut m = model();
        assert_eq!(press(&mut m, KeyCode::Enter, KeyModifiers::NONE), None);
        typed(&mut m, "   ");
        assert_eq!(press(&mut m, KeyCode::Enter, KeyModifiers::NONE), None);
    }

    #[test]
    fn tab_changes_nothing_and_shift_tab_cycles_the_mode() {
        let mut m = model();
        typed(&mut m, "ab");
        press(&mut m, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(text(&m), "ab");
        assert_eq!(m.mode, Mode::Build);
        for want in [Mode::Plan, Mode::Ask, Mode::Review, Mode::Build] {
            press(&mut m, KeyCode::BackTab, KeyModifiers::SHIFT);
            assert_eq!(m.mode, want);
        }
    }

    #[test]
    fn shift_and_alt_enter_add_a_line() {
        let mut m = model();
        typed(&mut m, "a");
        press(&mut m, KeyCode::Enter, KeyModifiers::SHIFT);
        typed(&mut m, "b");
        press(&mut m, KeyCode::Enter, KeyModifiers::ALT);
        typed(&mut m, "c");
        assert_eq!(text(&m), "a\nb\nc");
    }

    #[test]
    fn enter_starts_a_task_in_the_folder_with_the_mode_and_clears_the_input() {
        let mut m = model();
        press(&mut m, KeyCode::BackTab, KeyModifiers::SHIFT);
        typed(&mut m, "add a CSV export");
        let cmd = press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(
            cmd,
            Some(Cmd::Send(ClientMsg::StartTask {
                repo: PathBuf::from("/home/me/code/app"),
                text: "add a CSV export".into(),
                mode: Mode::Plan,
                agent: AgentKind::Fake,
                model: None,
            }))
        );
        assert!(m.input.is_empty());
    }

    #[test]
    fn a_started_task_appears_in_the_list_and_tabs_from_core_events_alone() {
        let mut m = model();
        update(&mut m, Msg::Tasks(vec![]));
        typed(&mut m, "add csv");
        press(&mut m, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            m.tasks.is_empty(),
            "nothing appears before the core says so"
        );
        for state in [TaskState::Queued, TaskState::Running, TaskState::Ready] {
            update(
                &mut m,
                Msg::from(CoreMsg::Task(summary("add-csv-1a2b", state, None, 0))),
            );
            assert_eq!(m.tasks.len(), 1);
            assert_eq!(m.tasks[0].s.state, state);
            assert_eq!(m.tabs, ["add-csv-1a2b"]);
        }
        m.active = Some("add-csv-1a2b".into());
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary(
                "add-csv-1a2b",
                TaskState::Landed,
                None,
                0,
            ))),
        );
        assert_eq!(m.tasks.len(), 1, "a landed task stays in the list");
        assert!(m.tabs.is_empty(), "and closes its tab");
        assert_eq!(m.active, None);
    }

    #[test]
    fn opening_gives_tabs_to_tasks_still_going() {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![
                summary("a-1", TaskState::Running, None, 0),
                summary("b-2", TaskState::Landed, None, 0),
                summary("c-3", TaskState::Failed, None, 0),
                summary("d-4", TaskState::Ready, None, 0),
            ]),
        );
        assert_eq!(m.tasks.len(), 4);
        assert_eq!(m.tabs, ["a-1", "d-4"]);
    }

    #[test]
    fn ctrl_arrows_and_alt_digits_switch_tabs() {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![
                summary("a-1", TaskState::Running, None, 0),
                summary("b-2", TaskState::Ready, None, 0),
            ]),
        );
        let right = |m: &mut Model| press(m, KeyCode::Right, KeyModifiers::CONTROL);
        right(&mut m);
        assert_eq!(m.active.as_deref(), Some("a-1"));
        right(&mut m);
        assert_eq!(m.active.as_deref(), Some("b-2"));
        right(&mut m);
        assert_eq!(m.active, None, "wraps to Home");
        press(&mut m, KeyCode::Left, KeyModifiers::CONTROL);
        assert_eq!(m.active.as_deref(), Some("b-2"));
        press(&mut m, KeyCode::Char('2'), KeyModifiers::ALT);
        assert_eq!(m.active.as_deref(), Some("a-1"));
        press(&mut m, KeyCode::Char('9'), KeyModifiers::ALT);
        assert_eq!(m.active.as_deref(), Some("a-1"), "no tab 9");
        press(&mut m, KeyCode::Char('1'), KeyModifiers::ALT);
        assert_eq!(m.active, None);
        assert!(m.input.is_empty(), "tab keys type nothing");
    }

    #[test]
    fn a_core_problem_shows_cleaned() {
        let mut m = model();
        let problem = Problem {
            what: "/x\x1b[2J isn't a git repository.".into(),
            why: "w".into(),
            fix: "Run `git init`.".into(),
        };
        update(
            &mut m,
            Msg::from(CoreMsg::Error {
                id: Some(4),
                code: "not_git".into(),
                problem,
            }),
        );
        let n = m.notice.unwrap();
        assert!(!n.contains('\x1b'), "{n:?}");
        assert!(n.ends_with("Run `git init`."), "{n}");
    }

    fn on_task_tab() -> Model {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![summary("fix-login-9f3c", TaskState::Running, None, 0)]),
        );
        let cmd = press(&mut m, KeyCode::Char('2'), KeyModifiers::ALT);
        assert_eq!(
            cmd,
            Some(Cmd::Send(ClientMsg::Subscribe {
                task: Some("fix-login-9f3c".into()),
                since_seq: 0,
            })),
            "the first showing asks for the task's events"
        );
        m
    }

    fn esc(m: &mut Model) -> Option<Cmd> {
        press(m, KeyCode::Esc, KeyModifiers::NONE)
    }

    #[test]
    fn esc_once_does_nothing_and_twice_from_the_input_sends_one_stop() {
        let mut m = on_task_tab();
        assert_eq!(esc(&mut m), None);
        assert_eq!(m.hint, Some(Hint::StopAgain));
        assert_eq!(
            esc(&mut m),
            Some(Cmd::Send(ClientMsg::Stop {
                task: "fix-login-9f3c".into()
            }))
        );
        assert_eq!(esc(&mut m), None, "a third Esc starts over");
        typed(&mut m, "x");
        assert_eq!(esc(&mut m), None, "a key between the two cancels the stop");
        let mut home = model();
        assert_eq!(esc(&mut home), None);
        assert_eq!(esc(&mut home), None, "Home has no task to stop");
    }

    #[test]
    fn enter_in_a_task_tab_sends_a_message_and_logs_it() {
        let mut m = on_task_tab();
        typed(&mut m, "also fix the test");
        assert_eq!(
            press(&mut m, KeyCode::Enter, KeyModifiers::NONE),
            Some(Cmd::Send(ClientMsg::Message {
                task: "fix-login-9f3c".into(),
                text: "also fix the test".into(),
            }))
        );
        let log = &m.logs["fix-login-9f3c"];
        assert_eq!(log.entries.last().unwrap().text, "also fix the test");
    }

    #[test]
    fn a_tab_subscribes_once_from_the_last_event_seen() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::from(CoreMsg::Event {
                task: "fix-login-9f3c".into(),
                seq: 7,
                at: "t".into(),
                event: igris_contracts::TaskEvent::Note("hi".into()),
            }),
        );
        press(&mut m, KeyCode::Char('1'), KeyModifiers::ALT);
        assert_eq!(press(&mut m, KeyCode::Char('2'), KeyModifiers::ALT), None);
        let mut fresh = model();
        update(
            &mut fresh,
            Msg::from(CoreMsg::Event {
                task: "b-1".into(),
                seq: 4,
                at: "t".into(),
                event: igris_contracts::TaskEvent::Note("hi".into()),
            }),
        );
        update(
            &mut fresh,
            Msg::from(CoreMsg::Task(summary("b-1", TaskState::Running, None, 0))),
        );
        assert_eq!(
            press(&mut fresh, KeyCode::Char('2'), KeyModifiers::ALT),
            Some(Cmd::Send(ClientMsg::Subscribe {
                task: Some("b-1".into()),
                since_seq: 4,
            }))
        );
    }

    #[test]
    fn page_keys_scroll_the_log_and_new_lines_follow_only_at_the_end() {
        let mut m = on_task_tab();
        m.size = (80, 24);
        let note = |m: &mut Model, i: u64| {
            update(
                m,
                Msg::from(CoreMsg::Event {
                    task: "fix-login-9f3c".into(),
                    seq: i,
                    at: "t".into(),
                    event: igris_contracts::TaskEvent::Note(format!("line {i}")),
                }),
            );
        };
        for i in 1..=60 {
            note(&mut m, i);
        }
        assert_eq!(m.logs["fix-login-9f3c"].top, None, "it follows the end");
        press(&mut m, KeyCode::PageUp, KeyModifiers::NONE);
        let top = m.logs["fix-login-9f3c"].top;
        assert!(top.is_some());
        note(&mut m, 61);
        assert_eq!(m.logs["fix-login-9f3c"].top, top, "scrolled up, it stays");
        press(&mut m, KeyCode::End, KeyModifiers::CONTROL);
        assert_eq!(m.logs["fix-login-9f3c"].top, None);
        assert!(m.input.is_empty(), "scroll keys type nothing");
    }

    #[test]
    fn a_landed_task_closes_its_tab_and_stays_on_home() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary(
                "fix-login-9f3c",
                TaskState::Landed,
                None,
                0,
            ))),
        );
        assert_eq!(m.active, None);
        assert!(m.tabs.is_empty());
        assert_eq!(m.tasks.len(), 1);
        assert_eq!(m.tasks[0].s.state, TaskState::Landed);
    }

    pub fn perm_card(task: &str, n: u32) -> Card {
        Card {
            id: format!("{task}:{n}"),
            task: task.into(),
            kind: CardKind::Permission(igris_contracts::PermissionRequest {
                id: format!("p{n}"),
                kind: igris_contracts::ToolKind::Execute,
                command: Some("cargo test\x1b[2J".into()),
                paths: vec![],
                cwd: PathBuf::from("/home/me/code/app"),
                network_hosts: vec![],
                raw: serde_json::Value::Null,
            }),
        }
    }

    pub fn land_card(task: &str, flags: &[&str], diff_lines: usize) -> Card {
        let view = |short: &str, subject: &str| igris_contracts::CommitView {
            short: short.into(),
            subject: subject.into(),
            ..Default::default()
        };
        let diff: Vec<String> = (1..=diff_lines).map(|i| format!("+line {i}")).collect();
        Card {
            id: format!("{task}:9"),
            task: task.into(),
            kind: CardKind::Land {
                commit: "m3rge0000000000000000000000000000000000".into(),
                task_branch: format!("igris/{task}"),
                task_commit: "7a5c0000000000000000000000000000000000".into(),
                target_branch: "main".into(),
                target_commit: "ta4900000000000000000000000000000000000".into(),
                overall: igris_contracts::Overall::Unverified,
                flags: flags.iter().map(|f| f.to_string()).collect(),
                view: Box::new(igris_contracts::LandView {
                    merge: view("m3rge00", "Merge igris task"),
                    task: view("7a5c000", "add csv export"),
                    target: view("ta49000", "earlier work"),
                    stat: igris_contracts::DiffStat {
                        files: 2,
                        insertions: 40,
                        deletions: 3,
                        ..Default::default()
                    },
                    diff: diff.join("\n"),
                }),
            },
        }
    }

    pub fn auto_card(task: &str) -> Card {
        Card {
            id: format!("{task}:8"),
            task: task.into(),
            kind: CardKind::Automation {
                task_commit: "7a5c0000000000000000000000000000000000".into(),
                base_commit: "ta4900000000000000000000000000000000000".into(),
                files: vec![".github/workflows/ci.yml".into()],
                diff: "+run: curl x\n+run: y".into(),
            },
        }
    }

    pub fn with_cards(cards: Vec<Card>) -> Model {
        let mut m = model();
        for c in cards {
            update(&mut m, Msg::from(CoreMsg::Card(c)));
        }
        m
    }

    fn key(m: &mut Model, code: KeyCode) -> Option<Cmd> {
        press(m, code, KeyModifiers::NONE)
    }

    fn answer(card: &str, a: Answer) -> Option<Cmd> {
        Some(Cmd::Send(ClientMsg::Answer {
            card: card.into(),
            answer: a,
            from: "tui".into(),
        }))
    }

    #[test]
    fn a_card_answers_only_after_focus_a_pick_and_one_enter() {
        let mut m = with_cards(vec![perm_card("t-1", 1)]);
        // Letters typed in the input stay text, even the card's own letters.
        typed(&mut m, "a");
        assert_eq!(key(&mut m, KeyCode::Backspace), None);
        assert_eq!(ctrl(&mut m, 'n'), None);
        assert_eq!(m.focus, Focus::Card("t-1:1".into()));
        // Nothing is preselected: Enter alone does nothing.
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        // A letter only picks.
        assert_eq!(key(&mut m, KeyCode::Char('a')), None);
        assert_eq!(m.pick, Some(Button::AllowOnce));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            answer("t-1:1", Answer::AllowOnce)
        );
        // The pick is used up: a second Enter sends nothing more.
        assert_eq!(key(&mut m, KeyCode::Enter), None);
    }

    #[test]
    fn a_message_typed_on_a_focused_card_reaches_the_input_and_answers_nothing() {
        for (card, words) in [
            (perm_card("t-1", 1), "fix the test file"),
            (perm_card("t-1", 1), "add a test"),
            (perm_card("t-1", 1), "draft"),
            (land_card("t-1", &[], 3), "write a util"),
            (land_card("t-1", &[], 3), "land the rest later"),
        ] {
            let mut m = with_cards(vec![card]);
            ctrl(&mut m, 'n');
            typed(&mut m, words);
            assert_eq!(text(&m), words);
            assert_eq!((&m.focus, m.pick), (&Focus::Input, None), "{words}");
        }
        // A second letter is a change of mind, and a pasted text is never an answer.
        let mut m = with_cards(vec![perm_card("t-1", 1)]);
        ctrl(&mut m, 'n');
        typed(&mut m, "ad");
        assert_eq!(m.pick, Some(Button::Deny));
        update(&mut m, Msg::Term(Event::Paste("a fix".into())));
        assert_eq!(text(&m), "a fix");
        assert_eq!((&m.focus, m.pick), (&Focus::Input, None));
        // What was typed before an arrow key was no message.
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('a'));
        key(&mut m, KeyCode::Right);
        typed(&mut m, " too");
        assert_eq!(text(&m), "a fix too");
    }

    #[test]
    fn keys_and_clicks_do_nothing_in_a_window_too_small_to_show_what_they_do() {
        for size in [(79, 24), (80, 16)] {
            let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
            ctrl(&mut m, 'n');
            key(&mut m, KeyCode::Char('l'));
            m.size = size;
            assert_eq!(key(&mut m, KeyCode::Enter), None);
            assert_eq!(click(&mut m, 12), None);
            update(&mut m, Msg::Term(Event::Paste("x".into())));
            assert_eq!(text(&m), "");
            // The way out it names: the tasks go on.
            assert_eq!(ctrl(&mut m, 'c'), Some(Cmd::Exit(Exit::Quit)));
            m.size = (80, 24);
            assert_eq!(m.pick, Some(Button::Land), "as it was");
        }
    }

    #[test]
    fn a_new_answer_clears_what_was_said_about_the_last() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        m.linked = true;
        m.notice = Some("That land card is out of date.".into());
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('l'));
        assert!(key(&mut m, KeyCode::Enter).is_some());
        assert_eq!(m.notice, None);
    }

    #[test]
    fn ctrl_n_goes_to_an_agent_that_waits_before_finished_work() {
        let mut m = model();
        let tasks = [("a-1", TaskState::Ready), ("b-2", TaskState::NeedsYou)];
        let tasks = tasks.map(|(id, state)| summary(id, state, None, 0));
        update(&mut m, Msg::Tasks(tasks.to_vec()));
        for c in [land_card("a-1", &[], 3), perm_card("b-2", 1)] {
            update(&mut m, Msg::from(CoreMsg::Card(c)));
        }
        m.selected = Some("a-1".into());
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, Focus::Card("b-2:1".into()));
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, Focus::Card("a-1:9".into()));
    }

    #[test]
    fn ctrl_n_goes_from_card_to_card_across_tasks_and_picks_nothing() {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![
                summary("a-1", TaskState::NeedsYou, None, 0),
                summary("b-2", TaskState::Running, None, 0),
                summary("c-3", TaskState::NeedsYou, None, 0),
            ]),
        );
        for c in [
            perm_card("a-1", 1),
            perm_card("a-1", 2),
            perm_card("c-3", 1),
        ] {
            update(&mut m, Msg::from(CoreMsg::Card(c)));
        }
        let focus = |id: &str| Focus::Card(id.into());
        // From a tab without a card, on to the next task with one; its log is asked for.
        press(&mut m, KeyCode::Char('3'), KeyModifiers::ALT);
        assert_eq!(m.active.as_deref(), Some("b-2"));
        assert_eq!(
            ctrl(&mut m, 'n'),
            Some(Cmd::Send(ClientMsg::Subscribe {
                task: Some("c-3".into()),
                since_seq: 0,
            }))
        );
        assert_eq!(m.active.as_deref(), Some("c-3"));
        assert_eq!(m.focus, focus("c-3:1"));
        // A pick stays behind with its card: Enter on the next card answers nothing.
        key(&mut m, KeyCode::Char('a'));
        ctrl(&mut m, 'n');
        assert_eq!(m.active.as_deref(), Some("a-1"), "goes round");
        assert_eq!(m.focus, focus("a-1:1"));
        assert_eq!(m.pick, None);
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        // A task's own cards come before the next task's.
        assert_eq!(ctrl(&mut m, 'n'), None);
        assert_eq!(m.focus, focus("a-1:2"));
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, focus("c-3:1"));
        // Home lists every card already, so there it stays on Home.
        key(&mut m, KeyCode::Esc);
        press(&mut m, KeyCode::Char('1'), KeyModifiers::ALT);
        for id in ["a-1:1", "a-1:2", "c-3:1", "a-1:1"] {
            assert_eq!(ctrl(&mut m, 'n'), None);
            assert_eq!(m.focus, focus(id));
            assert_eq!(m.active, None);
        }
    }

    #[test]
    fn a_running_check_can_be_stopped_and_counts_as_running() {
        let mut m = on_task_tab();
        let id = m.tasks[0].s.id.clone();
        let checking = summary(&id, TaskState::Checking, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(checking)));
        assert!(!m.quit_buttons().contains(&QuitButton::StopCore));
        assert_eq!(esc(&mut m), None);
        assert_eq!(esc(&mut m), Some(Cmd::Send(ClientMsg::Stop { task: id })));
    }

    #[test]
    fn a_check_that_hasnt_passed_takes_an_explicit_land_anyway() {
        let mut card = land_card("t-1", &[], 3);
        let CardKind::Land {
            commit, overall, ..
        } = &mut card.kind
        else {
            unreachable!()
        };
        *overall = igris_contracts::Overall::Failed;
        let commit = commit.clone();
        let mut m = with_cards(vec![card]);
        ctrl(&mut m, 'n');
        assert_eq!(key(&mut m, KeyCode::Enter), None, "nothing is picked yet");
        assert_eq!(key(&mut m, KeyCode::Char('l')), None);
        assert_eq!(m.pick, Some(Button::LandAnyway));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Land {
                task: "t-1".into(),
                commit,
                anyway: true,
            }))
        );
    }

    #[test]
    fn a_failed_check_goes_back_to_the_agent_from_its_card() {
        let (id, text) = ("fix-login-9f3c", "Fix what makes the check fail.");
        for automation in [None, Some(auto_card(id))] {
            let mut card = land_card(id, &[], 3);
            let CardKind::Land { overall, .. } = &mut card.kind else {
                unreachable!()
            };
            *overall = igris_contracts::Overall::Failed;
            let mut m = on_task_tab();
            update(
                &mut m,
                Msg::from(CoreMsg::Task(summary(id, TaskState::Ready, None, 0))),
            );
            for c in [Some(card), automation].into_iter().flatten() {
                update(&mut m, Msg::from(CoreMsg::Card(c)));
            }
            ctrl(&mut m, 'n');
            assert_eq!(key(&mut m, KeyCode::Char('f')), None, "a letter only picks");
            assert_eq!(
                key(&mut m, KeyCode::Enter),
                Some(Cmd::Send(ClientMsg::Message {
                    task: id.into(),
                    text: text.into(),
                }))
            );
            assert_eq!(m.logs[id].entries.last().unwrap().text, text);
        }

        let mut passed = with_cards(vec![land_card("t-1", &[], 3)]);
        ctrl(&mut passed, 'n');
        key(&mut passed, KeyCode::Char('f'));
        assert_eq!(key(&mut passed, KeyCode::Enter), None, "nothing to fix");
    }

    #[test]
    fn a_conflict_goes_back_to_the_agent_from_its_card() {
        let id = "fix-login-9f3c";
        let mut m = on_task_tab();
        let ready = summary(id, TaskState::Ready, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(ready)));
        let kind = CardKind::Conflict {
            target_branch: "main".into(),
            files: vec!["src/a.rs".into(), "b\u{1b}[2J.rs".into()],
        };
        let (task, card) = (id.into(), format!("{id}:9"));
        update(
            &mut m,
            Msg::from(CoreMsg::Card(Card {
                id: card,
                task,
                kind,
            })),
        );
        let shown = crate::cards::visible(&m);
        let (title, lines) = crate::cards::content(&m, &shown[0]);
        assert!(title.contains("conflicts with main"), "{title}");
        assert!(lines.contains(&"  src/a.rs".into()), "{lines:?}");
        assert!(lines.contains(&"  b\\u{1b}[2J.rs".into()), "{lines:?}");
        assert_eq!(
            crate::cards::buttons(&m, &shown[0]),
            [Button::Resolve, Button::Drop]
        );
        ctrl(&mut m, 'n');
        assert_eq!(key(&mut m, KeyCode::Char('r')), None, "a letter only picks");
        let text = "Resolve the conflicts with main.";
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Message {
                task: id.into(),
                text: text.into(),
            }))
        );
        assert_eq!(m.logs[id].entries.last().unwrap().text, text);
        // Out of the way while the agent works on it.
        let running = summary(id, TaskState::Running, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(running)));
        assert!(crate::cards::visible(&m).is_empty());
    }

    #[test]
    fn arrows_pick_and_cancel_answers_deny_and_cancel() {
        let mut m = with_cards(vec![perm_card("t-1", 1)]);
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Left);
        assert_eq!(m.pick, Some(Button::Cancel));
        key(&mut m, KeyCode::Right);
        assert_eq!(m.pick, Some(Button::AllowOnce));
        key(&mut m, KeyCode::Char('c'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            answer("t-1:1", Answer::DenyAndCancel)
        );
        update(
            &mut m,
            Msg::from(CoreMsg::CardClosed {
                card: "t-1:1".into(),
            }),
        );
        assert_eq!(m.focus, Focus::Input);
        assert!(m.cards.is_empty());
    }

    #[test]
    fn esc_twice_on_a_focused_card_returns_to_the_input_and_stops_nothing() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::from(CoreMsg::Card(perm_card("fix-login-9f3c", 1))),
        );
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, Focus::Card("fix-login-9f3c:1".into()));
        assert_eq!(key(&mut m, KeyCode::Esc), None);
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(key(&mut m, KeyCode::Esc), None, "the first Esc only warns");
    }

    #[test]
    fn the_land_card_lands_the_bound_commit_or_drops() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('l'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Land {
                task: "t-1".into(),
                commit: "m3rge0000000000000000000000000000000000".into(),
                anyway: false,
            }))
        );
        key(&mut m, KeyCode::Char('d'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Drop { task: "t-1".into() }))
        );
    }

    #[test]
    fn a_land_card_with_automation_changes_offers_review_not_land() {
        let mut m = with_cards(vec![
            auto_card("t-1"),
            land_card("t-1", &["automation changed: .github/workflows/ci.yml"], 3),
        ]);
        // Focus the land card, the second one.
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Down);
        assert_eq!(m.focus, Focus::Card("t-1:9".into()));
        key(&mut m, KeyCode::Char('l'));
        assert_eq!(m.pick, None, "there is no Land to pick");
        key(&mut m, KeyCode::Char('r'));
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        assert_eq!(m.focus, Focus::Card("t-1:8".into()));
        assert!(m.overlay.is_some(), "Review opens the automation diff");
        key(&mut m, KeyCode::Esc);
        assert!(m.overlay.is_none());
        key(&mut m, KeyCode::Char('a'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            answer("t-1:8", Answer::AllowOnce)
        );
        // Once it closes, the land card offers Land again.
        update(
            &mut m,
            Msg::from(CoreMsg::CardClosed {
                card: "t-1:8".into(),
            }),
        );
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('l'));
        assert_eq!(m.pick, Some(Button::Land));
    }

    #[test]
    fn a_ready_task_with_nothing_to_land_offers_only_drop() {
        let mut m = model();
        let mut s = summary("t-1", TaskState::Ready, None, 0);
        s.final_commit = None;
        update(&mut m, Msg::Tasks(vec![s]));
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, Focus::Card("nothing:t-1".into()));
        key(&mut m, KeyCode::Char('l'));
        assert_eq!(m.pick, None);
        assert_eq!(key(&mut m, KeyCode::Char('d')), None, "a letter only picks");
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Drop { task: "t-1".into() }))
        );
    }

    #[test]
    fn the_diff_view_scrolls_to_its_last_line_and_esc_closes_it() {
        let mut m = with_cards(vec![land_card("t-1", &[], 100)]);
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('v'));
        key(&mut m, KeyCode::Enter);
        let page = m.overlay_rows();
        key(&mut m, KeyCode::End);
        let o = m.overlay.as_ref().unwrap();
        let len = o.lines.len();
        assert_eq!(o.lines.last().unwrap(), "+line 100");
        assert_eq!(o.top + page, len, "End shows the last line at the bottom");
        key(&mut m, KeyCode::Down);
        assert_eq!(m.overlay.as_ref().unwrap().top + page, len);
        key(&mut m, KeyCode::Home);
        assert_eq!(m.overlay.as_ref().unwrap().top, 0);
        // Keys in the view never reach the card below it.
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        key(&mut m, KeyCode::Esc);
        assert!(m.overlay.is_none());
        assert_eq!(m.focus, Focus::Card("t-1:9".into()));
    }

    fn mouse(m: &mut Model, kind: MouseEventKind, column: u16, row: u16) -> Option<Cmd> {
        update(
            m,
            Msg::Term(Event::Mouse(crossterm::event::MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })),
        )
    }

    fn click(m: &mut Model, row: u16) -> Option<Cmd> {
        mouse(m, MouseEventKind::Down(MouseButton::Left), 10, row)
    }

    #[test]
    fn a_click_on_a_card_focuses_it_and_answers_nothing() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        // 80×24: the land card's box sits above the input, status, rule and hint rows.
        assert_eq!(click(&mut m, 0), None);
        assert_eq!(m.focus, Focus::Input, "the header isn't a card");
        assert_eq!(click(&mut m, 12), None);
        assert_eq!(m.focus, Focus::Card("t-1:9".into()));
        assert_eq!(m.pick, None);
        assert_eq!(key(&mut m, KeyCode::Enter), None, "nothing is preselected");
    }

    fn ctrl_c_twice(m: &mut Model) -> Option<Cmd> {
        assert_eq!(ctrl(m, 'c'), None);
        ctrl(m, 'c')
    }

    #[test]
    fn with_a_task_running_ctrl_c_twice_asks_and_only_quit_or_stay_are_offered() {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![summary("t-1", TaskState::Running, None, 0)]),
        );
        assert_eq!(ctrl_c_twice(&mut m), None, "a dialog, not an exit");
        assert!(m.quit.is_some());
        assert_eq!(m.quit_buttons(), [QuitButton::Quit, QuitButton::Stay]);
        // Nothing is preselected, and a third Ctrl+C doesn't quit.
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(key(&mut m, KeyCode::Char('x')), None);
        assert_eq!(m.quit.as_ref().unwrap().pick, None, "no stop while running");
        key(&mut m, KeyCode::Char('s'));
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        assert!(m.quit.is_none(), "Stay closes the dialog");
        ctrl_c_twice(&mut m);
        assert_eq!(key(&mut m, KeyCode::Esc), None);
        assert!(m.quit.is_none(), "Esc stays");
        ctrl_c_twice(&mut m);
        key(&mut m, KeyCode::Right);
        assert_eq!(m.quit.as_ref().unwrap().pick, Some(QuitButton::Quit));
        assert_eq!(key(&mut m, KeyCode::Enter), Some(Cmd::Exit(Exit::Quit)));
    }

    #[test]
    fn with_only_cards_open_the_core_can_be_stopped_and_igris_quits_when_it_hangs_up() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        update(
            &mut m,
            Msg::Tasks(vec![summary("t-1", TaskState::Ready, None, 0)]),
        );
        assert_eq!(ctrl_c_twice(&mut m), None);
        key(&mut m, KeyCode::Char('x'));
        assert_eq!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::Shutdown { keep_tasks: false }))
        );
        assert!(m.stopping && m.quit.is_none());
        assert_eq!(
            update(
                &mut m,
                Msg::CoreGone("the core closed the connection".into())
            ),
            Some(Cmd::Exit(Exit::Quit))
        );
    }

    #[test]
    fn stopping_a_core_already_gone_just_quits() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        update(&mut m, Msg::CoreGone("reset".into()));
        ctrl_c_twice(&mut m);
        key(&mut m, KeyCode::Char('x'));
        assert_eq!(key(&mut m, KeyCode::Enter), Some(Cmd::Exit(Exit::Quit)));
    }

    #[test]
    fn a_stop_picked_before_a_task_started_is_not_taken() {
        let mut m = with_cards(vec![land_card("t-1", &[], 3)]);
        ctrl_c_twice(&mut m);
        key(&mut m, KeyCode::Char('x'));
        update(
            &mut m,
            Msg::Tasks(vec![summary("t-2", TaskState::Queued, None, 0)]),
        );
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        assert!(!m.stopping);
    }

    #[test]
    fn a_refusal_from_git_shows_line_by_line_cleaned() {
        let mut m = model();
        update(
            &mut m,
            Msg::from(CoreMsg::Error {
                id: Some(5),
                code: "merge_refused".into(),
                problem: Problem {
                    what: "git refused to land task t-1:\nerror: untracked files would be overwritten:\n\tout.txt\n".into(),
                    why: "w".into(),
                    fix: "Move or remove those files, then land again.".into(),
                },
            }),
        );
        let n = m.notice.clone().unwrap();
        assert!(!n.contains("\\u{a}") && !n.contains("\\u{9}"), "{n}");
        assert_eq!(
            n.lines().collect::<Vec<_>>(),
            [
                "git refused to land task t-1:",
                "error: untracked files would be overwritten:",
                "    out.txt",
                "Move or remove those files, then land again.",
            ]
        );
    }

    #[test]
    fn the_ready_line_says_nothing_to_land_without_a_commit() {
        let ready = |m: &mut Model, id: &str, seq| {
            update(
                m,
                Msg::from(CoreMsg::Event {
                    task: id.into(),
                    seq,
                    at: "t".into(),
                    event: igris_contracts::TaskEvent::State(TaskState::Ready),
                }),
            )
        };
        let line = |m: &Model, id: &str| m.logs[id].entries.last().unwrap().text.clone();
        let mut m = model();
        // No commit, the summary after the event.
        let mut none = summary("a-1", TaskState::Ready, None, 0);
        none.final_commit = None;
        ready(&mut m, "a-1", 3);
        update(&mut m, Msg::from(CoreMsg::Task(none)));
        assert_eq!(line(&m, "a-1"), "── ready · nothing to land ──");
        // A commit, the summary before the event.
        let b = |state| summary("b-1", state, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(b(TaskState::Ready))));
        ready(&mut m, "b-1", 5);
        assert_eq!(line(&m, "b-1"), "── ready to land ──");
        // A commit, but the event comes while the TUI still holds the running summary.
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary("c-1", TaskState::Running, None, 0))),
        );
        ready(&mut m, "c-1", 2);
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary("c-1", TaskState::Ready, None, 0))),
        );
        assert_eq!(line(&m, "c-1"), "── ready to land ──");
    }

    #[test]
    fn completed_reviews_do_not_advertise_a_pending_land() {
        for state in [TaskState::Landed, TaskState::Dropped] {
            for replay in [false, true] {
                let mut m = model();
                let mut summary = summary("t", TaskState::Ready, None, 0);
                summary.state = state;
                let closed = Msg::from(CoreMsg::Task(summary));
                let ready = Msg::from(CoreMsg::Event {
                    task: "t".into(),
                    seq: 1,
                    at: "t".into(),
                    event: igris_contracts::TaskEvent::State(TaskState::Ready),
                });
                let messages = if replay {
                    [closed, ready]
                } else {
                    [ready, closed]
                };
                for msg in messages {
                    update(&mut m, msg);
                }
                assert_eq!(m.logs["t"].entries[0].text, "── review prepared ──");
            }
        }
    }

    #[test]
    fn dropping_the_last_card_returns_focus_to_the_input() {
        let mut m = model();
        let mut s = summary("t-1", TaskState::Ready, None, 0);
        s.final_commit = None;
        update(&mut m, Msg::Tasks(vec![s.clone()]));
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('d'));
        key(&mut m, KeyCode::Enter);
        // IGris's own card has no CardClosed: it goes when the task does.
        s.state = TaskState::Dropped;
        update(&mut m, Msg::from(CoreMsg::Task(s)));
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(m.pick, None);
    }

    #[test]
    fn a_task_that_cant_stop_neither_offers_nor_sends_stop() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary(
                "fix-login-9f3c",
                TaskState::Stopped,
                None,
                0,
            ))),
        );
        assert!(!m.can_stop());
        assert_eq!(esc(&mut m), None);
        assert_eq!(esc(&mut m), None, "Esc twice sends no Stop");
        assert_eq!(m.hint, None, "no \"press Esc again\"");
        let landed = summary("fix-login-9f3c", TaskState::Landed, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(landed)));
        show(&mut m, Some("fix-login-9f3c".into()));
        assert_eq!(m.input.placeholder_text(), "This task isn't running.");
        typed(&mut m, "still there?");
        assert_eq!(
            press(&mut m, KeyCode::Enter, KeyModifiers::NONE),
            None,
            "no Message"
        );
        let mut m = on_task_tab();
        assert!(m.can_stop(), "a running task can stop");
        esc(&mut m);
        assert!(esc(&mut m).is_some());
    }

    #[test]
    fn a_task_that_ended_early_takes_a_message_that_continues_it() {
        let id = "fix-login-9f3c";
        for state in [
            TaskState::Stopped,
            TaskState::Failed,
            TaskState::Interrupted,
        ] {
            let mut m = on_task_tab();
            let mut ended = summary(id, state, None, 0);
            update(&mut m, Msg::from(CoreMsg::Task(ended.clone())));
            assert_eq!(m.input.placeholder_text(), "Reply to continue this task…");
            typed(&mut m, "try again");
            assert_eq!(
                press(&mut m, KeyCode::Enter, KeyModifiers::NONE),
                Some(Cmd::Send(ClientMsg::Message {
                    task: id.into(),
                    text: "try again".into(),
                }))
            );
            ended.parent = Some("parent".into());
            update(&mut m, Msg::from(CoreMsg::Task(ended)));
            assert!(!m.can_message(), "a child's work is its parent's");
        }
    }

    #[test]
    fn a_ready_task_takes_a_reply_and_its_land_card_waits_for_the_answer() {
        let id = "fix-login-9f3c";
        let state = |m: &mut Model, s| {
            update(m, Msg::from(CoreMsg::Task(summary(id, s, None, 0))));
        };
        let mut m = on_task_tab();
        state(&mut m, TaskState::Ready);
        update(&mut m, Msg::from(CoreMsg::Card(land_card(id, &[], 3))));
        assert_eq!(crate::cards::visible(&m).len(), 1);
        assert_eq!(m.input.placeholder_text(), "Reply to continue this task…");
        typed(&mut m, "also rename it");
        assert_eq!(
            press(&mut m, KeyCode::Enter, KeyModifiers::NONE),
            Some(Cmd::Send(ClientMsg::Message {
                task: id.into(),
                text: "also rename it".into(),
            }))
        );
        for working in [TaskState::Queued, TaskState::Running] {
            state(&mut m, working);
            assert!(crate::cards::visible(&m).is_empty(), "{working:?}");
        }
        state(&mut m, TaskState::Ready);
        assert_eq!(crate::cards::visible(&m).len(), 1);
    }

    #[test]
    fn leaving_a_tab_clears_its_notice() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::from(CoreMsg::Error {
                id: Some(3),
                code: "busy".into(),
                problem: Problem {
                    what: "Task fix-login-9f3c is still preparing.".into(),
                    why: "x".into(),
                    fix: "Try again in a moment.".into(),
                },
            }),
        );
        assert!(m.notice.is_some());
        press(&mut m, KeyCode::Char('1'), KeyModifiers::ALT);
        assert_eq!(m.notice, None);
        // A broken link stays said wherever you go.
        update(&mut m, Msg::CoreGone("eof".into()));
        press(&mut m, KeyCode::Char('2'), KeyModifiers::ALT);
        assert!(m.notice.is_some());
    }

    fn home_with(ids: &[&str]) -> Model {
        let mut m = model();
        let tasks = ids
            .iter()
            .map(|id| summary(id, TaskState::Running, None, 0));
        update(&mut m, Msg::Tasks(tasks.collect()));
        m
    }

    fn subscribe_to(id: &str) -> Option<Cmd> {
        Some(Cmd::Send(ClientMsg::Subscribe {
            task: Some(id.into()),
            since_seq: 0,
        }))
    }

    fn note(m: &mut Model, id: &str, seq: u64) -> Option<Cmd> {
        update(
            m,
            Msg::from(CoreMsg::Event {
                task: id.into(),
                seq,
                at: "t".into(),
                event: igris_contracts::TaskEvent::Note(format!("line {seq}")),
            }),
        )
    }

    #[test]
    fn tab_moves_to_the_task_list_and_arrows_select_loading_each_log_once() {
        let mut m = home_with(&["a-1", "b-2", "c-3"]);
        assert_eq!(key(&mut m, KeyCode::Tab), subscribe_to("a-1"));
        assert_eq!(m.focus, Focus::Tasks);
        assert_eq!(key(&mut m, KeyCode::Up), None, "stays on the first");
        assert_eq!(key(&mut m, KeyCode::Down), subscribe_to("b-2"));
        assert_eq!(key(&mut m, KeyCode::End), subscribe_to("c-3"));
        assert_eq!(key(&mut m, KeyCode::Down), None, "stays on the last");
        assert_eq!(m.selected.as_deref(), Some("c-3"));
        assert_eq!(key(&mut m, KeyCode::Home), None, "already loaded");
        assert_eq!(m.selected.as_deref(), Some("a-1"));
        key(&mut m, KeyCode::Tab);
        assert_eq!(m.focus, Focus::Input);
        assert!(m.input.is_empty(), "list keys type nothing");
    }

    #[test]
    fn the_list_starts_on_the_task_that_needs_you() {
        let mut m = home_with(&["a-1", "b-2"]);
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary("b-2", TaskState::NeedsYou, None, 0))),
        );
        key(&mut m, KeyCode::Tab);
        assert_eq!(m.selected.as_deref(), Some("b-2"));
        // Once chosen, news about other tasks doesn't move the selection.
        for (id, state) in [("a-1", TaskState::NeedsYou), ("b-2", TaskState::Running)] {
            update(
                &mut m,
                Msg::from(CoreMsg::Task(summary(id, state, None, 0))),
            );
        }
        assert_eq!(m.selected_task().unwrap().s.id, "b-2");
    }

    #[test]
    fn enter_opens_the_selected_task_and_tab_returns_to_it_in_the_list() {
        let mut m = home_with(&["a-1", "b-2"]);
        // A landed task has no tab, but its log still opens from the list.
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary("b-2", TaskState::Landed, None, 0))),
        );
        key(&mut m, KeyCode::Tab);
        key(&mut m, KeyCode::Down);
        assert_eq!(key(&mut m, KeyCode::Enter), None, "its log is loaded");
        assert_eq!(m.active.as_deref(), Some("b-2"));
        assert_eq!(m.focus, Focus::Input);
        key(&mut m, KeyCode::Tab);
        assert_eq!(m.active, None);
        assert_eq!(m.focus, Focus::Tasks);
        assert_eq!(m.selected.as_deref(), Some("b-2"));
    }

    #[test]
    fn typing_or_pasting_in_the_list_starts_a_new_task_text() {
        let mut m = home_with(&["a-1"]);
        key(&mut m, KeyCode::Tab);
        typed(&mut m, "add csv");
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(text(&m), "add csv", "the first letter isn't lost");
        assert!(matches!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::StartTask { .. }))
        ));
        key(&mut m, KeyCode::Tab);
        update(&mut m, Msg::Term(Event::Paste("fix".into())));
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(text(&m), "fix");
    }

    #[test]
    fn the_list_never_stops_a_task_and_keeps_the_global_shortcuts() {
        let mut m = home_with(&["a-1"]);
        key(&mut m, KeyCode::Tab);
        assert_eq!(key(&mut m, KeyCode::Esc), None);
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(key(&mut m, KeyCode::Esc), None, "Esc twice stops nothing");
        key(&mut m, KeyCode::Tab);
        press(&mut m, KeyCode::BackTab, KeyModifiers::SHIFT);
        assert_eq!(m.mode, Mode::Plan);
        press(&mut m, KeyCode::Right, KeyModifiers::CONTROL);
        assert_eq!(m.active.as_deref(), Some("a-1"));
        key(&mut m, KeyCode::Tab);
        update(&mut m, Msg::from(CoreMsg::Card(perm_card("a-1", 1))));
        assert_eq!(m.focus, Focus::Tasks, "a new card takes no focus");
        ctrl(&mut m, 'n');
        assert_eq!(m.focus, Focus::Card("a-1:1".into()));
        assert_eq!(m.pick, None);
        key(&mut m, KeyCode::Esc);
        key(&mut m, KeyCode::Tab);
        assert_eq!(ctrl_c_twice(&mut m), None);
        assert!(m.quit.is_some());
    }

    #[test]
    fn page_keys_scroll_the_selected_log_only_where_it_is_shown() {
        for (size, scrolls) in [((120, 40), true), ((80, 24), false)] {
            let mut m = home_with(&["a-1"]);
            update(&mut m, Msg::Term(Event::Resize(size.0, size.1)));
            key(&mut m, KeyCode::Tab);
            for i in 1..=90 {
                note(&mut m, "a-1", i);
            }
            key(&mut m, KeyCode::PageUp);
            assert_eq!(m.logs["a-1"].top.is_some(), scrolls, "{size:?}");
            assert_eq!(m.focus, Focus::Tasks);
        }
    }

    // On Home the list's rows start at row 3, below the header, its rule and the title.
    #[test]
    fn a_click_on_a_task_row_selects_it_and_enter_opens_it() {
        let mut m = home_with(&["a-1", "b-2"]);
        for row in [2, 5] {
            assert_eq!(click(&mut m, row), None, "row {row} holds no task");
            assert_eq!(m.focus, Focus::Input);
        }
        assert_eq!(click(&mut m, 4), subscribe_to("b-2"));
        assert_eq!(m.focus, Focus::Tasks);
        assert_eq!(m.selected.as_deref(), Some("b-2"));
        assert_eq!(m.active, None, "a click selects, it doesn't open");
        key(&mut m, KeyCode::Up);
        assert_eq!(m.selected.as_deref(), Some("a-1"), "arrows go on from it");
        click(&mut m, 4);
        key(&mut m, KeyCode::Enter);
        assert_eq!(m.active.as_deref(), Some("b-2"));
        click(&mut m, 3);
        assert_eq!(m.active.as_deref(), Some("b-2"), "a task's tab has no list");
    }

    #[test]
    fn clicks_in_a_scrolled_list_take_the_row_under_the_pointer_and_dont_move_it() {
        let ids: Vec<String> = (1..=50).map(|i| format!("t-{i:02}")).collect();
        let mut m = home_with(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        key(&mut m, KeyCode::Tab);
        key(&mut m, KeyCode::End);
        // 80×24 shows 17 tasks: 34 to 50.
        for (row, id) in [(3, "t-34"), (4, "t-35"), (19, "t-50"), (3, "t-34")] {
            click(&mut m, row);
            assert_eq!(m.selected.as_deref(), Some(id), "row {row}");
        }
    }

    /// Beside the pane a task has two rows: a click on either, or the wheel, takes that task.
    #[test]
    fn clicks_and_the_wheel_in_the_two_row_list_take_the_task_under_the_pointer() {
        let ids: Vec<String> = (1..=50).map(|i| format!("t-{i:02}")).collect();
        let mut m = home_with(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        update(&mut m, Msg::Term(Event::Resize(110, 24)));
        for (row, id) in [(3, "t-01"), (4, "t-01"), (5, "t-02"), (6, "t-02")] {
            click(&mut m, row);
            assert_eq!(m.selected.as_deref(), Some(id), "row {row}");
        }
        key(&mut m, KeyCode::End);
        // 110×24 has 17 rows: 8 tasks, 43 to 50, and an empty row.
        for (row, id) in [(3, "t-43"), (4, "t-43"), (17, "t-50"), (18, "t-50")] {
            click(&mut m, row);
            assert_eq!(m.selected.as_deref(), Some(id), "row {row}");
        }
        assert_eq!(click(&mut m, 19), None, "the empty row holds no task");
        assert_eq!(m.selected.as_deref(), Some("t-50"));
        mouse(&mut m, MouseEventKind::ScrollUp, 10, 4);
        assert_eq!(m.selected.as_deref(), Some("t-49"));
        // At the top, the last row shows the first half of a ninth task.
        key(&mut m, KeyCode::Home);
        click(&mut m, 19);
        assert_eq!(m.selected.as_deref(), Some("t-09"));
        assert_eq!(m.list_top, 1, "and now all of it");
    }

    #[test]
    fn a_click_on_a_task_row_drops_a_cards_pick_and_answers_nothing() {
        let mut m = home_with(&["a-1", "b-2"]);
        update(&mut m, Msg::from(CoreMsg::Card(perm_card("a-1", 1))));
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('a'));
        assert_eq!(click(&mut m, 4), subscribe_to("b-2"));
        assert_eq!(m.focus, Focus::Tasks);
        assert_eq!(m.pick, None);
        assert_eq!(key(&mut m, KeyCode::Enter), None, "opens b-2, no answer");
        assert_eq!(m.active.as_deref(), Some("b-2"));
        assert_eq!(m.cards.len(), 1, "the card stays open");
    }

    #[test]
    fn the_wheel_over_the_list_moves_the_selection_and_typing_or_pasting_still_works() {
        let mut m = home_with(&["a-1", "b-2"]);
        assert_eq!(
            mouse(&mut m, MouseEventKind::ScrollDown, 10, 3),
            subscribe_to("b-2")
        );
        assert_eq!(m.focus, Focus::Tasks);
        mouse(&mut m, MouseEventKind::ScrollDown, 10, 3);
        assert_eq!(m.selected.as_deref(), Some("b-2"), "stays on the last");
        mouse(&mut m, MouseEventKind::ScrollUp, 10, 3);
        mouse(&mut m, MouseEventKind::ScrollUp, 10, 3);
        assert_eq!(m.selected.as_deref(), Some("a-1"), "stays on the first");
        typed(&mut m, "x");
        mouse(&mut m, MouseEventKind::ScrollDown, 10, 3);
        update(&mut m, Msg::Term(Event::Paste("y".into())));
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(text(&m), "xy");
        // Row 20 is the input.
        mouse(&mut m, MouseEventKind::ScrollUp, 10, 20);
        assert_eq!(m.focus, Focus::Input);
        assert_eq!(m.selected.as_deref(), Some("b-2"));
    }

    #[test]
    fn beside_the_list_the_wheel_scrolls_the_log_and_a_click_selects_nothing() {
        let mut m = home_with(&["a-1", "b-2"]);
        update(&mut m, Msg::Term(Event::Resize(120, 40)));
        key(&mut m, KeyCode::Tab);
        for i in 1..=90 {
            note(&mut m, "a-1", i);
        }
        mouse(&mut m, MouseEventKind::ScrollUp, 80, 4);
        assert!(m.logs["a-1"].top.is_some());
        mouse(&mut m, MouseEventKind::Down(MouseButton::Left), 80, 4);
        assert_eq!(m.selected.as_deref(), Some("a-1"));
        mouse(&mut m, MouseEventKind::ScrollDown, 10, 4);
        assert_eq!(m.selected.as_deref(), Some("b-2"));
    }

    #[test]
    fn the_wheel_never_takes_focus_from_a_card_or_reaches_the_list_under_a_dialog() {
        let mut m = home_with(&["a-1", "b-2"]);
        update(&mut m, Msg::from(CoreMsg::Card(long_card("a-1"))));
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('d'));
        // Focused, a long card leaves the list its title and one row.
        assert_eq!(mouse(&mut m, MouseEventKind::ScrollDown, 10, 3), None);
        assert_eq!(m.focus, Focus::Card("a-1:1".into()));
        assert_eq!(m.pick, Some(Button::Deny));
        assert_eq!(m.card_top, 3, "it scrolls the card being read");

        let mut m = home_with(&["a-1", "b-2"]);
        ctrl_c_twice(&mut m);
        assert_eq!(click(&mut m, 4), None);
        assert_eq!(mouse(&mut m, MouseEventKind::ScrollDown, 10, 3), None);
        assert_eq!(m.selected, None);
        assert!(m.quit.is_some());
    }

    pub fn long_card(task: &str) -> Card {
        let mut c = perm_card(task, 1);
        if let CardKind::Permission(r) = &mut c.kind {
            r.command = Some(format!("echo {}THE-END\x1b[2J", "x ".repeat(1490)));
        }
        c
    }

    #[test]
    fn scrolling_a_long_card_picks_nothing_and_a_new_focus_starts_at_the_top() {
        let mut m = with_cards(vec![long_card("t-1"), perm_card("t-1", 2)]);
        ctrl(&mut m, 'n');
        for k in [KeyCode::PageDown, KeyCode::End] {
            let before = m.card_top;
            assert_eq!(key(&mut m, k), None);
            assert!(m.card_top > before, "{k:?}");
        }
        let last = m.card_top;
        key(&mut m, KeyCode::PageDown);
        assert_eq!(m.card_top, last, "stops at the end");
        assert_eq!(m.pick, None);
        assert_eq!(key(&mut m, KeyCode::Enter), None, "nothing is preselected");
        key(&mut m, KeyCode::Home);
        assert_eq!(m.card_top, 0);
        key(&mut m, KeyCode::End);
        key(&mut m, KeyCode::Down);
        assert_eq!(m.focus, Focus::Card("t-1:2".into()));
        assert_eq!(m.card_top, 0);
        // A card that fits has nothing to scroll.
        key(&mut m, KeyCode::End);
        assert_eq!(m.card_top, 0);
    }

    #[test]
    fn tab_on_a_card_opens_its_live_log_and_answers_nothing() {
        let mut m = with_cards(vec![perm_card("t-1", 1)]);
        ctrl(&mut m, 'n');
        key(&mut m, KeyCode::Char('a'));
        assert_eq!(key(&mut m, KeyCode::Tab), subscribe_to("t-1"));
        assert_eq!(m.active, None, "the tab doesn't change");
        for i in 1..=60 {
            note(&mut m, "t-1", i);
        }
        let page = m.overlay_rows();
        let o = m.overlay.as_ref().expect("the log");
        assert_eq!(o.lines.last().unwrap().trim(), "line 60");
        assert_eq!(o.top + page, o.lines.len(), "it follows the end");
        key(&mut m, KeyCode::Home);
        note(&mut m, "t-1", 61);
        assert_eq!(m.overlay.as_ref().unwrap().top, 0, "scrolled up, it stays");
        assert_eq!(key(&mut m, KeyCode::Enter), None, "no answer from the log");
        key(&mut m, KeyCode::Esc);
        assert!(m.overlay.is_none());
        assert_eq!(m.focus, Focus::Card("t-1:1".into()));
        assert_eq!(m.cards.len(), 1);
    }

    /// The picker's list for a Linux machine with these srt and Claude Code versions.
    pub fn offers(srt: &str, claude: &str) -> Vec<Offer> {
        igris_core::offers(&igris_core::Machine {
            os: igris_core::Os::Linux,
            srt: Ok(srt.into()),
            claude: Ok(claude.into()),
        })
    }

    /// A model told this machine runs the tested combination, or a Claude Code it hasn't.
    pub fn with_offers(claude: &str) -> Model {
        let mut m = model();
        update(&mut m, Msg::Offers(offers(igris_core::TESTED.srt, claude)));
        m
    }

    fn slash_model(m: &mut Model) -> Option<Cmd> {
        typed(m, "/model");
        key(m, KeyCode::Enter)
    }

    fn start(m: &mut Model) -> AgentKind {
        typed(m, "add csv");
        match key(m, KeyCode::Enter) {
            Some(Cmd::Send(ClientMsg::StartTask { agent, .. })) => agent,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn claude_is_the_default_once_offered_else_the_fake() {
        let mut m = model();
        assert_eq!(m.agent, AgentKind::Fake, "nothing checked yet");
        assert_eq!(with_offers("2.1.355").agent, AgentKind::Claude);
        assert_eq!(with_offers("2.1.400").agent, AgentKind::Claude);
        assert_eq!(with_offers("2.1.300").agent, AgentKind::Fake);
        assert_eq!(start(&mut m), AgentKind::Fake);
    }

    #[test]
    fn slash_model_opens_the_picker_and_esc_closes_it_unchanged() {
        let mut m = with_offers("2.1.355");
        assert_eq!(slash_model(&mut m), None, "/model is never sent");
        assert!(m.input.is_empty());
        let p = m.picker.as_ref().expect("the picker is open");
        assert_eq!(
            m.offers[p.at].agent,
            AgentKind::Claude,
            "starts on the agent in use"
        );
        key(&mut m, KeyCode::Down);
        key(&mut m, KeyCode::Esc);
        assert!(m.picker.is_none());
        assert_eq!(m.agent, AgentKind::Claude);
        assert_eq!(start(&mut m), AgentKind::Claude);
    }

    #[test]
    fn enter_picks_the_highlighted_agent_for_new_tasks() {
        let mut m = with_offers("2.1.355");
        slash_model(&mut m);
        key(&mut m, KeyCode::Down);
        assert_eq!(key(&mut m, KeyCode::Enter), None);
        assert!(m.picker.is_none());
        assert_eq!(m.agent, AgentKind::Fake);
        assert_eq!(start(&mut m), AgentKind::Fake);
        slash_model(&mut m);
        key(&mut m, KeyCode::Up);
        key(&mut m, KeyCode::Enter);
        assert_eq!(start(&mut m), AgentKind::Claude);
    }

    #[test]
    fn a_read_only_mode_becomes_build_only_when_the_user_picks_claude() {
        // The offers arrive in the background, maybe while the user types a Plan prompt.
        let mut m = model();
        press(&mut m, KeyCode::BackTab, KeyModifiers::SHIFT);
        update(&mut m, Msg::Offers(offers("0.0.83", "2.1.355")));
        assert_eq!((m.agent.clone(), m.mode), (AgentKind::Fake, Mode::Plan));

        slash_model(&mut m);
        key(&mut m, KeyCode::Up);
        key(&mut m, KeyCode::Enter);
        press(&mut m, KeyCode::BackTab, KeyModifiers::SHIFT);
        typed(&mut m, "inspect this repo");
        assert!(matches!(
            key(&mut m, KeyCode::Enter),
            Some(Cmd::Send(ClientMsg::StartTask {
                agent: AgentKind::Claude,
                mode: Mode::Build,
                ..
            }))
        ));
    }

    #[test]
    fn an_agent_not_offered_cant_be_picked() {
        for mut m in [with_offers("2.1.300"), {
            let mut m = model();
            update(&mut m, Msg::Offers(offers("0.0.84", "2.1.355")));
            m
        }] {
            assert!(m.offers[0].why_not.is_some(), "{:?}", m.offers);
            slash_model(&mut m);
            for k in [KeyCode::Up, KeyCode::Down, KeyCode::Down, KeyCode::Up] {
                key(&mut m, k);
                let at = m.picker.as_ref().unwrap().at;
                assert_eq!(m.offers[at].agent, AgentKind::Fake, "after {k:?}");
            }
            key(&mut m, KeyCode::Enter);
            assert_eq!(start(&mut m), AgentKind::Fake);
        }
    }

    #[test]
    fn slash_model_in_a_task_tab_opens_the_picker_and_messages_nothing() {
        let mut m = on_task_tab();
        update(
            &mut m,
            Msg::Offers(offers(igris_core::TESTED.srt, "2.1.355")),
        );
        assert_eq!(slash_model(&mut m), None);
        assert!(m.picker.is_some());
        assert!(m.logs["fix-login-9f3c"].entries.is_empty());
    }

    #[test]
    fn keys_in_the_picker_never_reach_the_input() {
        let mut m = with_offers("2.1.355");
        slash_model(&mut m);
        key(&mut m, KeyCode::Char('q'));
        assert!(m.input.is_empty());
        assert!(m.picker.is_some());
    }
}
