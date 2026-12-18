//! The Elm loop's pure parts: the model, its messages, `update` (no I/O; returns commands) and
//! `view` (draws the model and nothing else).

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

/// The smallest window the screens are laid out for.
pub const MIN: (u16, u16) = (80, 24);

pub enum Msg {
    Term(Event),
    /// SIGTERM, SIGHUP or SIGINT, by number.
    Signal(u8),
    /// Reading the terminal failed; nothing more can arrive.
    InputLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Quit,
    Signal(u8),
    InputLost,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Cmd {
    Exit(Exit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hint {
    QuitAgain,
    NoSuspend,
}

#[derive(Debug)]
pub struct Model {
    pub version: &'static str,
    pub input: String,
    pub hint: Option<Hint>,
}

impl Model {
    pub fn new(version: &'static str) -> Model {
        Model {
            version,
            input: String::new(),
            hint: None,
        }
    }
}

pub fn update(m: &mut Model, msg: Msg) -> Option<Cmd> {
    match msg {
        Msg::Signal(n) => Some(Cmd::Exit(Exit::Signal(n))),
        Msg::InputLost => Some(Cmd::Exit(Exit::InputLost)),
        Msg::Term(Event::Key(k)) if k.kind == KeyEventKind::Press => key(m, k),
        Msg::Term(Event::Paste(s)) => {
            // Pasted text is typed text, never keys; control characters don't reach the screen.
            m.input.extend(s.chars().filter(|c| !c.is_control()));
            m.hint = None;
            None
        }
        Msg::Term(_) => None,
    }
}

fn key(m: &mut Model, k: KeyEvent) -> Option<Cmd> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let prev = m.hint.take();
    match k.code {
        KeyCode::Char('c') if ctrl => {
            if !m.input.is_empty() {
                m.input.clear();
            } else if prev == Some(Hint::QuitAgain) {
                return Some(Cmd::Exit(Exit::Quit));
            } else {
                m.hint = Some(Hint::QuitAgain);
            }
        }
        // Raw mode turns off the terminal's own suspend, so Ctrl+Z arrives here as a key.
        KeyCode::Char('z') if ctrl => m.hint = Some(Hint::NoSuspend),
        KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => m.input.push(c),
        KeyCode::Backspace => drop(m.input.pop()),
        _ => {}
    }
    None
}

pub fn view(m: &Model, f: &mut Frame) {
    let area = f.area();
    if area.width < MIN.0 || area.height < MIN.1 {
        let text = format!(
            "IGris needs a window of at least {}×{}.\nThis one is {}×{}.",
            MIN.0, MIN.1, area.width, area.height
        );
        let [mid] = Layout::vertical([Constraint::Length(2)])
            .flex(ratatui::layout::Flex::Center)
            .areas(area);
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center), mid);
        return;
    }
    let [head, rule1, _body, input, rule2, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let rule = "─".repeat(area.width as usize);
    f.render_widget(Line::from(format!(" IGris {}", m.version)), head);
    f.render_widget(Line::from("Home ").alignment(Alignment::Right), head);
    f.render_widget(Line::from(rule.as_str()), rule1);
    f.render_widget(Line::from(format!(" ▎ {}", m.input)), input);
    f.render_widget(Line::from(rule.as_str()), rule2);
    let hint = match m.hint {
        None => " ctrl+c twice to quit",
        Some(Hint::QuitAgain) => " Press Ctrl+C again to quit.",
        Some(Hint::NoSuspend) => " Ctrl+Z does nothing yet; suspend comes in a later version.",
    };
    f.render_widget(Line::from(hint), hints);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn press(m: &mut Model, code: KeyCode, mods: KeyModifiers) -> Option<Cmd> {
        update(m, Msg::Term(Event::Key(KeyEvent::new(code, mods))))
    }

    fn ctrl(m: &mut Model, c: char) -> Option<Cmd> {
        press(m, KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn typed(m: &mut Model, s: &str) {
        for c in s.chars() {
            assert_eq!(press(m, KeyCode::Char(c), KeyModifiers::NONE), None);
        }
    }

    #[test]
    fn ctrl_c_clears_text_then_quits_only_on_a_second_press_on_an_empty_input() {
        let mut m = Model::new("test");
        typed(&mut m, "fix it");
        assert_eq!(m.input, "fix it");
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(m.input, "");
        assert_eq!(m.hint, None);
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(m.hint, Some(Hint::QuitAgain));
        assert_eq!(ctrl(&mut m, 'c'), Some(Cmd::Exit(Exit::Quit)));
    }

    #[test]
    fn another_key_between_the_two_ctrl_c_cancels_the_quit() {
        let mut m = Model::new("test");
        ctrl(&mut m, 'c');
        press(&mut m, KeyCode::Left, KeyModifiers::NONE);
        assert_eq!(m.hint, None);
        assert_eq!(ctrl(&mut m, 'c'), None);
        assert_eq!(m.hint, Some(Hint::QuitAgain));
    }

    #[test]
    fn ctrl_z_changes_nothing_but_the_hint() {
        let mut m = Model::new("test");
        typed(&mut m, "abc");
        assert_eq!(ctrl(&mut m, 'z'), None);
        assert_eq!(m.input, "abc");
        assert_eq!(m.hint, Some(Hint::NoSuspend));
    }

    #[test]
    fn a_paste_is_text_without_control_characters() {
        let mut m = Model::new("test");
        update(&mut m, Msg::Term(Event::Paste("a\x1b[31mb\nc".into())));
        assert_eq!(m.input, "a[31mbc");
    }

    #[test]
    fn signals_and_a_lost_terminal_exit() {
        let mut m = Model::new("test");
        assert_eq!(
            update(&mut m, Msg::Signal(15)),
            Some(Cmd::Exit(Exit::Signal(15)))
        );
        assert_eq!(
            update(&mut m, Msg::InputLost),
            Some(Cmd::Exit(Exit::InputLost))
        );
    }

    fn screen(m: &Model, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| view(m, f)).unwrap();
        t.backend().to_string()
    }

    #[test]
    fn first_screen_80x24() {
        insta::assert_snapshot!(screen(&Model::new("0.x"), 80, 24));
    }

    #[test]
    fn first_screen_120x40() {
        let mut m = Model::new("0.x");
        typed(&mut m, "add a CSV export");
        ctrl(&mut m, 'z');
        insta::assert_snapshot!(screen(&m, 120, 40));
    }

    #[test]
    fn below_80x24_shows_the_size_message() {
        for (w, h) in [(79, 24), (80, 23), (72, 20)] {
            let s = screen(&Model::new("0.x"), w, h);
            assert!(
                s.contains(&format!("This one is {w}×{h}.")),
                "{w}×{h}:\n{s}"
            );
            assert!(!s.contains("IGris 0.x"), "{w}×{h}");
        }
    }
}
