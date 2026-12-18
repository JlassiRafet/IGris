//! `view` draws the model and nothing else.

use igris_contracts::{AgentKind, Mode, Overall, TaskState};
use igris_core::text::clean;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};

use unicode_width::UnicodeWidthChar;

use crate::app::{Hint, Model, Task, agent};
use crate::log::{Log, Who};
use crate::wordmark;

/// The smallest window the screens are laid out for.
pub const MIN: (u16, u16) = (80, 24);
/// The empty Home shows the large wordmark from this many rows (T§13).
const LARGE_LOGO_ROWS: u16 = 30;
const ATTENTION: Color = Color::Rgb(0xe8, 0x50, 0x4c);

pub fn view(m: &Model, f: &mut Frame) {
    let area = f.area();
    if area.width < MIN.0 || area.height < MIN.1 {
        let text = format!(
            "IGris needs a window of at least {}×{}.\nThis one is {}×{}.",
            MIN.0, MIN.1, area.width, area.height
        );
        let [mid] = Layout::vertical([Constraint::Length(2)])
            .flex(Flex::Center)
            .areas(area);
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center), mid);
        return;
    }
    let input_rows = m.input.lines().len().clamp(1, 5) as u16;
    let [head, rule1, body, notice, input, status, rule2, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(u16::from(m.notice.is_some())),
        Constraint::Length(input_rows),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let rule = "─".repeat(area.width as usize);
    header(m, f, head);
    f.render_widget(Line::from(rule.as_str()), rule1);
    match &m.active {
        None if m.tasks.is_empty() => logo(f, body, area.height),
        None => task_list(m, f, body, &m.tasks.iter().collect::<Vec<_>>()),
        Some(id) => {
            let shown: Vec<&Task> = m.tasks.iter().filter(|t| t.s.id == *id).collect();
            let [line, log] =
                Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(body);
            task_rows(m, f, line, &shown);
            let name = shown
                .first()
                .map_or("agent".into(), |t| agent_name(&t.s.agent));
            if let Some(l) = m.logs.get(id) {
                log_view(f, log, l, &name);
            }
        }
    }
    if let Some(n) = &m.notice {
        f.render_widget(
            Line::styled(format!(" {n}"), Style::new().fg(ATTENTION)),
            notice,
        );
    }
    let [bar, text] = Layout::horizontal([Constraint::Length(3), Constraint::Fill(1)]).areas(input);
    f.render_widget(
        Paragraph::new(vec![Line::from(" ▎"); input_rows as usize]),
        bar,
    );
    f.render_widget(&m.input, text);
    status_line(m, f, status);
    f.render_widget(Line::from(rule.as_str()), rule2);
    let hint = match m.hint {
        None if m.active.is_some() => {
            " ↵ message · esc twice: stop task · pgup/pgdn scroll · ctrl+c twice to quit"
        }
        None => " ↵ send · alt+↵ new line · shift+tab mode · ctrl+←/→ tabs · ctrl+c twice to quit",
        Some(Hint::StopAgain) => " Press Esc again to stop this task (Stop task).",
        Some(Hint::QuitAgain) => " Press Ctrl+C again to quit.",
        Some(Hint::NoSuspend) => " Ctrl+Z does nothing yet; suspend comes in a later version.",
    };
    f.render_widget(Line::from(hint), hints);
}

fn header(m: &Model, f: &mut Frame, area: Rect) {
    let active = Style::new().add_modifier(Modifier::REVERSED);
    let mut spans = vec![Span::raw(format!(" IGris {}   ", m.version))];
    let home = if m.active.is_none() {
        active
    } else {
        Style::new()
    };
    spans.push(Span::styled("Home", home));
    for id in &m.tabs {
        let Some(t) = m.tasks.iter().find(|t| t.s.id == *id) else {
            continue;
        };
        let mut style = if m.active.as_ref() == Some(id) {
            active
        } else {
            Style::new()
        };
        if t.s.needs_you {
            style = style.fg(ATTENTION);
        }
        spans.push(Span::raw("  "));
        let short: String = id.chars().take(14).collect();
        spans.push(Span::styled(format!("{short} {}", glyph(t.s.state)), style));
    }
    let n = m.needs_you();
    let right = if n > 0 {
        format!("  {n} needs you ")
    } else {
        String::new()
    };
    // The tabs stop short of the count, so a long row of tabs never hides it.
    let [tabs, count] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(right.chars().count() as u16),
    ])
    .areas(area);
    f.render_widget(Line::from(spans), tabs);
    f.render_widget(Line::styled(right, Style::new().fg(ATTENTION)), count);
}

