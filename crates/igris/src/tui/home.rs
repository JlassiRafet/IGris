//! Task history for the current repository.
use super::{action::Action, hit::HitMap, state::State, style::Role, theme::Theme, widgets};
use igris_core::orchestrate::{Report, Status, list_reports_with_ids};
use ratatui::{
    Frame,
    layout::Rect,
    widgets::{Paragraph, Wrap},
};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeUi {
    reports: Vec<Report>,
    selected: usize,
    error: Option<String>,
}

fn normalized(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut result = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part.as_os_str()),
        }
    }
    result
}

fn clean(text: &str) -> String {
    let text = crate::clean::strip_escapes(text);
    igris_core::events::without_screen(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn status(status: Status) -> &'static str {
    match status {
        Status::Running => "Running",
        Status::Done => "Done",
        Status::Merged => "Merged",
        Status::Blocked => "Blocked",
        Status::Failed => "Failed",
        Status::NeedsApproval => "Needs approval",
    }
}

impl HomeUi {
    pub fn load(home: &Path, repo: &Path) -> Self {
        match list_reports_with_ids(home) {
            Ok(reports) => Self {
                reports: reports
                    .into_iter()
                    .rev()
                    .filter_map(|(id, report)| {
                        (id == report.id && normalized(&report.repo) == normalized(repo))
                            .then_some(report)
                    })
                    .collect(),
                ..Self::default()
            },
            Err(e) => Self {
                error: Some(clean(&e.to_string())),
                ..Self::default()
            },
        }
    }
    pub fn update(&mut self, action: Action) {
        let last = self.reports.len().saturating_sub(1);
        self.selected = match action {
            Action::Up => self.selected.saturating_sub(1),
            Action::Down => (self.selected + 1).min(last),
            Action::PageUp => self.selected.saturating_sub(5),
            Action::PageDown => (self.selected + 5).min(last),
            Action::Home => 0,
            Action::End => last,
            Action::Select(i) if i < self.reports.len() => i,
            _ => self.selected,
        };
    }
}

pub fn draw(f: &mut Frame, area: Rect, s: &State, t: &Theme, hits: &mut HitMap, clickable: bool) {
    let ui = &s.home_view;
    if let Some(error) = &ui.error {
        f.render_widget(
            Paragraph::new(format!("Could not load tasks: {error}")).wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    if ui.reports.is_empty() {
        f.render_widget(
            Paragraph::new("No tasks yet. Start one with: igris run --task \"<what to do>\"")
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    // Reserve half the panel for details even at the minimum terminal size.
    let list_height = area.height.saturating_sub(9).max(1);
    let offset = (ui.selected + 1).saturating_sub(list_height as usize);
    for (i, report) in ui
        .reports
        .iter()
        .enumerate()
        .skip(offset)
        .take(list_height as usize)
    {
        let row = Rect::new(area.x, area.y + (i - offset) as u16, area.width, 1);
        let count = report.files_changed.len();
        let prefix = format!(
            "{} {} | {} | {} file{} | ",
            if i == ui.selected { ">" } else { " " },
            clean(&report.id),
            status(report.status),
            count,
            if count == 1 { "" } else { "s" }
        );
        let text = widgets::fit(
            t,
            &format!("{prefix}{}", clean(&report.task)),
            row.width as usize,
        );
        f.render_widget(
            Paragraph::new(text).style(t.style(if i == ui.selected {
                Role::Text
            } else {
                Role::Dim
            })),
            row,
        );
        if clickable {
            hits.add(row, Action::Select(i));
        }
    }
    let report = &ui.reports[ui.selected];
    let detail_y = area.y + list_height + 1;
    let detail = Rect::new(
        area.x,
        detail_y,
        area.width,
        area.bottom().saturating_sub(detail_y),
    );
    let lines = [
        widgets::fit(
            t,
            &format!("Task: {}", clean(&report.task)),
            detail.width as usize,
        ),
        widgets::fit(
            t,
            &format!("Status: {}", status(report.status)),
            detail.width as usize,
        ),
        format!("Reason: {}", clean(&report.reason)),
        format!("Next: {}", clean(&report.next)),
    ];
    f.render_widget(
        Paragraph::new(lines.join("\n")).wrap(Wrap { trim: true }),
        detail,
    );
}

#[cfg(test)]
mod tests {
    use super::super::{draw, theme::Env};
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn fixture(id: &str, repo: &Path) -> Report {
        serde_json::from_value(serde_json::json!({
            "id": id, "task": "first\n\u{1b}[31msecond\u{1b}[0m", "status": "blocked", "stage": "build", "repo": repo,
            "base": "main", "branch": "branch", "workspace": "", "worktree": "", "panes": {},
            "files_changed": ["a", "b"], "checks": {"exit": null, "tail": ""}, "verdict": null,
            "findings": "", "rounds": {"review": 0, "fix": 0}, "decisions": [],
            "reason": "bad\n\u{1b}[31mreason\u{1b}[0m; on screen: secret", "next": "try\nagain",
            "builder_started": false, "reviewer_started": false, "pending": null, "review_tag": null
        })).unwrap()
    }

    #[test]
    fn repository_identity_sanitization_and_selection() {
        let root = std::env::temp_dir().join(format!("igris-home-view-{}", std::process::id()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        for (file, report) in [
            ("01", fixture("01", &repo)),
            ("02", fixture("02", &repo.join("."))),
            ("03", fixture("03", &root.join("other"))),
            ("04", fixture("wrong", &repo)),
        ] {
            std::fs::write(
                root.join("tasks").join(format!("{file}.json")),
                serde_json::to_vec(&report).unwrap(),
            )
            .unwrap();
        }
        let mut ui = HomeUi::load(&root, &repo);
        assert_eq!(
            ui.reports.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["02", "01"]
        );
        ui.update(Action::Down);
        assert_eq!(ui.selected, 1);
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        s.home_view = ui;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let text = rows.join("\n");
        for expected in [
            "first second",
            "bad reason",
            "try again",
            "2 files",
            "Blocked",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        assert!(!text.contains("secret"));
        assert!(rows[23].contains("quit"));
        let panel = super::super::layout::compute(Rect::new(0, 0, 80, 24), false).panel;
        let action = hits.at(panel.x + 2, panel.y + 1).unwrap();
        assert_eq!(action, Action::Select(0));
        super::super::state::update(&mut s, action);
        assert_eq!(s.home_view.selected, 0);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn long_list_scrolls_to_selection_and_keeps_detail_and_footer_visible() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        s.home_view.reports = (0..25)
            .map(|i| fixture(&format!("id{i:02}"), Path::new(".")))
            .collect();
        s.home_view.update(Action::End);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
            .unwrap();
        let b = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect())
            .collect();
        let text = rows.join("\n");
        assert!(text.contains("id24") && !text.contains("id00"));
        assert!(text.contains("Reason: bad reason") && text.contains("Next: try again"));
        assert!(rows[23].contains("quit"));
        let panel = super::super::layout::compute(Rect::new(0, 0, 80, 24), false).panel;
        assert!(matches!(hits.at(panel.x + 2, panel.y + 1), Some(Action::Select(i)) if i > 0));
    }

    #[test]
    fn file_count_uses_singular_and_plural() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut one = fixture("one", Path::new("."));
        one.files_changed.truncate(1);
        s.home_view.reports = vec![one, fixture("two", Path::new("."))];
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    &s,
                    &Theme::detect(&Env::default()),
                    &mut HitMap::default(),
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        let text: String = (0..24)
            .flat_map(|y| (0..80).map(move |x| b[(x, y)].symbol()))
            .collect();
        assert!(text.contains("1 file |"), "{text}");
        assert!(text.contains("2 files |"), "{text}");
    }

    #[test]
    fn long_details_wrap_and_keep_footer_and_list_visible() {
        let next = format!("igris continue id {}", "abcdefghij ".repeat(17));
        for (width, height) in [(100, 30), (80, 24)] {
            let mut s = State::new((width, height));
            s.screen = super::super::state::Screen::Home;
            s.home_view.reports = (0..4)
                .map(|i| fixture(&format!("id{i}"), Path::new(".")))
                .collect();
            s.home_view.reports[0].next = next.clone();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|f| {
                    draw(
                        f,
                        &s,
                        &Theme::detect(&Env::default()),
                        &mut HitMap::default(),
                    )
                })
                .unwrap();
            let b = terminal.backend().buffer();
            let rows: Vec<String> = (0..height)
                .map(|y| (0..width).map(|x| b[(x, y)].symbol()).collect())
                .collect();
            let text = rows.join("\n");
            assert!(rows[height as usize - 1].contains("quit"));
            for id in ["id0", "id1", "id2"] {
                assert!(text.contains(id));
            }
            if width == 100 {
                let start = rows.iter().position(|row| row.contains("Next:")).unwrap();
                let column = rows[start].chars().position(|c| c == 'N').unwrap();
                let shown = rows[start..start + 4]
                    .iter()
                    .map(|row| {
                        row.chars()
                            .skip(column)
                            .take_while(|&c| c != '│')
                            .collect::<String>()
                            .trim()
                            .to_owned()
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                assert!(shown.contains(next.trim()), "{shown}");
                assert!(!shown.contains('…'));
            }
        }
    }

    #[test]
    fn long_reason_wraps_before_next_and_is_sanitized() {
        let reason = "explanation ".repeat(10);
        let mut s = State::new((100, 30));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("id", Path::new("."));
        report.reason = format!("\u{1b}[31m{reason}\u{1b}[0m; on screen: secret");
        s.home_view.reports.push(report);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    &s,
                    &Theme::detect(&Env::default()),
                    &mut HitMap::default(),
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        let rows: Vec<String> = (0..30)
            .map(|y| (0..100).map(|x| b[(x, y)].symbol()).collect())
            .collect();
        let start = rows.iter().position(|row| row.contains("Reason:")).unwrap();
        let end = rows.iter().position(|row| row.contains("Next:")).unwrap();
        let column = rows[start].chars().position(|c| c == 'R').unwrap();
        let shown = rows[start..end]
            .iter()
            .map(|row| {
                row.chars()
                    .skip(column)
                    .take_while(|&c| c != '│')
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(shown.contains(reason.trim()), "{shown}");
        assert!(!shown.contains("secret") && !shown.contains('…'));
    }
}
