//! The chain screen: header band, history of answered questions, the active question with its
//! hint right under the options, and a one-line footer. Pure drawing of a `ChainUi`.
use super::model::{ChainUi, Choice, Mark, Step, Tried, Work, name};
use crate::tui::action::Action;
use crate::tui::apply::DiffLine;
use crate::tui::hit::HitMap;
use crate::tui::input::Input;
use crate::tui::style::{GLOW, GUIDE, GUIDE_GLOW, Role, SHEEN, VIOLET, rgb};
use crate::tui::theme::{ColorDepth, Glyphs, Theme};
use crate::tui::widgets::{Glint, glint};
use crate::tui::{header, layout, widgets};
use igris_detect::Snapshot;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

/// The marks of one terminal kind: Unicode, or plain ASCII when the terminal cannot show it.
struct Marks {
    done: &'static str,
    active: &'static str,
    rail: &'static str,
    close: &'static str,
    dash: &'static str,
    on: &'static str,
    off: &'static str,
    warn: &'static str,
    bar: &'static str,
    enter: &'static str,
    choose: &'static str,
    back: &'static str,
}

fn marks(t: &Theme) -> Marks {
    if t.glyphs == Glyphs::Ascii {
        Marks {
            done: "o",
            active: "*",
            rail: "|",
            close: "`",
            dash: "-",
            on: "(*)",
            off: "( )",
            warn: "!",
            bar: ">",
            enter: "Enter",
            choose: "up/down",
            back: "Left",
        }
    } else {
        Marks {
            done: "◇",
            active: "◆",
            rail: "│",
            close: "└",
            dash: "─",
            on: "●",
            off: "○",
            warn: "⚠",
            bar: "▌",
            enter: "Enter",
            choose: "↑/↓",
            back: "←",
        }
    }
}

/// Rows that are not options: the blank line above the question, the question, and the action row
/// that closes the tree. Each dim note line under the options adds one more.
const FIXED_ROWS: usize = 3;
/// Rows of a box that are not text: the two borders.
const BOX_FRAME: usize = 2;
/// Columns of a box that are not text: the two borders and one column of padding on each side.
const BOX_SIDES: u16 = 4;
/// The column where the status words start, in the history and in the option rows alike. It leaves
/// room for the longest agent name ("GitHub Copilot CLI", 18 columns) in the history.
const NOTE_COL: usize = 32;
/// The width of the label column in the history: the longest step name ("Test tools") and one space.
const LABEL_W: usize = 11;
/// Columns before an option's label: the tree line, the bar and the choice mark.
fn option_prefix(m: &Marks) -> usize {
    let w = |s: &str| unicode_width::UnicodeWidthStr::width(s);
    w(m.rail) + 1 + w(m.bar) + 2 + w(m.on)
}

#[cfg(test)]
pub fn draw(f: &mut Frame, area: Rect, ui: &ChainUi, snap: &Snapshot, t: &Theme, tick: usize) {
    draw_with(f, area, ui, snap, t, tick, &mut HitMap::default());
}

/// `draw`, and what a click on each row does: an option moves the highlight, the action row
/// confirms, an answered line asks its question again.
pub fn draw_with(
    f: &mut Frame,
    area: Rect,
    ui: &ChainUi,
    snap: &Snapshot,
    t: &Theme,
    tick: usize,
    hits: &mut HitMap,
) {
    let big = area.height >= layout::TALL_HEIGHT && t.glyphs == Glyphs::Unicode;
    let a = layout::compute(area, big);
    header::draw_band(f, a.band, t, tick, big);
    let rule = if t.glyphs == Glyphs::Ascii {
        "-"
    } else {
        "─"
    };
    f.render_widget(
        Paragraph::new(Line::styled(
            rule.repeat(a.rule.width as usize),
            t.style(Role::Border),
        )),
        a.rule,
    );
    let top = a.rule.y + 1;
    let body = Rect::new(a.band.x, top, a.band.width, a.footer.y.saturating_sub(top));
    let m = marks(t);
    let blocker = ui.blocker(snap);
    let mut lines: Vec<Line> = ui
        .history(snap)
        .iter()
        .map(|(label, answer, state)| {
            Line::from(vec![
                Span::styled(format!("{} ", m.done), t.style(Role::Dim)),
                Span::styled(format!("{label:<LABEL_W$}"), t.style(Role::Dim)),
                Span::styled(
                    format!("{answer:<w$} ", w = NOTE_COL - 2 - LABEL_W - 1),
                    t.style(Role::Text),
                ),
                Span::styled(ascii_safe(state, t), t.style(Role::Dim)),
            ])
        })
        .collect();
    let answered = lines.len();
    let row_at = |line: usize| Rect::new(body.x, body.y + line as u16, body.width, 1);
    let on_screen = |line: usize| line < usize::from(body.height);
    for i in (0..answered).filter(|i| on_screen(*i)) {
        hits.add(row_at(i), Action::ChainTo(i));
    }
    // A note wraps rather than being cut: the last words can be an instruction.
    let note_room = usize::from(body.width).saturating_sub(4);
    let raw: Vec<String> = ui
        .note()
        .iter()
        .map(|n| ascii_safe(n, t).to_string())
        .collect();
    // Wrapping never pushes the question, an option and the action row off the screen; every note
    // keeps at least its first row.
    let room_for = (body.height as usize).saturating_sub(lines.len() + FIXED_ROWS + 3);
    let notes = fit_notes(&raw, room_for, note_room);
    // Reserve the failure box before giving any remaining rows to the explanation.
    let fixed = FIXED_ROWS + notes.len();
    let box_rows = blocker.as_deref().map_or(0, |text| {
        let wanted = wrapped_rows(text, body.width.saturating_sub(BOX_SIDES)) + BOX_FRAME;
        let cap = (body.height as usize).saturating_sub(lines.len() + fixed + 2);
        wanted.min(cap.max(BOX_FRAME + 1)) as u16
    });
    let explanation_room = room_for.saturating_sub(notes.len()).min(
        (body.height as usize).saturating_sub(lines.len() + fixed + usize::from(box_rows) + 2),
    );
    let explanation: Vec<String> = ui
        .explanation()
        .iter()
        .flat_map(|n| wrap(&ascii_safe(n, t), note_room))
        .collect();
    let explanation = if explanation_room >= explanation.len() {
        explanation
    } else {
        vec![]
    };
    let used = lines.len() + fixed + explanation.len() + usize::from(box_rows);
    let room = (body.height as usize).saturating_sub(used).max(1);
    match ui.step {
        Step::End => {
            lines.push(Line::raw(""));
            let (mark, headline) = if ui.tried == Tried::Failed {
                (Role::Info, "Setup is saved; the sample task did not pass.")
            } else {
                (Role::Ok, "Setup is done.")
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{} ", m.done), t.style(mark)),
                Span::styled(headline, t.style(Role::Text).add_modifier(Modifier::BOLD)),
            ]));
            let inner = usize::from(body.width).saturating_sub(4);
            for l in ui.done_lines() {
                for row in wrap(&ascii_safe(&l, t), inner) {
                    lines.push(Line::styled(row, t.style(Role::Dim)));
                }
            }
        }
        _ => {
            let options = ui.choices(snap);
            for text in &explanation {
                lines.push(Line::styled(format!("    {text}"), t.style(Role::Dim)));
            }
            lines.push(Line::raw(""));
            lines.push(question(ui, &m, t));
            // The planned change sits under the question; the options keep their rows below it.
            let block = link_block(ui, options.len(), room, body.width, &m, t);
            let room = room.saturating_sub(block.len()).max(1);
            lines.extend(block);
            let rows = if let Some(field) = &ui.typing {
                vec![(field_row(field, &m, t), None)]
            } else if options.is_empty() {
                ui.wait_line(snap)
                    .map(|w| {
                        let row = Line::from(vec![
                            Span::styled(format!("{}   ", m.rail), t.style(Role::Dim)),
                            Span::styled(w, t.style(Role::Dim)),
                        ]);
                        (row, None)
                    })
                    .into_iter()
                    .collect()
            } else {
                option_rows(
                    &options,
                    ui.cursor,
                    &m,
                    t,
                    !matches!(ui.step, Step::Assistant | Step::Decision),
                )
            };
            let at = rows
                .iter()
                .position(|(_, i)| *i == Some(ui.cursor))
                .unwrap_or(0);
            let start = (at + 1).saturating_sub(room);
            for (line, i) in rows
                .iter()
                .skip(start)
                .take(room)
                .map(|(_, i)| *i)
                .enumerate()
            {
                let line = lines.len() + line;
                if let (Some(i), true) = (i, ui.typing.is_none() && on_screen(line)) {
                    hits.add(row_at(line), Action::ChainPick(i));
                }
            }
            lines.extend(rows.into_iter().skip(start).take(room).map(|(l, _)| l));
            for note in &notes {
                lines.push(Line::from(vec![
                    Span::styled(format!("{}   ", m.rail), t.style(Role::Dim)),
                    Span::styled(note.clone(), t.style(Role::Dim)),
                ]));
            }
            if on_screen(lines.len()) {
                hits.add(row_at(lines.len()), Action::ChainConfirm);
            }
            lines.push(action_row(ui, &options, &m, t, tick));
        }
    }
    let n = lines.len() as u16;
    f.render_widget(Paragraph::new(lines), body);
    if let Some(text) = blocker {
        let y = body.y + n.min(body.height.saturating_sub(box_rows));
        let r = Rect::new(body.x, y, body.width, box_rows.min(body.height));
        let block = widgets::frame(
            t,
            t.style(Role::Guide),
            guide_title("Needs a step", tick, t),
        );
        f.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: true }).block(block),
            r,
        );
    }
    // `q` is a letter while the command field is open: only Ctrl-C quits then.
    let (quit_key, quit_verb) = if ui.typing.is_some() {
        ("Ctrl-C", " quit")
    } else {
        ("q", " quit")
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(quit_key, t.style(Role::Key)),
            Span::styled(quit_verb, t.style(Role::Dim)),
        ])),
        a.footer,
    );
}

