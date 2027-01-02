//! `view` draws the model and nothing else.

use igris_contracts::{AgentKind, Mode, Overall, TaskState, TaskSummary};
use igris_core::text::clean;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table};

use unicode_width::UnicodeWidthChar;

use crate::app::{
    Focus, Hint, Model, Overlay, QuitButton, Task, closes_tab, going, next_waiting_tab,
};
use crate::cards::{self, Shown};
use crate::diff::{Diff, Kind, SIDE};
use crate::log::{Entry, Log, Who};
use crate::pane;
use crate::wordmark;

/// The smallest window the screens are laid out for.
pub const MIN: (u16, u16) = (80, 24);
/// From this width, Home shows the selected task beside the list.
pub const WIDE: u16 = 110;
/// The list's column for a task's name, and how far long names widen it where there is room.
const NAME: (u16, u16) = (24, 48);
/// What the longest state about landing needs: in full, and beside the pane.
const STATE: (u16, u16) = (33, 25);
/// The columns a name has in a tab.
const TAB: usize = 14;
/// The fewest columns of a name a card's title keeps, whatever it asks.
const CARD_NAME: usize = 8;
/// Rows a focused card leaves for the task list, or for the log or diff it is about.
const KEEP: u16 = 5;
/// The input box's largest height, which the Home wordmark is placed to clear.
const INPUT_MAX: u16 = 5;
pub(crate) const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const ATTENTION: Color = Color::Rgb(0xe8, 0x50, 0x4c);
/// What has focus or is shown. One of the terminal's own colours, so its theme decides; a mark,
/// bold or reverse always goes with it.
const ACCENT: Color = Color::Magenta;
/// The tab shown, the selected task, the button or row picked.
pub(crate) const SHOWN: Style = Style::new()
    .fg(ACCENT)
    .add_modifier(Modifier::BOLD.union(Modifier::REVERSED))
    .remove_modifier(Modifier::DIM);
/// A hint: its key and what that does.
type Keys<'a> = (&'a str, &'a str);

/// A window in which none of the screen is drawn.
pub fn too_small(size: (u16, u16)) -> bool {
    size.0 < MIN.0 || size.1 < MIN.1
}

pub fn view(m: &Model, f: &mut Frame) {
    let area = f.area();
    if too_small((area.width, area.height)) {
        let text = format!(
            "IGris needs a window of at least {}×{}.\nThis one is {}×{}.\n\
             Ctrl+C leaves; your tasks go on.",
            MIN.0, MIN.1, area.width, area.height
        );
        let [mid] = Layout::vertical([Constraint::Length(3)])
            .flex(Flex::Center)
            .areas(area);
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center), mid);
        return;
    }
    let card = card_box(m, area);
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
    let home = split(m, area);
    let rule = "─".repeat(area.width as usize);
    header(m, f, head);
    f.render_widget(Line::from(rule.as_str()), rule1);
    match &m.active {
        None if m.tasks.is_empty() => logo(f, body, area),
        None if let Some([list, pane]) = home => {
            task_list(m, f, list, true);
            pane::draw(m, f, pane, card.as_ref().map_or(0, |c| c.height));
        }
        None => task_list(m, f, body, false),
        Some(id) => {
            let shown: Vec<&Task> = m.tasks.iter().filter(|t| t.s.id == *id).collect();
            let [line, back, log] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(body);
            task_rows(m, f, line, &shown, None);
            f.render_widget(Line::styled(" tab: back to the task list", DIM), back);
            let agent = shown
                .first()
                .map_or("agent".into(), |t| agent_name(&t.s.agent));
            if let Some(l) = m.logs.get(id) {
                log_view(f, log, l, &agent);
            }
        }
    }
    if let Some(c) = card {
        let at = home.map_or(card_area, |[_, p]| pane::areas(p, c.height).card);
        draw_card(f, at, c);
    }
    let shown: Vec<Line> = notice_rows(m, area.width)
        .into_iter()
        .chain(waiting_line(m, area))
        .map(|r| Line::styled(format!(" {r}"), Style::new().fg(ATTENTION)))
        .collect();
    f.render_widget(Paragraph::new(shown), notice);
    let typing = m.focus == Focus::Input && !covered(m);
    let bar_style = if typing {
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let [bar, text] = Layout::horizontal([Constraint::Length(3), Constraint::Fill(1)]).areas(input);
    f.render_widget(
        Paragraph::new(vec![Line::from(" ▎"); usize::from(input.height)]).style(bar_style),
        bar,
    );
    f.render_widget(&m.input, text);
    status_line(m, f, status);
    f.render_widget(Line::from(rule.as_str()), rule2);
    f.render_widget(hint(m, usize::from(hints.width), home.is_some()), hints);
    if let Some(o) = &m.overlay {
        overlay(m, f, area, o);
    }
    if let Some(q) = &m.quit {
        quit_dialog(m, f, area, q.pick);
    }
    if let Some(p) = &m.picker {
        picker(m, f, area, p.at);
    }
}

/// The keys that work now, those most likely wanted first, the way out last; or what a key just
/// pressed needs to take effect.
fn hint(m: &Model, width: usize, beside: bool) -> Line<'static> {
    match m
        .hint
        .filter(|_| !covered(m) && !matches!(m.focus, Focus::Card(_)))
    {
        Some(Hint::StopAgain) => {
            return Line::from(" Press Esc again to stop this task (Stop task).");
        }
        Some(Hint::QuitAgain) => return Line::from(" Press Ctrl+C again to quit."),
        Some(Hint::NoSuspend) => {
            return Line::from(" Ctrl+Z does nothing yet; suspend comes in a later version.");
        }
        None => {}
    }
    hint_line(&hint_groups(m, beside), width)
}

fn hint_groups(m: &Model, beside: bool) -> Vec<Vec<Keys<'static>>> {
    const QUIT: Keys = ("ctrl+c", "twice to quit");
    const GO_TO_CARD: Keys = ("ctrl+n", "go to card");
    const NEXT_CARD: Keys = ("ctrl+n", "next card");
    const TABS: Keys = ("ctrl+←/→", "tabs");
    let pick = |picked: bool| {
        let (pick, confirm) = (("←/→", "or a letter picks"), ("↵", "confirm"));
        if picked {
            vec![confirm, pick]
        } else {
            vec![pick, confirm]
        }
    };
    if let Some(q) = &m.quit {
        return vec![pick(q.pick.is_some()), vec![("esc", "stays")]];
    }
    if m.picker.is_some() {
        return vec![vec![("↑/↓", "move"), ("↵", "pick"), ("esc", "close")]];
    }
    if let Some(o) = &m.overlay {
        let files = has_files(o).then_some(("n/p", "next/previous file"));
        return vec![
            files.into_iter().collect(),
            vec![("↑/↓ pgup/pgdn", "scroll"), ("home/end", "")],
            vec![("esc", "close")],
        ];
    }
    let has_cards = !cards::visible(m).is_empty();
    let others_wait = next_waiting_tab(m).is_some();
    if matches!(m.focus, Focus::Card(_)) {
        let other = if others_wait {
            NEXT_CARD
        } else {
            ("↑/↓", "other cards")
        };
        let back = ("esc", "back to the input");
        return vec![pick(m.pick.is_some()), vec![other], vec![back]];
    }
    // A card waits for an answer; text already typed is sent first.
    let card_first = has_cards && m.input.is_empty();
    if m.active.is_some() {
        // A task tab offers only what works now (D120): a message needs its running agent, a
        // stop a task that is still going.
        let (card, message) = (
            has_cards.then_some(GO_TO_CARD),
            m.can_message().then_some(("↵", "message")),
        );
        let first = if card_first {
            [card, message]
        } else {
            [message, card]
        };
        let rest = [
            (!has_cards && others_wait).then_some(NEXT_CARD),
            m.can_stop().then_some(("esc", "twice: stop task")),
            (!has_cards && !others_wait).then_some(("pgup/pgdn", "scroll")),
        ];
        return vec![
            first.into_iter().flatten().collect(),
            rest.into_iter().flatten().collect(),
            vec![QUIT],
        ];
    }
    if m.focus == Focus::Tasks {
        let mut keys = vec![("↑/↓", "select")];
        keys.extend(beside.then_some(("←/→", "activity/diff")));
        keys.extend([("↵", "open"), ("type", "a new task")]);
        let card = has_cards.then_some(GO_TO_CARD);
        return vec![
            card.into_iter().collect(),
            keys,
            vec![QUIT],
            vec![("esc", "input")],
        ];
    }
    let to_tasks = (!m.tasks.is_empty()).then_some(("tab", "tasks"));
    if has_cards {
        let mut card = vec![GO_TO_CARD];
        card.extend(to_tasks);
        let send = vec![("↵", "send")];
        let [first, second] = if card_first {
            [card, send]
        } else {
            [send, card]
        };
        return vec![first, second, vec![TABS], vec![QUIT]];
    }
    let send = match to_tasks {
        Some(tasks) => vec![("↵", "new task"), tasks],
        None => vec![("↵", "send"), ("alt+↵", "new line")],
    };
    let modes = !igris_core::read_only_modes(&m.agent).is_empty();
    let mut more = vec![];
    more.extend(modes.then_some(("shift+tab", "mode")));
    more.push(TABS);
    vec![send, more, vec![QUIT]]
}