/// The large wordmark when the window has room for it, else the one-line logo (T§4.1).
fn logo(f: &mut Frame, area: Rect, rows: u16) {
    let scale = if area.width >= wordmark::width(2) {
        2
    } else {
        1
    };
    let mut lines = if rows >= LARGE_LOGO_ROWS && area.height >= wordmark::height(scale) + 2 {
        wordmark::large(scale)
    } else {
        vec![Line::from("▗▄▄ IGris ▄▄▖")]
    };
    lines.push(Line::from(""));
    lines.push(Line::from("hand a task to your agents"));
    let [mid] = Layout::vertical([Constraint::Length(lines.len() as u16)])
        .flex(Flex::Center)
        .areas(area);
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), mid);
}

fn task_list(m: &Model, f: &mut Frame, area: Rect, tasks: &[&Task]) {
    let [title, list] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    f.render_widget(Line::from(" Tasks"), title);
    task_rows(m, f, list, tasks);
}

fn task_rows(m: &Model, f: &mut Frame, list: Rect, tasks: &[&Task]) {
    let right = |s: String| Cell::from(Line::from(s).alignment(Alignment::Right));
    let rows = tasks.iter().map(|t| {
        Row::new(vec![
            Cell::from(format!(" {}", glyph(t.s.state))),
            Cell::from(t.s.id.clone()),
            Cell::from(mode(t.s.mode)),
            Cell::from(words(t.s.state, t.s.overall)),
            right(elapsed(m, t)),
            right(cost(t.s.cost_usd, t.s.cost_estimate)),
        ])
    });
    let widths = [
        Constraint::Length(2),
        Constraint::Length(24),
        Constraint::Length(6),
        Constraint::Fill(1),
        Constraint::Length(7),
        Constraint::Length(8),
    ];
    f.render_widget(Table::new(rows, widths), list);
}

fn status_line(m: &Model, f: &mut Frame, area: Rect) {
    let read_only = matches!(m.mode, Mode::Plan | Mode::Ask);
    let left = format!(
        " ▎ {}{} · fake",
        mode(m.mode),
        if read_only { " · read-only" } else { "" }
    );
    f.render_widget(Line::from(left), area);
    let repo = clean(&home_tilde(&m.repo.display().to_string()));
    let right = format!("repo: {repo} · {} ", (m.runs_where)(&agent()));
    f.render_widget(Line::from(right).alignment(Alignment::Right), area);
}

fn home_tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && path.starts_with(&h) => format!("~{}", &path[h.len()..]),
        _ => path.to_owned(),
    }
}

fn mode(m: Mode) -> &'static str {
    match m {
        Mode::Build => "Build",
        Mode::Plan => "Plan",
        Mode::Ask => "Ask",
        Mode::Review => "Review",
    }
}

pub fn glyph(s: TaskState) -> &'static str {
    match s {
        TaskState::Queued => "○",
        TaskState::NeedsYou => "!",
        TaskState::Ready | TaskState::Landed => "✓",
        TaskState::Failed => "✗",
        TaskState::Dropped | TaskState::Stopped | TaskState::Interrupted => "·",
        TaskState::Preparing
        | TaskState::Baseline
        | TaskState::Running
        | TaskState::Checking
        | TaskState::Reviewing => "●",
    }
}

fn agent_name(a: &AgentKind) -> String {
    match a {
        AgentKind::Fake => "fake".into(),
        AgentKind::Claude => "claude".into(),
        AgentKind::Codex => "codex".into(),
        AgentKind::Acp { name } => clean(name),
    }
}

/// The log, cut into rows of the area's width; the end shows unless the user scrolled up.
fn log_view(f: &mut Frame, area: Rect, log: &Log, agent: &str) {
    let w = usize::from(area.width).max(1);
    let h = usize::from(area.height);
    let start = log.top.unwrap_or(0);
    let mut rows: Vec<Line> = Vec::new();
    for (i, e) in log.entries.iter().enumerate() {
        if log.top.is_some() && i < start {
            continue;
        }
        let (prefix, style) = match (e.who, e.first) {
            (Who::Agent, true) => (format!(" ▎ {agent} · "), Style::new()),
            (Who::You, true) => (" ▎ you · ".into(), Style::new()),
            (Who::Agent | Who::You, false) => (" ▎ ".into(), Style::new()),
            (Who::Igris, _) => (" ".into(), Style::new()),
            (Who::Detail, _) => ("   ".into(), Style::new().add_modifier(Modifier::DIM)),
        };
        rows.extend(wrap(&format!("{prefix}{}", e.text), w).map(|r| Line::styled(r, style)));
    }
    let shown: Vec<Line> = if log.top.is_none() {
        rows.split_off(rows.len().saturating_sub(h))
    } else {
        let more = rows.len() > h;
        rows.truncate(h);
        if more && let Some(last) = rows.last_mut() {
            *last = Line::styled(" ↓ more below · pgdn", Style::new().fg(ATTENTION));
        }
        rows
    };
    f.render_widget(Paragraph::new(shown), area);
}