/// Most diff lines shown at once, however tall the terminal is.
const DIFF_WINDOW_MAX: usize = 12;

/// The Link question's change: one summary line, then a window of the diff that leaves `options`
/// rows (and the action row, counted in `room` already) on screen. Empty with nothing to show.
fn link_block(
    ui: &ChainUi,
    options: usize,
    room: usize,
    width: u16,
    m: &Marks,
    t: &Theme,
) -> Vec<Line<'static>> {
    let Some(v) = ui
        .link
        .as_ref()
        .filter(|v| ui.step == Step::Link && !v.diff.is_empty())
    else {
        return vec![];
    };
    let ascii = t.glyphs == Glyphs::Ascii;
    let inner = usize::from(width).saturating_sub(4);
    // The options win over the diff: with no spare row the diff is left out, and with one the
    // summary alone stays.
    if room < options + 1 {
        ui.window.set(0);
        return vec![];
    }
    let window = (room - options - 1).min(DIFF_WINDOW_MAX);
    ui.window.set(window);
    let (add, del) = v.diff.iter().fold((0, 0), |(a, d), l| match l {
        DiffLine::Add(_) => (a + 1, d),
        DiffLine::Del(_) => (a, d + 1),
        DiffLine::Same(_) => (a, d),
    });
    let sign = if ascii { "-" } else { "−" };
    let mut summary = if v.same {
        format!(
            "{} No changes: the file already matches",
            if ascii { "[x]" } else { "✓" }
        )
    } else if !v.existed {
        format!("New file, {add} line{}", if add == 1 { "" } else { "s" })
    } else {
        format!("+{add} added   {sign}{del} removed")
    };
    let from = ui.scroll.min(v.diff.len().saturating_sub(1));
    let to = (from + window).min(v.diff.len());
    if v.diff.len() > window && window > 0 {
        summary.push_str(&format!(
            " · lines {}-{} of {} · PgUp/PgDn scroll",
            from + 1,
            to,
            v.diff.len()
        ));
    }
    let rail = || Span::styled(format!("{}   ", m.rail), t.style(Role::Dim));
    let mut rows = vec![Line::from(vec![
        rail(),
        Span::styled(widgets::fit(t, &summary, inner), t.style(Role::Info)),
    ])];
    for l in &v.diff[from..to] {
        let (mark, text, style) = match l {
            DiffLine::Same(x) => (" ", x, t.style(Role::Dim)),
            DiffLine::Add(x) => ("+", x, t.style(Role::Ok)),
            DiffLine::Del(x) => (if ascii { "-" } else { "−" }, x, t.style(Role::Bad)),
        };
        rows.push(Line::from(vec![
            rail(),
            Span::styled(mark, style),
            Span::raw(" "),
            Span::styled(widgets::fit(t, text, inner.saturating_sub(2)), style),
        ]));
    }
    rows
}

/// The notes wrapped to `width`, in at most `room` rows once each note has its first row: a long
/// note can lose its extra rows but never a later note.
fn fit_notes(raw: &[String], room: usize, width: usize) -> Vec<String> {
    let wrapped: Vec<Vec<String>> = raw.iter().map(|n| wrap(n, width)).collect();
    let mut extra = room.saturating_sub(wrapped.len());
    wrapped
        .into_iter()
        .flat_map(|rows| {
            let keep = (1 + extra).min(rows.len());
            extra -= keep.saturating_sub(1);
            rows.into_iter().take(keep)
        })
        .collect()
}

/// `text` broken at spaces into rows of at most `width` columns; a row after the first is
/// indented two columns. A word wider than a row is cut by columns, so no character is lost.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let w = |s: &str| unicode_width::UnicodeWidthStr::width(s);
    let mut rows: Vec<String> = vec![];
    let cap = width.saturating_sub(2).max(1);
    for word in text.split(' ') {
        if w(word) > cap {
            // Too wide for any row (a long path): cut by columns and keep every character.
            let (mut piece, mut used) = (String::new(), 0);
            let mut pieces = vec![];
            for c in word.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                if used + cw > cap && !piece.is_empty() {
                    pieces.push(std::mem::take(&mut piece));
                    used = 0;
                }
                piece.push(c);
                used += cw;
            }
            pieces.push(piece);
            for piece in pieces {
                rows.push(if rows.is_empty() {
                    piece
                } else {
                    format!("  {piece}")
                });
            }
            continue;
        }
        match rows.last_mut() {
            Some(row) if w(row) + 1 + w(word) <= width => {
                row.push(' ');
                row.push_str(word);
            }
            Some(_) => rows.push(format!("  {word}")),
            None => rows.push(word.to_string()),
        }
    }
    rows
}

/// How many rows `text` takes when wrapped greedily at `width` columns, one row at least per line.
fn wrapped_rows(text: &str, width: u16) -> usize {
    let width = usize::from(width.max(1));
    let w = |s: &str| unicode_width::UnicodeWidthStr::width(s);
    text.lines()
        .map(|line| {
            let (mut rows, mut used) = (1, 0);
            for word in line.split_whitespace() {
                let n = w(word);
                if used > 0 && used + 1 + n <= width {
                    used += 1 + n;
                    continue;
                }
                if used > 0 {
                    rows += 1;
                }
                // A word longer than a row is broken over several rows.
                rows += (n - 1) / width;
                used = (n - 1) % width + 1;
            }
            rows
        })
        .sum()
}

/// The status words use a middle dot; an ASCII terminal gets a hyphen instead.
fn ascii_safe(text: &str, t: &Theme) -> String {
    if t.glyphs == Glyphs::Ascii {
        text.replace('·', "-")
    } else {
        text.to_string()
    }
}

/// The active question: a bold title, then the question itself.
fn question(ui: &ChainUi, m: &Marks, t: &Theme) -> Line<'static> {
    let who = ui.subject.as_deref().map(name).unwrap_or_default();
    let (title, ask) = match ui.step {
        Step::Workspace => (
            "Workspace",
            ": Herdr runs your agents side by side".to_string(),
        ),
        Step::Builder => ("Builder", ": which agent writes the code?".to_string()),
        Step::Reviewer => ("Reviewer", ": which agent reviews the code?".to_string()),
        Step::Decision => (
            "Decision",
            ": what decides how risky a task is?".to_string(),
        ),
        Step::Assistant => ("Assistant", ": how do you send tasks to IGRIS?".to_string()),
        Step::Install => ("Install", format!(": {who} is not installed")),
        Step::Connect => (
            "Connect",
            match ui.subject.as_deref().and_then(|k| ui.work.get(k)) {
                Some(Work::Installing { .. } | Work::InstallDone) => {
                    format!(": {who} is installing")
                }
                Some(Work::InstallFailed { .. }) => format!(": the install of {who} failed"),
                Some(Work::Checking { .. }) => format!(": checking {who}"),
                Some(Work::CheckFailed { .. }) => format!(": the check of {who} failed"),
                _ => format!(": make {who} ready"),
            },
        ),
        Step::Pipeline if ui.typing.is_some() => (
            "Checks",
            ": type the command that proves the work is done".to_string(),
        ),
        Step::Pipeline => (
            "Checks",
            ": which command proves the work is done?".to_string(),
        ),
        Step::Verify => (
            "Test tools",
            ": make sure every tool you chose works".to_string(),
        ),
        Step::Link => ("Save", ": write these answers to igris.toml?".to_string()),
        Step::Test => (
            "Try it",
            match &ui.test.sample {
                _ if ui.test.sample_running => ": running the sample task".to_string(),
                Some(Err(_)) if ui.test.waiting => {
                    ": the sample task is waiting for you".to_string()
                }
                None => ": run one small task to see it work?".to_string(),
                Some(Ok(_)) => ": the sample task passed".to_string(),
                Some(Err(_)) => ": the sample task did not pass".to_string(),
            },
        ),
        Step::End => ("", String::new()),
    };
    Line::from(vec![
        Span::styled(format!("{} ", m.active), t.style(Role::Info)),
        Span::styled(title, t.style(Role::Text).add_modifier(Modifier::BOLD)),
        Span::styled(ask, t.style(Role::Text)),
    ])
}

/// The option rows, with "Installed" and "Not installed yet" above their groups when both exist
/// and `groups` is set (the Assistant question is not a list of installs, so it has none).
/// Each row carries the index of its option; a label row carries none.
fn option_rows(
    options: &[Choice],
    cursor: usize,
    m: &Marks,
    t: &Theme,
    groups: bool,
) -> Vec<(Line<'static>, Option<usize>)> {
    let grouped = groups
        && options.iter().any(|c| c.mark == Mark::Dim)
        && options.iter().any(|c| c.mark != Mark::Dim);
    let label = |text: &'static str| {
        Line::from(vec![
            Span::styled(format!("{}   ", m.rail), t.style(Role::Dim)),
            Span::styled(text, t.style(Role::Dim)),
        ])
    };
    let mut rows = Vec::new();
    for (i, c) in options.iter().enumerate() {
        if grouped && i == 0 {
            rows.push((label("Installed"), None));
        }
        if grouped && c.mark == Mark::Dim && (i == 0 || options[i - 1].mark != Mark::Dim) {
            rows.push((label("Not installed yet"), None));
        }
        rows.push((option_line(c, i == cursor, m, t), Some(i)));
    }
    rows
}