/// The hints in one line, keys bold and labels dim. The last one always shows; of the others, as
/// many as fit before it, each whole.
fn hint_line(groups: &[Vec<Keys<'static>>], width: usize) -> Line<'static> {
    // Each with what goes before it: groups are further apart than the keys in them.
    let mut hints: Vec<(&str, Keys)> = groups
        .iter()
        .flat_map(|g| {
            let seps = std::iter::once(" │ ").chain(std::iter::repeat(" · "));
            seps.zip(g.iter().copied())
        })
        .collect();
    let Some(last) = hints.pop() else {
        return Line::default();
    };
    let wide = |(sep, (key, label)): &(&str, Keys)| {
        cols(sep) + cols(key) + cols(label) + usize::from(!label.is_empty())
    };
    let mut used = wide(&last);
    let fit = hints.iter().take_while(|h| {
        used += wide(h);
        // The first has one space before it, not a separator.
        used <= width + 2
    });
    let mut line = Line::from(" ");
    for (i, (sep, (key, label))) in fit.chain([&last]).enumerate() {
        if i > 0 {
            line.push_span(Span::styled(*sep, DIM));
        }
        let bold = Style::new().add_modifier(Modifier::BOLD);
        line.push_span(Span::styled(*key, bold));
        if !label.is_empty() {
            line.push_span(Span::styled(format!(" {label}"), DIM));
        }
    }
    line
}

fn has_files(o: &Overlay) -> bool {
    o.diff.as_ref().is_some_and(Diff::has_files)
}

/// The overlay's box: the whole screen above the hint line, so nothing beneath shows through.
/// Then, inside its border, the diff's file list (empty when it isn't beside it) and the text.
fn overlay_areas(area: Rect, o: &Overlay) -> [Rect; 3] {
    let box_area = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    let side = match &o.diff {
        Some(d) if d.beside => SIDE,
        _ => 0,
    };
    let widths = [Constraint::Length(side), Constraint::Fill(1)];
    let inner = Block::bordered().inner(box_area);
    let [list, text] = Layout::horizontal(widths).areas(inner);
    [box_area, list, text]
}

fn overlay(m: &Model, f: &mut Frame, area: Rect, o: &Overlay) {
    let [box_area, list, text] = overlay_areas(area, o);
    f.render_widget(Clear, box_area);
    let end = (o.top + usize::from(text.height)).min(o.lines.len());
    let lines = format!(
        " lines {}–{end} of {} ",
        (o.top + 1).min(end),
        o.lines.len()
    );
    let room = usize::from(box_area.width).saturating_sub(lines.chars().count() + 5);
    let place = o.diff.as_ref().and_then(|d| d.place(room));
    let title = match &o.log {
        Some(task) => {
            let room = usize::from(box_area.width).saturating_sub(cols("┌  · log · esc closes ┐"));
            format!("{} · log", name(m, task, room))
        }
        None => o.title.clone(),
    };
    let block = Block::bordered()
        .title(format!(" {title} · esc closes "))
        .title_bottom(match place {
            Some(p) => format!("{lines}· {p} "),
            None => lines,
        });
    f.render_widget(block, box_area);
    for (i, (l, area)) in o.lines.iter().skip(o.top).zip(text.rows()).enumerate() {
        match &o.diff {
            Some(d) => diff_row(f, area, d, o.top + i, l),
            None => f.render_widget(Line::from(l.as_str()), area),
        }
    }
    if let Some(d) = o.diff.as_ref().filter(|d| d.beside) {
        f.render_widget(Block::new().borders(Borders::RIGHT), list);
        let list = Rect {
            width: list.width.saturating_sub(2),
            ..list
        };
        let mut rows = list.rows();
        if let Some(title) = rows.next() {
            f.render_widget(Line::styled(d.list_title(), DIM), title);
        }
        let height = usize::from(list.height).saturating_sub(1);
        for (i, area) in d.list_rows(height).zip(rows) {
            listed(f, area, d, i);
        }
    }
}

/// A row of the diff: its line numbers, then its text; a tint goes to the window's edge.
pub(crate) fn diff_row(f: &mut Frame, area: Rect, d: &Diff, i: usize, text: &str) {
    let Some(r) = d.rows.get(i) else { return };
    if let Kind::Listed(i) = r.kind {
        return listed(f, area, d, i);
    }
    let widths = [
        Constraint::Length(r.gutter.len() as u16),
        Constraint::Fill(1),
    ];
    let [gutter, code] = Layout::horizontal(widths).areas(area);
    f.render_widget(Line::styled(r.gutter.as_str(), DIM), gutter);
    f.render_widget(Line::styled(text, r.kind.style()), code);
    if !r.strong.is_empty() {
        let part = Rect {
            x: code.x + r.strong.start,
            width: r.strong.len() as u16,
            ..code
        };
        f.buffer_mut()
            .set_style(part.intersection(code), r.kind.strong());
    }
}

/// A file in the diff's list; the one being read stands out.
fn listed(f: &mut Frame, area: Rect, d: &Diff, i: usize) {
    let here = d.at == Some(i);
    let style = if here { SHOWN } else { Style::new() };
    let text = d.listed(i, usize::from(area.width), here);
    f.render_widget(Line::styled(text, style), area);
}

/// The diff's file listed at this point of the screen, if any: where a click goes.
pub fn file_at(m: &Model, column: u16, row: u16) -> Option<usize> {
    let area = Rect::new(0, 0, m.size.0, m.size.1);
    if area.width < MIN.0 || area.height < MIN.1 || m.quit.is_some() {
        return None;
    }
    let o = m.overlay.as_ref()?;
    let d = o.diff.as_ref()?;
    let [_, list, text] = overlay_areas(area, o);
    let at = Position::new(column, row);
    if list.contains(at) {
        // The list's title comes first.
        let i = usize::from(row - list.y).checked_sub(1)?;
        return d
            .list_rows(usize::from(list.height).saturating_sub(1))
            .nth(i);
    }
    let i = text
        .contains(at)
        .then(|| o.top + usize::from(row - text.y))?;
    match d.rows.get(i)?.kind {
        Kind::Listed(i) => Some(i),
        _ => None,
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
                    if i == at { SHOWN } else { Style::new() },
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
        let going = m.tasks.iter().filter(|t| going(t.s.state));
        lines.extend(named(m, going.map(|t| t.s.id.as_str()).collect()));
    }
    if cards > 0 {
        lines.push(Line::from(if cards == 1 {
            "1 card waits for you; it stays open.".to_owned()
        } else {
            format!("{cards} cards wait for you; they stay open.")
        }));
        lines.extend(named(m, cards::tasks(m)));
    }
    if running == 0 {
        lines.push(Line::from(
            "Nothing is running. Stopping the core keeps your tasks and cards for next time.",
        ));
    }
    lines.push(Line::from(""));
    let mut row: Vec<Span> = vec![];
    for b in m.quit_buttons() {
        let style = if pick == Some(b) { SHOWN } else { Style::new() };
        row.push(Span::styled(format!("[{}] {}", b.key(), b.label()), style));
        row.push(Span::raw("  "));
    }
    lines.push(Line::from(row));
    dialog(f, area, " Quit IGris? ", lines);
}

/// The quit dialog's rows for these tasks: the first few by name, then how many more.
fn named(m: &Model, ids: Vec<&str>) -> Vec<Line<'static>> {
    let shown = if ids.len() > QUIT_NAMES {
        QUIT_NAMES - 1
    } else {
        ids.len()
    };
    let room = usize::from(DIALOG - 2 - 2);
    let mut rows: Vec<Line> = ids[..shown]
        .iter()
        .map(|id| Line::styled(format!("  {}", name(m, id, room)), DIM))
        .collect();
    if shown < ids.len() {
        rows.push(Line::styled(
            format!("  and {} more", ids.len() - shown),
            DIM,
        ));
    }
    rows
}

/// Rows the quit dialog names tasks on, for those running and for those with a card.
const QUIT_NAMES: usize = 4;
/// A dialog's width; the smallest window has room for it.
const DIALOG: u16 = 72;

/// A box with a thick border centred over the screen, its lines wrapped.
fn dialog(f: &mut Frame, area: Rect, title: &str, lines: Vec<Line>) {
    let width = area.width.saturating_sub(4).min(DIALOG);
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
        .border_style(ACCENT)
        .title(title);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .block(block),
        mid,
    );
}

