//! `view` draws the model and nothing else.

use igris_contracts::{AgentKind, Mode, Overall, TaskState};
use igris_core::text::clean;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table};

use unicode_width::UnicodeWidthChar;

use crate::app::{Focus, Hint, Model, QuitButton, Task, next_waiting_tab};
use crate::cards::{self, Shown};
use crate::log::{Log, Who};
use crate::wordmark;

/// The smallest window the screens are laid out for.
pub const MIN: (u16, u16) = (80, 24);
/// The input box's largest height, which the Home wordmark is placed to clear.
const INPUT_MAX: u16 = 5;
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
    let card = card_box(m, area.width);
    let [
        head,
        rule1,
        body,
        card_area,
        notice,
        input,
        status,
        rule2,
        hints,
    ] = rows(m, area, card.as_ref());
    let rule = "─".repeat(area.width as usize);
    header(m, f, head);
    f.render_widget(Line::from(rule.as_str()), rule1);
    match &m.active {
        None if m.tasks.is_empty() => logo(f, body, area),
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
    if let Some(c) = card {
        draw_card(f, card_area, c);
    }
    let shown: Vec<Line> = notice_rows(m, area.width)
        .into_iter()
        .map(|r| Line::styled(format!(" {r}"), Style::new().fg(ATTENTION)))
        .collect();
    f.render_widget(Paragraph::new(shown), notice);
    let [bar, text] = Layout::horizontal([Constraint::Length(3), Constraint::Fill(1)]).areas(input);
    f.render_widget(
        Paragraph::new(vec![Line::from(" ▎"); usize::from(input.height)]),
        bar,
    );
    f.render_widget(&m.input, text);
    status_line(m, f, status);
    f.render_widget(Line::from(rule.as_str()), rule2);
    let has_cards = !cards::visible(m).is_empty();
    let others_wait = next_waiting_tab(m).is_some();
    // A task tab offers only what works now (D120): a message needs its running agent, a
    // stop a task that is still going.
    let task_tab = || {
        let parts = [
            (m.can_message(), "↵ message"),
            (has_cards, "ctrl+n go to card"),
            (!has_cards && others_wait, "ctrl+n next card"),
            (m.can_stop(), "esc twice: stop task"),
            (!has_cards && !others_wait, "pgup/pgdn scroll"),
            (true, "ctrl+c twice to quit"),
        ];
        let on: Vec<&str> = parts.iter().filter(|p| p.0).map(|p| p.1).collect();
        format!(" {}", on.join(" · "))
    };
    let hint: String = match m.hint {
        _ if m.quit.is_some() => " ←/→ or a letter picks · ↵ confirm · esc stays".into(),
        _ if m.picker.is_some() => " ↑/↓ move · ↵ pick · esc close".into(),
        _ if m.overlay.is_some() => " ↑/↓ pgup/pgdn scroll · home/end · esc close".into(),
        _ if matches!(m.focus, Focus::Card(_)) && others_wait => {
            " ←/→ or a letter picks · ↵ confirm · ctrl+n next card · esc back to the input".into()
        }
        _ if matches!(m.focus, Focus::Card(_)) => {
            " ←/→ or a letter picks · ↵ confirm · ↑/↓ other cards · esc back to the input".into()
        }
        None if m.active.is_some() => task_tab(),
        None if has_cards => {
            " ↵ send · ctrl+n go to card · ctrl+←/→ tabs · ctrl+c twice to quit".into()
        }
        None => {
            let mode_hint = if igris_core::read_only_modes(&m.agent).is_empty() {
                ""
            } else {
                " · shift+tab mode"
            };
            format!(" ↵ send · alt+↵ new line{mode_hint} · ctrl+←/→ tabs · ctrl+c twice to quit")
        }
        Some(Hint::StopAgain) => " Press Esc again to stop this task (Stop task).".into(),
        Some(Hint::QuitAgain) => " Press Ctrl+C again to quit.".into(),
        Some(Hint::NoSuspend) => {
            " Ctrl+Z does nothing yet; suspend comes in a later version.".into()
        }
    };
    f.render_widget(Line::from(hint), hints);
    if let Some(o) = &m.overlay {
        // The whole screen above the hint line, so nothing beneath shows through.
        let box_area = Rect {
            height: area.height.saturating_sub(1),
            ..area
        };
        f.render_widget(Clear, box_area);
        let inner_rows = usize::from(box_area.height.saturating_sub(2));
        let shown: Vec<Line> = o
            .lines
            .iter()
            .skip(o.top)
            .take(inner_rows)
            .map(|l| Line::from(l.as_str()))
            .collect();
        let end = (o.top + inner_rows).min(o.lines.len());
        let block = Block::bordered()
            .title(format!(" {} · esc closes ", o.title))
            .title_bottom(format!(
                " lines {}–{end} of {} ",
                (o.top + 1).min(end),
                o.lines.len()
            ));
        f.render_widget(Paragraph::new(shown).block(block), box_area);
    }
    if let Some(q) = &m.quit {
        quit_dialog(m, f, area, q.pick);
    }
    if let Some(p) = &m.picker {
        picker(m, f, area, p.at);
    }
}

