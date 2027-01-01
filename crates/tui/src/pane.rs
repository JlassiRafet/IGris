//! The selected task's pane on a wide Home: its tabs, its facts, then its log or its diff, and
//! its card at the bottom. The diff is the land card's, parsed once and laid out for the pane.

use igris_contracts::TaskState;
use igris_core::text::clean;
use ratatui::Frame;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::{Model, Overlay, Task};
use crate::cards;
use crate::diff::{Diff, Kind};
use crate::view::{self, DIM, SHOWN, cols};

/// Rows above the log or diff: the tabs, then the facts.
pub const HEAD: u16 = 1 + FACTS;
const FACTS: u16 = 3;
const TITLE: &str = " Inspector  ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Activity,
    Diff,
}

impl Tab {
    const ALL: [Tab; 2] = [Tab::Activity, Tab::Diff];

    fn label(self) -> &'static str {
        match self {
            Tab::Activity => " Activity ",
            Tab::Diff => " Diff ",
        }
    }
}

/// A land card's diff as the pane shows it.
pub struct Shown {
    pub text: Overlay,
    /// The width it is laid out for.
    width: u16,
}

/// The pane's parts, top to bottom.
pub struct Areas {
    tabs: Rect,
    facts: Rect,
    pub text: Rect,
    pub card: Rect,
}

/// The pane without the line that sets it off from the list.
pub fn inner(pane: Rect) -> Rect {
    Block::new().borders(Borders::LEFT).inner(pane)
}

/// The card keeps its height; where there is too little room, what is above it gives way.
pub fn areas(pane: Rect, card: u16) -> Areas {
    let mut rest = inner(pane);
    let card = card.min(rest.height);
    rest.height -= card;
    let mut next = |height: u16| {
        let at = Rect {
            height: height.min(rest.height),
            ..rest
        };
        rest.y += at.height;
        rest.height -= at.height;
        at
    };
    let (tabs, facts, text) = (next(1), next(FACTS), next(u16::MAX));
    Areas {
        tabs,
        facts,
        text,
        card: Rect {
            y: text.bottom(),
            height: card,
            ..text
        },
    }
}

/// Where each tab's label is, on the pane's top line.
fn labels(line: Rect) -> [(Tab, Rect); 2] {
    let mut x = line.x + cols(TITLE) as u16;
    Tab::ALL.map(|t| {
        let at = Rect {
            x,
            width: cols(t.label()) as u16,
            ..line
        };
        x = at.right() + 1;
        (t, at)
    })
}

/// The pane as drawn, unless something is over it: what the mouse can reach.
fn reach(m: &Model) -> Option<Areas> {
    view::pane_areas(m).filter(|_| !view::covered(m))
}

/// The tab at this point of the screen, if any: where a click goes.
pub fn tab_at(m: &Model, column: u16, row: u16) -> Option<Tab> {
    let at = Position::new(column, row);
    let tabs = labels(reach(m)?.tabs);
    tabs.into_iter().find(|(_, a)| a.contains(at)).map(|t| t.0)
}

/// Whether this point of the screen is on the pane, above its card.
pub fn over(m: &Model, column: u16, row: u16) -> bool {
    let at = Position::new(column, row);
    reach(m).is_some_and(|a| [a.tabs, a.facts, a.text].iter().any(|a| a.contains(at)))
}

/// The selected task's diff, and the rows that show of it, while the Diff tab is shown.
fn shown(m: &mut Model) -> Option<(&mut Overlay, usize)> {
    let page = usize::from(view::pane_areas(m)?.text.height).max(1);
    let id = cards::land(m, &m.selected_task()?.s.id)?.0.id.clone();
    let d = m.diffs.get_mut(&id).filter(|_| m.tab == Tab::Diff)?;
    Some((&mut d.text, page))
}

pub fn scroll(m: &mut Model, by: isize) {
    if let Some((d, page)) = shown(m) {
        d.scroll_to(d.top.saturating_add_signed(by), page);
    }
}

/// Goes to the file listed at this point of the screen; says whether there is one.
pub fn jump(m: &mut Model, column: u16, row: u16) -> bool {
    let Some(text) = reach(m).map(|a| a.text) else {
        return false;
    };
    if !text.contains(Position::new(column, row)) {
        return false;
    }
    let Some((d, page)) = shown(m) else {
        return false;
    };
    let at = d.top + usize::from(row - text.y);
    let Some(Kind::Listed(file)) = d.diff.as_ref().and_then(|d| Some(d.rows.get(at)?.kind)) else {
        return false;
    };
    d.jump_to(file, page);
    true
}

/// Gets the diff ready to draw: parsed the first time its land card shows here, laid out again
/// only when the pane's width changes, and forgotten with its card.
pub fn fit(m: &mut Model) {
    let open = &m.cards;
    m.diffs.retain(|id, _| open.iter().any(|c| c.id == *id));
    if m.tab != Tab::Diff {
        return;
    }
    let Some(area) = view::pane_areas(m).map(|a| a.text) else {
        return;
    };
    let task = m.selected_task().map(|t| t.s.id.clone());
    let Some((card, view)) = task.and_then(|t| cards::land(m, &t)) else {
        return;
    };
    let id = card.id.clone();
    if !m.diffs.contains_key(&id) {
        let text = Overlay {
            title: String::new(),
            lines: vec![],
            top: 0,
            log: None,
            diff: Some(Diff::new(vec![], &view.diff)),
        };
        m.diffs.insert(id.clone(), Shown { text, width: 0 });
    }
    let Some(d) = m.diffs.get_mut(&id) else {
        return;
    };
    let page = usize::from(area.height).max(1);
    if d.width != area.width {
        d.width = area.width;
        d.text.lay_again(page, |diff| diff.lay_in(area.width));
    }
    // A card that got smaller leaves more rows: the end stays at the bottom.
    d.text.top = d.text.top.min(d.text.lines.len().saturating_sub(page));
}