fn input_rows(m: &Model) -> u16 {
    m.input.lines().len().clamp(1, usize::from(INPUT_MAX)) as u16
}

/// Whether the list has the selected task's pane beside it.
fn wide_home(m: &Model, area: Rect) -> bool {
    let fits = area.width >= WIDE && area.height >= MIN.1;
    fits && m.active.is_none() && !m.tasks.is_empty()
}

/// A wide Home's list and the selected task's pane, each as high as the body.
fn split(m: &Model, area: Rect) -> Option<[Rect; 2]> {
    let widths = [Constraint::Length(list_width(m, area)), Constraint::Fill(1)];
    wide_home(m, area).then(|| Layout::horizontal(widths).areas(rows(m, area, None)[2]))
}

/// What a task's name, its mark and the longest state need; always less than half the window.
/// Where they don't fit, a long name gives way first.
fn list_width(m: &Model, area: Rect) -> u16 {
    let state = short_state_width(m);
    let most = area.width.saturating_sub(1) / 2;
    (beside_name_width(m, most, state) + 5 + state).min(most)
}

fn short_state_width(m: &Model) -> u16 {
    let longest = m.tasks.iter().map(|t| cols(&short_words(m, &t.s))).max();
    // No window is so wide, and the sums with it stay in range.
    longest.unwrap_or(0).clamp("Status".len(), 1000) as u16
}

/// The name's column in a list this wide beside the pane. The rest is the mark, the state, and
/// a space after each column; a state that names a long parent takes no more than the others.
fn beside_name_width(m: &Model, width: u16, state: u16) -> u16 {
    name_width(m, width.saturating_sub(5 + state.min(STATE.1)))
}

/// The column the longest name needs, within `room` where that is more than the least.
fn name_width(m: &Model, room: u16) -> u16 {
    let longest = m.tasks.iter().map(|t| cols(&title(t))).max().unwrap_or(0);
    // Names alike grow by the end of their ids.
    let mut seen = std::collections::HashSet::new();
    let mut open = m.tasks.iter().filter(|t| !closes_tab(t.s.state));
    let alike = open.any(|t| !t.s.title.is_empty() && !seen.insert(&t.s.title));
    let need = longest + if alike { 5 } else { 0 };
    let need = need.clamp(NAME.0.into(), NAME.1.into()) as u16;
    need.min(room.max(NAME.0))
}

/// The pane of a wide Home as drawn; `None` while it isn't on the screen or something is over it.
pub fn pane_areas(m: &Model) -> Option<pane::Areas> {
    let area = Rect::new(0, 0, m.size.0, m.size.1);
    let [_, pane] = split(m, area)?;
    let card = card_box(m, area).map_or(0, |c| c.height);
    Some(pane::areas(pane, card))
}

/// On a wide Home, where the pane shows only its own task's card: that others wait.
fn waiting_line(m: &Model, area: Rect) -> Option<String> {
    let n = if wide_home(m, area) {
        cards::elsewhere(m)
    } else {
        0
    };
    match n {
        0 => None,
        1 => Some("1 task waits for you · Ctrl+N goes to it".into()),
        n => Some(format!("{n} tasks wait for you · Ctrl+N goes to them")),
    }
}

/// The screen's rows, top to bottom; the card's height comes from its box, none when the card
/// is in the pane.
fn rows(m: &Model, area: Rect, card: Option<&CardBox>) -> [Rect; 9] {
    let card = card.filter(|_| !wide_home(m, area));
    let notice = notice_rows(m, area.width).len() + usize::from(waiting_line(m, area).is_some());
    Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(card.map_or(0, |c| c.height)),
        Constraint::Length(notice as u16),
        Constraint::Length(input_rows(m)),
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

/// The card drawn at this point of the screen, if any: what a click focuses.
pub fn card_at(m: &Model, column: u16, row: u16) -> Option<String> {
    let area = Rect::new(0, 0, m.size.0, m.size.1);
    if area.width < MIN.0 || area.height < MIN.1 || m.overlay.is_some() {
        return None;
    }
    let card = card_box(m, area)?;
    let at = match split(m, area) {
        Some([_, pane]) => pane::areas(pane, card.height).card,
        None => rows(m, area, Some(&card))[3],
    };
    at.contains(Position::new(column, row)).then_some(card.id)
}

/// Whether a dialog, or a text over the whole screen, is open.
pub fn covered(m: &Model) -> bool {
    m.overlay.is_some() || m.quit.is_some() || m.picker.is_some()
}

/// Rows a task takes in Home's list: one where the list is alone; beside the pane two, and an
/// empty one after them while all tasks fit so in a list this high.
fn task_height(m: &Model, height: u16, beside: bool) -> u16 {
    match beside {
        true if m.tasks.len() * 3 <= usize::from(height) + 1 => 3,
        true => 2,
        false => 1,
    }
}

/// Home's list as drawn, below its title, the first task in it, and the rows each has; `None`
/// while it isn't on the screen or something is over it.
pub fn list_rows(m: &Model) -> Option<(Rect, usize, u16)> {
    let area = Rect::new(0, 0, m.size.0, m.size.1);
    if area.width < MIN.0 || area.height < MIN.1 || covered(m) {
        return None;
    }
    if m.active.is_some() || m.tasks.is_empty() {
        return None;
    }
    let home = split(m, area);
    let beside = home.is_some();
    let body = match home {
        Some([list, _]) => list,
        None => rows(m, area, card_box(m, area).as_ref())[2],
    };
    let list = Rect {
        y: body.y + 1,
        height: body.height.saturating_sub(1),
        ..body
    };
    let each = task_height(m, list.height, beside);
    Some((list, list_from(m, list.height, beside), each))
}

/// The place in Home's list at this point of the screen; the empty row after a task is still
/// its own, and past the last task, one that is empty.
pub fn task_at(m: &Model, column: u16, row: u16) -> Option<usize> {
    let (list, from, each) = list_rows(m)?;
    list.contains(Position::new(column, row))
        .then(|| from + usize::from((row - list.y) / each))
}

/// The first task to draw in a list this high: as before, unless the selected one would be off
/// the screen or rows would be left empty.
fn list_from(m: &Model, height: u16, beside: bool) -> usize {
    // Those that show whole; half of one more may show below them. The last needs no empty row.
    let each = task_height(m, height, beside);
    let fit = usize::from((height + u16::from(each == 3)) / each).max(1);
    let at = m
        .selected_task()
        .filter(|_| beside || m.focus == Focus::Tasks)
        .and_then(|s| m.tasks.iter().position(|t| t.s.id == s.s.id))
        .unwrap_or(0);
    m.list_top
        .min(m.tasks.len().saturating_sub(fit))
        .max((at + 1).saturating_sub(fit))
        .min(at)
}

/// Rows of the card's text on the screen, and rows it has: what scrolling it needs.
pub fn card_rows(m: &Model) -> Option<(usize, usize)> {
    let c = card_box(m, Rect::new(0, 0, m.size.0, m.size.1))?;
    Some((c.rows, c.body.len()))
}

struct CardBox {
    id: String,
    title: String,
    /// All of the card's text, cut to the width; `rows` of it show, from `top`.
    body: Vec<String>,
    top: usize,
    rows: usize,
    /// Always on the screen, below the text.
    buttons: Vec<Line<'static>>,
    focused: bool,
    more: usize,
    height: u16,
}

/// The card shown: the focused one, else `cards::lead`; and how many more there are. On a wide
/// Home it is in the selected task's pane, and only that task's shows before one has focus;
/// elsewhere it is above the input. Text too long for its place scrolls, so the buttons never
/// leave the screen.
fn card_box(m: &Model, area: Rect) -> Option<CardBox> {
    let home = split(m, area).map(|[_, p]| pane::inner(p));
    let shown = cards::visible(m);
    let focused_id = match &m.focus {
        Focus::Card(id) => Some(id.clone()),
        Focus::Input | Focus::Tasks => None,
    };
    let s: Shown = match &focused_id {
        Some(id) => *shown.iter().find(|s| s.id() == *id)?,
        None if home.is_some() && !cards::waiting(m, &m.selected_task()?.s.id) => return None,
        None => *shown.get(cards::lead(m, &shown))?,
    };
    let focused = focused_id.is_some();
    let width = home.map_or(area.width, |p| p.width);
    let inner = usize::from(width.saturating_sub(4)).max(1);
    let (title, text) = cards::content(m, &s);
    // A long name gives way to what the card says after it.
    let whole = name(m, s.task(), usize::MAX);
    let says = cols(&title) - cols(&whole);
    let room = usize::from(width.saturating_sub(2)).saturating_sub(says);
    let title = title.replacen(&whole, &name(m, s.task(), room.max(CARD_NAME)), 1);
    let body: Vec<String> = text.iter().flat_map(|l| wrap(l, inner)).collect();
    // Buttons, packed into rows; the picked one stands out.
    let mut buttons: Vec<Line> = vec![];
    let mut row: Vec<Span> = vec![];
    let mut used = 0;
    for b in cards::buttons(m, &s) {
        let text = format!("[{}] {}", b.key(), b.label());
        let w = text.chars().count() + 2;
        if used + w > inner && !row.is_empty() {
            buttons.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        let style = if focused && m.pick == Some(b) {
            SHOWN
        } else {
            Style::new()
        };
        row.push(Span::styled(text, style));
        row.push(Span::raw("  "));
        used += w;
    }
    if !row.is_empty() {
        buttons.push(Line::from(row));
    }
    let more = shown.len() - 1;
    // The border, the blank row above the buttons, the buttons and the "more" row.
    let fixed = 3 + buttons.len() + usize::from(more > 0);
    // What the header, input, status, rules, hints and notice leave, or the pane. A few rows
    // stay for the task list or log, unless the text would get none.
    let (free, keep) = match home {
        // Half stays for the log or diff until the card itself is being read.
        Some(p) => {
            let below = p.height.saturating_sub(pane::HEAD);
            let half = if focused { 0 } else { below / 2 };
            (p.height, pane::HEAD + half.max(KEEP))
        }
        None => {
            let chrome = 5 + input_rows(m) + notice_rows(m, area.width).len() as u16;
            (area.height.saturating_sub(chrome), KEEP)
        }
    };
    let room = usize::from(free)
        .saturating_sub(usize::from(keep) + fixed)
        .max(1);
    let rows = body.len().min(room);
    Some(CardBox {
        id: s.id(),
        title,
        top: if focused {
            m.card_top.min(body.len() - rows)
        } else {
            0
        },
        rows,
        body,
        buttons,
        focused,
        more,
        height: (fixed + rows) as u16,
    })
}

fn draw_card(f: &mut Frame, area: Rect, c: CardBox) {
    let [card, more] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(c.more > 0)),
    ])
    .areas(area);
    let total = c.body.len();
    let cut = c.rows < total;
    let lines = format!("lines {}–{} of {total}", c.top + 1, c.top + c.rows);
    let foot = match (c.focused, cut) {
        (true, true) => format!(" tab: log · {lines} · pgup/pgdn scroll "),
        (true, false) => " tab: log ".into(),
        (false, true) => format!(" {lines} · ctrl+n to review "),
        (false, false) => String::new(),
    };
    let foot_style = if cut {
        Style::new().fg(ATTENTION)
    } else {
        Style::new()
    };
    let (border, border_style) = if c.focused {
        (BorderType::Thick, Style::new().fg(ACCENT))
    } else {
        (BorderType::Plain, Style::new())
    };
    let block = Block::bordered()
        .title(c.title)
        .title_bottom(Line::styled(foot, foot_style))
        .border_type(border)
        .border_style(border_style);
    let mut text: Vec<Line> = c
        .body
        .into_iter()
        .skip(c.top)
        .take(c.rows)
        .map(Line::from)
        .collect();
    text.push(Line::from(""));
    text.extend(c.buttons);
    f.render_widget(Paragraph::new(text).block(block), card);
    if c.more > 0 {
        f.render_widget(
            Line::from(format!(" and {} more · ctrl+n, then ↑/↓", c.more)),
            more,
        );
    }
}