/// `/model`'s list, in the core's order: an agent that can't be picked is dimmed, with why.
fn picker(m: &Model, f: &mut Frame, area: Rect, at: usize) {
    let dim = Style::new().add_modifier(Modifier::DIM);
    let mut lines: Vec<Line> = m
        .offers
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let label = clean(&o.label);
            match &o.why_not {
                None => Line::styled(
                    match &o.note {
                        Some(note) => {
                            format!("{label} · {} · {}", (m.runs_where)(&o.agent), clean(note))
                        }
                        None => format!("{label} · {}", (m.runs_where)(&o.agent)),
                    },
                    if i == at {
                        Style::new().add_modifier(Modifier::REVERSED)
                    } else {
                        Style::new()
                    },
                ),
                Some(why) => Line::styled(format!("{label} · not offered: {}", clean(why)), dim),
            }
        })
        .collect();
    if lines.is_empty() {
        lines.push(Line::from("Checking which agents this machine can run…"));
    }
    lines.push(Line::from(""));
    lines.push(Line::styled(
        "An agent IGris can't run on this machine is dimmed, with why.",
        dim,
    ));
    dialog(f, area, " Agent for new tasks ", lines);
}

/// The quit dialog, centred over the screen.
fn quit_dialog(m: &Model, f: &mut Frame, area: Rect, pick: Option<QuitButton>) {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let (running, cards) = (m.running(), cards::open(m));
    let mut lines: Vec<Line> = vec![];
    if running > 0 {
        lines.push(Line::from(format!(
            "{} running in the core.",
            plural(running, "task keeps", "tasks keep")
        )));
    }
    if cards > 0 {
        lines.push(Line::from(if cards == 1 {
            "1 card waits for you; it stays open.".to_owned()
        } else {
            format!("{cards} cards wait for you; they stay open.")
        }));
    }
    if running == 0 {
        lines.push(Line::from(
            "Nothing is running. Stopping the core keeps your tasks and cards for next time.",
        ));
    }
    lines.push(Line::from(""));
    let mut row: Vec<Span> = vec![];
    for b in m.quit_buttons() {
        let style = if pick == Some(b) {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        row.push(Span::styled(format!("[{}] {}", b.key(), b.label()), style));
        row.push(Span::raw("  "));
    }
    lines.push(Line::from(row));
    dialog(f, area, " Quit IGris? ", lines);
}

/// A box with a thick border centred over the screen, its lines wrapped.
fn dialog(f: &mut Frame, area: Rect, title: &str, lines: Vec<Line>) {
    let width = area.width.saturating_sub(4).min(72);
    let inner = usize::from(width.saturating_sub(2)).max(1);
    let rows: u16 = lines
        .iter()
        .map(|l| l.width().div_ceil(inner).max(1) as u16)
        .sum();
    let [mid] = Layout::vertical([Constraint::Length(rows + 2)])
        .flex(Flex::Center)
        .areas(area);
    let [mid] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(mid);
    f.render_widget(Clear, mid);
    let block = Block::bordered()
        .border_type(BorderType::Thick)
        .title(title);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .block(block),
        mid,
    );
}

/// The screen's rows, top to bottom; the card's height comes from its box.
fn rows(m: &Model, area: Rect, card: Option<&CardBox>) -> [Rect; 9] {
    let input_rows = m.input.lines().len().clamp(1, 5) as u16;
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(card.map_or(0, |c| c.height)),
        Constraint::Length(notice_rows(m, area.width).len() as u16),
        Constraint::Length(input_rows),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area)
}

/// The notice's rows: its lines cut to the width, at most `NOTICE_MAX`.
fn notice_rows(m: &Model, width: u16) -> Vec<String> {
    let Some(n) = &m.notice else { return vec![] };
    let mut rows: Vec<String> = n
        .lines()
        .flat_map(|l| wrap(l, usize::from(width.saturating_sub(1)).max(1)))
        .collect();
    if rows.len() > NOTICE_MAX {
        rows.truncate(NOTICE_MAX - 1);
        rows.push("…".into());
    }
    rows
}

/// shortcut: a longer problem is cut here; when the core logs problems (later), say where.
const NOTICE_MAX: usize = 6;

