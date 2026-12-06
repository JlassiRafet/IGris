//! The key hints on the bottom row. Each one is clickable and names a key from the keymap.
use super::action::Action;
use super::hit::HitMap;
use super::keymap::{Context, keys_for};
use super::style::Role;
use super::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub fn footer_hints(ctx: Context) -> Vec<(String, Action)> {
    let spec: &[(Action, &str)] = match ctx {
        Context::List => &[
            (Action::Activate, "open"),
            (Action::Rescan, "rescan"),
            (Action::Palette, "filter"),
            (Action::Help, "help"),
            (Action::Quit, "quit"),
        ],
        Context::Dialog => &[
            (Action::Yes, "yes"),
            (Action::No, "no"),
            (Action::Cancel, "cancel"),
        ],
        Context::Input => &[(Action::Cancel, "close")],
    };
    spec.iter()
        .map(|(a, verb)| {
            (
                format!(
                    "{} {verb}",
                    keys_for(*a).first().cloned().unwrap_or_default()
                ),
                *a,
            )
        })
        .collect()
}

/// Draw the hints on one row and register each as a clickable area. The key is violet and the
/// word dim; a hint that does not fit is left out, never wrapped.
pub fn draw_footer(f: &mut Frame, row: Rect, ctx: Context, t: &Theme, hits: &mut HitMap) {
    draw_hints(f, row, footer_hints(ctx), t, hits);
}

pub fn draw_home_footer(
    f: &mut Frame,
    row: Rect,
    focused: bool,
    approvable: bool,
    t: &Theme,
    hits: &mut HitMap,
) {
    if focused {
        draw_hints(
            f,
            row,
            vec![
                ("Enter start task".into(), Action::SubmitTask),
                ("Esc leave".into(), Action::Stay),
            ],
            t,
            hits,
        );
        return;
    }
    let mut hints: Vec<_> = [
        (Action::Up, "previous task"),
        (Action::Down, "next task"),
        (Action::Quit, "quit"),
        (Action::Goto(super::state::Screen::Home), "Home"),
        (Action::Help, "help"),
    ]
    .into_iter()
    .map(|(a, text)| (format!("{} {text}", keys_for(a)[0]), a))
    .collect();
    if approvable {
        hints.insert(0, ("a approve".into(), Action::ApproveTask));
    }
    hints.insert(0, ("o open agent".into(), Action::OpenAgent));
    hints.insert(0, ("n new task".into(), Action::Stay));
    draw_hints(f, row, hints, t, hits);
}

fn draw_hints(
    f: &mut Frame,
    row: Rect,
    hints: Vec<(String, Action)>,
    t: &Theme,
    hits: &mut HitMap,
) {
    let mut x = row.x;
    let mut spans = Vec::new();
    for (text, action) in hints {
        let width = text.chars().count() as u16;
        if x + width > row.x + row.width {
            break;
        }
        if action != Action::Stay {
            hits.add(Rect::new(x, row.y, width, 1), action);
        }
        let (key, verb) = text.split_once(' ').unwrap_or((text.as_str(), ""));
        spans.push(Span::styled(key.to_string(), t.style(Role::Key)));
        spans.push(Span::styled(format!(" {verb}"), t.style(Role::Dim)));
        spans.push(Span::raw("   "));
        x += width + 3;
    }
    f.render_widget(Paragraph::new(Line::from(spans)), row);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::keymap::BINDINGS;
    use crate::tui::theme::Env;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn every_hint_names_a_real_key_for_its_action() {
        for ctx in [Context::List, Context::Dialog, Context::Input] {
            for (text, action) in footer_hints(ctx) {
                let key = text.split(' ').next().unwrap();
                assert!(keys_for(action).iter().any(|k| k == key), "{ctx:?}: {text}");
                assert!(BINDINGS.iter().any(|b| b.action == action));
            }
        }
    }

    #[test]
    fn drawing_the_footer_registers_one_clickable_area_per_hint() {
        let mut term = Terminal::new(TestBackend::new(80, 3)).unwrap();
        let mut hits = HitMap::default();
        term.draw(|f| {
            draw_footer(
                f,
                Rect::new(0, 2, 80, 1),
                Context::List,
                &Theme::detect(&Env::default()),
                &mut hits,
            )
        })
        .unwrap();
        let mut x = 0u16;
        for (text, action) in footer_hints(Context::List) {
            assert_eq!(hits.at(x, 2), Some(action), "first cell of {text}");
            assert_eq!(
                hits.at(x + text.chars().count() as u16 - 1, 2),
                Some(action),
                "last cell of {text}"
            );
            x += text.chars().count() as u16 + 3;
        }
        assert_eq!(hits.at(x, 2), None, "nothing past the last hint");
    }
}