/// Draws all but the card, which takes the last `card` rows.
pub fn draw(m: &Model, f: &mut Frame, pane: Rect, card: u16) {
    let Some(t) = m.selected_task() else { return };
    f.render_widget(Block::new().borders(Borders::LEFT), pane);
    let at = areas(pane, card);
    let land = cards::land(m, &t.s.id);
    let diff = land
        .filter(|_| m.tab == Tab::Diff)
        .and_then(|(c, _)| m.diffs.get(&c.id))
        .map(|d| &d.text);
    f.render_widget(Line::styled(TITLE, DIM), at.tabs);
    let tabs = labels(at.tabs);
    for (tab, area) in tabs {
        let style = if tab == m.tab { SHOWN } else { Style::new() };
        f.render_widget(Line::styled(tab.label(), style), area);
    }
    let used = tabs[1].1.right() + 2;
    let room = usize::from(at.tabs.right().saturating_sub(used));
    if let Some(place) = diff.and_then(|d| d.diff.as_ref()?.place(room)) {
        let place = Line::styled(place, DIM).alignment(Alignment::Right);
        f.render_widget(place, at.tabs);
    }
    f.render_widget(Paragraph::new(facts(m, t, at.facts.width)), at.facts);
    let dim = |f: &mut Frame, s: &str| f.render_widget(Line::styled(s, DIM), at.text);
    match (m.tab, m.logs.get(&t.s.id)) {
        (Tab::Diff, _) if t.s.state == TaskState::Landed => dim(f, " This task has landed."),
        (Tab::Diff, _) if land.is_none() => {
            dim(f, " The task's diff shows here when it is ready to land.");
        }
        (Tab::Diff, _) => {
            let Some((text, d)) = diff.and_then(|t| Some((t, t.diff.as_ref()?))) else {
                return;
            };
            if text.lines.is_empty() {
                dim(f, " The merge changes no files.");
            }
            let rows = text.lines.iter().enumerate().skip(text.top);
            for ((i, l), area) in rows.zip(at.text.rows()) {
                view::diff_row(f, area, d, i, l);
            }
        }
        (Tab::Activity, Some(l)) if l.subscribed => {
            view::log_view(f, at.text, l, &view::agent_name(&t.s.agent));
        }
        (Tab::Activity, _) if cards::waiting(m, &t.s.id) => {
            dim(f, " Ctrl+N to review the pending request");
        }
        (Tab::Activity, _) => dim(f, " Tab or click a task to follow its log"),
    }
}