/// The open text field: the typed text with the caret where the next character goes.
fn field_row(field: &Input, m: &Marks, t: &Theme) -> Line<'static> {
    let caret = if t.glyphs == Glyphs::Ascii {
        "_"
    } else {
        "▏"
    };
    Line::from(vec![
        Span::styled(format!("{}   ", m.rail), t.style(Role::Dim)),
        Span::styled(widgets::input_line(t, field, caret), t.style(Role::Text)),
    ])
}

/// The call to action closes the tree: the corner, the Enter key, then the label with its glint.
/// The other keys follow as plain keycaps. With nothing to confirm (the app is working) there is no
/// call to action, only the keys that still work.
fn action_row(
    ui: &ChainUi,
    options: &[Choice],
    m: &Marks,
    t: &Theme,
    tick: usize,
) -> Line<'static> {
    let key = |k: &str, verb: &str| {
        [
            Span::styled(k.to_string(), t.style(Role::Key)),
            Span::styled(format!(" {verb}   "), t.style(Role::Dim)),
        ]
    };
    let mut spans = vec![Span::styled(
        format!("{}{} ", m.close, m.dash.repeat(2)),
        t.style(Role::Dim),
    )];
    if ui.typing.is_some() {
        // Every letter goes into the field, so `r` and `q` are not offered here.
        spans.push(Span::styled(m.enter.to_string(), t.style(Role::Key)));
        spans.push(Span::raw("  "));
        spans.extend(shine("Use this command", tick, t));
        spans.push(Span::raw("   "));
        spans.extend(key("Esc", "close the field"));
        return Line::from(spans);
    }
    if let Some(c) = options.get(ui.cursor) {
        let words = c.cta.clone().unwrap_or_else(|| format!("Use {}", c.label));
        spans.push(Span::styled(m.enter.to_string(), t.style(Role::Key)));
        spans.push(Span::raw("  "));
        spans.extend(shine(&words, tick, t));
        spans.push(Span::raw("   "));
    }
    if options.len() > 1 {
        spans.extend(key(m.choose, "choose"));
    }
    if !matches!(ui.step, Step::Workspace | Step::Assistant) {
        spans.extend(key(m.back, "back"));
    }
    spans.extend(key("r", "re-scan"));
    Line::from(spans)
}

/// The label of the call to action. With motion on, the shared glint slides over its letters: the
/// letter under it is the sheen, its neighbours the glow, the rest the plain violet. Without motion
/// it is one steady span.
fn shine(text: &str, tick: usize, t: &Theme) -> Vec<Span<'static>> {
    glint_spans(text, tick, t, t.style(Role::Cta), (VIOLET, GLOW))
}

/// The title of the guidance box: bold periwinkle, with the same glint passing over it.
fn guide_title(text: &str, tick: usize, t: &Theme) -> Vec<Span<'static>> {
    let bold = t.style(Role::Guide).add_modifier(Modifier::BOLD);
    glint_spans(text, tick, t, bold, (GUIDE, GUIDE_GLOW))
}

/// `text` in `steady`, one span per letter while the glint moves: the sheen, then `ramp.1` on the
/// neighbours, `ramp.0` everywhere else. Steady, one span, without motion or truecolor.
fn glint_spans(
    text: &str,
    tick: usize,
    t: &Theme,
    steady: Style,
    ramp: ((u8, u8, u8), (u8, u8, u8)),
) -> Vec<Span<'static>> {
    if !t.motion || t.depth != ColorDepth::True {
        return vec![Span::styled(text.to_string(), steady)];
    }
    let len = text.chars().count();
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let colour = match glint(tick, len, i) {
                Glint::Sheen => SHEEN,
                Glint::Glow => ramp.1,
                Glint::Off => ramp.0,
            };
            Span::styled(ch.to_string(), steady.fg(rgb(colour)))
        })
        .collect()
}

/// Red is for a step the user must take, and only on the row the cursor is on; colour marks focus.
fn note_role(c: &Choice, selected: bool) -> Role {
    match c.mark {
        Mark::Ready => Role::Ok,
        Mark::Step if selected => Role::Bad,
        Mark::Step | Mark::Warn | Mark::Dim => Role::Dim,
    }
}