/// The card drawn at this screen row, if any: what a click focuses.
pub fn card_at(m: &Model, row: u16) -> Option<String> {
    let area = Rect::new(0, 0, m.size.0, m.size.1);
    if area.width < MIN.0 || area.height < MIN.1 || m.overlay.is_some() {
        return None;
    }
    let card = card_box(m, area.width)?;
    let at = rows(m, area, Some(&card))[3];
    (at.y..at.bottom()).contains(&row).then_some(card.id)
}

struct CardBox {
    id: String,
    title: String,
    lines: Vec<Line<'static>>,
    focused: bool,
    more: usize,
    height: u16,
}

/// The card above the input: the focused one, else the newest; and how many more there are.
fn card_box(m: &Model, width: u16) -> Option<CardBox> {
    let shown = cards::visible(m);
    let focused_id = match &m.focus {
        Focus::Card(id) => Some(id.clone()),
        Focus::Input => None,
    };
    let s: Shown = match &focused_id {
        Some(id) => *shown.iter().find(|s| s.id() == *id)?,
        None => *shown.last()?,
    };
    let inner = usize::from(width.saturating_sub(4)).max(1);
    let (title, body) = cards::content(m, &s);
    let mut lines: Vec<Line> = body
        .iter()
        .flat_map(|l| wrap(l, inner))
        .map(Line::from)
        .collect();
    lines.push(Line::from(""));
    // Buttons, packed into rows; the picked one stands out.
    let mut row: Vec<Span> = vec![];
    let mut used = 0;
    for b in cards::buttons(m, &s) {
        let text = format!("[{}] {}", b.key(), b.label());
        let w = text.chars().count() + 2;
        if used + w > inner && !row.is_empty() {
            lines.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        let style = if focused_id.is_some() && m.pick == Some(b) {
            Style::new().add_modifier(Modifier::REVERSED)
        } else {
            Style::new()
        };
        row.push(Span::styled(text, style));
        row.push(Span::raw("  "));
        used += w;
    }
    if !row.is_empty() {
        lines.push(Line::from(row));
    }
    let more = shown.len() - 1;
    let height = lines.len() as u16 + 2 + u16::from(more > 0);
    Some(CardBox {
        id: s.id(),
        title,
        lines,
        focused: focused_id.is_some(),
        more,
        height,
    })
}

fn draw_card(f: &mut Frame, area: Rect, c: CardBox) {
    let [card, more] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(c.more > 0)),
    ])
    .areas(area);
    let block = Block::bordered().title(c.title).border_type(if c.focused {
        BorderType::Thick
    } else {
        BorderType::Plain
    });
    f.render_widget(Paragraph::new(c.lines).block(block), card);
    if c.more > 0 {
        f.render_widget(
            Line::from(format!(" and {} more · ctrl+n, then ↑/↓", c.more)),
            more,
        );
    }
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
    let open: Vec<(&Task, String)> = m
        .tabs
        .iter()
        .filter_map(|id| m.tasks.iter().find(|t| t.s.id == *id))
        .map(|t| {
            let short: String = t.s.id.chars().take(14).collect();
            (t, format!("{short} {}", glyph(t.s.state)))
        })
        .collect();
    let is_active = |t: &Task| m.active.as_ref() == Some(&t.s.id);
    let widths: Vec<usize> = open.iter().map(|(_, label)| 2 + cols(label)).collect();
    let used: usize = spans.iter().map(Span::width).sum();
    let (from, to) = tab_window(
        &widths,
        open.iter().position(|(t, _)| is_active(t)),
        usize::from(tabs.width).saturating_sub(used),
    );
    spans.extend(left_out(&open[..from], format!("‹{from}")));
    for (t, label) in &open[from..to] {
        let mut style = if is_active(t) { active } else { Style::new() };
        if t.s.needs_you {
            style = style.fg(ATTENTION);
        }
        spans.push(Span::raw("  "));
        spans.push(Span::styled(label.clone(), style));
    }
    spans.extend(left_out(&open[to..], format!("{}›", open.len() - to)));
    f.render_widget(Line::from(spans), tabs);
    f.render_widget(Line::styled(right, Style::new().fg(ATTENTION)), count);
}

/// Columns kept at each end of a cut row of tabs for how many are left out ("  ‹12").
const LEFT_OUT: usize = 5;

/// The tabs to draw in `room` columns, from the first up to but not including the second: whole
/// tabs, and always the shown one.
fn tab_window(widths: &[usize], active: Option<usize>, room: usize) -> (usize, usize) {
    if widths.iter().sum::<usize>() <= room {
        return (0, widths.len());
    }
    let room = room.saturating_sub(2 * LEFT_OUT);
    let active = active.unwrap_or(0);
    let mut used: usize = widths[..=active].iter().sum();
    let mut from = 0;
    while from < active && used > room {
        used -= widths[from];
        from += 1;
    }
    let mut to = active + 1;
    while to < widths.len() && used + widths[to] <= room {
        used += widths[to];
        to += 1;
    }
    (from, to)
}

