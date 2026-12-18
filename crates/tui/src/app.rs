//! The Elm loop's pure parts: the model, its messages and `update`, which does no I/O and
//! returns commands for the loop to run. `view` lives in `view.rs`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use igris_contracts::{AgentKind, ClientMsg, CoreMsg, Mode, TaskId, TaskState, TaskSummary};
use igris_core::text::clean;
use ratatui::style::Style;
use ratatui_textarea::TextArea;

use crate::log::Log;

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
    pub hint: Option<Hint>,
    /// The last problem, cleaned, shown above the input.
    pub notice: Option<String>,
    pub tasks: Vec<Task>,
    /// Open task tabs, after Home.
    pub tabs: Vec<TaskId>,
    /// The tab shown; `None` is Home.
    pub active: Option<TaskId>,
    /// Each task's log, from its events.
    pub logs: HashMap<TaskId, Log>,
    /// The terminal's size, for paging the log.
    pub size: (u16, u16),
    pub now: Instant,
}

/// shortcut: the fake agent is the only one until real adapters arrive (M4); then the model
/// chip picks one.
pub fn agent() -> AgentKind {
    AgentKind::Fake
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
            hint: None,
            notice: None,
            tasks: Vec::new(),
            tabs: Vec::new(),
            active: None,
            logs: HashMap::new(),
            size: (80, 24),
            now,
        }
    }

    fn placeholder(&self) -> &'static str {
        if self.active.is_some() {
            "Message this task…"
        } else {
            HOME_PLACEHOLDER
        }
    }

    /// Rows of log a page key moves: the screen less its chrome.
    fn page(&self) -> usize {
        usize::from(self.size.1.saturating_sub(10)).max(1)
    }

    pub fn needs_you(&self) -> usize {
        self.tasks.iter().filter(|t| t.s.needs_you).count()
    }
}

const HOME_PLACEHOLDER: &str = "Describe a task…";

/// Landed and dropped tasks close their tab; they stay in the Home list.
fn closes_tab(s: TaskState) -> bool {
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
    match msg {
        Msg::Signal(n) => return Some(Cmd::Exit(Exit::Signal(n))),
        Msg::InputLost => return Some(Cmd::Exit(Exit::InputLost)),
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
        }
        Msg::Term(Event::Resize(w, h)) => m.size = (w, h),
        Msg::Term(Event::Mouse(e)) => match e.kind {
            MouseEventKind::ScrollUp => scroll(m, -3),
            MouseEventKind::ScrollDown => scroll(m, 3),
            _ => {}
        },
        Msg::Term(_) => {}
        Msg::Tick(now) => m.now = now,
        Msg::Tasks(list) => {
            m.tabs = list
                .iter()
                .filter(|s| !finished(s.state))
                .map(|s| s.id.clone())
                .collect();
            m.tasks = list.into_iter().map(|s| Task { s, seen: m.now }).collect();
        }
        Msg::Core(c) => match *c {
            CoreMsg::Task(s) => task(m, s),
            CoreMsg::Event {
                task, seq, event, ..
            } => m.logs.entry(task).or_default().event(seq, &event),
            CoreMsg::Error { problem, .. } => {
                m.notice = Some(clean(&format!("{} {}", problem.what, problem.fix)));
            }
            // Cards and the log arrive in their own screens; letters keep going to the input.
            _ => {}
        },
        Msg::CoreGone(why) => {
            m.notice = Some(clean(&format!(
                "The connection to the IGris core broke ({why}). Quit and run `igris` again."
            )));
        }
    }
    None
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
    let prev = m.hint.take();
    match k.code {
        KeyCode::Char('c') if ctrl => {
            if !m.input.is_empty() {
                m.input = new_input(m.placeholder());
            } else if prev == Some(Hint::QuitAgain) {
                return Some(Cmd::Exit(Exit::Quit));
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
            if let Some(task) = m.active.clone() {
                if prev == Some(Hint::StopAgain) {
                    return Some(Cmd::Send(ClientMsg::Stop { task }));
                }
                m.hint = Some(Hint::StopAgain);
            }
        }
        KeyCode::PageUp => scroll(m, -(m.page() as isize)),
        KeyCode::PageDown => scroll(m, m.page() as isize),
        KeyCode::End if ctrl => {
            if let Some(l) = m.active.as_ref().and_then(|t| m.logs.get_mut(t)) {
                l.top = None;
            }
        }
        KeyCode::BackTab => {
            m.mode = match m.mode {
                Mode::Build => Mode::Plan,
                Mode::Plan => Mode::Ask,
                Mode::Ask => Mode::Review,
                Mode::Review => Mode::Build,
            }
        }
        // Tab and Shift+Tab belong to the mode; Tab alone does nothing.
        KeyCode::Tab => {}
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

/// Shows a tab. A task's first showing asks the core for its events since the last one seen.
fn show(m: &mut Model, tab: Option<TaskId>) -> Option<Cmd> {
    m.active = tab;
    m.input.set_placeholder_text(m.placeholder());
    let task = m.active.clone()?;
    let log = m.logs.entry(task.clone()).or_default();
    if log.subscribed {
        return None;
    }
    log.subscribed = true;
    Some(Cmd::Send(ClientMsg::Subscribe {
        task: Some(task),
        since_seq: log.last_seq,
    }))
}

fn scroll(m: &mut Model, by: isize) {
    let page = m.page();
    if let Some(l) = m.active.as_ref().and_then(|t| m.logs.get_mut(t)) {
        l.scroll(by, page);
    }
}

/// Enter: on Home the text becomes a task in the folder `igris` was opened in; in a task tab
/// it is a message to that task's agent.
fn send(m: &mut Model) -> Option<Cmd> {
    let text = m.input.lines().join("\n");
    if text.trim().is_empty() {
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
        agent: agent(),
        model: None,
    }))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use igris_contracts::{Card, CardKind, Problem};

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
            repo: PathBuf::from("/home/me/code/app"),
            mode: Mode::Build,
            agent: AgentKind::Fake,
            state,
            overall: None,
            cost_usd: cost,
            cost_estimate: false,
            elapsed_ms: ms,
            needs_you: state == TaskState::NeedsYou,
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
        assert_eq!(ctrl(&mut m, 'c'), Some(Cmd::Exit(Exit::Quit)));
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
}