fn option_line(c: &Choice, selected: bool, m: &Marks, t: &Theme) -> Line<'static> {
    let note_role = note_role(c, selected);
    let mut label = t.style(if c.mark == Mark::Dim {
        Role::Dim
    } else {
        Role::Text
    });
    if selected {
        label = label.add_modifier(Modifier::BOLD);
    }
    let width = NOTE_COL - option_prefix(m) - 1;
    // The band starts at the bar, so it never touches the tree line.
    let mut row = vec![
        Span::styled(if selected { m.bar } else { " " }, t.style(Role::Info)),
        Span::styled(
            format!(" {} ", if selected { m.on } else { m.off }),
            t.style(if selected { Role::Info } else { Role::Dim }),
        ),
        Span::styled(format!("{:<width$} ", c.label), label),
        Span::styled(ascii_safe(&c.note, t), t.style(note_role)),
    ];
    if let (true, Some(w)) = (selected, &c.warn) {
        row.push(Span::styled(
            format!("  {} {w}", m.warn),
            t.style(note_role),
        ));
    }
    if selected {
        row = row
            .into_iter()
            .map(|s| s.patch_style(t.style(Role::Hover)))
            .collect();
    }
    let mut spans = vec![Span::styled(format!("{} ", m.rail), t.style(Role::Dim))];
    spans.extend(row);
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tool;
    use crate::tui::theme::ColorDepth;
    use crate::tui::tools_screen::tests::snap;
    use igris_detect::Login::{LoggedIn, LoggedOut};
    use ratatui::{Terminal, backend::TestBackend};

    fn theme(glyphs: Glyphs) -> Theme {
        Theme {
            depth: ColorDepth::None,
            glyphs,
            motion: false,
        }
    }

    fn render(ui: &ChainUi, s: &Snapshot, glyphs: Glyphs, w: u16, h: u16) -> Vec<String> {
        let t = theme(glyphs);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, f.area(), ui, s, &t, 0)).unwrap();
        let b = term.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol().to_string()).collect())
            .collect()
    }

    /// The screen's text and what a click on each row does.
    fn render_hits(ui: &ChainUi, s: &Snapshot, w: u16, h: u16) -> (Vec<String>, HitMap) {
        let t = theme(Glyphs::Unicode);
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hits = HitMap::default();
        term.draw(|f| draw_with(f, f.area(), ui, s, &t, 0, &mut hits))
            .unwrap();
        let b = term.backend().buffer().clone();
        let rows = (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol().to_string()).collect())
            .collect();
        (rows, hits)
    }

    fn click_on(rows: &[String], hits: &HitMap, text: &str) -> Option<Action> {
        let y = rows.iter().position(|r| r.contains(text))?;
        let x = rows[y].find(text)?;
        hits.at(rows[y][..x].chars().count() as u16 + 1, y as u16)
    }

    #[test]
    fn options_the_action_row_and_answered_lines_carry_a_click() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let u = at_builder(&s);
        let (rows, hits) = render_hits(&u, &s, 110, 34);
        assert_eq!(
            click_on(&rows, &hits, "Codex CLI"),
            Some(Action::ChainPick(1))
        );
        assert_eq!(
            click_on(&rows, &hits, "Claude Code  "),
            Some(Action::ChainPick(0))
        );
        assert_eq!(
            click_on(&rows, &hits, "Enter  Use"),
            Some(Action::ChainConfirm)
        );
        assert_eq!(
            click_on(&rows, &hits, "Workspace"),
            Some(Action::ChainTo(0))
        );
        assert_eq!(
            click_on(&rows, &hits, "Terminal only"),
            Some(Action::ChainTo(1))
        );
        assert_eq!(
            click_on(&rows, &hits, "Builder: which agent"),
            None,
            "the question itself is not a button"
        );
        // An open field takes the keys: no option is a click target then.
        let mut u = at_builder(&s);
        u.typing = Some(crate::tui::input::Input::new("x"));
        let (rows, hits) = render_hits(&u, &s, 110, 34);
        assert_eq!(click_on(&rows, &hits, "Codex CLI"), None);
    }

    /// The first question, the Assistant.
    fn at_assistant(s: &Snapshot) -> ChainUi {
        let mut u = ChainUi::new();
        u.settle(s);
        u
    }

    /// The Builder question: the Assistant question answered with its default.
    fn at_builder(s: &Snapshot) -> ChainUi {
        let mut u = at_assistant(s);
        u.enter(s);
        u
    }

    #[test]
    fn the_assistant_question_lists_the_chat_assistants_first_and_terminal_only_last() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        for (glyphs, w) in [(Glyphs::Unicode, 120), (Glyphs::Ascii, 80)] {
            let text = render(&at_assistant(&s), &s, glyphs, w, 36).join("\n");
            assert!(
                text.contains("Assistant: how do you send tasks to IGRIS?"),
                "{text}"
            );
            for row in ["Hermes Agent", "OpenClaw", "Terminal only", "not installed"] {
                assert!(text.contains(row), "{row}: {text}");
            }
            assert!(
                !text.contains("Not installed yet") && !text.contains("Installed\n"),
                "no install group labels on this question: {text}"
            );
            assert!(
                !text.contains("Decision"),
                "the decision line comes after the reviewer, not before: {text}"
            );
            assert!(
                text.contains("Enter  Use the terminal only"),
                "default is Terminal only: {text}"
            );
        }
    }

    #[test]
    fn the_back_hint_is_shown_where_back_goes_somewhere() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        for (glyphs, w) in [(Glyphs::Unicode, 120), (Glyphs::Ascii, 80)] {
            let first = render(&at_assistant(&s), &s, glyphs, w, 36).join("\n");
            assert!(
                !first.contains("back"),
                "Back does nothing on the first question: {first}"
            );
            let second = render(&at_builder(&s), &s, glyphs, w, 36).join("\n");
            assert!(
                second.contains("back"),
                "Back returns to the Assistant from the Builder: {second}"
            );
        }
    }

    #[test]
    fn a_ready_hosted_hermes_is_the_default_row_and_says_hosted() {
        let mut s = snap(&[
            ("claude", true, LoggedIn),
            ("codex", true, LoggedIn),
            ("hermes", true, LoggedIn),
        ]);
        s.hermes.found = true;
        s.hermes.provider = Some("anthropic".into());
        let text = render(&at_assistant(&s), &s, Glyphs::Unicode, 120, 36).join("\n");
        assert!(text.contains("hosted model (anthropic)"), "{text}");
        assert!(text.contains("Enter  Use Hermes"), "{text}");
    }

    #[test]
    fn the_tree_closes_on_the_action_row_right_after_the_options() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        for (glyphs, corner) in [(Glyphs::Unicode, '└'), (Glyphs::Ascii, '`')] {
            let rows = render(&at_builder(&s), &s, glyphs, 120, 36);
            let last = rows.iter().rposition(|r| r.contains("Codex")).unwrap();
            assert!(
                rows[last + 1]
                    .trim_start()
                    .starts_with(&format!("{corner}--"))
                    || rows[last + 1]
                        .trim_start()
                        .starts_with(&format!("{corner}──")),
                "the corner sits on the action row: {rows:#?}"
            );
            assert!(rows[last + 1].contains("choose"), "{rows:#?}");
            assert_eq!(
                rows.iter()
                    .filter(|r| r.trim_start().starts_with(corner))
                    .count(),
                1,
                "{rows:#?}"
            );
        }
    }

    #[test]
    fn the_call_to_action_names_the_enter_key_in_words_and_appears_once() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
            let rows = render(&at_builder(&s), &s, glyphs, 120, 36);
            assert_eq!(
                rows.iter()
                    .filter(|r| r.contains("Enter  Use Claude Code"))
                    .count(),
                1,
                "{rows:#?}"
            );
            assert!(rows.iter().all(|r| !r.contains('⏎')), "{rows:#?}");
        }
    }

    #[test]
    fn a_missing_agent_says_how_to_install_it_in_the_call_to_action() {
        let s = snap(&[("qodercli", false, LoggedIn)]);
        let rows = render(&at_builder(&s), &s, Glyphs::Unicode, 120, 36).join("\n");
        assert!(rows.contains("Enter  How to install"), "{rows}");
        let s = snap(&[("codex", false, LoggedIn)]);
        let rows = render(&at_builder(&s), &s, Glyphs::Unicode, 120, 36).join("\n");
        assert!(rows.contains("Enter  Install Codex"), "{rows}");
        assert!(!rows.contains("comes in the next step"), "{rows}");
    }

    fn truecolour_with_motion() -> Theme {
        Theme {
            depth: ColorDepth::True,
            glyphs: Glyphs::Unicode,
            motion: true,
        }
    }

    fn fgs(spans: &[Span<'static>]) -> Vec<Option<ratatui::style::Color>> {
        spans.iter().map(|s| s.style.fg).collect()
    }

    #[test]
    fn the_glint_slides_over_the_letters_one_step_per_tick_then_rests() {
        let t = truecolour_with_motion();
        let sheen = Some(rgb(crate::tui::style::SHEEN));
        let at = |tick| shine("Use Codex", tick, &t);
        let lead = |tick| fgs(&at(tick)).iter().position(|c| *c == sheen);
        assert_eq!(at(0).len(), 9, "one span per letter");
        let path: Vec<_> = (2..=10).map(lead).collect();
        assert_eq!(
            path,
            (0..=8).map(Some).collect::<Vec<_>>(),
            "the brightest letter moves right one step per tick"
        );
        let violet = Some(rgb(crate::tui::style::VIOLET));
        assert!(
            fgs(&at(14)).iter().all(|c| *c == violet),
            "at rest every letter is the plain violet: {:?}",
            fgs(&at(14))
        );
        assert_eq!(fgs(&at(0)), fgs(&at(27)), "the cycle repeats");
    }

    #[test]
    fn every_letter_of_the_glint_stays_bold_and_has_no_background() {
        let t = truecolour_with_motion();
        for tick in 0..30 {
            for span in shine("Use Codex", tick, &t) {
                assert!(
                    span.style
                        .add_modifier
                        .contains(ratatui::style::Modifier::BOLD),
                    "tick {tick}"
                );
                assert_eq!(span.style.bg, None, "tick {tick}: no rectangle");
            }
        }
    }

    #[test]
    fn without_motion_the_call_to_action_is_one_steady_span() {
        for depth in [ColorDepth::True, ColorDepth::Ansi16, ColorDepth::None] {
            let t = Theme {
                depth,
                glyphs: Glyphs::Unicode,
                motion: false,
            };
            let spans = shine("Use Codex", 5, &t);
            assert_eq!(spans.len(), 1, "{depth:?}");
            assert_eq!(spans[0].style, t.style(Role::Cta), "{depth:?}");
        }
        let odd = Theme {
            depth: ColorDepth::Ansi16,
            glyphs: Glyphs::Unicode,
            motion: true,
        };
        assert_eq!(
            shine("Use Codex", 5, &odd).len(),
            1,
            "motion needs truecolor"
        );
    }

    #[test]
    fn the_glint_never_changes_the_text_on_screen() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let u = at_builder(&s);
        let t = truecolour_with_motion();
        let text_at = |tick| {
            let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
            term.draw(|f| draw(f, f.area(), &u, &s, &t, tick)).unwrap();
            let b = term.backend().buffer().clone();
            let rows: Vec<String> = (0..36)
                .map(|y| (0..120).map(|x| b[(x, y)].symbol().to_string()).collect())
                .collect();
            rows[rows.iter().position(|r| r.contains("Use Claude")).unwrap()].clone()
        };
        let first = text_at(0);
        for tick in 1..30 {
            assert_eq!(text_at(tick), first, "tick {tick}");
        }
    }

    #[test]
    fn the_call_to_action_is_violet_text_with_no_rectangle_behind_it() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let (b, rows) = true_colour(&at_builder(&s), &s);
        let st = cell_style(&b, &rows, "Use Claude");
        assert_eq!(st.fg, Some(rgb(crate::tui::style::VIOLET)));
        assert_eq!(st.bg, Some(ratatui::style::Color::Reset), "no rectangle");
    }

    #[test]
    fn the_selected_band_starts_at_the_marker_bar_not_at_the_tree_line() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let (b, rows) = true_colour(&at_builder(&s), &s);
        let y = rows.iter().position(|r| r.contains('▌')).unwrap();
        let col = |ch: char| rows[y].chars().position(|c| c == ch).unwrap() as u16;
        let hover = rgb((0x1a, 0x15, 0x27));
        assert_ne!(
            b[(col('│'), y as u16)].bg,
            hover,
            "the tree line stays clear"
        );
        assert_eq!(
            b[(col('▌'), y as u16)].bg,
            hover,
            "the band starts at the bar"
        );
        assert_eq!(b[(col('●'), y as u16)].bg, hover);
    }

    #[test]
    fn history_status_and_option_notes_share_one_column() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let u = at_builder(&s);
        let note = u.choices(&s)[0].note.clone();
        for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
            let rows = render(&u, &s, glyphs, 120, 36);
            let col = |needle: &str, row: &str| {
                let b = row
                    .find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {row}"));
                row[..b].chars().count()
            };
            let hist = rows.iter().find(|r| r.contains("Workspace")).unwrap();
            let opt = rows.iter().find(|r| r.contains("Claude Code")).unwrap();
            assert_eq!(col("ready", hist), col(&note, opt), "{glyphs:?}: {rows:#?}");
        }
    }

    #[test]
    fn the_longest_agent_name_keeps_history_and_option_notes_in_one_column() {
        let s = snap(&[("copilot", true, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.cursor = u
            .choices(&s)
            .iter()
            .position(|c| c.id == "copilot")
            .unwrap();
        u.enter(&s);
        for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
            let rows = render(&u, &s, glyphs, 80, 36);
            let col = |needle: &str, row: &str| {
                let b = row
                    .find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {row}"));
                row[..b].chars().count()
            };
            let hist = rows
                .iter()
                .find(|r| r.contains("GitHub Copilot CLI"))
                .unwrap();
            let opt = rows.iter().find(|r| r.contains("Codex CLI")).unwrap();
            assert_eq!(
                col("ready", hist),
                col("ready", opt),
                "{glyphs:?}: {rows:#?}"
            );
        }
    }

    #[test]
    fn every_agent_name_fits_before_the_note_column() {
        for g in [
            crate::catalog::Group::Builder,
            crate::catalog::Group::Reviewer,
        ] {
            for t in crate::catalog::tools_in(g) {
                assert!(
                    t.name.chars().count() <= 18,
                    "{} is wider than the history column leaves room for",
                    t.name
                );
            }
        }
    }

    #[test]
    fn the_selected_row_has_a_bar_and_the_others_do_not() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let rows = render(&at_builder(&s), &s, Glyphs::Unicode, 120, 36);
        let bars: Vec<_> = rows.iter().filter(|r| r.contains('▌')).collect();
        assert_eq!(bars.len(), 1, "{rows:#?}");
        assert!(bars[0].contains("Claude Code"));
    }

    #[test]
    fn group_labels_appear_only_when_both_groups_exist() {
        let both = snap(&[("claude", true, LoggedIn), ("gemini", false, LoggedIn)]);
        let rows = render(&at_builder(&both), &both, Glyphs::Unicode, 120, 36).join("\n");
        assert!(
            rows.contains("Installed") && rows.contains("Not installed yet"),
            "{rows}"
        );
        let only = snap(&[("claude", true, LoggedIn)]);
        let rows = render(&at_builder(&only), &only, Glyphs::Unicode, 120, 36).join("\n");
        assert!(
            !rows.contains("Not installed yet") && !rows.contains("Installed"),
            "{rows}"
        );
    }

    fn cell_style(
        buf: &ratatui::buffer::Buffer,
        rows: &[String],
        needle: &str,
    ) -> ratatui::style::Style {
        let y = rows
            .iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle}"));
        let x = rows[y]
            .find(needle)
            .map(|b| rows[y][..b].chars().count())
            .unwrap();
        buf[(x as u16, y as u16)].style()
    }

    fn true_colour(ui: &ChainUi, s: &Snapshot) -> (ratatui::buffer::Buffer, Vec<String>) {
        let t = Theme {
            depth: ColorDepth::True,
            glyphs: Glyphs::Unicode,
            motion: false,
        };
        let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
        term.draw(|f| draw(f, f.area(), ui, s, &t, 0)).unwrap();
        let b = term.backend().buffer().clone();
        let rows = (0..36)
            .map(|y| (0..120).map(|x| b[(x, y)].symbol().to_string()).collect())
            .collect();
        (b, rows)
    }

    #[test]
    fn history_is_quieter_than_the_question() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.enter(&s);
        let (b, rows) = true_colour(&u, &s);
        let t = Theme {
            depth: ColorDepth::True,
            glyphs: Glyphs::Unicode,
            motion: false,
        };
        assert_eq!(
            cell_style(&b, &rows, "Workspace").fg,
            t.style(Role::Dim).fg,
            "answered label is dim"
        );
        let q = cell_style(&b, &rows, "Reviewer: which agent reviews the code?");
        assert!(
            q.add_modifier.contains(ratatui::style::Modifier::BOLD),
            "the question title is bold"
        );
    }

    #[test]
    fn colour_marks_focus_the_step_is_red_only_on_the_selected_row() {
        let s = snap(&[("claude", true, LoggedOut), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        let red = Theme {
            depth: ColorDepth::True,
            glyphs: Glyphs::Unicode,
            motion: false,
        }
        .style(Role::Bad)
        .fg;
        let (b, rows) = true_colour(&u, &s); // the default is Codex, so Claude is not selected
        assert_ne!(cell_style(&b, &rows, "needs a step").fg, red);
        u.cursor = u.choices(&s).iter().position(|c| c.id == "claude").unwrap();
        let (b, rows) = true_colour(&u, &s);
        assert_eq!(cell_style(&b, &rows, "needs a step").fg, red);
    }

    #[test]
    fn history_stays_above_the_question_and_the_footer_is_one_line() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.enter(&s);
        let rows = render(&u, &s, Glyphs::Unicode, 120, 36);
        let h = rows
            .iter()
            .position(|r| r.contains("Builder") && r.contains("Claude Code"))
            .unwrap();
        let q = rows.iter().position(|r| r.contains("Reviewer")).unwrap();
        assert!(h < q, "{rows:#?}");
        let keys: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.contains("q quit"))
            .collect();
        assert_eq!(keys.len(), 1, "{rows:#?}");
        assert_eq!(keys[0].0, rows.len() - 1);
    }

    #[test]
    fn at_80x24_with_three_agents_the_whole_active_zone_is_visible() {
        let s = snap(&[
            ("claude", true, LoggedIn),
            ("codex", true, LoggedIn),
            ("gemini", true, LoggedIn),
        ]);
        let mut u = at_builder(&s);
        u.enter(&s);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Reviewer",
            "Claude Code",
            "Codex",
            "Gemini",
            "↑/↓ choose",
            "q quit",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
    }

    #[test]
    fn ascii_glyphs_replace_the_marks() {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.enter(&s);
        let text = render(&u, &s, Glyphs::Ascii, 100, 30).join("\n");
        for g in ['◇', '◆', '●', '○', '│', '└', '↑', '↓', '←', '·', '⚠'] {
            assert!(!text.contains(g), "{g} in an ASCII terminal:\n{text}");
        }
        assert!(text.contains("Reviewer"), "{text}");
    }

    #[test]
    fn an_ascii_terminal_gets_no_middle_dot_even_in_the_status_words() {
        let s = snap(&[
            ("claude", true, igris_detect::Login::Unknown),
            ("codex", true, igris_detect::Login::Unknown),
        ]);
        let mut u = at_builder(&s);
        u.enter(&s);
        let text = render(&u, &s, Glyphs::Ascii, 100, 30).join("\n");
        assert!(text.contains("login unverified"), "{text}");
        assert!(text.is_ascii(), "{text}");
    }

    use crate::tui::chain::model::{Step, Work};
    use igris_detect::Login::Unknown;

    fn connecting(kind: &str) -> (Snapshot, ChainUi) {
        let other = if kind == "claude" { "codex" } else { "claude" };
        let s = snap(&[(kind, true, LoggedOut), (other, true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.builder = Some(kind.into());
        u.reviewer = Some(other.into());
        u.decision = Some("rules".into());
        u.step = Step::End;
        u.settle(&s);
        (s, u)
    }

    fn failed(u: &mut ChainUi, s: &Snapshot) {
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "not logged in".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.settle(s);
    }

    #[test]
    fn a_long_failure_reason_keeps_the_unchanged_and_fix_lines_visible_at_80x24() {
        let (s, mut u) = connecting("claude");
        u.work.insert(
            "claude".into(),
            Work::CheckFailed {
                reason: "the agent answered with a very long message about its account, its plan and its limits, which wraps over several rows of the box".into(),
                fix: Some("claude auth login".into()),
            },
        );
        u.settle(&s);
        let rows = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(rows.contains("Unchanged:"), "{rows}");
        assert!(rows.contains("Fix: claude auth login"), "{rows}");
        assert!(
            rows.contains("Check again"),
            "the recovery action stays: {rows}"
        );
    }

    #[test]
    fn connect_failure_box_takes_priority_over_explanation_at_80x24() {
        let (s, mut u) = connecting("claude");
        u.work.insert("claude".into(), Work::CheckFailed {
            reason: format!("{} and requires attention before the next attempt", "the agent answered with a very long message about its account, its plan and its limits, which wraps over several rows of the box ".repeat(3)),
            fix: Some("claude auth login".into()),
        });
        u.settle(&s);
        assert_eq!(u.history(&s).len(), 5);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("Fix: claude auth login"), "{text}");
    }

    #[test]
    fn the_row_count_of_a_wrapped_text_matches_what_the_paragraph_really_draws() {
        let texts = [
            "short",
            "Claude Code: not logged in.\nUnchanged: no setting was changed.\nFix: claude auth login",
            "the agent answered with a very long message about its account, its plan and its limits",
            "https://docs.anthropic.com/en/docs/claude-code/overview. Install it yourself, then press r",
            "one\n\nthree",
        ];
        for text in texts {
            for width in [12u16, 20, 37, 60] {
                let mut term = Terminal::new(TestBackend::new(width, 40)).unwrap();
                term.draw(|f| {
                    f.render_widget(
                        Paragraph::new(text).wrap(ratatui::widgets::Wrap { trim: true }),
                        f.area(),
                    )
                })
                .unwrap();
                let b = term.backend().buffer().clone();
                let last = (0..40)
                    .rposition(|y| (0..width).any(|x| b[(x, y)].symbol() != " "))
                    .unwrap()
                    + 1;
                assert_eq!(wrapped_rows(text, width), last, "{text:?} at {width}");
            }
        }
    }

    #[test]
    fn the_workspace_question_offers_the_herdr_install_with_the_exact_command() {
        let mut s = snap(&[("claude", true, LoggedIn)]);
        s.herdr.found = false;
        let mut u = ChainUi::new();
        u.settle(&s);
        let rows = render(&u, &s, Glyphs::Unicode, 160, 36).join("\n");
        let cmd = crate::tui::install::quote_cmd(tool("herdr").unwrap().install.unwrap());
        assert!(rows.contains("Install Herdr in the background"), "{rows}");
        assert!(rows.contains(&cmd), "{rows}");
        assert!(rows.contains("Enter  Install Herdr"), "{rows}");
    }

    #[test]
    fn an_agent_without_a_command_says_so_in_a_box_and_has_one_way_out() {
        let s = snap(&[("qodercli", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.cursor = u
            .choices(&s)
            .iter()
            .position(|c| c.id == "qodercli")
            .unwrap();
        u.enter(&s);
        let text = render(&u, &s, Glyphs::Unicode, 140, 36).join("\n");
        assert!(
            text.contains("Install: Qoder CLI is not installed"),
            "{text}"
        );
        assert!(text.contains('╭'), "{text}");
        assert!(text.contains("Enter  Choose another agent"), "{text}");
    }

    #[test]
    fn a_vendor_script_agent_shows_the_line_to_copy_and_never_runs_it() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.cursor = u.choices(&s).iter().position(|c| c.id == "claude").unwrap();
        assert_eq!(u.enter(&s), None, "nothing is run");
        let text = render(&u, &s, Glyphs::Unicode, 160, 36).join("\n");
        assert!(text.contains("Enter  Copy the command"), "{text}");
        let line =
            crate::tui::install::script_line(tool("claude").unwrap(), cfg!(windows)).unwrap();
        assert!(text.contains(line), "{text}");
    }

    #[test]
    fn a_running_install_shows_the_clock_in_history_and_a_wait_line_without_a_call_to_action() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.builder = Some("claude".into());
        u.reviewer = Some("codex".into());
        u.decision = Some("rules".into());
        u.step = Step::End;
        u.work
            .insert("claude".into(), Work::Installing { secs: 42 });
        u.settle(&s);
        let text = render(&u, &s, Glyphs::Unicode, 120, 36).join("\n");
        assert!(text.contains("installing 00:42"), "history: {text}");
        assert!(
            text.contains("Installing Claude Code: 00:42"),
            "wait line: {text}"
        );
        assert!(!text.contains("Enter  "), "nothing to confirm: {text}");
        assert!(text.contains("r re-scan"), "{text}");
    }

    #[test]
    fn a_failure_box_has_three_lines_and_the_fix() {
        let (s, mut u) = connecting("claude");
        failed(&mut u, &s);
        let text = render(&u, &s, Glyphs::Unicode, 140, 36).join("\n");
        for want in [
            "Claude Code: not logged in.",
            "Unchanged: no setting was changed.",
            "Fix: claude auth login",
            "Enter  Check again",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
    }

    #[test]
    fn the_connect_question_lists_methods_and_one_call_to_action() {
        let (s, u) = connecting("claude");
        let rows = render(&u, &s, Glyphs::Unicode, 120, 36);
        let text = rows.join("\n");
        for want in ["Log in", "Check now", "Choose another agent"] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
        assert_eq!(
            rows.iter().filter(|r| r.contains("Enter  Log in")).count(),
            1,
            "{text}"
        );
    }

    #[test]
    fn at_80x24_the_failure_box_and_the_call_to_action_are_visible() {
        let (s, mut u) = connecting("claude");
        failed(&mut u, &s);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in ["Fix: claude auth login", "Enter  Check again", "q quit"] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
    }

    #[test]
    fn ascii_has_no_unicode_marks_in_install_and_connect() {
        let (s, mut u) = connecting("claude");
        failed(&mut u, &s);
        let text = render(&u, &s, Glyphs::Ascii, 120, 36).join("\n");
        assert!(text.is_ascii(), "{text}");
        let s2 = snap(&[("claude", true, Unknown), ("codex", true, Unknown)]);
        let mut u2 = at_builder(&s2);
        u2.enter(&s2);
        u2.enter(&s2);
        let text = render(&u2, &s2, Glyphs::Ascii, 120, 36).join("\n");
        assert!(text.is_ascii(), "{text}");
    }

    #[test]
    fn red_is_only_for_a_selected_step_the_user_must_take() {
        let mut c = Choice {
            id: "claude".into(),
            label: "Claude Code".into(),
            note: "installed · login unverified".into(),
            mark: Mark::Warn,
            warn: Some("same agent, new session".into()),
            cta: None,
        };
        assert_eq!(
            note_role(&c, true),
            Role::Dim,
            "unverified, and the neutral same-agent note"
        );
        c.mark = Mark::Step;
        assert_eq!(note_role(&c, false), Role::Dim);
        assert_eq!(note_role(&c, true), Role::Bad);
        c.mark = Mark::Ready;
        assert_eq!(note_role(&c, false), Role::Ok);
    }

    #[test]
    fn no_next_banner_and_no_rail() {
        let s = snap(&[("claude", true, LoggedIn)]);
        let text = render(&at_builder(&s), &s, Glyphs::Unicode, 120, 36).join("\n");
        assert!(text.contains("Builder"), "the question is drawn:\n{text}");
        assert!(!text.contains("Next:"), "{text}");
        assert!(!text.contains("Scan"), "{text}");
    }

    #[test]
    fn the_herdr_command_is_on_its_install_row_once_with_no_box_repeating_it() {
        let mut s = snap(&[("claude", true, LoggedIn)]);
        s.herdr.found = false;
        let mut u = ChainUi::new();
        u.settle(&s);
        let rows = render(&u, &s, Glyphs::Unicode, 160, 36);
        let cmd = crate::tui::install::quote_cmd(tool("herdr").unwrap().install.unwrap());
        assert_eq!(
            rows.iter().filter(|r| r.contains(&cmd)).count(),
            1,
            "{rows:#?}"
        );
        assert!(!rows.iter().any(|r| r.contains('╭')), "no box: {rows:#?}");
    }

    #[test]
    fn a_box_names_the_agent_install_when_no_coding_agent_is_installed() {
        let s = snap(&[("claude", false, LoggedIn), ("codex", false, LoggedIn)]);
        let rows = render(&at_builder(&s), &s, Glyphs::Unicode, 160, 36);
        assert!(
            rows.iter()
                .any(|r| r.contains("No coding agent is installed")),
            "{rows:#?}"
        );
        assert!(rows.iter().any(|r| r.contains('╭')), "a box: {rows:#?}");
    }

    #[test]
    fn the_guidance_box_is_periwinkle_on_its_border_and_title_and_white_in_its_body() {
        use crate::tui::style::GUIDE;
        let s = snap(&[("claude", false, LoggedIn), ("codex", false, LoggedIn)]);
        let (b, rows) = true_colour(&at_builder(&s), &s);
        let guide = Some(rgb(GUIDE));
        assert_eq!(cell_style(&b, &rows, "╭").fg, guide, "border");
        let title = cell_style(&b, &rows, "Needs a step");
        assert_eq!(title.fg, guide, "title");
        assert!(title.add_modifier.contains(ratatui::style::Modifier::BOLD));
        let body = cell_style(&b, &rows, "No coding agent");
        assert_ne!(body.fg, guide, "the body stays readable white");
    }

    #[test]
    fn the_guidance_title_glints_from_periwinkle_through_a_light_tint_to_the_sheen() {
        use crate::tui::style::{GUIDE, GUIDE_GLOW, SHEEN};
        let t = truecolour_with_motion();
        let at = |tick| guide_title("Needs a step", tick, &t);
        let sheen = Some(rgb(SHEEN));
        let lead = |tick| fgs(&at(tick)).iter().position(|c| *c == sheen);
        assert_eq!(at(0).len(), 12, "one span per letter");
        let path: Vec<_> = (2..=6).map(lead).collect();
        assert_eq!(path, (0..=4).map(Some).collect::<Vec<_>>());
        assert!(
            fgs(&at(4)).contains(&Some(rgb(GUIDE_GLOW))),
            "neighbours glow"
        );
        assert!(
            fgs(&at(20)).iter().all(|c| *c == Some(rgb(GUIDE))),
            "at rest"
        );
        for tick in 0..40 {
            let spans = at(tick);
            let text: String = spans.iter().map(|s| s.content.to_string()).collect();
            assert_eq!(text, "Needs a step", "tick {tick}");
            assert!(spans.iter().all(|s| {
                s.style
                    .add_modifier
                    .contains(ratatui::style::Modifier::BOLD)
                    && s.style.bg.is_none()
            }));
        }
    }

    #[test]
    fn without_motion_the_guidance_title_is_one_steady_bold_span() {
        for depth in [ColorDepth::True, ColorDepth::Ansi16, ColorDepth::None] {
            let t = Theme {
                depth,
                glyphs: Glyphs::Unicode,
                motion: false,
            };
            let spans = guide_title("Needs a step", 5, &t);
            assert_eq!(spans.len(), 1, "{depth:?}");
            assert_eq!(
                spans[0].style,
                t.style(Role::Guide)
                    .add_modifier(ratatui::style::Modifier::BOLD)
            );
        }
    }

    // ---- Pipeline and Verify (slice 4a) ----

    fn ready_pair() -> Snapshot {
        snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)])
    }

    #[test]
    fn question_screens_explain_why_before_asking() {
        let s = ready_pair();
        for (step, why, question) in [
            (
                Step::Workspace,
                "Separate panes let you watch each tool and step in.",
                "Workspace: Herdr runs your agents side by side",
            ),
            (
                Step::Assistant,
                "A chat assistant lets you send tasks from a chat app; Terminal needs nothing else.",
                "Assistant: how do you send tasks to IGRIS?",
            ),
            (
                Step::Builder,
                "The builder works on a separate branch; your own branch changes only when you merge.",
                "Builder: which agent writes the code?",
            ),
            (
                Step::Reviewer,
                "A second tool reads the builder's changes, even if it is the same tool in a new session.",
                "Reviewer: which agent reviews the code?",
            ),
            (
                Step::Decision,
                "This decides whether a task needs your approval; Jev sends the task text off your machine.",
                "Decision: what decides how risky a task is?",
            ),
            (
                Step::Pipeline,
                "Your check command, not the agent's say-so, helps decide when a task is done.",
                "Checks: which command proves the work is done?",
            ),
        ] {
            let mut u = ChainUi::new();
            u.step = step;
            let rows = render(&u, &s, Glyphs::Unicode, 160, 36);
            let reason = rows.iter().position(|r| r.contains(why)).expect("why line");
            let ask = rows
                .iter()
                .position(|r| r.contains(question))
                .expect("question");
            assert!(reason < ask, "{step:?}: {rows:#?}");
        }
    }

    fn on_pipeline(s: &Snapshot, proposals: &[(&str, &str)]) -> ChainUi {
        let mut u = at_builder(s);
        u.proposals = proposals
            .iter()
            .map(|(c, w)| crate::tui::chain::model::Proposal {
                command: (*c).into(),
                why: (*w).into(),
            })
            .collect();
        u.risky = vec![".env*".into(), "**/auth/**".into()];
        u.enter(s);
        u.enter(s);
        u.enter(s);
        assert_eq!(u.step, Step::Pipeline);
        u
    }

    #[test]
    fn the_pipeline_question_lists_the_commands_the_risk_paths_and_one_call_to_action() {
        let s = ready_pair();
        let u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Checks: which command proves the work is done?",
            "cargo test",
            "found Cargo.toml",
            "Type my own command",
            "These paths need your approval before a merge:",
            ".env*, **/auth/** · edit them in igris.toml",
            "Check with this command",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
        assert_eq!(text.matches("Check with this command").count(), 1);
    }

    #[test]
    fn the_open_field_shows_the_typed_text_a_caret_and_only_the_keys_that_still_work() {
        let s = ready_pair();
        let mut u = on_pipeline(&s, &[]);
        u.enter(&s);
        u.typing = Some(Input::new("make verify"));
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("make verify▏"), "{text}");
        assert!(text.contains("Use this command") && text.contains("Esc close the field"));
        assert!(
            !text.contains("re-scan"),
            "r is a letter while typing:\n{text}"
        );
        assert!(
            !text.contains("q quit"),
            "q is a letter while typing:\n{text}"
        );
        assert!(text.contains("Ctrl-C quit"), "{text}");
        assert!(
            !text.contains("Enter confirms"),
            "the action row already says it:\n{text}"
        );
        let ascii = render(&u, &s, Glyphs::Ascii, 80, 24).join("\n");
        assert!(ascii.contains("make verify_"), "{ascii}");
    }

    #[test]
    fn the_verify_rows_say_the_role_and_the_result_and_check_all_leads() {
        let s = ready_pair();
        let mut u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        u.enter(&s);
        u.work.insert("claude".into(), Work::Passed { ms: 2100 });
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Test tools: make sure every tool you chose works",
            "Test the tools now",
            "Claude Code",
            "Builder · replied in 2.1 s",
            "Reviewer · not checked yet",
            "Workspace · not checked yet",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
        let ascii = render(&u, &s, Glyphs::Ascii, 80, 24).join("\n");
        assert!(!ascii.contains('·'), "ASCII has no middle dot:\n{ascii}");
    }

    #[test]
    fn a_running_check_shows_the_wait_line_and_no_call_to_action() {
        let s = ready_pair();
        let mut u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        u.enter(&s);
        u.work.insert("claude".into(), Work::Checking { secs: 7 });
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("Checking Claude Code: 00:07"), "{text}");
        assert!(!text.contains("Check all"), "{text}");
    }

    #[test]
    fn at_80x24_six_history_lines_the_rows_the_failure_box_and_the_action_are_visible() {
        let s = ready_pair();
        let mut u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        u.enter(&s);
        u.work.insert(
            "herdr".into(),
            Work::CheckFailed {
                reason: "herdr did not answer within 20 seconds, so the workspace cannot start"
                    .into(),
                fix: Some("run herdr --version in a terminal and read its error".into()),
            },
        );
        assert_eq!(u.history(&s).len(), 6, "the six answered lines");
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Checks",
            "Test tools: make sure every tool you chose works",
            "Check again",
            "Herdr",
            "Needs a step",
            "Fix: run herdr --version",
            "q quit",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
    }

    #[test]
    fn a_short_terminal_still_shows_the_note_and_the_call_to_action_of_the_pipeline_question() {
        let s = ready_pair();
        let u = on_pipeline(
            &s,
            &[
                ("make check", "in igris.toml"),
                ("cargo test", "found Cargo.toml"),
                ("npm test", "found package.json"),
                ("pytest", "found pyproject.toml"),
            ],
        );
        for h in 14..=24 {
            let text = render(&u, &s, Glyphs::Unicode, 80, h).join("\n");
            assert!(
                text.contains("These paths need your approval")
                    && text.contains("edit them in igris.toml")
                    && text.contains("Check with this command"),
                "at height {h}:\n{text}"
            );
        }
    }

    #[test]
    fn the_step_explanation_precedes_the_question_and_preserves_existing_notes() {
        let s = ready_pair();
        let u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        let rows = render(&u, &s, Glyphs::Unicode, 80, 24);
        let explanation = rows
            .iter()
            .position(|r| r.contains("Your check command"))
            .unwrap();
        let question = rows
            .iter()
            .position(|r| r.contains("Checks: which command"))
            .unwrap();
        assert!(explanation < question, "{rows:#?}");
        assert!(
            rows.iter()
                .any(|r| r.contains("These paths need your approval")),
            "{rows:#?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("edit them in igris.toml")),
            "{rows:#?}"
        );
    }

    #[test]
    fn pipeline_explanation_is_complete_or_omitted_at_80x24() {
        let s = ready_pair();
        let mut u = on_pipeline(&s, &[("cargo test", "found Cargo.toml")]);
        for n in 1..=35 {
            u.risky = vec!["a-long-risk-path/".repeat(n)];
            let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
            assert!(
                !text.contains("Your check command") || text.contains("done."),
                "n={n}\n{text}"
            );
        }
    }

    use crate::tui::apply::DiffLine;
    use crate::tui::chain::model::LinkView;

    /// The Link question with a planned change of `n` added lines.
    fn on_link(s: &Snapshot, diff: Vec<DiffLine>, same: bool) -> ChainUi {
        let mut u = on_pipeline(s, &[("cargo test", "found Cargo.toml")]);
        u.enter(s);
        for id in ["herdr", "claude", "codex"] {
            u.work.insert(id.into(), Work::Passed { ms: 900 });
        }
        u.enter(s);
        assert_eq!(u.step, Step::Link);
        u.link = Some(LinkView {
            path: "/home/dev/repo/igris.toml".into(),
            in_repo: true,
            other: Some("your user config folder"),
            existed: diff.iter().any(|l| !matches!(l, DiffLine::Add(_))),
            same,
            diff,
            ..LinkView::default()
        });
        u
    }

    fn fresh_file(n: usize) -> Vec<DiffLine> {
        (0..n)
            .map(|i| DiffLine::Add(format!("key{i} = \"value\"")))
            .collect()
    }

    #[test]
    fn the_link_question_shows_the_summary_the_diff_and_the_write_action() {
        let s = ready_pair();
        let u = on_link(&s, fresh_file(4), false);
        for (glyphs, w) in [(Glyphs::Unicode, 120), (Glyphs::Ascii, 80)] {
            let text = render(&u, &s, glyphs, w, 30).join("\n");
            for want in [
                "Save: write these answers to igris.toml?",
                "New file, 4 lines",
                "+ key0 = \"value\"",
                "Write igris.toml",
                "Put it in your user config folder instead",
            ] {
                assert!(text.contains(want), "missing {want}:\n{text}");
            }
        }
    }

    #[test]
    fn the_longest_step_name_still_has_a_space_before_its_answer_in_the_history() {
        let s = ready_pair();
        let u = on_link(&s, fresh_file(2), false);
        let text = render(&u, &s, Glyphs::Unicode, 120, 30).join("\n");
        let line = text
            .lines()
            .find(|l| l.contains("Test tools"))
            .unwrap_or_else(|| panic!("no Test tools line:\n{text}"));
        let after = line.split("Test tools").nth(1).unwrap();
        assert!(
            after.starts_with(' ') && after.trim_start().len() > 1,
            "{line:?}"
        );
    }

    #[test]
    fn a_changed_file_counts_what_is_added_and_removed_and_says_the_old_one_is_kept() {
        let s = ready_pair();
        let u = on_link(
            &s,
            vec![
                DiffLine::Same("[agents]".into()),
                DiffLine::Del("builder = \"codex\"".into()),
                DiffLine::Add("builder = \"claude\"".into()),
            ],
            false,
        );
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(
            text.contains("+1 added") && text.contains("−1 removed"),
            "{text}"
        );
        assert!(text.contains("kept as a backup"), "{text}");
        let ascii = render(&u, &s, Glyphs::Ascii, 100, 30).join("\n");
        assert!(
            ascii.contains("-1 removed") && !ascii.contains('−'),
            "{ascii}"
        );
    }

    #[test]
    fn a_file_that_already_matches_says_so_and_offers_continue() {
        let s = ready_pair();
        let u = on_link(&s, vec![DiffLine::Same("a".into())], true);
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(
            text.contains("already matches") && text.contains("Continue"),
            "{text}"
        );
        assert!(!text.contains("Write igris.toml"), "{text}");
    }

    #[test]
    fn at_80x24_a_long_file_shows_a_window_of_the_diff_the_options_and_the_action() {
        let s = ready_pair();
        let u = on_link(&s, fresh_file(40), false);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Save: write these answers",
            "New file, 40 lines",
            "key0 =",
            "PgDn",
            "Write igris.toml",
            "Put it in your user config folder instead",
            "q quit",
        ] {
            assert!(text.contains(want), "missing {want}:\n{text}");
        }
        assert!(
            !text.contains("key39"),
            "only a window of the diff is shown:\n{text}"
        );
    }

    #[test]
    fn paging_moves_the_window_and_says_which_lines_are_shown() {
        let s = ready_pair();
        let mut u = on_link(&s, fresh_file(40), false);
        u.scroll_diff(20);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("key20 ="), "{text}");
        assert!(!text.contains("key0 ="), "{text}");
        assert!(text.contains("21-"), "the range starts at line 21:\n{text}");
    }

    #[test]
    fn a_short_terminal_still_shows_the_options_and_the_call_to_action_of_the_link_question() {
        let s = ready_pair();
        let u = on_link(&s, fresh_file(40), false);
        for h in 16..=24 {
            let text = render(&u, &s, Glyphs::Unicode, 80, h).join("\n");
            assert!(
                text.contains("Write igris.toml") && text.contains("Put it in your user config"),
                "at height {h}:\n{text}"
            );
        }
    }

    #[test]
    fn a_very_short_terminal_draws_the_link_question_without_panicking() {
        // Fewer rows than the options need: the diff gives way, nothing underflows.
        let s = ready_pair();
        let u = on_link(&s, fresh_file(40), false);
        for h in 6..=15 {
            let text = render(&u, &s, Glyphs::Unicode, 80, h).join("\n");
            assert!(!text.contains("key39"), "at height {h}:\n{text}");
        }
    }

    #[test]
    fn a_failed_write_shows_its_reason_in_the_guidance_box() {
        let s = ready_pair();
        let mut u = on_link(&s, fresh_file(4), false);
        u.link.as_mut().unwrap().outcome = Some(Err("Permission denied".into()));
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(
            text.contains("Needs a step") && text.contains("Permission denied"),
            "{text}"
        );
        assert!(text.contains("Write igris.toml"), "{text}");
    }

    #[test]
    fn a_written_file_says_where_it_went() {
        let s = ready_pair();
        let mut u = on_link(&s, vec![DiffLine::Same("a".into())], true);
        u.link.as_mut().unwrap().outcome = Some(Ok(
            "Wrote /home/dev/repo/igris.toml. Commit it before you run a task.".into(),
        ));
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(text.contains("Wrote /home/dev/repo/igris.toml"), "{text}");
    }

    #[test]
    fn while_the_change_is_not_planned_yet_the_question_waits_in_words() {
        let s = ready_pair();
        let mut u = on_link(&s, vec![], false);
        u.link = None;
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(
            text.contains("Preparing the change to igris.toml"),
            "{text}"
        );
    }

    #[test]
    fn a_new_file_of_one_line_is_singular() {
        let s = ready_pair();
        let u = on_link(&s, fresh_file(1), false);
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(
            text.contains("New file, 1 line") && !text.contains("1 lines"),
            "{text}"
        );
    }

    #[test]
    fn at_80x24_an_existing_files_summary_keeps_the_range_and_the_scroll_hint() {
        let s = ready_pair();
        let mut diff = vec![DiffLine::Del("builder = \"codex\"".into())];
        diff.extend(fresh_file(40));
        let u = on_link(&s, diff, false);
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(
            text.contains("+40 added") && text.contains("PgUp/PgDn scroll"),
            "{text}"
        );
        assert!(
            text.contains("kept as a backup"),
            "the backup is still said:\n{text}"
        );
    }

    #[test]
    fn a_page_never_exceeds_the_rows_the_diff_window_shows_even_with_an_error_box() {
        let s = ready_pair();
        let mut u = on_link(&s, fresh_file(40), false);
        u.link.as_mut().unwrap().outcome = Some(Err(
            "Permission denied while writing a very long path name that wraps the box".into(),
        ));
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        let shown = text.lines().filter(|l| l.contains("+ key")).count();
        assert!(shown > 0, "{text}");
        assert_eq!(u.page(), shown, "a page is exactly the window:\n{text}");
    }

    fn at_done(assistant: &str) -> (Snapshot, ChainUi) {
        let s = snap(&[("claude", true, LoggedIn), ("codex", true, LoggedIn)]);
        let mut u = at_builder(&s);
        u.assistant = Some(assistant.into());
        u.builder = Some("claude".into());
        u.reviewer = Some("codex".into());
        u.decision = Some("rules".into());
        u.check = Some("cargo test".into());
        u.verified = true;
        u.linked = true;
        u.tested = true;
        u.link = Some(crate::tui::chain::model::LinkView {
            in_repo: true,
            ..Default::default()
        });
        u.step = Step::End;
        (s, u)
    }

    #[test]
    fn done_shows_every_command_and_the_whole_chat_line_at_80x24() {
        let (s, u) = at_done("cli");
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Setup is done.",
            "igris run --task",
            "igris doctor",
            "igris continue <id>",
            "Chat later",
            "~/.hermes/skills/igris/SKILL.md",
        ] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        assert!(!text.contains('…'), "no clipped line:\n{text}");
    }

    #[test]
    fn done_with_hermes_chosen_has_no_chat_later_line() {
        let (s, u) = at_done("hermes");
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(
            !text.contains("Chat later") && text.contains("Chat: copy"),
            "{text}"
        );
    }

    #[test]
    fn the_test_question_shows_both_rows_the_quota_and_the_failing_checks_at_80x24() {
        let (s, mut u) = at_done("cli");
        u.tested = false;
        u.step = Step::Test;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            failing: vec![
                ("clean".into(), "commit or stash them".into()),
                ("base".into(), "create it".into()),
                ("herdr".into(), "see herdr".into()),
            ],
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        for want in [
            "Try it: run one small task",
            "Run the sample task",
            "spends your agents' quota",
            "Skip it",
            "3 checks fail",
            "and 1 more",
            "Enter  Run the sample task",
        ] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
    }

    #[test]
    fn a_failed_sample_puts_its_reason_in_the_guidance_box() {
        let (s, mut u) = at_done("cli");
        u.tested = false;
        u.step = Step::Test;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            sample: Some(Err("blocked: Claude Code asks to trust the folder".into())),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(text.contains("Needs a step"), "{text}");
        assert!(text.contains("did not pass: blocked"), "{text}");
        assert!(text.contains("Try the sample again"), "{text}");
    }

    #[test]
    fn a_long_note_under_the_options_wraps_and_keeps_its_last_words() {
        let (s, mut u) = at_done("cli");
        u.tested = false;
        u.step = Step::Test;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            sample: Some(Ok("done: ok. could not remove the throwaway folder /tmp/igris-sample-12345/deeply/nested/path (permission denied): delete it by hand".into())),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 80, 30).join("\n");
        assert!(
            text.contains("it by hand"),
            "the end of the note is cut:\n{text}"
        );
    }

    #[test]
    fn done_at_80_by_24_shows_home_and_next_steps() {
        let (s, u) = at_done("cli");
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("Enter opens Home."), "{text}");
        assert!(text.contains("igris run --task"), "{text}");
    }

    #[test]
    fn done_keeps_the_leftover_folder_note_from_the_sample() {
        let (s, mut u) = at_done("cli");
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            sample: Some(Ok("done: ok. run `igris merge abc123` to merge.".into())),
            left_behind: Some("could not remove the throwaway folder /tmp/igris-sample-1/x (permission denied): delete it by hand".into()),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 80, 30).join("\n");
        assert!(text.contains("Setup is done."), "{text}");
        assert!(
            !text.contains("igris merge abc123"),
            "the sample's merge line is not guidance here:\n{text}"
        );
        assert!(
            text.contains("it by hand"),
            "the Done screen drops the note:\n{text}"
        );
    }

    #[test]
    fn a_note_taller_than_the_screen_never_hides_the_action_row() {
        let (s, mut u) = at_done("cli");
        u.tested = false;
        u.step = Step::Test;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            sample: Some(Ok(format!("done: ok. {}", "word ".repeat(400)))),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(
            text.contains("Enter  Continue"),
            "the action row is pushed off:\n{text}"
        );
    }

    #[test]
    fn every_note_keeps_its_first_row_however_long_the_first_one_is() {
        let long = format!("success {}", "word ".repeat(60));
        let notes = vec![
            long,
            "the repository igris.toml takes precedence".to_string(),
        ];
        let rows = fit_notes(&notes, 3, 40);
        assert!(
            rows.iter().any(|r| r.contains("the repository igris.toml")),
            "the second note was cut:\n{rows:#?}"
        );
        assert!(rows.len() <= 3, "{rows:#?}");
    }

    #[test]
    fn a_word_wider_than_the_row_is_split_and_loses_no_character() {
        let path = "/var/folders/zz/".to_string() + &"d".repeat(70);
        let rows = wrap(&format!("remove {path} now"), 20);
        assert!(
            rows.iter()
                .all(|r| unicode_width::UnicodeWidthStr::width(r.as_str()) <= 20),
            "a row is wider than the screen:\n{rows:#?}"
        );
        let joined: String = rows.iter().map(|r| r.trim()).collect::<Vec<_>>().join("");
        assert!(
            joined.contains(&path.replace(' ', "")),
            "a character was lost:\n{rows:#?}"
        );
    }

    #[test]
    fn done_shows_the_leftover_folder_note_first_and_at_80x24_with_a_long_history() {
        let (s, mut u) = at_done("cli");
        u.wrote_repo = true;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            left_behind: Some(format!(
                "could not remove the throwaway folder /tmp/{} (permission denied): delete it by hand",
                "d".repeat(150)
            )),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 80, 24).join("\n");
        assert!(text.contains("it by hand"), "the note is cut off:\n{text}");
    }

    #[test]
    fn finishing_a_blocked_sample_whose_folder_stays_says_so_on_done() {
        let (s, mut u) = at_done("cli");
        u.tried = Tried::Failed;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            sample: Some(Err("blocked: Claude Code asks to trust the folder".into())),
            ..Default::default()
        };
        u.test.left_behind = Some(
            "could not remove the throwaway folder /tmp/igris-sample-1 (busy): delete it by hand"
                .into(),
        );
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(text.contains("it by hand"), "{text}");
    }

    #[test]
    fn done_after_a_failed_sample_does_not_claim_success() {
        let (s, mut u) = at_done("cli");
        u.tried = Tried::Failed;
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        assert!(text.contains("the sample task did not pass"), "{text}");
        assert!(!text.contains("Setup is done."), "{text}");
        assert!(
            text.contains("did not pass") && text.contains("Try it"),
            "{text}"
        );
    }

    #[test]
    fn a_blocked_sample_says_it_waits_for_you_and_offers_carry_on() {
        let (s, mut u) = at_done("cli");
        u.tested = false;
        u.step = Step::Test;
        u.test = crate::tui::chain::model::TestView {
            checked: true,
            waiting: true,
            sample: Some(Err("Claude Code asks to trust the folder".into())),
            ..Default::default()
        };
        let text = render(&u, &s, Glyphs::Unicode, 100, 30).join("\n");
        for want in ["waiting for you", "Carry on", "Start over"] {
            assert!(text.contains(want), "{want}:\n{text}");
        }
        assert!(!text.contains("did not pass"), "{text}");
    }
}