/// How many tabs are left out at one end, in the attention colour if one of them needs you.
fn left_out(tabs: &[(&Task, String)], mark: String) -> Vec<Span<'static>> {
    if tabs.is_empty() {
        return vec![];
    }
    let style = if tabs.iter().any(|(t, _)| t.s.needs_you) {
        Style::new().fg(ATTENTION)
    } else {
        Style::new()
    };
    vec![Span::raw("  "), Span::styled(mark, style)]
}

/// The empty Home's wordmark and tagline. Where it goes depends on the window alone: it is
/// centred in the space the body would have under the largest input box, so it stays put as
/// the box grows. If a notice or card would reach it, the one-line logo (T§4.1) takes its place,
/// else nothing: it never overlaps.
fn logo(f: &mut Frame, body: Rect, screen: Rect) {
    let tagline = Line::styled(
        "hand a task to your agents",
        Style::new().add_modifier(Modifier::DIM),
    );
    let mut compact = wordmark::compact();
    compact.extend([Line::from(""), tagline.clone()]);
    let one_line = vec![Line::from("▗▄▄ IGris ▄▄▖"), Line::from(""), tagline];
    // Header and rule above; input, status line, rule and hints below.
    let space = Rect {
        y: screen.y + 2,
        height: screen.height.saturating_sub(2 + INPUT_MAX + 3),
        ..screen
    };
    for lines in [compact, one_line] {
        let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
        let height = lines.len() as u16;
        if width > space.width || height > space.height {
            continue;
        }
        let at = Rect {
            x: space.x + (space.width - width) / 2,
            y: space.y + (space.height - height) / 2,
            width,
            height,
        };
        if at.y >= body.y && at.bottom() <= body.bottom() {
            f.render_widget(Paragraph::new(lines).alignment(Alignment::Center), at);
            return;
        }
    }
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
            Cell::from(
                if t.s.state == TaskState::Ready && t.s.final_commit.is_none() {
                    "nothing to land".to_owned()
                } else {
                    words(t.s.state, t.s.overall)
                },
            ),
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
    let read_only = igris_core::read_only_modes(&m.agent).contains(&m.mode);
    let left = format!(
        " ▎ {}{} · {}",
        mode(m.mode),
        if read_only { " · read-only" } else { "" },
        agent_name(&m.agent)
    );
    let place = format!(" · {} ", (m.runs_where)(&m.agent));
    // The mode and the isolation words always show; a long repo path gives way, from the left.
    let room =
        usize::from(area.width).saturating_sub(cols(&left) + 1 + cols("repo: ") + cols(&place));
    let repo = clean(&home_tilde(&m.repo.display().to_string()));
    let right = match room {
        0..2 => place.trim_start_matches(" · ").to_owned(),
        r if cols(&repo) > r => format!("repo: …{}{place}", tail(&repo, r - 1)),
        _ => format!("repo: {repo}{place}"),
    };
    f.render_widget(Line::from(left), area);
    f.render_widget(Line::from(right).alignment(Alignment::Right), area);
}

fn cols(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
}

/// The end of `s` that fits in `w` columns.
fn tail(s: &str, w: usize) -> String {
    let mut used = 0;
    let mut out: Vec<char> = s
        .chars()
        .rev()
        .take_while(|c| {
            used += unicode_width::UnicodeWidthChar::width(*c).unwrap_or(0);
            used <= w
        })
        .collect();
    out.reverse();
    out.into_iter().collect()
}

/// `~` for the home folder, whole folder names only (`/home/me2` is not under `/home/me`).
pub(crate) fn home_tilde(path: &str) -> String {
    tilde(path, &std::env::var("HOME").unwrap_or_default())
}

fn tilde(path: &str, home: &str) -> String {
    match std::path::Path::new(path).strip_prefix(home) {
        Ok(rest) if !home.is_empty() && rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) if !home.is_empty() => format!("~/{}", rest.display()),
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
    // While a reply runs, the last result is for the commit before it.
    match overall.filter(|_| matches!(s, TaskState::Ready | TaskState::Landed)) {
        Some(o) => format!("{w} · {}", overall_words(o)),
        None => w.to_owned(),
    }
}