fn header(m: &Model, f: &mut Frame, area: Rect) {
    let mut spans = vec![Span::raw(format!(" IGris {}   ", m.version))];
    let home = if m.active.is_none() {
        SHOWN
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
        .map(|t| (t, format!("{} ", called(m, t, TAB))))
        .collect();
    let is_active = |t: &Task| m.active.as_ref() == Some(&t.s.id);
    let widths: Vec<usize> = open
        .iter()
        .map(|(t, label)| 2 + cols(label) + cols(glyph(t.s.state)))
        .collect();
    let used: usize = spans.iter().map(Span::width).sum();
    let (from, to) = tab_window(
        &widths,
        open.iter().position(|(t, _)| is_active(t)),
        usize::from(tabs.width).saturating_sub(used),
    );
    spans.extend(left_out(&open[..from], format!("‹{from}")));
    for (t, label) in &open[from..to] {
        let style = if is_active(t) { SHOWN } else { Style::new() };
        let needs = if t.s.needs_you {
            style.fg(ATTENTION)
        } else {
            style
        };
        // The one shown keeps the accent, and its mark the red.
        let name = if is_active(t) { style } else { needs };
        spans.push(Span::raw("  "));
        spans.push(Span::styled(label.clone(), name));
        spans.push(Span::styled(glyph(t.s.state), needs));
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

/// Home's tasks. The selected one is marked beside its detail (`beside`) or while the list has
/// focus, and stays on the screen however long the list is.
fn task_list(m: &Model, f: &mut Frame, area: Rect, beside: bool) {
    let [title, list] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let label = format!("Tasks ({})", m.tasks.len());
    let right = |s| Cell::from(Line::from(s).right_aligned());
    let mut headings = vec![
        Cell::from(""),
        Cell::from(format!("{label:<11} Tab / click")),
        Cell::from("Status"),
    ];
    if !beside {
        headings.insert(2, Cell::from("Mode"));
        headings.extend([right("Time"), right("Cost")]);
    }
    let header = Table::new(
        [Row::new(headings).style(DIM)],
        task_widths(m, area.width, beside),
    );
    f.render_widget(header, title);
    let selected = m
        .selected_task()
        .filter(|_| beside || m.focus == Focus::Tasks)
        .map(|t| t.s.id.as_str());
    let from = list_from(m, list.height, beside);
    // One more than fits whole: its first row may show.
    let show = usize::from(list.height / task_height(m, list.height, beside)) + 1;
    let tasks: Vec<&Task> = m.tasks.iter().skip(from).take(show).collect();
    if beside {
        task_pairs(m, f, list, &tasks, selected);
    } else {
        task_rows(m, f, list, &tasks, selected);
    }
}

/// Each task on one row, with all its facts.
fn task_rows(m: &Model, f: &mut Frame, list: Rect, tasks: &[&Task], selected: Option<&str>) {
    let right = |s: String| Cell::from(Line::from(s).alignment(Alignment::Right));
    let widths = task_widths(m, list.width, false);
    let (name, state) = (
        full_name_width(m, list.width),
        full_state_width(m, list.width),
    );
    let rows = tasks.iter().map(|t| {
        let here = selected == Some(t.s.id.as_str());
        let style = if here { SHOWN } else { task_style(t) };
        Row::new(vec![
            Cell::from(mark(t, here)).style(style),
            Cell::from(called(m, t, name.into())),
            Cell::from(mode(t.s.mode)),
            Cell::from(clip(&state_words(m, &t.s), state.into())).style(style),
            right(elapsed(m, t)),
            right(cost(t.s.cost_usd, t.s.cost_estimate)),
        ])
        .style(if here { SHOWN } else { Style::new() })
    });
    f.render_widget(Table::new(rows, widths), list);
}

/// Each task on two rows beside the pane, which has the rest: its name and state, then, dimmed,
/// its agent, its time and the size of its change.
fn task_pairs(m: &Model, f: &mut Frame, list: Rect, tasks: &[&Task], selected: Option<&str>) {
    let columns = Layout::horizontal(task_widths(m, list.width, true)).spacing(1);
    let apart = task_height(m, list.height, true) == 3;
    let mut rows = list.rows();
    for t in tasks {
        let here = selected == Some(t.s.id.as_str());
        let Some(first) = rows.next() else { return };
        let [at_mark, at_name, at_state] = columns.areas(first);
        f.render_widget(Line::styled(mark(t, here), task_style(t)), at_mark);
        f.render_widget(Line::from(called(m, t, at_name.width.into())), at_name);
        // The last column is the space before the pane.
        let words = clip(
            &short_words(m, &t.s),
            at_state.width.saturating_sub(1).into(),
        );
        f.render_widget(Line::styled(words, task_style(t)), at_state);
        if here {
            // Over both rows, and over the state's own colour: one solid block.
            let block = Rect { height: 2, ..first };
            f.buffer_mut().set_style(block.intersection(list), SHOWN);
        }
        let Some(second) = rows.next() else { return };
        let facts = pair_facts(m, t, list.width.saturating_sub(4).into());
        let style = if here { SHOWN } else { DIM };
        f.render_widget(Line::styled(format!("   {facts}"), style), second);
        if apart {
            rows.next();
        }
    }
}

/// A task's second row; a long agent's name gives way to the rest.
fn pair_facts(m: &Model, t: &Task, room: usize) -> String {
    let mut rest = String::new();
    let time = elapsed(m, t);
    if !time.is_empty() {
        rest.push_str(&format!(" · {time}"));
    }
    if let Some((_, view)) = cards::land(m, &t.s.id) {
        let (added, removed) = (view.stat.insertions, view.stat.deletions);
        rest.push_str(&format!(" · +{added} -{removed}"));
    }
    let agent = clip(&agent_name(&t.s.agent), room.saturating_sub(cols(&rest)));
    agent + &rest
}

fn mark(t: &Task, here: bool) -> String {
    format!("{}{}", if here { "›" } else { " " }, glyph(t.s.state))
}

/// What a one-row list leaves for names and states: all but the mark, mode, time, cost and the
/// space between columns.
fn full_room(width: u16) -> u16 {
    width.saturating_sub(2 + 6 + 7 + 8 + 5)
}

fn full_name_width(m: &Model, width: u16) -> u16 {
    name_width(m, full_room(width).saturating_sub(STATE.0))
}

fn full_state_width(m: &Model, width: u16) -> u16 {
    full_room(width).saturating_sub(full_name_width(m, width))
}

/// The columns of a list this wide; `short` is the one beside the pane.
fn task_widths(m: &Model, width: u16, short: bool) -> Vec<Constraint> {
    let mark = Constraint::Length(2);
    if short {
        let name = beside_name_width(m, width, short_state_width(m));
        return vec![mark, Constraint::Length(name), Constraint::Fill(1)];
    }
    vec![
        mark,
        Constraint::Length(full_name_width(m, width)),
        Constraint::Length(6),
        Constraint::Fill(1),
        Constraint::Length(7),
        Constraint::Length(8),
    ]
}

pub(crate) fn task_style(t: &Task) -> Style {
    if t.s.needs_you || t.s.state == TaskState::Failed || t.s.overall == Some(Overall::Failed) {
        return Style::new().fg(ATTENTION);
    }
    match t.s.state {
        TaskState::Ready
            if t.s.final_commit.is_some() && t.s.overall == Some(Overall::Verified) =>
        {
            Style::new().fg(Color::Green)
        }
        TaskState::Running | TaskState::Checking | TaskState::Reviewing => {
            Style::new().fg(Color::Cyan)
        }
        _ => Style::new(),
    }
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

pub(crate) fn cols(s: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(s)
}

/// `s`, or its start and a … when it has more than `w` columns.
pub(crate) fn clip(s: &str, w: usize) -> String {
    if cols(s) <= w {
        return s.to_owned();
    }
    wrap(s, w.saturating_sub(1)).next().unwrap_or_default() + "…"
}

/// A task's title, cleaned, or its id when it has none that shows.
pub(crate) fn title(t: &Task) -> String {
    let title = clean(t.s.title.trim());
    if cols(&title) == 0 {
        clean(&t.s.id)
    } else {
        title
    }
}

/// `title` in at most `w` columns. Where it would look like another open task's, it ends with
/// the end of its id, as an id that is cut does.
fn called(m: &Model, t: &Task, w: usize) -> String {
    let title = title(t);
    let cut = cols(&title) > w;
    let (_, end) = t.s.id.rsplit_once('-').unwrap_or(("", &t.s.id));
    if title == clean(&t.s.id) {
        let end = format!("-{}", clean(end));
        return match title.strip_suffix(&end) {
            Some(start) if cut => keep_end(start, &end, w),
            _ => clip(&title, w),
        };
    }
    let short = clip(&title, w);
    let start = short.strip_suffix('…').unwrap_or(&short);
    let same = |o: &Task| {
        o.s.id != t.s.id
            && !closes_tab(o.s.state)
            && (o.s.title == t.s.title
                || cut && o.s.title.starts_with(start) && cols(&o.s.title) > w)
    };
    if closes_tab(t.s.state) || !m.tasks.iter().any(same) {
        return short;
    }
    keep_end(&title, &format!(" {}", clean(end)), w)
}

/// `called`, for a task by its id: one not listed yet has only that.
pub(crate) fn name(m: &Model, task: &str, w: usize) -> String {
    match m.tasks.iter().find(|t| t.s.id == task) {
        Some(t) => called(m, t, w),
        None => clip(&clean(task), w),
    }
}

/// Both, the start cut so that the end shows whole.
fn keep_end(start: &str, end: &str, w: usize) -> String {
    clip(start, w.saturating_sub(cols(end))) + end
}

/// The end of `s` that fits in `w` columns.
pub(crate) fn tail(s: &str, w: usize) -> String {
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

pub(crate) fn mode(m: Mode) -> &'static str {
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

pub(crate) fn agent_name(a: &AgentKind) -> String {
    match a {
        AgentKind::Fake => "fake".into(),
        AgentKind::Claude => "claude".into(),
        AgentKind::Codex => "codex".into(),
        AgentKind::Acp { name } => clean(name),
    }
}

/// A log entry as a line, with who it is from.
fn entry(e: &Entry, agent: &str) -> (String, Style) {
    let (prefix, style) = match (e.who, e.first) {
        (Who::Agent, true) => (format!(" ▎ {agent} · "), Style::new()),
        (Who::You, true) => (" ▎ you · ".into(), Style::new()),
        (Who::Agent | Who::You, false) => (" ▎ ".into(), Style::new()),
        (Who::Igris, _) => (" ".into(), Style::new()),
        (Who::Detail, _) => ("   ".into(), DIM),
    };
    (format!("{prefix}{}", e.text), style)
}

/// A task's whole log, cut to the width inside the overlay's border.
pub fn log_text(m: &Model, task: &str) -> Vec<String> {
    let w = usize::from(m.size.0.saturating_sub(2)).max(1);
    let agent = m
        .tasks
        .iter()
        .find(|t| t.s.id == task)
        .map_or("agent".into(), |t| agent_name(&t.s.agent));
    match m.logs.get(task) {
        Some(l) if !l.entries.is_empty() => l
            .entries
            .iter()
            .flat_map(|e| wrap(&entry(e, &agent).0, w).collect::<Vec<_>>())
            .collect(),
        _ => vec![" Nothing logged yet.".into()],
    }
}

/// The log, cut into rows of the area's width; the end shows unless the user scrolled up.
pub(crate) fn log_view(f: &mut Frame, area: Rect, log: &Log, agent: &str) {
    let w = usize::from(area.width).max(1);
    let h = usize::from(area.height);
    let start = log.top.unwrap_or(0);
    let mut rows: Vec<Line> = Vec::new();
    for (i, e) in log.entries.iter().enumerate() {
        if log.top.is_some() && i < start {
            continue;
        }
        let (text, style) = entry(e, agent);
        rows.extend(wrap(&text, w).map(|r| Line::styled(r, style)));
    }
    let shown: Vec<Line> = if log.top.is_none() {
        rows.split_off(rows.len().saturating_sub(h))
    } else {
        let more = rows.len() > h;
        rows.truncate(h);
        if more && let Some(last) = rows.last_mut() {
            let bold = Style::new().add_modifier(Modifier::BOLD);
            *last = Line::styled(" ↓ more below · pgdn", bold);
        }
        rows
    };
    f.render_widget(Paragraph::new(shown), area);
}

/// Cuts a line into rows of at most `w` columns, by character width.
pub fn wrap(s: &str, w: usize) -> impl Iterator<Item = String> {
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

/// A task's state on Home. A child task names its parent, which its work goes to: it never lands
/// by itself.
pub(crate) fn state_words(m: &Model, s: &TaskSummary) -> String {
    let parent = s.parent.as_ref().map(|p| name(m, p, usize::MAX));
    match parent {
        Some(p) if s.state == TaskState::Ready => format!("done · for {p}"),
        Some(p) => format!("{} · for {p}", words(s.state, None)),
        None if s.state == TaskState::Ready && s.final_commit.is_none() => "nothing to land".into(),
        None => words(s.state, s.overall),
    }
}

/// The same for the list beside the pane, where a check's result says what it is ready for.
fn short_words(m: &Model, s: &TaskSummary) -> String {
    state_words(m, s).replacen("ready to land · ", "ready · ", 1)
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
pub(crate) fn elapsed(m: &Model, t: &Task) -> String {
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
pub(crate) fn cost(usd: Option<f64>, estimate: bool) -> String {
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
    use crate::app::tests::{model, summary, titled, typed};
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
    fn home_labels_the_task_columns_and_shows_how_to_navigate() {
        let m = three_tasks();
        for width in [80, 109, 110, 120, 180] {
            let screen = text(&m, width, 24);
            let header = screen.lines().nth(2).unwrap();
            for label in ["Tasks (3)", "Status"] {
                assert!(header.contains(label), "{header}");
            }
            assert!(screen.contains("click"), "{screen}");
            if width >= WIDE {
                assert!(header.contains("Inspector"));
                assert!(screen.contains("Activity"));
            } else {
                assert!(header.contains("Cost"));
                assert!(header.contains("Time"));
            }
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

    use crate::app::tests::{auto_card, land_card, long_card, perm_card, with_cards};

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
    fn home_shows_the_selected_tasks_card_and_ctrl_n_goes_to_the_one_shown() {
        let mut m = model();
        m.size = (120, 30);
        update(
            &mut m,
            Msg::Tasks(vec![
                summary("a-1", TaskState::NeedsYou, None, 0),
                summary("b-2", TaskState::NeedsYou, None, 0),
                summary("c-3", TaskState::Running, None, 0),
            ]),
        );
        for c in [
            perm_card("a-1", 1),
            perm_card("a-1", 2),
            perm_card("b-2", 1),
        ] {
            update(&mut m, Msg::from(CoreMsg::Card(c)));
        }
        // c-3 has no card of its own: none shows, and Ctrl+N goes to the longest waiting one.
        for (row, task) in [(0, "a-1"), (1, "b-2"), (2, "a-1")] {
            pressed(&mut m, &[KeyCode::Esc, KeyCode::Tab, KeyCode::Home]);
            pressed(&mut m, &vec![KeyCode::Down; row]);
            let s = text(&m, 120, 30);
            if row == 2 {
                assert!(!s.contains('┌'), "{s}");
                assert!(s.contains("2 tasks wait for you · Ctrl+N"), "{s}");
            } else {
                assert!(s.contains(&format!("┌ ! {task} ·")), "{row}: {s}");
            }
            ctrl_n(&mut m);
            assert_eq!(m.focus, Focus::Card(format!("{task}:1")));
        }
    }

    #[test]
    fn a_card_read_to_its_end_stays_there_when_the_window_changes() {
        let mut m = with_cards(vec![long_card("t-1")]);
        for (from, to) in [((120, 30), (80, 24)), ((80, 24), (120, 30))] {
            m.size = from;
            ctrl_n(&mut m);
            pressed(&mut m, &[KeyCode::End]);
            assert!(text(&m, from.0, from.1).contains("THE-END"));
            update(
                &mut m,
                Msg::Term(crossterm::event::Event::Resize(to.0, to.1)),
            );
            let s = text(&m, to.0, to.1);
            assert!(s.contains("THE-END"), "{from:?} to {to:?}: {s}");
        }
    }

    #[test]
    fn review_keeps_the_requesting_tasks_activity_visible() {
        let mut m = three_tasks();
        m.size = (120, 30);
        pressed(&mut m, &[KeyCode::Tab, KeyCode::End]);
        let task = "fix-login-redirect-9f3c";
        update(&mut m, Msg::from(CoreMsg::Card(long_card(task))));
        ctrl_n(&mut m);
        update(
            &mut m,
            Msg::from(CoreMsg::Event {
                task: task.into(),
                seq: 1,
                at: "t".into(),
                event: igris_contracts::TaskEvent::Note("Checking redirects".into()),
            }),
        );
        for key in [KeyCode::Home, KeyCode::End] {
            pressed(&mut m, &[key]);
            let s = text(&m, 120, 30);
            assert!(s.contains("›") && s.contains("Checking redirects"), "{s}");
            assert!(s.contains("[d] Deny"), "{s}");
        }
    }

    #[test]
    fn a_multiline_request_keeps_command_boundaries_and_escapes_controls() {
        let mut card = perm_card("t-1", 1);
        if let igris_contracts::CardKind::Permission(r) = &mut card.kind {
            r.command = Some("echo first\necho second\x1b".into());
        }
        let s = text(&with_cards(vec![card]), 80, 24);
        assert!(
            s.lines()
                .any(|line| line.contains("echo first") && !line.contains("second")),
            "{s}"
        );
        assert!(s.contains("echo second\\u{1b}"), "{s}");
    }

    #[test]
    fn a_long_command_scrolls_while_its_actions_stay_on_screen() {
        const ACTIONS: [&str; 4] = [
            "[a] Allow once",
            "[t] Allow this command for this task",
            "[d] Deny",
            "[c] Cancel task",
        ];
        for (w, h) in [(80, 24), (120, 40)] {
            let mut m = with_cards(vec![long_card("t-1"), long_card("t-2")]);
            m.size = (w, h);
            // The least room there is: the largest input and a full notice.
            input_lines(&mut m, 5);
            m.notice = Some("1\n2\n3\n4\n5\n6".into());
            let check = |m: &Model| {
                let s = text(m, w, h);
                for a in ACTIONS {
                    assert!(s.contains(a), "{w}×{h}, no {a}:\n{s}");
                }
                assert!(!s.contains('\x1b'));
                s
            };
            let s = check(&m);
            assert!(s.contains("ctrl+n to review"), "{s}");
            assert!(!s.contains("THE-END"), "{s}");
            ctrl_n(&mut m);
            let s = check(&m);
            assert!(s.contains("echo x x"), "{s}");
            assert!(s.contains("tab: log · lines 1–"), "{s}");
            // Every line of the request can be reached, one page after the other.
            let mut all = String::new();
            loop {
                all += &check(&m);
                let before = m.card_top;
                pressed(&mut m, &[KeyCode::PageDown]);
                if m.card_top == before {
                    break;
                }
            }
            assert!(all.contains("THE-END\\u{1b}[2J"), "{all}");
            assert!(all.contains("runs on the host (no isolation yet)"), "{all}");
        }
    }

    #[test]
    fn a_wide_home_shows_the_selected_task_beside_the_list() {
        let mut m = three_tasks();
        m.size = (120, 40);
        pressed(&mut m, &[KeyCode::Tab, KeyCode::End]);
        update(
            &mut m,
            Msg::from(CoreMsg::Event {
                task: "docs-typos-77aa".into(),
                seq: 1,
                at: "t".into(),
                event: igris_contracts::TaskEvent::Note("2 files changed".into()),
            }),
        );
        let s = text(&m, 120, 40);
        assert!(s.contains("›● docs-typos-77aa"), "{s}");
        assert!(s.contains("│ Build · fake · host, no isolation"), "{s}");
        assert!(s.contains("│   2 files changed"), "{s}");
        let row = "docs-typos-77aa          working";
        assert!(styled(&m, row, Modifier::REVERSED), "{s}");
        // A narrow window has the list alone; Enter opens the same detail, Tab goes back.
        let s = text(&m, 80, 24);
        assert!(s.contains("›● docs-typos-77aa"), "{s}");
        assert!(!s.contains("2 files changed"), "{s}");
        assert!(s.contains("↵ open · type a new task"), "{s}");
        pressed(&mut m, &[KeyCode::Enter]);
        let s = text(&m, 80, 24);
        assert!(s.contains("2 files changed"), "{s}");
        assert!(s.contains("tab: back to the task list"), "{s}");
    }

    #[test]
    fn a_long_list_keeps_the_selected_task_on_screen() {
        let mut m = model();
        let tasks = (1..=50).map(|i| summary(&format!("t-{i:02}"), TaskState::Failed, None, 0));
        update(&mut m, Msg::Tasks(tasks.collect()));
        pressed(&mut m, &[KeyCode::Tab, KeyCode::End]);
        for (w, h) in [(80, 24), (120, 40)] {
            let s = text(&m, w, h);
            assert!(s.contains("›✗ t-50"), "{w}×{h}:\n{s}");
            assert!(!s.contains("t-01"), "{w}×{h}:\n{s}");
        }
    }

    const LOGIN: &str = "Fix the login redirect after a new password";

    /// Four tasks with titles; the first two share theirs.
    fn with_titles(size: (u16, u16)) -> Model {
        let mut m = model();
        m.size = size;
        let mut child = titled("write-docs-77aa", "Write the docs", TaskState::Running);
        child.parent = Some("fix-the-login-9f3c".into());
        let tasks = vec![
            titled("fix-the-login-9f3c", LOGIN, TaskState::NeedsYou),
            titled("fix-the-login-0b1d", LOGIN, TaskState::Running),
            child,
            titled("old-1a2b", "", TaskState::Ready),
        ];
        update(&mut m, Msg::Tasks(tasks));
        m
    }

    fn line(m: &Model, needle: &str) -> String {
        let s = text(m, m.size.0, m.size.1);
        let l = s.lines().find(|l| l.contains(needle));
        l.unwrap_or_else(|| panic!("no {needle:?}:\n{s}"))
            .to_owned()
    }

    #[test]
    fn the_narrow_list_shows_each_title_in_place_of_the_id_on_one_row() {
        let m = with_titles((80, 24));
        let s = text(&m, 80, 24);
        let rows: Vec<&str> = s.lines().skip(3).take(5).collect();
        for (row, name) in rows.iter().zip([
            "! Fix the login redi… 9f3c Build  needs you",
            "● Fix the login redi… 0b1d Build  working",
            "● Write the docs            Build  working · for Fix",
            "✓ old-1a2b                  Build  ready to land",
        ]) {
            let squeezed = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(squeezed(row).contains(&squeezed(name)), "{name}\n{s}");
        }
        assert!(rows[2].contains('…'), "a long parent is cut too: {s}");
        assert!(rows[4].trim_matches(['"', ' ']).is_empty(), "{s}");
        assert!(!s.contains("fix-the-login") && !s.contains("write-docs"));
        insta::assert_snapshot!("home_titles_80x24", s);
        // A wider window has room for more of them.
        let m = with_titles((109, 24));
        assert!(text(&m, 109, 24).contains(&format!("{LOGIN} 9f3c")));
    }

    #[test]
    fn tabs_cards_the_quit_dialog_and_a_cards_log_show_the_title() {
        let mut m = with_titles((120, 40));
        let card = perm_card("fix-the-login-9f3c", 1);
        update(&mut m, Msg::from(CoreMsg::Card(card)));
        let head = text(&m, 120, 40).lines().next().unwrap().to_owned();
        for tab in [
            "Fix the … 9f3c !",
            "Fix the … 0b1d ●",
            "Write the docs ●",
            "old-1a2b ✓",
        ] {
            assert!(head.contains(tab), "{tab}: {head}");
        }
        for size in [(80, 24), (120, 40)] {
            m.size = size;
            let card = line(&m, "┌ ! ");
            assert!(card.contains("┌ ! Fix the login"), "{card}");
            assert!(card.contains(" 9f3c · wants to run a command "), "{card}");
        }
        m.size = (80, 24);
        ctrl_n(&mut m);
        pressed(&mut m, &[KeyCode::Tab]);
        line(&m, &format!("{LOGIN} 9f3c · log"));
        pressed(&mut m, &[KeyCode::Esc, KeyCode::Esc]);
        ctrl_c(&mut m);
        ctrl_c(&mut m);
        line(&m, "3 tasks keep running in the core.");
        line(&m, &format!("  {LOGIN} 0b1d "));
        line(&m, "  Write the docs ");
        insta::assert_snapshot!("quit_dialog_titles_80x24", text(&m, 80, 24));
    }

    #[test]
    fn a_long_title_leaves_room_for_what_its_card_asks() {
        let title = format!("{}…", "Word ".repeat(14).trim_end());
        let mut m = model();
        let t = titled("word-1a2b", &title, TaskState::Ready);
        update(&mut m, Msg::Tasks(vec![t]));
        update(&mut m, Msg::from(CoreMsg::Card(auto_card("word-1a2b"))));
        for (w, h) in [(80, 24), (110, 24), (120, 40)] {
            m.size = (w, h);
            let card = line(&m, "┌ ! ");
            let asks = "… · automation changes need your approval ";
            assert!(card.contains(asks), "{w}×{h}: {card}");
        }
    }

    #[test]
    fn the_quit_dialog_names_a_few_tasks_and_counts_the_rest() {
        let mut m = model();
        let tasks = (1..=9).map(|i| {
            let id = format!("t-{i}");
            titled(&id, &format!("Task number {i}"), TaskState::Running)
        });
        update(&mut m, Msg::Tasks(tasks.collect()));
        for i in 1..=9 {
            let c = perm_card(&format!("t-{i}"), 1);
            update(&mut m, Msg::from(CoreMsg::Card(c)));
        }
        ctrl_c(&mut m);
        ctrl_c(&mut m);
        let s = text(&m, 80, 24);
        assert!(s.contains("9 tasks keep running in the core."), "{s}");
        assert!(s.contains("  Task number 3 "), "{s}");
        assert!(s.contains("  and 6 more"), "{s}");
        assert!(s.contains("[q] Quit") && s.contains("[s] Stay"), "{s}");
    }

    #[test]
    fn only_open_tasks_with_the_same_title_need_the_end_of_their_ids() {
        let mut m = with_titles((109, 24));
        let landed = titled("fix-the-login-0b1d", LOGIN, TaskState::Landed);
        update(&mut m, Msg::from(CoreMsg::Task(landed)));
        let s = text(&m, 109, 24);
        assert!(!s.contains("9f3c") && !s.contains("0b1d"), "{s}");
        // Two that differ only after the cut look the same in a tab, so there they need it too.
        let tasks = vec![
            titled(
                "a-1111",
                "Fix the login page on a phone",
                TaskState::Running,
            ),
            titled("b-2222", "Fix the login page on a desk", TaskState::Running),
        ];
        update(&mut m, Msg::Tasks(tasks));
        let head = line(&m, "Home");
        assert!(head.contains("… 1111") && head.contains("… 2222"), "{head}");
        let list = line(&m, "on a phone");
        assert!(!list.contains("1111"), "{list}");
    }

    #[test]
    fn a_title_is_cleaned_wherever_it_shows() {
        let title = "a\x1b[2J\u{202e}b\n";
        let t = titled("t-1a2b", title, TaskState::NeedsYou);
        for size in [(80, 24), (120, 40)] {
            let mut m = model();
            m.size = size;
            update(&mut m, Msg::Tasks(vec![t.clone()]));
            update(&mut m, Msg::from(CoreMsg::Card(perm_card("t-1a2b", 1))));
            for step in 0..4 {
                match step {
                    1 => ctrl_n(&mut m),
                    2 => pressed(&mut m, &[KeyCode::Tab]),
                    3 => {
                        pressed(&mut m, &[KeyCode::Esc, KeyCode::Esc]);
                        ctrl_c(&mut m);
                        ctrl_c(&mut m);
                    }
                    _ => {}
                }
                let s = text(&m, size.0, size.1);
                assert!(!s.contains(['\x1b', '\u{202e}']), "{step}: {s}");
                assert!(s.contains("a\\u{1b}[2J"), "{step}: {s}");
            }
        }
        // White space, or nothing that shows, is no title.
        for title in [" \n\t", "\u{200b}"] {
            let mut m = model();
            let t = titled("t-1a2b", title, TaskState::Running);
            update(&mut m, Msg::Tasks(vec![t]));
            line(&m, "● t-1a2b ");
        }
    }

    /// The core cuts titles; the screen doesn't count on it.
    #[test]
    fn a_title_of_any_length_breaks_nothing() {
        for n in [65_530, 65_536, 200_000] {
            let mut m = with_titles((120, 40));
            let long = titled("fix-the-login-9f3c", &"日x".repeat(n), TaskState::NeedsYou);
            update(&mut m, Msg::from(CoreMsg::Task(long)));
            update(
                &mut m,
                Msg::from(CoreMsg::Card(perm_card("fix-the-login-9f3c", 1))),
            );
            for (w, h) in [(80, 24), (120, 40)] {
                m.size = (w, h);
                let card = line(&m, "┌ ! ");
                assert!(card.contains("… · wants to run a command"), "{card}");
                line(&m, "! 日x日x");
            }
        }
    }

    #[test]
    fn home_with_tasks_still_says_how_to_start_one() {
        for (w, h) in [(80, 24), (120, 40)] {
            let mut m = three_tasks();
            let s = text(&m, w, h);
            assert!(s.contains("Describe a task…"), "{s}");
            assert!(s.contains("↵ new task · tab tasks"), "{s}");
            assert!(s.contains("ctrl+c twice to quit"), "{s}");
            update(
                &mut m,
                Msg::from(CoreMsg::Card(perm_card("fix-login-redirect-9f3c", 1))),
            );
            let s = text(&m, w, h);
            assert!(s.contains("ctrl+n go to card · tab tasks"), "{s}");
            assert!(s.contains("ctrl+c twice to quit"), "{s}");
        }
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

    #[test]
    fn a_child_task_names_its_parent_and_never_offers_to_land_or_take_a_reply() {
        let mut m = model();
        let mut busy = summary("kid-1", TaskState::Running, None, 0);
        busy.parent = Some("tool-1a2b".into());
        let mut done = summary("kid-2", TaskState::Ready, None, 0);
        done.parent = Some("tool-1a2b".into());
        // One that changed nothing has no card to drop it with either.
        let mut empty = summary("kid-3", TaskState::Ready, None, 0);
        (empty.parent, empty.final_commit) = (Some("tool-1a2b".into()), None);
        update(&mut m, Msg::Tasks(vec![busy, done.clone(), empty]));
        let home = text(&m, 100, 24);
        let row = |id: &str| {
            let row = home.lines().find(|l| l.contains(id) && l.contains("Build"));
            row.unwrap_or_else(|| panic!("{id}: {home}")).to_owned()
        };
        assert!(row("kid-1").contains("working · for tool-1a2b"), "{home}");
        assert!(row("kid-2").contains("done · for tool-1a2b"), "{home}");
        assert!(row("kid-3").contains("done · for tool-1a2b"), "{home}");
        assert!(!home.contains("to land"), "{home}");
        assert_eq!(cards::open(&m), 0);

        m.active = Some("kid-2".into());
        let ready = igris_contracts::TaskEvent::State(TaskState::Ready);
        let event = igris_contracts::CoreMsg::Event {
            task: "kid-2".into(),
            seq: 1,
            at: "2026-12-29T20:00:00Z".into(),
            event: ready,
        };
        update(&mut m, Msg::from(event));
        update(&mut m, Msg::from(igris_contracts::CoreMsg::Task(done)));
        let tab = text(&m, 100, 24);
        assert!(!tab.contains("ready to land"), "{tab}");
        assert!(!tab.contains("Reply to continue"), "{tab}");
        assert!(!m.can_message());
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

    /// The first cell of `needle`.
    fn cell(m: &Model, needle: &str) -> ratatui::buffer::Cell {
        let (w, h) = m.size;
        let buf = screen(m, w, h).backend().buffer().clone();
        let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
        let at = (0..h).find_map(|y| {
            let l = row(y);
            Some((l[..l.find(needle)?].chars().count() as u16, y))
        });
        buf[at.unwrap_or_else(|| panic!("no {needle:?}"))].clone()
    }

    #[test]
    fn the_accent_marks_the_tab_shown_and_never_by_colour_alone() {
        for size in [(80, 24), (120, 40)] {
            let mut m = three_tasks();
            m.size = size;
            let home = cell(&m, "Home");
            assert_eq!(home.fg, ACCENT);
            assert!(home.modifier.contains(Modifier::REVERSED));
            m.active = Some("docs-typos-77aa".into());
            assert_eq!(cell(&m, "Home").fg, Color::Reset);
            let tab = cell(&m, "docs-typ…-77aa ●");
            assert_eq!(tab.fg, ACCENT);
            assert!(tab.modifier.contains(Modifier::REVERSED));
            // The tab shown keeps the red of a task that needs the user, on its mark.
            m.active = Some("fix-login-redirect-9f3c".into());
            assert_eq!(cell(&m, "fix-logi…-9f3c !").fg, ACCENT);
            let mark = cell(&m, "!");
            assert_eq!(mark.fg, ATTENTION);
            assert!(mark.modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn the_accent_is_on_the_input_bar_or_the_card_whichever_has_focus() {
        for size in [(80, 24), (120, 40)] {
            let mut m = three_tasks();
            m.size = size;
            let card = perm_card("fix-login-redirect-9f3c", 1);
            update(&mut m, Msg::from(CoreMsg::Card(card)));
            let bar = cell(&m, "▎  Describe");
            assert_eq!(bar.fg, ACCENT);
            assert!(bar.modifier.contains(Modifier::BOLD));
            assert_eq!(cell(&m, "┌").fg, Color::Reset);
            ctrl_n(&mut m);
            assert_eq!(cell(&m, "┏").fg, ACCENT);
            let bar = cell(&m, "▎  Describe");
            assert_eq!(bar.fg, Color::Reset);
            assert!(!bar.modifier.contains(Modifier::BOLD));
            pressed(&mut m, &[KeyCode::Esc, KeyCode::Tab]);
            assert_eq!(m.focus, Focus::Tasks);
            assert_eq!(cell(&m, "▎  Describe").fg, Color::Reset);
            // A dialog takes the keys from the input.
            pressed(&mut m, &[KeyCode::Esc]);
            assert_eq!(cell(&m, "▎  Describe").fg, ACCENT);
            ctrl_c(&mut m);
            ctrl_c(&mut m);
            assert_eq!(cell(&m, "▎  Describe").fg, Color::Reset);
        }
    }

    #[test]
    fn the_selected_task_is_one_solid_block() {
        // Narrow: its row; wide: both its rows, up to the pane.
        for (size, rows, width) in [((80, 24), 3..4, 80), ((120, 40), 3..5, 40)] {
            let mut m = three_tasks();
            m.size = size;
            pressed(&mut m, &[KeyCode::Tab, KeyCode::Home]);
            let buf = screen(&m, size.0, size.1).backend().buffer().clone();
            for y in rows.clone() {
                for x in 0..width {
                    let c = &buf[(x, y)];
                    assert_eq!((c.fg, c.bg), (ACCENT, Color::Reset), "{size:?} {x},{y}");
                    assert!(c.modifier.contains(Modifier::REVERSED), "{x},{y}");
                    assert!(!c.modifier.contains(Modifier::DIM), "{x},{y}");
                }
            }
            assert!(!buf[(3, rows.end)].modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn red_is_only_for_what_needs_the_user_or_failed() {
        let mut m = task_tab();
        m.size = (80, 24);
        for i in 6..=80 {
            let event = igris_contracts::TaskEvent::Note(format!("line {i}"));
            let task = "docs-typos-77aa".into();
            let at = "t".into();
            let e = CoreMsg::Event {
                task,
                seq: i,
                at,
                event,
            };
            update(&mut m, Msg::from(e));
        }
        m.logs.get_mut("docs-typos-77aa").unwrap().top = Some(10);
        assert_ne!(cell(&m, "↓ more below").fg, ATTENTION);
        assert_eq!(cell(&m, "1 needs you").fg, ATTENTION);
    }

    #[test]
    fn a_hint_has_a_bold_key_and_a_dim_label_and_groups_stand_apart() {
        let mut m = three_tasks();
        m.size = (80, 24);
        for (key, label) in [("↵ new", "new task"), ("ctrl+c", "twice to quit")] {
            assert!(cell(&m, key).modifier.contains(Modifier::BOLD), "{key}");
            let label = cell(&m, label).modifier;
            assert!(label.contains(Modifier::DIM) && !label.contains(Modifier::BOLD));
        }
        let hint = |m: &Model| {
            text(m, m.size.0, m.size.1)
                .lines()
                .last()
                .unwrap()
                .to_owned()
        };
        assert!(hint(&m).contains("tabs │ ctrl+c"), "{}", hint(&m));
        // What waits for the user comes first, until there is text to send.
        let card = perm_card("fix-login-redirect-9f3c", 1);
        update(&mut m, Msg::from(CoreMsg::Card(card)));
        assert!(hint(&m).starts_with("\" ctrl+n go to card"), "{}", hint(&m));
        typed(&mut m, "x");
        assert!(hint(&m).starts_with("\" ↵ send"), "{}", hint(&m));
        ctrl_n(&mut m);
        assert!(hint(&m).starts_with("\" ←/→ or a letter"), "{}", hint(&m));
        pressed(&mut m, &[KeyCode::Char('a')]);
        assert!(hint(&m).starts_with("\" ↵ confirm"), "{}", hint(&m));
    }

    #[test]
    fn a_hint_that_does_not_fit_is_left_out_whole_and_the_last_one_stays() {
        let groups = vec![
            vec![("a", "first"), ("b", "second")],
            vec![("c", "")],
            vec![("esc", "close")],
        ];
        let whole = " a first · b second │ c │ esc close";
        for w in 0..50 {
            let line = hint_line(&groups, w).to_string();
            let want = match w {
                35.. => whole,
                31..35 => " a first · b second │ esc close",
                20..31 => " a first │ esc close",
                _ => " esc close",
            };
            assert_eq!(line, want, "{w}");
        }
    }

    /// Every hint line in every window: nothing is cut, and the way out is there.
    #[test]
    fn the_hints_fit_every_window_and_keep_the_way_out() {
        for w in (80..=130).chain([200]) {
            let mut all = vec![];
            for cards in [false, true] {
                let fresh = || {
                    let mut m = three_tasks();
                    m.size = (w, 24);
                    if cards {
                        for t in ["fix-login-redirect-9f3c", "docs-typos-77aa"] {
                            update(&mut m, Msg::from(CoreMsg::Card(perm_card(t, 1))));
                        }
                    }
                    m
                };
                all.push(fresh());
                let mut m = fresh();
                pressed(&mut m, &[KeyCode::Tab]);
                all.push(m);
                let mut m = fresh();
                pressed(&mut m, &[KeyCode::Tab, KeyCode::Enter]);
                all.push(m);
                let mut m = fresh();
                ctrl_n(&mut m);
                all.push(m);
                let mut m = fresh();
                ctrl_c(&mut m);
                ctrl_c(&mut m);
                all.push(m);
            }
            for m in all {
                let s = text(&m, w, 24);
                let l = s.lines().last().unwrap().trim_matches('"').trim_end();
                let end = l.rsplit(['·', '│']).next().unwrap().trim();
                let out = [
                    "esc input",
                    "ctrl+c twice to quit",
                    "esc back to the input",
                    "esc stays",
                ];
                assert!(out.contains(&end), "{w}: {l}");
            }
        }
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