/// The task's facts, `FACTS` rows. Its id, which its branch is named after, shows whole: a long
/// title gives way to it, and a long repo path, from the left, to the state.
fn facts(m: &Model, t: &Task, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let mut time = match view::elapsed(m, t) {
        e if e.is_empty() => e,
        e => format!(" · {e}"),
    };
    let runs = format!(
        " {} · {} · {}",
        view::mode(t.s.mode),
        view::agent_name(&t.s.agent),
        (m.runs_where)(&t.s.agent)
    );
    let cost = format!(" · cost {}", view::cost(t.s.cost_usd, t.s.cost_estimate));
    // The time goes with the cost, or where they don't fit, with the id.
    let mut beside_id = String::new();
    if cols(&runs) + cols(&time) + cols(&cost) > width {
        beside_id = std::mem::take(&mut time);
    }
    let id = clean(&t.s.id);
    let title = view::title(t);
    let rest = if title == id {
        beside_id
    } else {
        format!(" · {id}{beside_id}")
    };
    let title = view::clip(&title, width.saturating_sub(1 + cols(&rest)));
    let state = format!(" {}", view::state_words(m, &t.s));
    let label = " · repo: ";
    let room = width.saturating_sub(cols(&state) + cols(label));
    let repo = clean(&view::home_tilde(&t.s.repo.display().to_string()));
    let repo = match room {
        0..2 => String::new(),
        r if cols(&repo) > r => format!("{label}…{}", view::tail(&repo, r - 1)),
        _ => format!("{label}{repo}"),
    };
    vec![
        Line::from(vec![
            Span::styled(
                format!(" {title}"),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::raw(rest),
        ]),
        Line::from(vec![
            Span::styled(view::clip(&state, width), view::task_style(t)),
            Span::raw(repo),
        ]),
        Line::from(format!("{runs}{time}{cost}")),
    ]
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
    use igris_contracts::{
        AgentKind, Card, CardKind, ClientMsg, CoreMsg, Overall, TaskEvent, TaskState, TaskSummary,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    use crate::app::tests::{
        auto_card, land_card, long_card, model, perm_card, summary, titled, typed,
    };
    use crate::app::{Cmd, Focus, Model, Msg, update};

    const CSV: &str = "add-csv-export-1a2b";
    const LOGIN: &str = "fix-login-redirect-9f3c";
    const DOCS: &str = "docs-typos-77aa";

    fn key(m: &mut Model, code: KeyCode) -> Option<Cmd> {
        update(
            m,
            Msg::Term(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))),
        )
    }

    fn ctrl(m: &mut Model, code: KeyCode) -> Option<Cmd> {
        update(
            m,
            Msg::Term(Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL))),
        )
    }

    fn mouse(m: &mut Model, kind: MouseEventKind, (column, row): (usize, usize)) -> Option<Cmd> {
        let e = crossterm::event::MouseEvent {
            kind,
            column: column as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        };
        update(m, Msg::Term(Event::Mouse(e)))
    }

    fn click(m: &mut Model, at: (usize, usize)) -> Option<Cmd> {
        mouse(m, MouseEventKind::Down(MouseButton::Left), at)
    }

    fn resize(m: &mut Model, (w, h): (u16, u16)) {
        update(m, Msg::Term(Event::Resize(w, h)));
    }

    fn card(m: &mut Model, c: Card) {
        update(m, Msg::from(CoreMsg::Card(c)));
    }

    fn note(m: &mut Model, task: &str, seq: u64) {
        let event = CoreMsg::Event {
            task: task.into(),
            seq,
            at: "t".into(),
            event: TaskEvent::Note(format!("note {seq}.")),
        };
        update(m, Msg::from(event));
    }

    fn home(size: (u16, u16), tasks: Vec<TaskSummary>) -> Model {
        let mut m = model();
        resize(&mut m, size);
        update(&mut m, Msg::Tasks(tasks));
        m
    }

    /// Three tasks; the one chosen, in the list, is the Ready one.
    fn three(size: (u16, u16)) -> Model {
        let mut ready = summary(CSV, TaskState::Ready, Some(0.54), 65_000);
        ready.overall = Some(Overall::Verified);
        let mut m = home(
            size,
            vec![
                ready,
                summary(LOGIN, TaskState::NeedsYou, None, 0),
                summary(DOCS, TaskState::Running, None, 0),
            ],
        );
        key(&mut m, KeyCode::Tab);
        key(&mut m, KeyCode::Home);
        m
    }

    /// Git's diff of `files` files, each with `lines` added lines.
    fn diff(files: usize, lines: usize) -> String {
        let file = |f| {
            let added: String = (1..=lines).map(|l| format!("\n+f{f} line {l}.")).collect();
            format!(
                "diff --git a/src/f{f}.rs b/src/f{f}.rs\n--- a/src/f{f}.rs\n+++ b/src/f{f}.rs\n\
                 @@ -0,0 +1,{lines} @@{added}"
            )
        };
        let all: Vec<String> = (1..=files).map(file).collect();
        all.join("\n")
    }

    fn land(task: &str, text: &str) -> Card {
        let mut c = land_card(task, &[], 0);
        if let CardKind::Land { view, .. } = &mut c.kind {
            view.diff = text.into();
        }
        c
    }

    /// The Ready task with its land card, the Diff tab shown.
    fn on_diff(size: (u16, u16), text: &str) -> Model {
        let mut m = three(size);
        card(&mut m, land(CSV, text));
        key(&mut m, KeyCode::Right);
        m
    }

    fn draw(m: &Model) -> Buffer {
        let mut t = Terminal::new(TestBackend::new(m.size.0, m.size.1)).unwrap();
        t.draw(|f| crate::view::view(m, f)).unwrap();
        t.backend().buffer().clone()
    }

    fn screen(m: &Model) -> Vec<String> {
        let b = draw(m);
        let row = |y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect();
        (0..b.area.height).map(row).collect()
    }

    /// Where `needle` starts, as column and row.
    fn find(m: &Model, needle: &str) -> (usize, usize) {
        let s = screen(m);
        let at = s.iter().enumerate().find_map(|(y, l)| {
            let x = l.find(needle)?;
            Some((l[..x].chars().count(), y))
        });
        at.unwrap_or_else(|| panic!("no {needle:?}:\n{}", s.join("\n")))
    }

    fn has(m: &Model, needle: &str) -> bool {
        screen(m).iter().any(|l| l.contains(needle))
    }

    /// The column of the line between the list and the pane.
    fn border(m: &Model) -> usize {
        edge(&screen(m))
    }

    fn edge(s: &[String]) -> usize {
        let x = s[2].chars().position(|c| c == '│');
        x.unwrap_or_else(|| panic!("no pane:\n{}", s.join("\n")))
    }

    /// The list's part of each body row, and the pane's.
    fn halves(m: &Model) -> Vec<(String, String)> {
        let s = screen(m);
        let x = edge(&s);
        let input = s.iter().position(|l| l.starts_with(" ▎ ")).unwrap();
        let half = |l: &String| {
            let c: Vec<char> = l.chars().collect();
            (c[..x].iter().collect(), c[x + 1..].iter().collect())
        };
        s[2..input].iter().map(half).collect()
    }

    fn pane(m: &Model) -> String {
        let rows: Vec<String> = halves(m).into_iter().map(|h| h.1).collect();
        rows.join("\n")
    }

    /// The tab that stands out.
    fn shown(m: &Model) -> Vec<&'static str> {
        let b = draw(m);
        let on = |tab: &&str| {
            let line = &screen(m)[2];
            let x = line[..line.find(*tab).unwrap()].chars().count() as u16;
            b[(x, 2)].modifier.contains(Modifier::REVERSED)
        };
        ["Activity", "Diff"].into_iter().filter(on).collect()
    }

    const SIZES: [(u16, u16); 6] = [
        (110, 24),
        (110, 40),
        (120, 30),
        (120, 40),
        (160, 50),
        (240, 70),
    ];

    #[test]
    fn the_card_is_docked_in_the_pane_and_the_list_keeps_its_height() {
        for size in SIZES {
            for focused in [false, true] {
                let mut m = three(size);
                for i in 0..80 {
                    let s = summary(&format!("t-{i:02}"), TaskState::Failed, None, 0);
                    update(&mut m, Msg::from(CoreMsg::Task(s)));
                }
                card(&mut m, land(CSV, &diff(1, 1)));
                if focused {
                    ctrl(&mut m, KeyCode::Char('n'));
                }
                let all = screen(&m).join("\n");
                let rows = halves(&m);
                assert_eq!(rows.len(), usize::from(size.1) - 6, "{size:?}\n{all}");
                // Every row under the title is a task.
                for (list, _) in &rows[1..] {
                    assert!(
                        list.contains('✓') || list[..8].trim() != "",
                        "{size:?}\n{all}"
                    );
                    assert!(!list.contains(['┌', '┏', '└', '┗']), "{size:?}\n{all}");
                }
                assert!(rows.last().unwrap().0.contains("t-"), "{size:?}\n{all}");
                // The card takes the pane's whole width, and its last row.
                let (top, end) = if focused {
                    ('┏', '┛')
                } else {
                    ('┌', '┘')
                };
                assert!(rows.iter().any(|r| r.1.starts_with(top)), "{size:?}\n{all}");
                assert!(rows.last().unwrap().1.ends_with(end), "{size:?}\n{all}");
                assert!(pane(&m).contains("[l] Land"), "{size:?}\n{all}");
            }
        }
    }

    #[test]
    fn the_list_takes_only_the_width_it_needs_and_the_pane_has_most_of_the_window() {
        let list = |w, states: &[(TaskState, Option<Overall>)], parent: Option<&str>| {
            let tasks = states.iter().enumerate().map(|(i, (state, overall))| {
                let mut s = summary(&format!("t-{i}"), *state, None, 0);
                (s.overall, s.parent) = (*overall, parent.map(Into::into));
                s
            });
            let m = home((w, 30), tasks.collect());
            (border(&m), halves(&m))
        };
        let working = [(TaskState::Running, None)];
        let checks = [
            (TaskState::Ready, Some(Overall::Verified)),
            (TaskState::Ready, Some(Overall::Failed)),
            (TaskState::Ready, Some(Overall::PartlyVerified)),
        ];
        for w in [110, 111, 120, 160, 240] {
            let (short, _) = list(w, &working, None);
            let (long, rows) = list(w, &checks, None);
            assert!(short < long, "{w}: {short} {long}");
            for (i, word) in ["Check passed", "Check not passed", "Merge not checked"]
                .iter()
                .enumerate()
            {
                // Each task has two rows, and an empty one after them.
                let row = &rows[3 * i + 1].0;
                assert!(row.contains(word), "{w}: {row:?}");
            }
            let (child, rows) = list(w, &working, Some("a-parent-with-a-long-name-1a2b"));
            assert!(rows[1].0.contains("working · for a-parent"), "{rows:?}");
            for x in [short, long, child] {
                assert!(x * 2 < usize::from(w), "{w}: the list takes {x}");
            }
        }
        assert_eq!(list(120, &working, None).0, list(240, &working, None).0);
    }

    const TITLE: &str = "Export every report as a CSV file with a header row";

    fn with_titles(size: (u16, u16)) -> Model {
        let mut ready = titled(CSV, TITLE, TaskState::Ready);
        (ready.overall, ready.elapsed_ms) = (Some(Overall::Verified), 65_000);
        ready.agent = AgentKind::Claude;
        let mut busy = titled(DOCS, "Fix typos", TaskState::Running);
        busy.elapsed_ms = 5_000;
        let waits = titled(LOGIN, "Fix the login redirect", TaskState::NeedsYou);
        let mut m = home(size, vec![ready, waits, busy]);
        key(&mut m, KeyCode::Tab);
        key(&mut m, KeyCode::Home);
        m
    }

    #[test]
    fn a_task_has_two_rows_beside_the_pane_its_title_then_its_facts() {
        for size in SIZES {
            let mut m = with_titles(size);
            let list = |m: &Model| -> Vec<String> { halves(m).into_iter().map(|h| h.0).collect() };
            let l = list(&m);
            assert!(l[1].starts_with("›✓ Export every report"), "{l:#?}");
            assert!(l[1].contains(" ready · Check passed"), "{l:#?}");
            assert_eq!(l[2].trim_end(), "   claude · 1m", "no land card yet");
            assert_eq!(l[3].trim(), "", "an empty row sets them apart");
            assert!(l[4].starts_with(" ! Fix the login redirect "), "{l:#?}");
            assert!(l[4].contains("needs you"), "{l:#?}");
            assert_eq!(l[5].trim_end(), "   fake", "no time yet");
            assert_eq!(l[6].trim(), "");
            assert!(l[7].starts_with(" ● Fix typos "), "{l:#?}");
            assert_eq!(l[8].trim_end(), "   fake · 5s");
            let b = draw(&m);
            let is = |x, y, style| b[(x, y)].modifier.contains(style);
            for y in [7, 10] {
                assert!(is(3, y, Modifier::DIM) && !is(3, y - 1, Modifier::DIM));
            }
            // Both rows of the selected task stand out, as one block: dimming one would break it.
            assert!(!is(3, 3, Modifier::DIM) && !is(3, 4, Modifier::DIM));
            let on: Vec<bool> = (3..11).map(|y| is(3, y, Modifier::REVERSED)).collect();
            assert_eq!(on, [true, true, false, false, false, false, false, false]);

            card(&mut m, land(CSV, &diff(1, 1)));
            assert_eq!(list(&m)[2].trim_end(), "   claude · 1m · +40 -3");
            // While a reply runs the card is out of date, and so is its size.
            let s = titled(CSV, TITLE, TaskState::Running);
            update(&mut m, Msg::from(CoreMsg::Task(s)));
            assert!(!list(&m)[2].contains('+'), "{:#?}", list(&m));
        }
    }

    #[test]
    fn the_tab_shown_has_the_accent() {
        let mut m = three((120, 40));
        for (k, on, off) in [
            (KeyCode::Left, "Activity", "Diff"),
            (KeyCode::Right, "Diff", "Activity"),
        ] {
            key(&mut m, k);
            let b = draw(&m);
            let fg = |tab| {
                let (x, y) = find(&m, tab);
                b[(x as u16, y as u16)].fg
            };
            assert_eq!(Some(fg(on)), crate::view::SHOWN.fg);
            assert_eq!(fg(off), ratatui::style::Color::Reset);
        }
    }

    /// 110×24 has 17 rows for the list: six tasks fit with an empty row between them.
    #[test]
    fn tasks_are_set_apart_while_all_of_them_fit_and_take_clicks_and_the_wheel() {
        let with = |n: usize, h: u16| {
            let tasks = (1..=n).map(|i| summary(&format!("t-{i}"), TaskState::Failed, None, 0));
            let mut m = home((110, h), tasks.collect());
            key(&mut m, KeyCode::Tab);
            m
        };
        for (n, h, each) in [(6, 24, 3), (7, 24, 2), (7, 27, 3), (7, 26, 2), (1, 24, 3)] {
            for from_end in [false, true] {
                let mut m = with(n, h);
                if from_end {
                    key(&mut m, KeyCode::End);
                }
                for i in 1..=n {
                    let y = 3 + (i - 1) * each;
                    let name = format!("✗ t-{i} ");
                    assert_eq!(find(&m, &name).1, y, "{n} in {h} rows");
                    for row in [y, y + 1] {
                        click(&mut m, (10, row));
                        assert_eq!(m.selected, Some(format!("t-{i}")), "row {row}");
                    }
                }
                // The wheel works anywhere between them, the empty rows too.
                key(&mut m, KeyCode::Home);
                for i in 2..=n {
                    mouse(&mut m, MouseEventKind::ScrollDown, (10, 5));
                    assert_eq!(m.selected, Some(format!("t-{i}")));
                }
            }
        }
    }

    #[test]
    fn a_long_agent_name_gives_way_to_the_time_and_size() {
        let mut s = titled(CSV, TITLE, TaskState::Ready);
        s.elapsed_ms = 65_000;
        s.agent = AgentKind::Acp {
            name: "agent\x1b".repeat(20),
        };
        let mut m = home((110, 24), vec![s]);
        card(&mut m, land(CSV, ""));
        let row = &halves(&m)[2].0;
        assert!(row.starts_with("   agent\\u{1b}"), "{row}");
        assert!(row.trim_end().ends_with("… · 1m · +40 -3"), "{row}");
    }

    #[test]
    fn the_selected_tasks_two_rows_stay_on_the_screen() {
        for size in [(110, 24), (111, 25), (120, 40), (160, 51)] {
            let tasks = (1..=60).map(|i| {
                let mut s = summary(&format!("t-{i:02}"), TaskState::Failed, None, i * 1000);
                s.title = format!("Task {i:02}.");
                s
            });
            let mut m = home(size, tasks.collect());
            key(&mut m, KeyCode::Tab);
            let check = |m: &Model, i: usize| {
                let rows = halves(m);
                let at = rows.iter().position(|r| r.0.starts_with("›✗"));
                let at = at.unwrap_or_else(|| panic!("{size:?}, {i}: {rows:#?}"));
                assert!(rows[at].0.contains(&format!("Task {i:02}.")), "{size:?}");
                let time = if i < 60 { format!("{i}s") } else { "1m".into() };
                let facts = rows.get(at + 1).unwrap().0.trim();
                assert_eq!(facts, format!("fake · {time}"), "{size:?}, {i}");
                // At most one row is left empty.
                let empty = rows.iter().filter(|r| r.0.trim().is_empty()).count();
                assert!(empty <= 1, "{size:?}, {i}: {rows:#?}");
            };
            check(&m, 1);
            for i in 2..=60 {
                key(&mut m, KeyCode::Down);
                check(&m, i);
            }
            for i in (1..60).rev() {
                mouse(&mut m, MouseEventKind::ScrollUp, (5, 6));
                check(&m, i);
            }
            key(&mut m, KeyCode::End);
            resize(&mut m, (80, 24));
            resize(&mut m, size);
            check(&m, 60);
        }
    }

    #[test]
    fn the_pane_shows_the_title_and_the_id_next_to_it() {
        for size in SIZES {
            let mut m = with_titles(size);
            let head = halves(&m)[1].1.clone();
            assert!(head.starts_with(" Export every report"), "{head}");
            assert!(head.contains(&format!(" · {CSV}")), "{size:?}: {head}");
            // A title another task shares needs no more than the id beside it.
            let same = titled("other-4444", "Fix typos", TaskState::Running);
            update(&mut m, Msg::from(CoreMsg::Task(same)));
            key(&mut m, KeyCode::End);
            let head = halves(&m)[1].1.trim_end().to_owned();
            assert_eq!(head, " Fix typos · other-4444");
        }
        // Without a title the id is there once.
        let m = three((110, 24));
        assert_eq!(halves(&m)[1].1.matches(CSV).count(), 1);
    }

    #[test]
    fn the_diff_tab_of_a_landed_task_says_that_it_landed() {
        let mut m = on_diff((120, 40), &diff(1, 1));
        let closed = CoreMsg::CardClosed {
            card: format!("{CSV}:9"),
        };
        update(&mut m, Msg::from(closed));
        let s = summary(CSV, TaskState::Landed, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(s)));
        assert!(pane(&m).contains("has landed"), "{}", pane(&m));
        assert!(!pane(&m).contains("when it is ready"), "{}", pane(&m));
    }

    #[test]
    fn a_wide_home_with_titles_120x40_and_110x24() {
        for (w, h) in [(120, 40), (110, 24)] {
            let mut m = with_titles((w, h));
            card(&mut m, land(CSV, &diff(2, 4)));
            let name = format!("pane_titles_{w}x{h}");
            insta::assert_snapshot!(name, screen(&m).join("\n"));
        }
    }

    #[test]
    fn a_long_task_name_is_whole_in_the_list() {
        let id = "supercalifragilistic-exp-1a2b";
        let m = home((110, 24), vec![summary(id, TaskState::Running, None, 0)]);
        assert!(halves(&m)[1].0.contains(&format!("{id} working")));
    }

    #[test]
    fn left_right_and_a_click_switch_the_tabs_and_the_one_shown_stands_out() {
        let mut m = three((120, 40));
        assert_eq!(shown(&m), ["Activity"]);
        assert!(screen(&m).last().unwrap().contains("←/→ activity/diff"));
        for (k, tab) in [
            (KeyCode::Right, "Diff"),
            (KeyCode::Right, "Diff"),
            (KeyCode::Left, "Activity"),
            (KeyCode::Left, "Activity"),
        ] {
            assert_eq!(key(&mut m, k), None);
            assert_eq!(shown(&m), [tab], "{k:?}");
            assert_eq!(m.focus, Focus::Tasks);
        }
        // It stays while the selection moves.
        key(&mut m, KeyCode::Right);
        key(&mut m, KeyCode::Down);
        assert_eq!(shown(&m), ["Diff"]);
        // In the input they move the cursor.
        key(&mut m, KeyCode::Tab);
        typed(&mut m, "ab");
        key(&mut m, KeyCode::Left);
        assert_eq!(shown(&m), ["Diff"]);
        assert!(!screen(&m).last().unwrap().contains("activity/diff"));
        // A click works from anywhere and leaves the text and the focus alone.
        for tab in ["Activity", "Diff"] {
            for end in [0, tab.len() - 1] {
                let other = if tab == "Diff" { "Activity" } else { "Diff" };
                let (x, y) = find(&m, other);
                click(&mut m, (x, y));
                let (x, y) = find(&m, tab);
                click(&mut m, (x + end, y));
                assert_eq!(shown(&m), [tab]);
            }
        }
        assert_eq!(
            (&m.focus, m.input.lines()),
            (&Focus::Input, &["ab".into()][..])
        );
    }

    #[test]
    fn a_click_on_activity_loads_the_log_it_shows() {
        let mut m = home((120, 40), vec![summary("a-1", TaskState::Running, None, 0)]);
        let at = find(&m, "Activity");
        assert!(matches!(
            click(&mut m, at),
            Some(Cmd::Send(ClientMsg::Subscribe { .. }))
        ));
        assert_eq!(click(&mut m, at), None);
    }

    #[test]
    fn diff_lists_the_files_then_shows_each_laid_out_for_the_pane() {
        for size in SIZES {
            let long = format!("{}END.", "x".repeat(300));
            let text = format!("{}\n+{long}", diff(2, 3)).replace("+1,3 @@\n+f2", "+1,4 @@\n+f2");
            let mut m = on_diff(size, &text);
            let at = find(&m, "Changed files: 2");
            let all = screen(&m).join("\n");
            assert!(at.0 > border(&m) && at.1 <= 6, "{size:?}\n{all}");
            for i in 1..=2 {
                let row = &halves(&m)[at.1 - 2 + i].1;
                assert!(row.contains(&format!("M src/f{i}.rs")), "{size:?}: {row}");
            }
            let mut seen = String::new();
            for _ in 0..60 {
                let p = pane(&m);
                let card = p.find(['┌', '┏']).unwrap();
                seen += &p[..card];
                let over = (border(&m) + 5, 7);
                mouse(&mut m, MouseEventKind::ScrollDown, over);
            }
            for l in [
                "@@ -0,0 +1,3 @@",
                "1 +f1 line 1.",
                "3 +f1 line 3.",
                "1 +f2 line 1.",
            ] {
                assert!(seen.contains(l), "{size:?}, no {l}:\n{seen}");
            }
            // Wrapped in the pane, none of the line is lost.
            let xs = seen.split("line 3.").last().unwrap();
            assert!(xs.contains("END."), "{size:?}\n{seen}");
            assert!(!seen.contains("Author and committer"), "{seen}");
        }
    }

    #[test]
    fn a_task_without_a_land_card_says_when_its_diff_shows() {
        let mut m = on_diff((120, 40), &diff(1, 1));
        assert!(has(&m, "Changed files: 1"));
        let says = |m: &Model| {
            let rows = halves(m);
            let n = rows.iter().filter(|r| r.1.contains("diff shows")).count();
            assert!(!pane(m).contains("Changed files"), "{}", pane(m));
            n == 1 && pane(m).contains("when it is ready")
        };
        key(&mut m, KeyCode::Down);
        assert!(says(&m), "{}", pane(&m));
        // While a reply runs, the land card and its diff are out of date.
        key(&mut m, KeyCode::Up);
        assert!(has(&m, "Changed files: 1"));
        let s = summary(CSV, TaskState::Running, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(s)));
        assert!(says(&m), "{}", pane(&m));
        // A new land card brings a new diff.
        let closed = CoreMsg::CardClosed {
            card: format!("{CSV}:9"),
        };
        update(&mut m, Msg::from(closed));
        let s = summary(CSV, TaskState::Ready, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(s)));
        assert!(says(&m), "{}", pane(&m));
        card(&mut m, land(CSV, &diff(3, 1)));
        assert!(has(&m, "Changed files: 3"));
    }

    #[test]
    fn a_land_card_is_parsed_once() {
        let parsed = || crate::diff::PARSED.with(|n| n.get());
        let before = parsed();
        let mut m = three((120, 40));
        card(&mut m, land(CSV, &diff(3, 50)));
        draw(&m);
        assert_eq!(parsed(), before, "not before it shows");
        key(&mut m, KeyCode::Right);
        for w in [120, 130, 90, 240, 110] {
            resize(&mut m, (w, 40));
            note(&mut m, CSV, w.into());
            for k in [
                KeyCode::PageDown,
                KeyCode::Down,
                KeyCode::Up,
                KeyCode::Left,
                KeyCode::Right,
            ] {
                key(&mut m, k);
                draw(&m);
            }
            key(&mut m, KeyCode::Tab);
            key(&mut m, KeyCode::Tab);
        }
        assert!(has(&m, "Changed files: 3") || has(&m, "+f"));
        assert_eq!(parsed(), before + 1);
    }

    #[test]
    fn page_keys_and_the_wheel_scroll_the_tab_shown() {
        for size in SIZES {
            let mut m = on_diff(size, &diff(2, 120));
            for i in 1..=90 {
                note(&mut m, CSV, i);
            }
            let first = pane(&m);
            key(&mut m, KeyCode::PageDown);
            assert_ne!(pane(&m), first, "{size:?}");
            key(&mut m, KeyCode::PageUp);
            assert_eq!(pane(&m), first, "{size:?}");
            assert_eq!(m.logs[CSV].top, None, "the log under it stays");
            // Page by page to the end, no line is skipped.
            let (mut seen, mut last) = (String::new(), String::new());
            while last != pane(&m) {
                last = pane(&m);
                seen += &last;
                key(&mut m, KeyCode::PageDown);
            }
            for l in 1..=120 {
                for f in 1..=2 {
                    let line = format!("+f{f} line {l}.");
                    assert!(seen.contains(&line), "{size:?}, no {line}");
                }
            }
            let end = pane(&m);
            assert!(end.contains("+f2 line 120."), "{size:?}\n{end}");
            // The wheel, over the pane only; over the list it moves the selection.
            let over = (border(&m) + 5, 7);
            mouse(&mut m, MouseEventKind::ScrollUp, over);
            assert_ne!(pane(&m), end, "{size:?}");
            assert_eq!(m.selected.as_deref(), Some(CSV));
            mouse(&mut m, MouseEventKind::ScrollDown, (5, 7));
            assert_eq!(m.selected.as_deref(), Some(LOGIN));
            key(&mut m, KeyCode::Up);
            // Activity.
            key(&mut m, KeyCode::Left);
            assert!(pane(&m).contains("note 90."), "{size:?}\n{}", pane(&m));
            let (mut seen, mut last) = (String::new(), String::new());
            while last != pane(&m) {
                last = pane(&m);
                seen += &last;
                key(&mut m, KeyCode::PageUp);
            }
            for i in 1..=80 {
                assert!(seen.contains(&format!("note {i}.")), "{size:?}, no {i}");
            }
            mouse(&mut m, MouseEventKind::ScrollDown, over);
            assert_eq!(m.logs[CSV].top, Some(3), "{size:?}");
        }
    }

    #[test]
    fn with_a_card_in_focus_the_wheel_scrolls_what_is_under_it() {
        let mut m = three((120, 30));
        key(&mut m, KeyCode::Down);
        for i in 1..=60 {
            note(&mut m, LOGIN, i);
        }
        card(&mut m, long_card(LOGIN));
        ctrl(&mut m, KeyCode::Char('n'));
        key(&mut m, KeyCode::Char('d'));
        let x = border(&m) + 5;
        mouse(&mut m, MouseEventKind::ScrollUp, (x, 7));
        assert!(m.logs[LOGIN].top.is_some());
        assert_eq!(m.card_top, 0);
        let (_, y) = find(&m, "[d] Deny");
        mouse(&mut m, MouseEventKind::ScrollDown, (x, y));
        assert_eq!(m.card_top, 3);
        assert_eq!(m.focus, Focus::Card(format!("{LOGIN}:1")));
        assert!(m.pick.is_some());
    }

    #[test]
    fn a_click_on_a_file_in_the_pane_jumps_to_it() {
        let mut m = on_diff((120, 40), &diff(3, 60));
        let at = find(&m, "M src/f2.rs");
        assert_eq!(click(&mut m, at), None);
        let rows = halves(&m);
        let first = rows
            .iter()
            .position(|r| r.1.contains(".rs  +60 -0"))
            .unwrap();
        assert!(rows[first].1.contains("src/f2.rs"), "{}", pane(&m));
        assert!(first <= 4, "{}", pane(&m));
        assert_eq!(m.focus, Focus::Tasks);
    }

    #[test]
    fn the_facts_above_the_log_take_at_most_three_rows() {
        for size in SIZES {
            let mut s = summary("supercalifragilistic-exp-1a2b", TaskState::Ready, None, 0);
            s.repo = format!("/srv/{}/my-project", "deep/".repeat(40)).into();
            s.overall = Some(Overall::PartlyVerified);
            (s.cost_usd, s.cost_estimate, s.elapsed_ms) = (Some(10.31), true, 39_540_000);
            let id = s.id.clone();
            let mut m = home(size, vec![s]);
            key(&mut m, KeyCode::Tab);
            note(&mut m, &id, 1);
            let rows = halves(&m);
            let log = rows.iter().position(|r| r.1.contains("note 1.")).unwrap();
            assert!(log <= 4, "{size:?}\n{}", pane(&m));
            for fact in [
                id.as_str(),
                "ready to land · Merge not checked",
                "Build · fake · host, no isolation",
                "10h 59m",
                "cost ≈$10.31",
                "my-project",
            ] {
                assert!(pane(&m).contains(fact), "{size:?}, no {fact}\n{}", pane(&m));
            }
        }
    }

    #[test]
    fn another_tasks_card_is_a_line_above_the_input_and_ctrl_n_goes_to_it() {
        for size in SIZES {
            let mut m = three(size);
            key(&mut m, KeyCode::End);
            let line = |m: &Model| {
                let (_, input) = find(m, " ▎ ");
                screen(m)[input - 1].clone()
            };
            assert!(!line(&m).contains("Ctrl+N"), "{}", line(&m));
            card(&mut m, perm_card(LOGIN, 1));
            card(&mut m, perm_card(LOGIN, 2));
            assert!(line(&m).contains("1 task waits"), "{}", line(&m));
            assert!(line(&m).contains("Ctrl+N"), "{}", line(&m));
            card(&mut m, land(CSV, &diff(1, 1)));
            assert!(line(&m).contains("2 tasks wait"), "{}", line(&m));
            // With a notice too, it is still the line above the input.
            m.notice = Some("one\ntwo".into());
            assert!(line(&m).contains("2 tasks wait"), "{}", line(&m));
            for tab in [KeyCode::Right, KeyCode::Left] {
                key(&mut m, tab);
                assert!(!pane(&m).contains(['┌', '┏']), "{}", pane(&m));
                assert!(!pane(&m).contains(LOGIN) && !pane(&m).contains("[l]"));
            }
            ctrl(&mut m, KeyCode::Char('n'));
            assert_eq!(m.focus, Focus::Card(format!("{LOGIN}:1")));
            assert_eq!(m.selected.as_deref(), Some(LOGIN));
            assert_eq!(m.pick, None);
            assert!(pane(&m).contains(&format!("┏ ! {LOGIN} ·")), "{}", pane(&m));
            assert!(!has(&m, "tasks wait"));
            assert_eq!(key(&mut m, KeyCode::Enter), None, "nothing is picked");
        }
    }

    #[test]
    fn a_focused_card_is_on_screen_even_if_its_task_is_listed_later() {
        let mut m = three((120, 30));
        card(&mut m, perm_card("late-1", 1));
        ctrl(&mut m, KeyCode::Char('n'));
        assert!(pane(&m).contains("┏ ! late-1 ·"), "{}", pane(&m));
        let s = summary("late-1", TaskState::NeedsYou, None, 0);
        update(&mut m, Msg::from(CoreMsg::Task(s)));
        assert_eq!(m.selected.as_deref(), Some("late-1"));
        assert!(pane(&m).contains("┏ ! late-1 ·"), "{}", pane(&m));
    }

    /// The Ready task's land card with every answer it can have, or a long request.
    fn cards(land: bool) -> (Vec<Card>, Vec<&'static str>) {
        if !land {
            let answers = vec![
                "[a] Allow once",
                "[t] Allow this command for this task",
                "[d] Deny",
                "[c] Cancel task",
            ];
            return (vec![long_card(LOGIN), perm_card(LOGIN, 2)], answers);
        }
        let flags: Vec<String> = (0..60)
            .map(|i| format!("automation changed: {i}"))
            .collect();
        let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
        let mut c = land_card(CSV, &flags, 3);
        if let CardKind::Land { overall, .. } = &mut c.kind {
            *overall = Overall::Failed;
        }
        let answers = vec![
            "[f] Have it fixed",
            "[r] Review automation changes",
            "[d] Drop",
            "[v] View diff",
        ];
        (vec![c, auto_card(CSV)], answers)
    }

    #[test]
    fn a_long_cards_answers_stay_on_screen_at_every_size() {
        for kind in [true, false] {
            for (w, h) in (110..=124).flat_map(|w| [(w, 24), (w, 29), (w, 40)]) {
                let mut m = three((w, h));
                if !kind {
                    key(&mut m, KeyCode::Down);
                }
                let (open, answers) = cards(kind);
                for c in open {
                    card(&mut m, c);
                }
                // The least room there is: the largest input and a full notice.
                typed(&mut m, "x");
                for _ in 0..4 {
                    let k = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
                    update(&mut m, Msg::Term(Event::Key(k)));
                }
                m.notice = Some("1\n2\n3\n4\n5\n6".into());
                let check = |m: &Model| {
                    let p = pane(m);
                    for a in &answers {
                        assert!(p.contains(a), "{w}×{h}, no {a}:\n{p}");
                    }
                };
                for tab in ["Activity", "Diff"] {
                    if let Some(x) = screen(&m)[2].find(tab) {
                        let x = screen(&m)[2][..x].chars().count();
                        click(&mut m, (x, 2));
                    }
                    check(&m);
                }
                ctrl(&mut m, KeyCode::Char('n'));
                assert_eq!(key(&mut m, KeyCode::Enter), None);
                for k in [KeyCode::PageDown, KeyCode::End, KeyCode::Home] {
                    key(&mut m, k);
                    check(&m);
                }
            }
        }
    }

    #[test]
    fn landing_and_allowing_still_take_focus_a_pick_and_enter() {
        for tab in [KeyCode::Left, KeyCode::Right] {
            let mut m = three((120, 40));
            key(&mut m, tab);
            card(&mut m, land(CSV, &diff(1, 1)));
            // A click anywhere in the pane or on the card answers nothing, nor does Enter then.
            for y in 2..40 {
                for x in [border(&m) + 2, border(&m) + 12, 118] {
                    assert!(!matches!(
                        click(&mut m, (x, y)),
                        Some(Cmd::Send(ClientMsg::Land { .. } | ClientMsg::Drop { .. }))
                    ));
                    assert_eq!(m.pick, None);
                }
            }
            let at = find(&m, "[l] Land");
            click(&mut m, at);
            assert_eq!(m.focus, Focus::Card(format!("{CSV}:9")));
            assert_eq!(key(&mut m, KeyCode::Enter), None);
            assert_eq!(key(&mut m, KeyCode::Right), None, "picks a button");
            assert!(m.pick.is_some());
            assert!(matches!(
                key(&mut m, KeyCode::Enter),
                Some(Cmd::Send(ClientMsg::Land { .. }))
            ));
        }
    }

    #[test]
    fn a_click_on_the_list_beside_the_card_selects_that_task() {
        let mut m = three((120, 30));
        for i in 0..40 {
            let s = summary(&format!("t-{i:02}"), TaskState::Failed, None, 0);
            update(&mut m, Msg::from(CoreMsg::Task(s)));
        }
        card(&mut m, land(CSV, ""));
        let (_, y) = find(&m, "[l] Land");
        click(&mut m, (10, y));
        assert_eq!(m.focus, Focus::Tasks);
        let id = m.selected.clone().unwrap();
        assert!(id.starts_with("t-"), "{id}");
        // That was the task's second row; its first, above it, selects it too.
        assert_eq!(find(&m, &format!("✗ {id}")).1, y - 1);
        key(&mut m, KeyCode::Home);
        click(&mut m, (10, y - 1));
        assert_eq!(m.selected, Some(id));
    }

    #[test]
    fn a_narrower_window_and_a_task_tab_keep_the_card_across_the_window() {
        let across = |m: &Model| {
            let s = screen(m);
            let row = s.iter().find(|l| l.contains(['┌', '┏'])).unwrap();
            assert!(
                row.starts_with(['┌', '┏']) && row.ends_with(['┐', '┓']),
                "{row}"
            );
            assert!(!s[2].contains("Diff"), "{}", s[2]);
        };
        let mut m = three((109, 30));
        card(&mut m, land(CSV, &diff(1, 1)));
        across(&m);
        assert!(!screen(&m).last().unwrap().contains("activity/diff"));
        // The arrows still go to the input there.
        key(&mut m, KeyCode::Right);
        assert_eq!(m.focus, Focus::Input);
        // Another task's card still shows, as before.
        key(&mut m, KeyCode::Tab);
        key(&mut m, KeyCode::End);
        across(&m);
        assert!(!has(&m, "1 task waits"));
        resize(&mut m, (120, 30));
        assert!(has(&m, "1 task waits"));
        key(&mut m, KeyCode::Home);
        key(&mut m, KeyCode::Enter);
        assert_eq!(m.active.as_deref(), Some(CSV));
        across(&m);
    }

    #[test]
    fn every_resize_keeps_the_place_in_the_diff_and_breaks_nothing() {
        let mut m = on_diff((120, 40), &diff(3, 60));
        let at = find(&m, "M src/f2.rs");
        click(&mut m, at);
        let top = |m: &Model| {
            let p = pane(m);
            let l = p.lines().find(|l| l.contains(".rs  +60 -0"));
            assert!(
                l.is_some_and(|l| l.contains("src/f2.rs")),
                "{:?}\n{p}",
                m.size
            );
        };
        top(&m);
        for size in [
            (110, 24),
            (240, 70),
            (80, 24),
            (1, 1),
            (109, 24),
            (0, 0),
            (110, 23),
            (150, 31),
            (120, 40),
        ] {
            resize(&mut m, size);
            draw(&m);
            click(&mut m, (100, 7));
            m.focus = Focus::Tasks;
            key(&mut m, KeyCode::PageDown);
            key(&mut m, KeyCode::PageUp);
            if size.0 >= 110 && size.1 >= 24 {
                top(&m);
            }
        }
        // A request read to its end stays there.
        let mut m = three((120, 30));
        card(&mut m, long_card(LOGIN));
        ctrl(&mut m, KeyCode::Char('n'));
        key(&mut m, KeyCode::End);
        for size in [(110, 24), (80, 24), (150, 31), (120, 30), (109, 40)] {
            resize(&mut m, size);
            assert!(has(&m, "only."), "{}", screen(&m).join("\n"));
        }
    }

    #[test]
    fn a_wide_home_120x40_and_110x24() {
        let text = format!(
            "{}\n{}",
            diff(2, 4),
            "… cut at 512 KiB; see all of it: git diff a b"
        );
        for (w, h) in [(120, 40), (110, 24)] {
            let mut m = three((w, h));
            card(&mut m, land(CSV, &text));
            for i in 1..=30 {
                note(&mut m, CSV, i);
            }
            insta::assert_snapshot!(format!("pane_activity_{w}x{h}"), screen(&m).join("\n"));
            key(&mut m, KeyCode::Right);
            insta::assert_snapshot!(format!("pane_diff_{w}x{h}"), screen(&m).join("\n"));
            key(&mut m, KeyCode::End);
            insta::assert_snapshot!(format!("pane_others_wait_{w}x{h}"), screen(&m).join("\n"));
        }
    }
}