/// Cuts a line into rows of at most `w` columns, by character width.
fn wrap(s: &str, w: usize) -> impl Iterator<Item = String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > w {
            rows.push(String::new());
            used = 0;
        }
        if let Some(r) = rows.last_mut() {
            r.push(c);
        }
        used += cw;
    }
    rows.into_iter()
}

/// States in plain words (T§17), with the overall word once checked.
pub fn words(s: TaskState, overall: Option<Overall>) -> String {
    let w = match s {
        TaskState::Queued => "queued",
        TaskState::Preparing => "preparing",
        TaskState::Baseline => "checking the base",
        TaskState::Running => "working",
        TaskState::NeedsYou => "needs you",
        TaskState::Checking => "checking",
        TaskState::Reviewing => "reviewing",
        TaskState::Ready => "ready to land",
        TaskState::Landed => "landed",
        TaskState::Dropped => "dropped",
        TaskState::Failed => "failed",
        TaskState::Stopped => "stopped",
        TaskState::Interrupted => "interrupted",
    };
    match overall {
        Some(o) => format!("{w} · {}", overall_words(o)),
        None => w.to_owned(),
    }
}

pub fn overall_words(o: Overall) -> &'static str {
    match o {
        Overall::Verified => "Verified",
        Overall::PartlyVerified => "Partly verified",
        Overall::Unverified => "Unverified",
        Overall::Failed => "Checks failed",
    }
}

fn working(s: TaskState) -> bool {
    glyph(s) == "●" || s == TaskState::NeedsYou
}