pub fn overall_words(o: Overall) -> &'static str {
    match o {
        Overall::Verified => "Check passed",
        Overall::PartlyVerified => "Merge not checked",
        Overall::Unverified => "Not checked",
        Overall::Failed => "Check not passed",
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

    /// Screen rows holding the wordmark's pixels, and the widest of them (trimmed).
    fn wordmark_rows(s: &str) -> (Vec<usize>, usize) {
        let rows: Vec<usize> = s
            .lines()
            .enumerate()
            .filter(|(_, l)| l.contains("██"))
            .map(|(i, _)| i)
            .collect();
        let widest = s
            .lines()
            .filter(|l| l.contains("██"))
            .map(|l| l.trim_matches(|c| c == ' ' || c == '"').chars().count())
            .max()
            .unwrap_or(0);
        (rows, widest)
    }

    fn input_lines(m: &mut Model, n: usize) {
        for i in 0..n {
            if i > 0 {
                update(
                    m,
                    Msg::Term(crossterm::event::Event::Key(
                        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
                    )),
                );
            }
            typed(m, "line");
        }
    }

    #[test]
    fn the_wordmark_is_compact_at_every_size_and_has_no_plume() {
        for (w, h) in [(80, 24), (120, 40), (200, 60)] {
            let s = text(&model(), w, h);
            let (rows, widest) = wordmark_rows(&s);
            assert_eq!(rows.len(), 4, "{w}×{h}:\n{s}");
            assert_eq!(widest, 38, "{w}×{h}:\n{s}");
            assert!(!s.contains('ʅ'), "{w}×{h}: the plume is drawn:\n{s}");
            assert!(s.contains("hand a task to your agents"), "{s}");
        }
    }

    #[test]
    fn empty_home_80x24_and_120x40() {
        insta::assert_snapshot!("empty_home_80x24", text(&model(), 80, 24));
        insta::assert_snapshot!("empty_home_120x40", text(&model(), 120, 40));
    }

    #[test]
    fn the_wordmark_stays_put_as_the_input_grows_and_never_overlaps_it() {
        for (w, h) in [(80, 24), (100, 30), (120, 40)] {
            let mut first = None;
            for n in [1, 3, 5, 2] {
                let mut m = model();
                input_lines(&mut m, n);
                let s = text(&m, w, h);
                let (rows, _) = wordmark_rows(&s);
                assert_eq!(rows.len(), 4, "{w}×{h}, {n} lines:\n{s}");
                let input_top = s
                    .lines()
                    .position(|l| l.contains("▎ line"))
                    .unwrap_or_else(|| panic!("{s}"));
                let tagline = s
                    .lines()
                    .position(|l| l.contains("hand a task to your agents"))
                    .unwrap();
                assert!(tagline < input_top, "{w}×{h}, {n} lines: overlap\n{s}");
                match first {
                    None => first = Some(rows),
                    Some(ref f) => assert_eq!(&rows, f, "{w}×{h}, {n} lines moved it:\n{s}"),
                }
            }
        }
    }

    #[test]
    fn a_large_notice_never_overlaps_the_wordmark() {
        let mut m = model();
        input_lines(&mut m, 5);
        update(
            &mut m,
            Msg::from(CoreMsg::Error {
                id: None,
                code: "x".into(),
                problem: igris_contracts::Problem {
                    what: "one\ntwo\nthree\nfour\nfive".into(),
                    why: "w".into(),
                    fix: "six".into(),
                },
            }),
        );
        let s = text(&m, 80, 24);
        let notice_top = s.lines().position(|l| l.contains(" one")).unwrap();
        let (rows, _) = wordmark_rows(&s);
        assert!(rows.iter().all(|r| *r < notice_top), "overlap:\n{s}");
        if let Some(t) = s.lines().position(|l| l.contains("hand a task")) {
            assert!(t < notice_top, "overlap:\n{s}");
        }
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
    fn the_shown_task_keeps_its_tab_in_a_long_row_of_tabs() {
        let mut m = model();
        let ids: Vec<String> = (1..=12).map(|i| format!("task-number-{i:02}")).collect();
        let tasks = ids.iter().enumerate().map(|(i, id)| {
            let state = if i == 0 {
                TaskState::NeedsYou
            } else {
                TaskState::Running
            };
            summary(id, state, None, 0)
        });
        update(&mut m, Msg::Tasks(tasks.collect()));
        let header = |m: &Model, w: u16| text(m, w, 24).lines().next().unwrap().to_owned();
        assert!(header(&m, 80).contains("10›"), "{}", header(&m, 80));
        for (i, id) in ids.iter().enumerate() {
            m.active = Some(id.clone());
            for w in [80, 120] {
                let h = header(&m, w);
                assert!(h.contains(id.as_str()), "{w}, {id}: {h}");
                assert!(h.contains("1 needs you"), "{w}, {id}: {h}");
                // Every tab is either drawn whole or counted at its end.
                let drawn = h.matches("task-number-").count();
                let left = |mark: char| -> usize {
                    h.split_whitespace()
                        .find(|p| p.contains(mark))
                        .map_or(0, |p| p.trim_matches(['‹', '›']).parse().unwrap())
                };
                assert_eq!(left('‹') + drawn + left('›'), 12, "{w}, {id}: {h}");
                assert!(left('‹') <= i, "{w}, {id}: {h}");
            }
        }
    }

    #[test]
    fn a_task_tab_offers_the_next_card_only_while_another_task_has_one() {
        let mut m = task_tab();
        let hint = |m: &Model| text(m, 80, 24).lines().last().unwrap().to_owned();
        assert!(!hint(&m).contains("ctrl+n"), "{}", hint(&m));
        update(
            &mut m,
            Msg::from(CoreMsg::Card(perm_card("fix-login-redirect-9f3c", 1))),
        );
        let h = hint(&m);
        assert!(h.contains("ctrl+n next card"), "{h}");
        assert!(h.contains("ctrl+c twice to quit"), "{h}");
        ctrl_n(&mut m);
        assert_eq!(m.active.as_deref(), Some("fix-login-redirect-9f3c"));
        let h = hint(&m);
        assert!(h.contains("↑/↓ other cards"), "no other task waits: {h}");
        update(
            &mut m,
            Msg::from(CoreMsg::Card(perm_card("docs-typos-77aa", 1))),
        );
        let h = hint(&m);
        assert!(h.contains("ctrl+n next card"), "{h}");
        assert!(h.contains("esc back to the input"), "{h}");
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

    #[test]
    fn tilde_takes_only_whole_folder_names() {
        assert_eq!(tilde("/home/me/s7/repo", "/home/me"), "~/s7/repo");
        assert_eq!(tilde("/home/me", "/home/me"), "~");
        assert_eq!(tilde("/home/me2/repo", "/home/me"), "/home/me2/repo");
        assert_eq!(tilde("/srv/repo", ""), "/srv/repo");
    }

    #[test]
    fn a_stopped_task_tab_offers_neither_message_nor_stop() {
        let mut m = model();
        update(
            &mut m,
            Msg::Tasks(vec![summary("t-1", TaskState::Running, None, 0)]),
        );
        crate::app::tests::press(&mut m, KeyCode::Char('2'), KeyModifiers::ALT);
        let hint = |m: &Model| text(m, 100, 30).lines().last().unwrap().to_owned();
        assert!(hint(&m).contains("esc twice: stop task"), "{}", hint(&m));
        update(
            &mut m,
            Msg::from(igris_contracts::CoreMsg::Task(summary(
                "t-1",
                TaskState::Stopped,
                None,
                0,
            ))),
        );
        let h = hint(&m);
        assert!(!h.contains("stop task") && !h.contains("message"), "{h}");
        assert!(h.contains("pgup/pgdn scroll"), "{h}");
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

    use crate::app::tests::{auto_card, land_card, perm_card, with_cards};

    fn pressed(m: &mut Model, keys: &[KeyCode]) {
        for k in keys {
            update(
                m,
                Msg::Term(crossterm::event::Event::Key(
                    crossterm::event::KeyEvent::new(*k, KeyModifiers::NONE),
                )),
            );
        }
    }

    fn ctrl_n(m: &mut Model) {
        update(
            m,
            Msg::Term(crossterm::event::Event::Key(
                crossterm::event::KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
            )),
        );
    }

    #[test]
    fn a_permission_card_80x24_and_120x40() {
        let mut m = with_cards(vec![perm_card("fix-login-9f3c", 1)]);
        let s = text(&m, 80, 24);
        assert!(s.contains("[a] Allow once"), "{s}");
        assert!(s.contains("runs on the host (no isolation yet)"), "{s}");
        assert!(!s.contains('\x1b'));
        assert!(s.contains("ctrl+n go to card"), "{s}");
        insta::assert_snapshot!("permission_card_80x24", s);
        ctrl_n(&mut m);
        pressed(&mut m, &[KeyCode::Char('t')]);
        let s = text(&m, 120, 40);
        assert!(s.contains("↵ confirm"), "{s}");
        // Only the picked button is drawn reversed.
        let t = screen(&m, 120, 40);
        let buf = t.backend().buffer();
        let reversed = |x: u16, y: u16| buf[(x, y)].modifier.contains(Modifier::REVERSED);
        let (x, y) = (0..40)
            .flat_map(|y| (0..110).map(move |x| (x, y)))
            .find(|&(x, y)| {
                buf[(x, y)].symbol() == "["
                    && buf[(x + 1, y)].symbol() == "t"
                    && buf[(x + 2, y)].symbol() == "]"
            })
            .expect("the [t] button");
        assert!(reversed(x, y), "the picked button stands out");
        assert!(!reversed(x - 16, y), "[a] isn't picked");
        insta::assert_snapshot!("permission_card_focused_120x40", s);
    }

    #[test]
    fn a_land_card_80x24_and_120x40() {
        let m = with_cards(vec![land_card("add-csv-export-1a2b", &[], 3)]);
        let s = text(&m, 80, 24);
        assert!(s.contains("[l] Land"), "{s}");
        assert!(s.contains("git diff ta49000 m3rge00"), "{s}");
        insta::assert_snapshot!("land_card_80x24", s);
        insta::assert_snapshot!("land_card_120x40", text(&m, 120, 40));
    }

    #[test]
    fn a_flagged_land_card_offers_review_and_no_land() {
        let mut m = with_cards(vec![
            auto_card("add-csv-export-1a2b"),
            land_card(
                "add-csv-export-1a2b",
                &["automation changed: .github/workflows/ci.yml"],
                3,
            ),
        ]);
        ctrl_n(&mut m);
        pressed(&mut m, &[KeyCode::Down]);
        let s = text(&m, 120, 40);
        assert!(s.contains("[r] Review automation changes"), "{s}");
        assert!(!s.contains("[l] Land"), "{s}");
        assert!(s.contains("and 1 more"), "{s}");
        insta::assert_snapshot!("flagged_land_card_120x40", s);
        insta::assert_snapshot!("flagged_land_card_80x24", text(&m, 80, 24));
    }

    #[test]
    fn the_diff_view_after_end_shows_the_last_line() {
        let mut m = with_cards(vec![land_card("add-csv-export-1a2b", &[], 100)]);
        ctrl_n(&mut m);
        pressed(&mut m, &[KeyCode::Char('v'), KeyCode::Enter, KeyCode::End]);
        let s = text(&m, 80, 24);
        assert!(s.contains("+line 100"), "{s}");
        assert!(!s.contains("+line 79 "), "{s}");
        insta::assert_snapshot!("diff_view_end_80x24", s);
        m.size = (120, 40);
        pressed(&mut m, &[KeyCode::End]);
        let s = text(&m, 120, 40);
        assert!(s.contains("+line 100"), "{s}");
        insta::assert_snapshot!("diff_view_end_120x40", s);
    }

    fn ctrl_c(m: &mut Model) {
        update(
            m,
            Msg::Term(crossterm::event::Event::Key(
                crossterm::event::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            )),
        );
    }

    #[test]
    fn the_quit_dialog_80x24_and_120x40() {
        let mut m = three_tasks();
        update(
            &mut m,
            Msg::from(CoreMsg::Card(perm_card("fix-login-redirect-9f3c", 1))),
        );
        ctrl_c(&mut m);
        ctrl_c(&mut m);
        let s = text(&m, 80, 24);
        assert!(s.contains("2 tasks keep running in the core."), "{s}");
        assert!(s.contains("1 card waits for you; it stays open."), "{s}");
        assert!(!s.contains("Quit and stop the core"), "{s}");
        insta::assert_snapshot!("quit_dialog_running_80x24", s);

        let mut m = with_cards(vec![land_card("add-csv-export-1a2b", &[], 3)]);
        ctrl_c(&mut m);
        ctrl_c(&mut m);
        pressed(&mut m, &[KeyCode::Char('x')]);
        let s = text(&m, 120, 40);
        assert!(s.contains("[x] Quit and stop the core"), "{s}");
        assert!(s.contains("esc stays"), "{s}");
        insta::assert_snapshot!("quit_dialog_nothing_running_120x40", s);

        let mut m = model();
        ctrl_c(&mut m);
        ctrl_c(&mut m);
        let s = text(&m, 80, 24);
        assert!(s.contains("[x] Quit and stop the core"), "{s}");
        assert!(
            !s.contains("card waits") && !s.contains("running in the core"),
            "{s}"
        );
        insta::assert_snapshot!("quit_dialog_idle_80x24", s);
    }

    #[test]
    fn a_long_repo_path_never_covers_the_mode_or_the_isolation_words() {
        let mut m = model();
        m.repo = std::path::PathBuf::from(format!("/srv/{}/my-project", "deep/".repeat(20)));
        for w in [80, 120] {
            let s = text(&m, w, 24);
            let status = s
                .lines()
                .find(|l| l.contains("Build"))
                .unwrap_or_else(|| panic!("{s}"));
            assert!(status.contains("Build · fake "), "{status}");
            assert!(status.contains("…"), "{status}");
            assert!(
                status.contains("my-project · host, no isolation"),
                "{status}"
            );
        }
    }

    #[test]
    fn a_ready_task_with_nothing_to_land_says_so_in_the_list() {
        let mut m = model();
        let mut s = summary("t-1", TaskState::Ready, None, 0);
        s.final_commit = None;
        update(&mut m, Msg::Tasks(vec![s]));
        let row = text(&m, 80, 24)
            .lines()
            .find(|l| l.contains("t-1 ") && l.contains("Build"))
            .unwrap()
            .to_owned();
        assert!(row.contains("nothing to land"), "{row}");
        assert!(!row.contains("ready to land"), "{row}");
    }

    /// The picker open on Home, for a machine with these srt and Claude Code versions.
    fn picker(srt: &str, claude: &str) -> Model {
        let mut m = model();
        m.runs_where = igris_core::runs_where;
        update(&mut m, Msg::Offers(crate::app::tests::offers(srt, claude)));
        typed(&mut m, "/model");
        pressed(&mut m, &[KeyCode::Enter]);
        m
    }

    /// The screen row holding `needle`, and whether its first letter is drawn with `style`.
    fn styled(m: &Model, needle: &str, style: Modifier) -> bool {
        let t = screen(m, 120, 40);
        let buf = t.backend().buffer();
        let s = t.backend().to_string();
        let (y, line) = s
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?}:\n{s}"));
        let x = line.trim_start_matches('"').find(needle).unwrap();
        let x = line.trim_start_matches('"')[..x].chars().count() as u16;
        buf[(x, y as u16)].modifier.contains(style)
    }

    #[test]
    fn claude_home_shows_build_without_offering_a_mode_switch() {
        let m = crate::app::tests::with_offers("2.1.355");
        let s = text(&m, 120, 40);
        assert!(!s.contains("shift+tab mode"), "{s}");
        assert!(s.contains("Build · claude"), "{s}");
    }

    #[test]
    fn the_picker_offers_claude_on_the_tested_combination() {
        let m = picker("0.0.83", "2.1.355");
        let s = text(&m, 80, 24);
        assert!(s.contains("Claude Code 2.1.355 · sandboxed (srt)"), "{s}");
        assert!(s.contains("Fake agent (replays a demo recording) · host, no isolation"));
        assert!(!s.contains("not offered"), "{s}");
        assert!(s.contains("↑/↓ move · ↵ pick · esc close"), "{s}");
        assert!(styled(&m, "Claude Code 2.1.355", Modifier::REVERSED));
        assert!(!styled(&m, "Fake agent", Modifier::REVERSED));
        insta::assert_snapshot!("picker_tested_80x24", s);
        insta::assert_snapshot!("picker_tested_120x40", text(&m, 120, 40));
    }

    #[test]
    fn the_picker_offers_a_newer_claude_with_the_tested_version() {
        let m = picker("0.0.83", "2.1.400");
        let s = text(&m, 120, 40);
        assert!(
            s.contains("Claude Code 2.1.400 · sandboxed (srt) · tested with 2.1.355"),
            "{s}"
        );
        assert!(styled(&m, "Claude Code 2.1.400", Modifier::REVERSED));
    }

    #[test]
    fn the_picker_shows_an_untested_claude_version_dimmed_with_why() {
        let m = picker("0.0.83", "2.1.300");
        let s = text(&m, 80, 24);
        assert!(
            s.contains("Claude Code · not offered: Claude Code 2.1.300 is older than"),
            "{s}"
        );
        assert!(styled(&m, "Claude Code · not offered", Modifier::DIM));
        assert!(!styled(&m, "Claude Code · not offered", Modifier::REVERSED));
        assert!(styled(&m, "Fake agent", Modifier::REVERSED));
        assert!(s.contains("Build · fake"), "{s}");
        insta::assert_snapshot!("picker_untested_claude_80x24", s);
        insta::assert_snapshot!("picker_untested_claude_120x40", text(&m, 120, 40));
    }

    #[test]
    fn the_picker_shows_claude_dimmed_with_an_untested_srt() {
        let m = picker("0.0.84", "2.1.355");
        let s = text(&m, 120, 40);
        assert!(
            s.contains("Claude Code · not offered: srt 0.0.84 isn't the tested 0.0.83."),
            "{s}"
        );
        assert!(styled(&m, "Claude Code · not offered", Modifier::DIM));
        insta::assert_snapshot!("picker_untested_srt_80x24", text(&m, 80, 24));
        insta::assert_snapshot!("picker_untested_srt_120x40", s);
    }

    #[test]
    fn the_status_line_names_the_picked_agent_and_where_it_runs() {
        let mut m = model();
        m.runs_where = igris_core::runs_where;
        update(
            &mut m,
            Msg::Offers(crate::app::tests::offers("0.0.83", "2.1.355")),
        );
        let s = text(&m, 120, 40);
        assert!(s.contains("Build · claude "), "{s}");
        assert!(s.contains("app · sandboxed (srt)"), "{s}");
    }
}