/// Time so far: the core's figure plus the time since it came, while the task is going.
fn elapsed(m: &Model, t: &Task) -> String {
    let extra = if working(t.s.state) {
        m.now.saturating_duration_since(t.seen).as_millis() as u64
    } else {
        0
    };
    let s = (t.s.elapsed_ms + extra) / 1000;
    match s {
        0 if t.s.elapsed_ms == 0 && extra == 0 => String::new(),
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

/// As the agent reports it: Claude's own figure is an estimate (≈); nothing reported is "–".
fn cost(usd: Option<f64>, estimate: bool) -> String {
    match usd {
        Some(c) if estimate => format!("≈${c:.2}"),
        Some(c) => format!("${c:.2}"),
        None => "–".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use igris_contracts::{CoreMsg, TaskState};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crossterm::event::{KeyCode, KeyModifiers};

    use super::*;
    use crate::app::tests::{model, summary, typed};
    use crate::app::{Msg, update};

    fn screen(m: &Model, w: u16, h: u16) -> Terminal<TestBackend> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| view(m, f)).unwrap();
        t
    }

    fn text(m: &Model, w: u16, h: u16) -> String {
        screen(m, w, h).backend().to_string()
    }

    fn three_tasks() -> Model {
        let mut m = model();
        let mut ready = summary("add-csv-export-1a2b", TaskState::Ready, Some(0.54), 0);
        ready.overall = Some(Overall::Verified);
        ready.cost_estimate = true;
        update(
            &mut m,
            Msg::Tasks(vec![
                summary(
                    "fix-login-redirect-9f3c",
                    TaskState::NeedsYou,
                    Some(0.31),
                    0,
                ),
                ready,
                summary("docs-typos-77aa", TaskState::Running, None, 125_000),
            ]),
        );
        // Ten seconds later, the running task's time has moved on.
        let later = m.now + Duration::from_secs(10);
        update(&mut m, Msg::Tick(later));
        m
    }

    #[test]
    fn empty_home_80x24_has_the_small_logo() {
        let s = text(&model(), 80, 24);
        assert!(s.contains("▗▄▄ IGris ▄▄▖"));
        insta::assert_snapshot!(s);
    }

    #[test]
    fn empty_home_120x40_has_the_large_wordmark() {
        let s = text(&model(), 120, 40);
        assert!(s.contains(&"█".repeat(12)), "the large wordmark");
        assert!(s.contains("ʅ"), "the plume");
        insta::assert_snapshot!(s);
    }

    #[test]
    fn home_with_three_tasks_80x24() {
        insta::assert_snapshot!(text(&three_tasks(), 80, 24));
    }

    #[test]
    fn home_with_three_tasks_120x40() {
        insta::assert_snapshot!(text(&three_tasks(), 120, 40));
    }

    #[test]
    fn the_isolation_words_come_from_the_core_function() {
        let mut m = model();
        assert!(text(&m, 80, 24).contains("· host, no isolation"));
        m.runs_where = |_| "isolated";
        let s = text(&m, 80, 24);
        assert!(s.contains("· isolated"), "{s}");
        assert!(!s.contains("no isolation"));
    }

    #[test]
    fn the_input_shows_a_cursor_after_the_text() {
        let mut m = model();
        typed(&mut m, "fix it");
        let t = screen(&m, 80, 24);
        let buf = t.backend().buffer();
        // The input row: " ▎ " then the text from column 3.
        let y = (0..24)
            .find(|&y| buf[(3, y)].symbol() == "f" && buf[(4, y)].symbol() == "i")
            .expect("the input row");
        let cursor = &buf[(3 + 6, y)];
        assert!(
            cursor.modifier.contains(Modifier::REVERSED),
            "no cursor after the text: {cursor:?}"
        );
        assert!(!buf[(3, y)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_task_tab_shows_that_task_and_marks_who_needs_you() {
        let mut m = three_tasks();
        m.active = Some("docs-typos-77aa".into());
        let s = text(&m, 120, 40);
        assert!(s.contains("docs-typos-77aa"));
        assert!(!s.contains("add-csv-export-1a2b  "), "{s}");
        assert!(s.contains("1 needs you"));
        update(
            &mut m,
            Msg::from(CoreMsg::Task(summary(
                "fix-login-redirect-9f3c",
                TaskState::Running,
                None,
                0,
            ))),
        );
        assert!(!text(&m, 120, 40).contains("needs you"));
    }

    #[test]
    fn below_80x24_shows_the_size_message() {
        for (w, h) in [(79, 24), (80, 23), (72, 20)] {
            let s = text(&model(), w, h);
            assert!(
                s.contains(&format!("This one is {w}×{h}.")),
                "{w}×{h}:\n{s}"
            );
            assert!(!s.contains("IGris 0.x"), "{w}×{h}");
        }
    }

    fn task_tab() -> Model {
        let mut m = three_tasks();
        crate::app::tests::press(&mut m, KeyCode::Char('4'), KeyModifiers::ALT);
        assert_eq!(m.active.as_deref(), Some("docs-typos-77aa"));
        let events = [
            igris_contracts::TaskEvent::State(TaskState::Running),
            igris_contracts::TaskEvent::Agent(igris_contracts::AgentEvent::Text {
                delta: "I'll fix the typos in the docs folder first, then check the links.\n"
                    .into(),
            }),
            igris_contracts::TaskEvent::Agent(igris_contracts::AgentEvent::ToolUse {
                kind: igris_contracts::ToolKind::Edit,
                title: "Write".into(),
                detail: "docs/intro.md".into(),
            }),
            igris_contracts::TaskEvent::Agent(igris_contracts::AgentEvent::Text {
                delta: "esc \x1b[2J osc \x1b]0;pwned\x07 c1 \u{9b}31m bidi \u{202e}gnp.exe\n"
                    .into(),
            }),
            igris_contracts::TaskEvent::Note("2 files changed".into()),
        ];
        for (i, e) in events.into_iter().enumerate() {
            update(
                &mut m,
                Msg::from(CoreMsg::Event {
                    task: "docs-typos-77aa".into(),
                    seq: i as u64 + 1,
                    at: "t".into(),
                    event: e,
                }),
            );
        }
        m
    }

    #[test]
    fn task_tab_80x24_shows_controls_escaped() {
        let s = text(&task_tab(), 80, 24);
        for raw in ['\x1b', '\x07', '\u{9b}', '\u{202e}'] {
            assert!(!s.contains(raw));
        }
        assert!(
            s.contains("\\u{1b}[2J")
                && s.contains("\\u{202e}gnp")
                && s.contains("Message this task…"),
            "{s}"
        );
        insta::assert_snapshot!(s);
    }

    #[test]
    fn task_tab_120x40() {
        insta::assert_snapshot!(text(&task_tab(), 120, 40));
    }

    #[test]
    fn a_long_log_shows_its_end_and_a_scrolled_one_says_more_is_below() {
        let mut m = task_tab();
        for i in 6..=80 {
            update(
                &mut m,
                Msg::from(CoreMsg::Event {
                    task: "docs-typos-77aa".into(),
                    seq: i,
                    at: "t".into(),
                    event: igris_contracts::TaskEvent::Note(format!("line {i}")),
                }),
            );
        }
        let s = text(&m, 80, 24);
        assert!(s.contains("line 80") && !s.contains("line 60 "), "{s}");
        m.logs.get_mut("docs-typos-77aa").unwrap().top = Some(10);
        let s = text(&m, 80, 24);
        assert!(!s.contains("line 80"));
        assert!(s.contains("↓ more below"), "{s}");
    }
}
