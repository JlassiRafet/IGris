//! Task history for the current repository.
use super::{
    action::Action,
    hit::HitMap,
    state::State,
    style::Role,
    theme::{ColorDepth, Glyphs, Theme},
    widgets,
};
use igris_core::orchestrate::{Report, Status, load_report};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget, Wrap},
};
use std::path::{Component, Path, PathBuf};

/// From this window width the task list sits beside the detail; below it they stack. A starting
/// value to validate (guide section 7.6), so it lives here and nowhere else.
pub const WIDE_MIN_WIDTH: u16 = 160;
/// The width of the list beside the detail. One column of air and a rule follow it, then one more
/// column of air before the detail.
const LIST_WIDTH: u16 = 40;
/// The rows the list and detail keep above the live log when they sit side by side.
const WIDE_MIN_TOP: u16 = 6;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeUi {
    pub(super) input: super::input::Input,
    pub(super) focused: bool,
    pub(super) notice: Option<String>,
    launches: Vec<Launch>,
    merge_job: Option<crate::job::JobId>,
    reports: Vec<Report>,
    home: Option<PathBuf>,
    selected: usize,
    error: Option<String>,
    skipped: usize,
    log: Option<LogView>,
    stopped: std::collections::HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Launch {
    job: crate::job::JobId,
    id: String,
    task: String,
    failed: bool,
    started: bool,
    /// The held task this run was approved from, when it was (its claim is given back if the run
    /// cannot even be started).
    held: Option<String>,
}

/// What the owner is asked to approve, cleaned for the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub id: String,
    pub sha: String,
    pub task: String,
    pub reason: String,
    pub paths: Vec<String>,
}

/// What the owner is asked to approve before a task that was held before it started begins. The
/// text is the exact text that will run: `task` is shown in full, never cut or cleaned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartApproval {
    /// The held task's id (its report stays as it is; the approved run is a new one).
    pub id: String,
    pub task: String,
    pub reason: String,
    /// The `--config` the held task was run with: the approved run uses it too, and the box says so.
    pub config: Option<PathBuf>,
}

/// Letters whose appearance can be checked: precomposed Latin, Greek and Cyrillic letters, Hebrew
/// and Arabic letters, kana, Hangul syllables and CJK ideographs. Combining marks, fillers and
/// other invisible letters are in none of these ranges.
fn checkable_letter(c: char) -> bool {
    matches!(c,
        '\u{C0}'..='\u{24F}' if c != '\u{D7}' && c != '\u{F7}')
        || matches!(c, '\u{1E00}'..='\u{1EFF}')
        || matches!(c, '\u{391}'..='\u{3C9}')
        || matches!(c, '\u{400}'..='\u{482}' | '\u{48A}'..='\u{52F}')
        || matches!(c, '\u{5D0}'..='\u{5EA}')
        || matches!(c, '\u{621}'..='\u{64A}')
        || matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}')
        || matches!(c, '\u{4E00}'..='\u{9FFF}')
        || matches!(c, '\u{AC00}'..='\u{D7A3}')
}

/// Text that can be shown exactly as it is: one line, single plain spaces, and only characters
/// whose appearance can be checked: ASCII printable, the letters of `checkable_letter`, and the
/// ordinary general punctuation (quotes, dashes, ellipsis). Everything else (control characters,
/// format characters such as a soft hyphen, zero-width or direction marks, combining marks,
/// fillers, other spaces, emoji) could make the box show something other than what runs, so such
/// a task is started from a shell after reading it.
fn shown_exactly(text: &str) -> bool {
    !text.is_empty()
        && text == text.trim()
        && !text.contains("  ")
        && text.chars().all(|c| {
            c == ' '
                || c.is_ascii_graphic()
                || checkable_letter(c)
                || ('\u{2010}'..='\u{2027}').contains(&c)
        })
}

/// `text` in rows of at most `width` columns, all of it, or `None` when a word is wider than a row.
/// Words are never split, so a row break always stands for exactly one space and the rows
/// cannot hide whether a space is there.
fn wrap_all(text: &str, width: usize) -> Option<Vec<String>> {
    use unicode_width::UnicodeWidthStr;
    let mut rows: Vec<String> = Vec::new();
    for word in text.split(' ') {
        if word.width() > width {
            return None;
        }
        match rows.last_mut() {
            Some(last) if last.width() + 1 + word.width() <= width => {
                last.push(' ');
                last.push_str(word);
            }
            _ => rows.push(word.to_owned()),
        }
    }
    Some(rows)
}

/// The lines of the "Start this task?" box: the whole task text, why it was held, and the choice.
pub fn start_approval_lines(
    a: &StartApproval,
    yes: bool,
    inner: usize,
) -> Vec<ratatui::text::Line<'static>> {
    use ratatui::text::Line;
    let mut out = vec![Line::from("Task (the exact text that will run):")];
    // `start_approval_fits` has already refused a word wider than a row.
    for row in wrap_all(&a.task, inner.saturating_sub(2)).unwrap_or_default() {
        out.push(Line::from(format!("  {row}")));
    }
    let reason = if a.reason.is_empty() {
        "none recorded".to_owned()
    } else {
        a.reason.clone()
    };
    for (i, row) in wrap(&reason, inner.saturating_sub(8), 3)
        .into_iter()
        .enumerate()
    {
        out.push(Line::from(if i == 0 {
            format!("Reason: {row}")
        } else {
            format!("        {row}")
        }));
    }
    if let Some(config) = &a.config {
        out.push(Line::from(widgets::fit_path(
            &Theme::detect(&super::theme::Env::default()),
            &format!("Config: {}", clean(&config.to_string_lossy())),
            inner,
        )));
    }
    for row in config_rows(a, inner) {
        out.push(Line::from(row));
    }
    out.push(Line::from(
        "Starting runs the agents now, on your approval of this text only.",
    ));
    out.push(Line::from(""));
    out.push(Line::from(if yes {
        "  No   > Yes (y)"
    } else {
        "> No     Yes (y)"
    }));
    out
}

/// The lines that say which config file the approved run will use, when the held task had one.
fn config_rows(a: &StartApproval, inner: usize) -> Vec<String> {
    a.config
        .as_ref()
        .map(|c| {
            let text = format!("Config: {}", clean(&c.to_string_lossy()));
            wrap_all(&text, inner).unwrap_or_default()
        })
        .unwrap_or_default()
}

/// Whether the whole task (and its config path) shows in the box: no word wider than a row, and
/// every row fits a window `height` rows tall (two rows are its border).
pub fn start_approval_fits(a: &StartApproval, inner: usize, height: u16) -> bool {
    wrap_all(&a.task, inner.saturating_sub(2)).is_some()
        && a.config.as_ref().is_none_or(|c| {
            clean(&c.to_string_lossy()) == c.to_string_lossy()
                && wrap_all(&format!("Config: {}", c.to_string_lossy()), inner).is_some()
        })
        && start_approval_lines(a, false, inner).len() + 2 <= usize::from(height)
}

/// What Home says when it cannot show a held task whole.
pub const START_TOO_BIG: &str = "This task cannot be shown whole here (a word wider than a row, or a window too small). Read it with igris status and start it from a shell.";

/// The marker that a held task was approved to start. It is created exclusively, so one start wins
/// even with two Homes open, and it holds the id of the run that was started.
fn claim_path(home: &Path, held: &str) -> PathBuf {
    home.join("runs").join(held).join("started-as")
}

/// The run started from the held task `held`. Any marker counts, readable or not: a task whose
/// start may have happened is never offered for approval again from Home (the shell route stays).
pub fn started_as(home: &Path, held: &str) -> Option<String> {
    if !igris_core::orchestrate::valid_id(held) {
        return None;
    }
    let path = claim_path(home, held);
    if std::fs::symlink_metadata(&path).is_err() {
        return None;
    }
    Some(
        std::fs::read_to_string(&path)
            .map(|t| t.trim().to_owned())
            .unwrap_or_default(),
    )
}

/// Take the right to start the held task `held` as the run `run`. An error means it was already
/// taken, or the marker could not be made; either way nothing is started. The marker appears whole
/// or not at all: its content is written to a file of its own and linked into place, and linking
/// fails if the marker exists. There is no takeover: a marker stays until the run that took it
/// proves it never started (see `release_start`), and otherwise the task is started from a shell.
pub fn claim_start(home: &Path, held: &str, run: &str) -> std::io::Result<()> {
    if !igris_core::orchestrate::valid_id(held) || !igris_core::orchestrate::valid_id(run) {
        return Err(std::io::Error::other("invalid id"));
    }
    let path = claim_path(home, held);
    let dir = path.parent().expect("a claim has a folder");
    igris_core::private::create_dir_all(dir)?;
    let own = dir.join(format!("started-as.{run}.tmp"));
    let result = (|| {
        use std::io::Write;
        let mut file = igris_core::private::file_options()
            .write(true)
            .create_new(true)
            .open(&own)?;
        file.write_all(run.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::hard_link(&own, &path)
    })();
    let _ = std::fs::remove_file(&own);
    result
}

/// Give the right back, only when the run that took it could not be started at all (the program
/// did not run: nothing can be running), and only if the marker is still that run's own.
pub fn release_start(home: &Path, held: &str, run: &str) {
    if igris_core::orchestrate::valid_id(held)
        && std::fs::read_to_string(claim_path(home, held)).is_ok_and(|t| t.trim() == run)
    {
        let _ = std::fs::remove_file(claim_path(home, held));
    }
}

/// The lines of the "Approve merge?" box: the task, why it waits, the exact commit and the risky
/// paths of that commit, then the choice. `max_height` is the whole box. Risky paths use up to 10
/// rows, including any overflow summary, and give way first.
pub fn approval_lines(
    t: &Theme,
    a: &Approval,
    yes: bool,
    inner: usize,
    max_height: u16,
) -> Vec<ratatui::text::Line<'static>> {
    use ratatui::text::Line;
    let mut out = vec![Line::from(widgets::fit(
        t,
        &format!("Task: {}", a.task),
        inner,
    ))];
    let reason = if a.reason.is_empty() {
        "none recorded".to_owned()
    } else {
        a.reason.clone()
    };
    let reason_rows = wrap(&reason, inner.saturating_sub(8), 3);
    if reason_rows.is_empty() && inner > 0 {
        out.push(Line::from("Reason:"));
    }
    for (i, row) in reason_rows.into_iter().enumerate() {
        out.push(Line::from(if i == 0 {
            format!("Reason: {row}")
        } else {
            format!("        {row}")
        }));
    }
    out.push(Line::from(format!("Commit: {}", a.sha)));
    if a.paths.is_empty() {
        out.push(Line::from(widgets::fit(
            t,
            "Risky paths: not recorded; read the diff before approving.",
            inner,
        )));
    } else {
        out.push(Line::from(format!("Risky paths ({}):", a.paths.len())));
        // Borders, the blank row and the choice take 4 more rows.
        let room = usize::from(max_height)
            .saturating_sub(out.len() + 4)
            .clamp(1, 10);
        let shown = if a.paths.len() <= room {
            a.paths.len()
        } else {
            room - 1
        };
        for p in a.paths.iter().take(shown) {
            out.push(Line::from(widgets::fit_path(t, &format!("  {p}"), inner)));
        }
        if a.paths.len() > shown {
            out.push(Line::from(widgets::fit(
                t,
                &format!(
                    "  +{} more: igris status -- {}",
                    a.paths.len() - shown,
                    a.id
                ),
                inner,
            )));
        }
    }
    out.push(Line::from(""));
    out.push(Line::from(if yes {
        "  No   > Yes (y)"
    } else {
        "> No     Yes (y)"
    }));
    out
}

/// `text` in rows of at most `width` columns, at most `rows` of them; the last ends in an ellipsis
/// when words were left out.
fn wrap(text: &str, width: usize, rows: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    if width == 0 {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    let mut cut = false;
    for word in text.split_whitespace() {
        let fits = out
            .last()
            .is_some_and(|l| l.width() + 1 + word.width() <= width);
        if fits {
            let last = out.last_mut().expect("checked");
            last.push(' ');
            last.push_str(word);
        } else if out.len() == rows {
            cut = true;
            break;
        } else {
            out.push(word.to_owned());
        }
    }
    if cut
        && let Some(last) = out.last_mut()
        && !last.ends_with('…')
    {
        last.push('…');
    }
    for row in &mut out {
        if row.width() > width {
            *row = widgets::ellipsize(row, width);
        }
    }
    out
}

/// The detail under the task list for a task that waits for a yes. It carries the same evidence
/// as the box (reason, commit, a few paths) so the list never hides what `a` will ask about. The
/// next action comes before the evidence: a long list of paths can push the end off the screen.
fn approval_detail(report: &Report, home: Option<&Path>) -> String {
    let task = clean(&report.task);
    let (reason, next) = reason_and_next(home, report);
    let head = format!(
        "Task: {task}\nStatus: {}  ID: {}\nNext: {next}\nReason: {reason}",
        display_status(home, report),
        clean(&report.id)
    );
    let Some(sha) = &report.head_sha else {
        return head;
    };
    let paths = if report.risky_paths.is_empty() {
        "not recorded for this task; read the diff before approving.".to_owned()
    } else {
        let mut line = report
            .risky_paths
            .iter()
            .take(3)
            .map(|p| clean(p))
            .collect::<Vec<_>>()
            .join(", ");
        if report.risky_paths.len() > 3 {
            line.push_str(&format!(" +{} more", report.risky_paths.len() - 3));
        }
        line
    };
    format!("{head}\nCommit: {}\nRisky paths: {paths}", clean(sha))
}

/// Why a task is where it is, and what to do next: two separate parts, both always worded for a
/// task that is not finished. What the report recorded comes first; the words here fill in only
/// when it recorded nothing.
fn reason_and_next(home: Option<&Path>, report: &Report) -> (String, String) {
    let recorded = clean(&report.reason);
    let recorded_next = clean_command(&report.next);
    let id = clean(&report.id);
    let or = |text: String, fallback: String| {
        if text.trim().is_empty() {
            fallback
        } else {
            text
        }
    };
    let no_reason = |text: String| or(text, "no reason recorded".into());
    if interrupted(home, report) {
        let mut reason = String::from("Home was closed while it ran.");
        if !recorded.is_empty() {
            reason.push_str(&format!(" Last note: {recorded}"));
        }
        return (reason, format!("Run igris continue {id}"));
    }
    if held_before_start(report) {
        if let Some(run) = home.and_then(|h| started_as(h, &report.id)) {
            return (
                format!(
                    "You approved its start. It was held: {}",
                    no_reason(recorded)
                ),
                format!(
                    "It runs as a new task ({}). If it did not run, start it from a shell with igris run --approved.",
                    clean(&run)
                ),
            );
        }
        return (no_reason(recorded), HELD_HOW.into());
    }
    match report.status {
        Status::NeedsApproval => (no_reason(recorded), "Press a to review and approve.".into()),
        Status::Blocked => (
            or(recorded, "The agent is waiting for you.".into()),
            or(recorded_next, "Press o to open the agent.".into()),
        ),
        Status::Running => {
            let stage = match report.stage {
                igris_core::orchestrate::Stage::Build => "build",
                igris_core::orchestrate::Stage::Review => "review",
                igris_core::orchestrate::Stage::Checks => "checks",
                igris_core::orchestrate::Stage::Report => "report",
            };
            (
                or(recorded, format!("Working on the {stage} stage.")),
                or(recorded_next, "Wait, or press o to open the agent.".into()),
            )
        }
        Status::Failed => (
            no_reason(recorded),
            or(
                recorded_next,
                format!("Read igris status -- {id}, then start the task again."),
            ),
        ),
        Status::Done | Status::Merged => (no_reason(recorded), or(recorded_next, "none".into())),
    }
}

/// The text of a task's detail, as one string (the log's layout measures it).
fn detail_text(t: &Theme, home: Option<&Path>, report: &Report, width: usize) -> String {
    if report.status == Status::NeedsApproval {
        return approval_detail(report, home);
    }
    let (reason, next) = reason_and_next(home, report);
    format!(
        "Task: {}\n{}\nNext: {next}\nReason: {reason}",
        widgets::fit(t, &clean(&report.task), width.saturating_sub(6)),
        status_line(t, home, report, width),
    )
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

fn task_preview(text: &str) -> String {
    crate::clean::strip_escapes(text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn clean_command(text: &str) -> String {
    let mut safe = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c.is_control() {
            safe.push(' ');
        } else {
            safe.push(c);
        }
    }
    igris_core::events::without_screen(&safe).to_owned()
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

/// Waiting for a yes before any work: no commit exists yet (a finished task that waits has one).
fn held_before_start(report: &Report) -> bool {
    report.status == Status::NeedsApproval && report.head_sha.is_none()
}

/// How a held task is started. Home cannot: it never passes `--approved`.
const HELD_HOW: &str = "Nothing has run. Press a to read the task and approve starting it.";

fn interrupted(home: Option<&Path>, report: &Report) -> bool {
    if report.status != Status::Running
        || report.never_started()
        || !igris_core::orchestrate::valid_id(&report.id)
    {
        return false;
    }
    let Some(home) = home else { return false };
    let marker = home.join("runs").join(&report.id).join("interrupted");
    let report_path = home.join("tasks").join(format!("{}.json", report.id));
    let valid = || -> Option<bool> {
        std::fs::read_to_string(&marker)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(
            std::fs::metadata(report_path).ok()?.modified().ok()?
                <= std::fs::metadata(marker).ok()?.modified().ok()?,
        )
    };
    valid().unwrap_or(false)
}

fn display_status(home: Option<&Path>, report: &Report) -> &'static str {
    if interrupted(home, report) {
        "Interrupted"
    } else if held_before_start(report) {
        if home.is_some_and(|h| started_as(h, &report.id).is_some()) {
            "Started"
        } else {
            "Held before start"
        }
    } else {
        status(report.status)
    }
}

/// The last eight characters of a run ID: enough to tell tasks apart in a list. A run ID is 36
/// characters, so the full one stays in the detail of the selected task.
fn short_id(id: &str) -> String {
    let n = id.chars().count();
    id.chars().skip(n.saturating_sub(8)).collect()
}

/// How a state word is painted: a task that waits for you is `Bad` (bold when there is no colour),
/// a finished one is `Ok`, a running one `Info`. The word is always there, so colour is never the
/// only cue.
fn state_role(home: Option<&Path>, report: &Report) -> Role {
    if interrupted(home, report) {
        return Role::Bad;
    }
    // Held waits for you; a task whose start you approved already runs as a new one.
    if held_before_start(report) {
        return if display_status(home, report) == "Started" {
            Role::Info
        } else {
            Role::Bad
        };
    }
    match report.status {
        Status::Running => Role::Info,
        Status::Done | Status::Merged => Role::Ok,
        Status::Blocked | Status::Failed | Status::NeedsApproval => Role::Bad,
    }
}

/// Where a task sits in the list. Tasks that need you come first, then the ones that run, then
/// what is over. The state word still says which state a task is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    NeedsYou,
    Running,
    Recent,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Group::NeedsYou => "Needs you",
            Group::Running => "Running",
            Group::Recent => "Recent",
        }
    }
}

fn group(home: Option<&Path>, report: &Report) -> Group {
    match state_role(home, report) {
        Role::Bad => Group::NeedsYou,
        Role::Info => Group::Running,
        _ => Group::Recent,
    }
}

/// What a line of the list is: a group's header (with how many tasks follow it) or a task.
enum Item {
    Header(Group, usize),
    Task(usize),
}

/// The list's lines: a header before each run of tasks of one group, then the tasks.
fn list_items(home: Option<&Path>, reports: &[Report]) -> Vec<Item> {
    let groups: Vec<Group> = reports.iter().map(|r| group(home, r)).collect();
    let mut items = Vec::new();
    for (i, g) in groups.iter().enumerate() {
        if i == 0 || groups[i - 1] != *g {
            let count = groups[i..].iter().take_while(|n| *n == g).count();
            items.push(Item::Header(*g, count));
        }
        items.push(Item::Task(i));
    }
    items
}

/// The detail's second line: the state and the full ID, cut to `width` columns.
fn status_line(t: &Theme, home: Option<&Path>, report: &Report, width: usize) -> String {
    widgets::fit(
        t,
        &format!(
            "Status: {}  ID: {}",
            display_status(home, report),
            clean(&report.id)
        ),
        width,
    )
}

/// Only the background of a style: a shade and nothing else, for text that must not turn bold.
fn shade_of(style: Style) -> Style {
    style.bg.map_or(Style::new(), |c| Style::new().bg(c))
}

/// The room a task keeps in a list row before the file count and then the short ID give way.
const MIN_TASK: usize = 20;

/// One list row, never wider than `width` and never wrapped: the marker, the state word, the task
/// (cut with an ellipsis when long), then the file count and the short ID, muted. When the row is
/// narrow the ID goes first, then the file count, so the task keeps its room.
#[allow(clippy::too_many_arguments)]
fn list_row(
    t: &Theme,
    width: usize,
    selected: bool,
    state_width: usize,
    word: &str,
    role: Role,
    task: &str,
    files: usize,
    id: &str,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    let plural = if files == 1 { "" } else { "s" };
    let lead = 2 + state_width + 2;
    let mut right = format!("{files} file{plural}  {}", short_id(id));
    if width.saturating_sub(lead + right.width() + 2) < MIN_TASK {
        right = format!("{files} file{plural}");
    }
    if width.saturating_sub(lead + right.width() + 2) < MIN_TASK {
        right.clear();
    }
    let gap = if right.is_empty() { 0 } else { 2 };
    let task_width = width.saturating_sub(lead + right.width() + gap);
    let task = widgets::fit(t, task, task_width);
    let pad = task_width.saturating_sub(task.width());
    // The selected row is Raised (a shade in truecolor, bold below it) and starts with the stripe
    // (truecolor, Unicode) or the `>` marker.
    let raised = if selected {
        t.style(Role::Raised)
    } else {
        Style::new()
    };
    let body = t.style(if selected { Role::Text } else { Role::Dim });
    let stripe = t.depth == ColorDepth::True && t.glyphs == Glyphs::Unicode;
    let marker = match (selected, stripe) {
        (false, _) => Span::styled("  ", body),
        (true, false) => Span::styled("> ", body.patch(raised)),
        (true, true) => Span::styled("\u{258e} ", t.style(Role::BorderFocus).patch(raised)),
    };
    let mut spans = vec![
        marker,
        Span::styled(format!("{word:<state_width$}"), t.style(role).patch(raised)),
        Span::styled("  ", raised),
        Span::styled(format!("{task}{}", " ".repeat(pad)), body.patch(raised)),
    ];
    if !right.is_empty() {
        spans.push(Span::styled("  ", raised));
        spans.push(Span::styled(
            right,
            t.style(Role::Dim).patch(shade_of(raised)),
        ));
    }
    Line::from(spans)
}

impl HomeUi {
    pub fn load(home: &Path, repo: &Path) -> Self {
        let mut ui = Self {
            home: Some(home.to_path_buf()),
            ..Self::default()
        };
        let entries = match std::fs::read_dir(home.join("tasks")) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return ui,
            Err(e) => {
                ui.error = Some(clean(&e.to_string()));
                return ui;
            }
        };
        let mut reports = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                ui.skipped += 1;
                continue;
            };
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            match load_report(home, id) {
                Ok(report) if id == report.id && normalized(&report.repo) == normalized(repo) => {
                    reports.push((id.to_owned(), report))
                }
                Ok(_) => {}
                Err(_) => ui.skipped += 1,
            }
        }
        reports.sort_by(|a, b| b.0.cmp(&a.0));
        ui.reports = reports.into_iter().map(|(_, report)| report).collect();
        ui.regroup();
        // The first line of the list is selected, not the newest task.
        ui.selected = 0;
        ui
    }

    /// Keep the tasks in the order of the list: grouped, and newest first inside a group. The
    /// selected task stays selected.
    fn regroup(&mut self) {
        let selected = self.selected_id().map(str::to_owned);
        let home = self.home.clone();
        self.reports
            .sort_by_cached_key(|r| group(home.as_deref(), r));
        if let Some(id) = selected {
            self.selected = self.reports.iter().position(|r| r.id == id).unwrap_or(0);
        }
    }

    pub fn starting(&mut self, job: crate::job::JobId, id: String, task: String) {
        self.launches.insert(
            0,
            Launch {
                job,
                id,
                task,
                failed: false,
                started: false,
                held: None,
            },
        );
    }

    /// A run started from the held task `held`.
    pub fn starting_held(
        &mut self,
        job: crate::job::JobId,
        id: String,
        task: String,
        held: String,
    ) {
        self.starting(job, id, task);
        if let Some(l) = self.launches.first_mut() {
            l.held = Some(held);
        }
    }

    pub fn finish_job(&mut self, job: crate::job::JobId, end: &crate::job::JobEnd) -> bool {
        if self.merge_job == Some(job) {
            self.merge_job = None;
            self.notice = Some(if end.code == Some(0) {
                let cleanup = end.tail.iter().rev().find_map(|line| {
                    serde_json::from_str::<serde_json::Value>(line)
                        .ok()
                        .and_then(|v| v.get("cleanup").and_then(|c| c.as_str()).map(str::to_owned))
                });
                match cleanup.as_deref() {
                    Some(value) if value != "ok" => {
                        format!("Merged; cleanup incomplete: {}", clean(value))
                    }
                    _ => "Merged.".into(),
                }
            } else {
                let line = end
                    .tail
                    .iter()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .map(String::as_str)
                    .unwrap_or("Merge failed.");
                let json = serde_json::from_str::<serde_json::Value>(line).ok();
                clean(
                    json.as_ref()
                        .and_then(|v| v.get("error"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(line),
                )
            });
            return true;
        }
        if let Some(index) = self.launches.iter().position(|l| l.job == job) {
            if self.launches[index].started {
                let launch = self.launches.remove(index);
                if let Some(code) = end.code.filter(|code| *code != 0)
                    && self
                        .reports
                        .iter()
                        .any(|r| r.id == launch.id && r.status == Status::Running)
                {
                    self.stopped.insert(
                        launch.id,
                        format!("igris run stopped (code {code}); see igris status"),
                    );
                }
            } else {
                self.launches[index].failed = true;
                // A program that could not be started at all ran nothing: the task can be approved
                // again. Any other end keeps the claim (a run may have started, or have left a
                // report), and the task is then started from a shell.
                let run = self.launches[index].id.clone();
                if let (Some(held), Some(home)) = (self.launches[index].held.take(), &self.home)
                    && !end.started
                {
                    release_start(home, &held, &run);
                }
                if let Some(line) = end.tail.iter().rev().find(|line| !line.trim().is_empty()) {
                    let json = serde_json::from_str::<serde_json::Value>(line).ok();
                    let reason = json
                        .as_ref()
                        .and_then(|value| value.get("error"))
                        .and_then(|value| value.as_str())
                        .unwrap_or_else(|| {
                            line.trim().strip_prefix("igris: ").unwrap_or(line.trim())
                        });
                    self.notice = Some(format!("Start error: {}", clean(reason)));
                }
            }
            true
        } else {
            false
        }
    }

    pub fn refresh_launches(&mut self, home: &Path, repo: &Path) {
        let selected = self.selected_id().map(str::to_owned);
        for launch in &mut self.launches {
            if let Ok(report) = load_report(home, &launch.id)
                && report.id == launch.id
                && normalized(&report.repo) == normalized(repo)
            {
                launch.started = true;
                if let Some(existing) = self.reports.iter_mut().find(|r| r.id == report.id) {
                    *existing = report;
                } else {
                    self.reports.insert(0, report);
                }
            }
        }
        if let Some(id) = selected {
            self.selected = self.reports.iter().position(|r| r.id == id).unwrap_or(0);
        }
        self.regroup();
    }

    pub fn reload(&mut self, home: &Path, repo: &Path) {
        let selected = self.selected_id().map(str::to_owned);
        let log = self.log.take();
        let stopped = std::mem::take(&mut self.stopped);
        let launches = std::mem::take(&mut self.launches);
        let merge_job = self.merge_job.take();
        let input = std::mem::take(&mut self.input);
        let focused = self.focused;
        let notice = self.notice.take();
        *self = Self::load(home, repo);
        self.launches = launches;
        self.merge_job = merge_job;
        self.stopped = stopped;
        if let Some(index) = selected.and_then(|id| self.reports.iter().position(|r| r.id == id)) {
            self.selected = index;
            self.log = log;
        }
        self.input = input;
        self.focused = focused;
        self.notice = notice;
        self.refresh_launches(home, repo);
    }

    pub fn approval(&self) -> Result<Approval, &'static str> {
        let r = self
            .reports
            .get(self.selected)
            .ok_or("Select a task first.")?;
        if self.merge_job.is_some() {
            return Err("A merge is already running.");
        }
        if r.status != Status::NeedsApproval {
            return Err("This task is not waiting for approval.");
        }
        let sha = r.head_sha.as_deref().ok_or(
            "This task is held before it starts: press a again on it to approve the start.",
        )?;
        if r.checks.exit != Some(0) || r.verdict.as_deref() != Some("approve") {
            return Err("This task needs passing checks and an approving review.");
        }
        if !igris_core::orchestrate::valid_id(&r.id)
            || sha.len() != 40
            || !sha.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("Invalid task ID or commit.");
        }
        Ok(Approval {
            id: r.id.clone(),
            sha: sha.to_owned(),
            task: clean(&r.task),
            reason: clean(&r.reason),
            paths: r.risky_paths.iter().map(|p| clean(p)).collect(),
        })
    }

    /// The selected task is held before it started.
    pub fn selected_held(&self) -> bool {
        self.reports.get(self.selected).is_some_and(|r| {
            held_before_start(r)
                && !self
                    .home
                    .as_deref()
                    .is_some_and(|h| started_as(h, &r.id).is_some())
        })
    }

    /// The held task under the cursor, as the start-approve box shows it. Refuses when the text
    /// could not be shown exactly: that task is started from a shell after reading it.
    pub fn start_approval(&self) -> Result<StartApproval, &'static str> {
        let r = self
            .reports
            .get(self.selected)
            .ok_or("Select a task first.")?;
        if !held_before_start(r) {
            return Err("This task is not held before start.");
        }
        if self
            .home
            .as_deref()
            .is_some_and(|h| started_as(h, &r.id).is_some())
        {
            return Err("This task was already started: look for the new run in the list.");
        }
        if !igris_core::orchestrate::valid_id(&r.id) {
            return Err("Invalid task ID.");
        }
        if !shown_exactly(&r.task) {
            return Err(
                "This task's text cannot be shown exactly (control characters, extra spaces or hidden characters). Read it with igris status, then start it from a shell.",
            );
        }
        Ok(StartApproval {
            id: r.id.clone(),
            task: r.task.clone(),
            reason: clean(&r.reason),
            config: r.config.clone(),
        })
    }

    /// Whether the held task `id` is still held with exactly this text (the report can change
    /// between the box and the yes).
    pub fn start_approval_still_holds(&self, home: &Path, a: &StartApproval) -> bool {
        load_report(home, &a.id).is_ok_and(|r| {
            r.id == a.id
                && held_before_start(&r)
                && r.task == a.task
                && r.config == a.config
                && started_as(home, &a.id).is_none()
        })
    }

    pub fn home_dir(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn merging(&mut self, job: crate::job::JobId) {
        self.merge_job = Some(job);
    }

    pub fn open_agent_name(&self) -> Result<String, &'static str> {
        let report = self
            .reports
            .get(self.selected)
            .ok_or("Select a task first.")?;
        if !matches!(report.status, Status::Running | Status::Blocked)
            && !(report.status == Status::Failed && report.pending.is_some())
        {
            return Err("This task is finished or closed.");
        }
        if report.id.trim().is_empty() {
            return Err("This task has no agent name.");
        }
        let role = match if report.status == Status::Failed {
            report.pending.as_deref()
        } else {
            report.waiting.as_deref()
        } {
            Some("reviewer") => "reviewer",
            _ => "builder",
        };
        let pane = if role == "reviewer" {
            &report.panes.reviewer
        } else {
            &report.panes.builder
        };
        if pane.as_deref().is_none_or(|pane| pane.trim().is_empty()) {
            return Err("This task has no agent pane.");
        }
        Ok(igris_core::orchestrate::Orchestrator::agent_name(
            report, role,
        ))
    }

    pub fn selected_config(&self) -> Option<&Path> {
        self.reports
            .get(self.selected)
            .and_then(|r| r.config.as_deref())
    }

    pub fn open_notice(&mut self, message: &str) {
        self.notice = Some(clean(message));
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.reports.get(self.selected).map(|r| r.id.as_str())
    }

    pub fn apply_log(&mut self, view: LogView) {
        if self.selected_id() == Some(view.id.as_str()) {
            if let Some(report) = &view.report {
                self.reports[self.selected] = report.clone();
                self.log = Some(view);
                self.regroup();
            } else {
                self.reports.remove(self.selected);
                self.selected = self.selected.min(self.reports.len().saturating_sub(1));
                self.log = None;
            }
        }
    }

    pub fn update(&mut self, action: Action) {
        let old = self.selected;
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
        if old != self.selected {
            self.log = None;
        }
    }
}

/// Whether Home is drawn inside the panel frame. In truecolor it is not (decision 0022): the
/// `Surface` shade is the card's edge. Below truecolor there is no shade, so the frame stays.
pub fn framed(t: &Theme) -> bool {
    t.depth != ColorDepth::True
}

/// The area Home draws in, from the layout's panel: the inside of the frame, or in truecolor the
/// panel less one column of padding on each side (the frame's rows and column are Home's).
pub fn body(t: &Theme, panel: Rect) -> Rect {
    if framed(t) {
        widgets::panel(t, "", false).inner(panel)
    } else {
        Rect::new(
            panel.x + 1,
            panel.y,
            panel.width.saturating_sub(2),
            panel.height,
        )
    }
}

pub fn draw(f: &mut Frame, area: Rect, s: &State, t: &Theme, hits: &mut HitMap, clickable: bool) {
    let ui = &s.home_view;
    let mut area = area;
    if area.height >= 2 {
        let input_y = area.bottom() - 1;
        let button_width = 10.min(area.width);
        let input_area = Rect::new(area.x, input_y, area.width.saturating_sub(button_width), 1);
        let button = Rect::new(input_area.right(), input_y, button_width, 1);
        use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
        let preview = task_preview(ui.input.value());
        let prefix: String = ui.input.value().chars().take(ui.input.cursor()).collect();
        let cursor_width = UnicodeWidthStr::width(task_preview(&prefix).as_str());
        let label = if ui.focused { "Task > " } else { "n: Task > " };
        let width = (input_area.width as usize).saturating_sub(label.len());
        let start = cursor_width.saturating_sub(width.saturating_sub(1));
        let mut column = 0;
        let mut visible = String::new();
        let mut skipped = 0;
        for c in preview.chars() {
            let w = UnicodeWidthChar::width(c).unwrap_or(0);
            if column < start {
                skipped += w;
            } else {
                visible.push(c);
            }
            column += w;
        }
        // A focused field is Raised: a shade in truecolor, a bold label below it (and the label
        // loses its "n:" hint), so focus never rests on shade alone.
        let field = if ui.focused {
            t.style(Role::Raised)
        } else {
            Style::new()
        };
        f.render_widget(
            Paragraph::new(format!("{label}{visible}")).style(field),
            input_area,
        );
        if ui.focused && width > 0 {
            let x = input_area.x
                + label.len() as u16
                + cursor_width.saturating_sub(skipped).min(width - 1) as u16;
            f.set_cursor_position((x, input_y));
        }
        f.render_widget(Paragraph::new("[ Submit ]"), button);
        if clickable {
            hits.add(input_area, Action::FocusTask);
            hits.add(button, Action::SubmitTask);
        }
        area.height -= 1;
        if let Some(notice) = &ui.notice {
            let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
            f.render_widget(
                Paragraph::new(widgets::fit(t, notice, row.width as usize)),
                row,
            );
            area.height -= 1;
        }
    }
    let reserve_report = u16::from(!ui.reports.is_empty());
    for launch in ui.launches.iter().filter(|launch| !launch.started) {
        if area.height <= reserve_report {
            break;
        }
        let row = Rect::new(area.x, area.y, area.width, 1);
        let state = if launch.failed {
            "Start error: child exited before report"
        } else {
            "Starting"
        };
        f.render_widget(
            Paragraph::new(widgets::fit(
                t,
                &format!("{state} | {} | {}", task_preview(&launch.task), launch.id),
                row.width as usize,
            )),
            row,
        );
        area.y += 1;
        area.height -= 1;
    }
    if ui.skipped > 0 && area.height > reserve_report {
        f.render_widget(
            Paragraph::new(format!("{} task file(s) could not be read", ui.skipped))
                .style(t.style(Role::Dim)),
            Rect::new(area.x, area.y, area.width, 1),
        );
        area.y += 1;
        area.height -= 1;
    }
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
    if f.area().width >= WIDE_MIN_WIDTH {
        draw_wide(f, area, ui, t, hits, clickable);
        return;
    }
    // Reserve half the panel for details even at the minimum terminal size.
    let reserved_log = if ui.log.is_some() { 4 } else { 0 };
    let list_height = area
        .height
        .saturating_sub(reserved_log + 9)
        .max(1)
        .min(area.height);
    if let Some(log) = &ui.log {
        let detail_space = area.height.saturating_sub(list_height + 1);
        let max_detail = detail_space.saturating_sub(4);
        let report = &ui.reports[ui.selected];
        let probe_area = Rect::new(0, 0, area.width, max_detail);
        let mut probe = Buffer::empty(probe_area);
        Paragraph::new(detail_text(
            t,
            ui.home.as_deref(),
            report,
            area.width as usize,
        ))
        .wrap(Wrap { trim: false })
        .render(probe_area, &mut probe);
        let used = if area.width == 0 {
            max_detail
        } else {
            (0..max_detail)
                .rev()
                .find(|&y| (0..area.width).any(|x| probe[(x, y)].symbol() != " "))
                .map_or(0, |y| y + 1)
        };
        let height = detail_space
            .saturating_sub(used)
            .max(4)
            .min(area.height.saturating_sub(list_height));
        let log_area = Rect::new(area.x, area.bottom() - height, area.width, height);
        draw_log(f, log_area, log, t);
        area.height -= height;
    }
    draw_list(
        f,
        Rect::new(area.x, area.y, area.width, list_height),
        ui,
        t,
        hits,
        clickable,
    );
    separator(
        f,
        Rect::new(area.x, area.y + list_height, area.width, 1).intersection(area),
        t,
    );
    let detail_y = area.y + list_height + 1;
    let detail = Rect::new(
        area.x,
        detail_y,
        area.width,
        area.bottom().saturating_sub(detail_y),
    );
    draw_detail(f, detail, ui, t);
}

/// Beside each other: the list in a column of `LIST_WIDTH`, a rule, then the detail; the live log
/// and the task input run the whole width below them. The same pieces as the stacked layout, in
/// other rectangles.
fn draw_wide(
    f: &mut Frame,
    area: Rect,
    ui: &HomeUi,
    t: &Theme,
    hits: &mut HitMap,
    clickable: bool,
) {
    // The top keeps at least `WIDE_MIN_TOP` rows; the log takes a third, between 4 and 10.
    let room = area.height.saturating_sub(WIDE_MIN_TOP);
    let log_height = match &ui.log {
        Some(_) if room >= 2 => (area.height / 3).clamp(4, 10).min(room),
        _ => 0,
    };
    let top = Rect::new(area.x, area.y, area.width, area.height - log_height);
    let list = Rect::new(top.x, top.y, LIST_WIDTH.min(top.width), top.height);
    draw_list(f, list, ui, t, hits, clickable);
    let rule = if t.glyphs == Glyphs::Ascii {
        "|"
    } else {
        "\u{2502}"
    };
    let rule_x = top.x + LIST_WIDTH + 1;
    if rule_x < top.right() {
        f.render_widget(
            Paragraph::new(vec![rule; top.height as usize].join("\n")).style(t.style(Role::Border)),
            Rect::new(rule_x, top.y, 1, top.height),
        );
    }
    let detail_x = (rule_x + 2).min(top.right());
    let detail = Rect::new(detail_x, top.y, top.right() - detail_x, top.height);
    draw_detail(f, detail, ui, t);
    if let Some(log) = ui.log.as_ref().filter(|_| log_height > 0) {
        draw_log(
            f,
            Rect::new(area.x, top.bottom(), area.width, log_height),
            log,
            t,
        );
    }
}

/// The live log of the selected task, newest lines last, cut to `log_area`.
fn draw_log(f: &mut Frame, log_area: Rect, log: &LogView, t: &Theme) {
    let height = log_area.height;
    let heading = if log.omitted
        || log.lines.len() + usize::from(log.message.is_some()) > height.saturating_sub(1) as usize
    {
        "Live log (older events omitted)"
    } else {
        "Live log"
    };
    let available = height.saturating_sub(1) as usize;
    let mut entries: Vec<String> = log.lines.iter().cloned().collect();
    if let Some(message) = &log.message {
        entries.push(message.clone());
    }
    let lines: Vec<String> = entries
        .into_iter()
        .rev()
        .take(available)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    // The heading is bold; below truecolor a Border rule runs on from it, since no shade tells the
    // log from the detail above it.
    let mut spans = vec![Span::styled(
        heading,
        t.style(Role::Text).add_modifier(Modifier::BOLD),
    )];
    if t.depth != ColorDepth::True {
        use unicode_width::UnicodeWidthStr;
        let rest = (log_area.width as usize).saturating_sub(heading.width() + 1);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(
            rule_glyph(t).repeat(rest),
            t.style(Role::Border),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(log_area.x, log_area.y, log_area.width, height.min(1)),
    );
    if height > 1 {
        f.render_widget(
            Paragraph::new(lines.join("\n")),
            Rect::new(log_area.x, log_area.y + 1, log_area.width, height - 1),
        );
    }
}

/// The horizontal rule character of the glyph set.
fn rule_glyph(t: &Theme) -> &'static str {
    if t.glyphs == Glyphs::Ascii {
        "-"
    } else {
        "\u{2500}"
    }
}

/// Below truecolor, a `Border` rule across `row`: the shades that tell the regions apart in
/// truecolor do not exist there. Truecolor draws nothing.
fn separator(f: &mut Frame, row: Rect, t: &Theme) {
    if t.depth == ColorDepth::True || row.width == 0 || row.height == 0 {
        return;
    }
    f.render_widget(
        Paragraph::new(rule_glyph(t).repeat(row.width as usize)).style(t.style(Role::Border)),
        Rect::new(row.x, row.y, row.width, 1),
    );
}

/// The task rows of `area`, grouped under their headers, scrolled so the selection shows.
fn draw_list(
    f: &mut Frame,
    area: Rect,
    ui: &HomeUi,
    t: &Theme,
    hits: &mut HitMap,
    clickable: bool,
) {
    let items = list_items(ui.home.as_deref(), &ui.reports);
    let at = items
        .iter()
        .position(|item| matches!(item, Item::Task(i) if *i == ui.selected))
        .unwrap_or(0);
    let offset = (at + 1).saturating_sub(area.height as usize);
    let shown: Vec<&Item> = items
        .iter()
        .skip(offset)
        .take(area.height as usize)
        .collect();
    let state_width = shown
        .iter()
        .filter_map(|item| match item {
            Item::Task(i) => Some(
                display_status(ui.home.as_deref(), &ui.reports[*i])
                    .chars()
                    .count(),
            ),
            Item::Header(..) => None,
        })
        .max()
        .unwrap_or(0);
    for (n, item) in shown.into_iter().enumerate() {
        let row = Rect::new(area.x, area.y + n as u16, area.width, 1);
        match item {
            Item::Header(group, count) => {
                let text = widgets::fit(
                    t,
                    &format!("{} ({count})", group.label()),
                    row.width as usize,
                );
                f.render_widget(
                    Paragraph::new(Span::styled(
                        text,
                        t.style(Role::Text).add_modifier(Modifier::BOLD),
                    )),
                    row,
                );
            }
            Item::Task(i) => {
                let report = &ui.reports[*i];
                let line = list_row(
                    t,
                    row.width as usize,
                    *i == ui.selected,
                    state_width,
                    display_status(ui.home.as_deref(), report),
                    state_role(ui.home.as_deref(), report),
                    &clean(&report.task),
                    report.files_changed.len(),
                    &report.id,
                );
                let fill = if *i == ui.selected {
                    shade_of(t.style(Role::Raised))
                } else {
                    Style::new()
                };
                f.render_widget(Paragraph::new(line).style(fill), row);
                if clickable {
                    hits.add(row, Action::Select(*i));
                }
            }
        }
    }
}

/// The detail of the selected task in `detail`: heading, next action, reason, or the approval's
/// evidence.
fn draw_detail(f: &mut Frame, detail: Rect, ui: &HomeUi, t: &Theme) {
    let report = &ui.reports[ui.selected];
    let mut detail = detail;
    if report.status == Status::Running
        && !report.never_started()
        && let Some(note) = ui.stopped.get(&report.id)
        && detail.height > 0
    {
        f.render_widget(
            Paragraph::new(widgets::fit(t, note, detail.width as usize)),
            Rect::new(detail.x, detail.y, detail.width, 1),
        );
        detail.y += 1;
        detail.height -= 1;
    }
    if report.status == Status::NeedsApproval {
        let text = approval_detail(report, ui.home.as_deref());
        if detail.width > 0 && detail.height > 0 {
            let probe_area = Rect::new(0, 0, detail.width, detail.height.saturating_add(1));
            let mut probe = Buffer::empty(probe_area);
            Paragraph::new(text.as_str())
                .wrap(Wrap { trim: true })
                .render(probe_area, &mut probe);
            let overflow = (0..detail.width).any(|x| probe[(x, detail.height)].symbol() != " ");
            let body_height = detail.height.saturating_sub(u16::from(overflow));
            f.render_widget(
                Paragraph::new(text).wrap(Wrap { trim: true }),
                Rect::new(detail.x, detail.y, detail.width, body_height),
            );
            if overflow {
                let notice = format!(
                    "... more; run igris status -- {} for all",
                    clean(&report.id)
                );
                f.render_widget(
                    Paragraph::new(widgets::fit(t, &notice, detail.width as usize)),
                    Rect::new(detail.x, detail.y + body_height, detail.width, 1),
                );
            }
        }
        return;
    }
    let heading = [
        widgets::fit(
            t,
            &format!("Task: {}", clean(&report.task)),
            detail.width as usize,
        ),
        status_line(t, ui.home.as_deref(), report, detail.width as usize),
    ];
    let heading_height = detail.height.min(2);
    f.render_widget(
        Paragraph::new(heading.join("\n")),
        Rect::new(detail.x, detail.y, detail.width, heading_height),
    );
    let remaining = detail.height.saturating_sub(heading_height);
    if remaining == 0 || detail.width == 0 {
        return;
    }
    let (reason, next) = reason_and_next(ui.home.as_deref(), report);
    let next = format!("Next: {next}");
    let next_area = Rect::new(0, 0, detail.width, remaining);
    let mut next_buffer = Buffer::empty(next_area);
    Paragraph::new(next.as_str())
        .wrap(Wrap { trim: false })
        .render(next_area, &mut next_buffer);
    let next_height = (0..remaining)
        .rev()
        .find(|&y| (0..detail.width).any(|x| next_buffer[(x, y)].symbol() != " "))
        .map_or(1, |y| y + 1);
    f.render_widget(
        Paragraph::new(next).wrap(Wrap { trim: false }),
        Rect::new(
            detail.x,
            detail.y + heading_height,
            detail.width,
            next_height,
        ),
    );
    let reason_height = remaining.saturating_sub(next_height);
    if reason_height == 0 {
        return;
    }
    let reason = format!("Reason: {reason}");
    let probe_area = Rect::new(0, 0, detail.width, reason_height.saturating_add(1));
    let mut probe = Buffer::empty(probe_area);
    Paragraph::new(reason.clone())
        .wrap(Wrap { trim: true })
        .render(probe_area, &mut probe);
    let truncated = (0..detail.width).any(|x| probe[(x, reason_height)].symbol() != " ");
    let y = detail.y + heading_height + next_height;
    let text_height = reason_height.saturating_sub(u16::from(truncated));
    f.render_widget(
        Paragraph::new(reason).wrap(Wrap { trim: true }),
        Rect::new(detail.x, y, detail.width, text_height),
    );
    if truncated {
        let hint = format!("... (full text: igris status {})", clean(&report.id));
        f.render_widget(
            Paragraph::new(widgets::fit(t, &hint, detail.width as usize)),
            Rect::new(detail.x, y + text_height, detail.width, 1),
        );
    }
}

const BATCH: usize = 64 * 1024;
const LINE_LIMIT: usize = 16 * 1024;
const HISTORY: usize = 100;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogView {
    id: String,
    report: Option<Report>,
    lines: std::collections::VecDeque<String>,
    omitted: bool,
    message: Option<String>,
}

struct Follower {
    home: PathBuf,
    id: String,
    offset: u64,
    identity: Option<FileIdentity>,
    partial: Vec<u8>,
    dropping: bool,
    lines: std::collections::VecDeque<String>,
    omitted: bool,
    message: Option<String>,
    last_event: Option<String>,
    idle: u32,
    eof: bool,
    last_status: Option<Status>,
}

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(not(unix))]
type FileIdentity = Option<std::time::SystemTime>;
fn identity(metadata: &std::fs::Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    }
    #[cfg(not(unix))]
    {
        metadata.created().ok()
    }
}

impl Follower {
    fn new(home: PathBuf, id: String) -> Self {
        Self {
            home,
            id,
            offset: 0,
            identity: None,
            partial: Vec::new(),
            dropping: false,
            lines: Default::default(),
            omitted: false,
            message: None,
            last_event: None,
            idle: 0,
            eof: false,
            last_status: None,
        }
    }
    fn poll_log(&mut self) -> bool {
        use std::io::{Read, Seek, SeekFrom};
        self.eof = false;
        let file = igris_core::events::path(&self.home, &self.id);
        let mut file = match igris_core::events::open_regular(&file) {
            Ok(file) => file,
            Err(e) => {
                self.message = Some(if e.kind() == std::io::ErrorKind::NotFound {
                    "No event log yet; older tasks may not have one.".into()
                } else {
                    format!("Could not read event log: {}", clean(&e.to_string()))
                });
                return false;
            }
        };
        let result = (|| -> std::io::Result<(Vec<u8>, u64)> {
            let metadata = file.metadata()?;
            let current = identity(&metadata);
            if self.identity.is_some_and(|old| old != current) || metadata.len() < self.offset {
                self.offset = 0;
                self.partial.clear();
                self.dropping = false;
                self.lines.clear();
                self.last_event = None;
                self.omitted = false;
                self.idle = 0;
            }
            self.identity = Some(current);
            file.seek(SeekFrom::Start(self.offset))?;
            let mut bytes = Vec::new();
            (&mut file).take(BATCH as u64).read_to_end(&mut bytes)?;
            Ok((bytes, file.metadata()?.len()))
        })();
        let (bytes, len) = match result {
            Ok(result) => result,
            Err(e) => {
                self.message = Some(format!(
                    "Could not read event log: {}",
                    clean(&e.to_string())
                ));
                return false;
            }
        };
        self.message = None;
        self.offset += bytes.len() as u64;
        self.eof = self.offset == len;
        let mut complete = false;
        for byte in bytes {
            if byte == b'\n' {
                complete = true;
                if !self.dropping {
                    self.partial.push(byte);
                    if let Some(event) = crate::log::parse_line(&self.partial) {
                        self.last_event = event
                            .get("event")
                            .and_then(|v| v.as_str())
                            .map(str::to_owned);
                        self.lines.push_back(format_event(&event));
                        if self.lines.len() > HISTORY {
                            self.lines.pop_front();
                            self.omitted = true;
                        }
                    } else {
                        self.last_event = None;
                    }
                } else {
                    self.last_event = None;
                }
                self.partial.clear();
                self.dropping = false;
            } else if !self.dropping {
                if self.partial.len() == LINE_LIMIT {
                    self.partial.clear();
                    self.dropping = true;
                    self.omitted = true;
                } else {
                    self.partial.push(byte);
                }
            }
        }
        complete
    }
    fn poll(&mut self, repo: &Path) -> LogView {
        let complete = self.poll_log();
        let report = match load_report(&self.home, &self.id) {
            Ok(r) if r.id == self.id && normalized(&r.repo) == normalized(repo) => Some(r),
            Ok(_) => {
                self.message = Some("Task no longer belongs to this repository.".into());
                None
            }
            Err(e) => {
                self.message = Some(format!("Could not read task: {}", clean(&e.to_string())));
                None
            }
        };
        if let Some(r) = &report {
            if self.last_status != Some(r.status) || r.status == Status::Running || complete {
                self.idle = 0;
            } else if self.eof {
                self.idle = self.idle.saturating_add(1);
            }
            self.last_status = Some(r.status);
            if self.message.is_none()
                && r.status != Status::Running
                && self.last_event != crate::log::end_event(r.status)
                && self.idle >= crate::log::GRACE_PASSES
            {
                self.message = Some(format!(
                    "{}; final event was not recorded. See task status.",
                    status(r.status)
                ));
            }
        } else {
            self.lines.clear();
            self.partial.clear();
            self.offset = 0;
            self.identity = None;
            self.dropping = false;
            self.omitted = false;
            self.last_event = None;
            self.last_status = None;
            self.idle = 0;
        }
        LogView {
            id: self.id.clone(),
            report,
            lines: self.lines.clone(),
            omitted: self.omitted,
            message: self.message.clone(),
        }
    }
}

pub struct LogWorker {
    requests: std::sync::mpsc::Sender<Option<String>>,
    updates: std::sync::mpsc::Receiver<LogView>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LogWorker {
    pub fn start(home: PathBuf, repo: PathBuf) -> Self {
        let (requests, rx) = std::sync::mpsc::channel::<Option<String>>();
        let (tx, updates) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            let mut follower: Option<Follower> = None;
            loop {
                match rx.recv_timeout(std::time::Duration::from_millis(300)) {
                    Ok(id) => {
                        follower = id.map(|id| Follower::new(home.clone(), id));
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
                if let Some(follower) = &mut follower {
                    let _ = tx.try_send(follower.poll(&repo));
                }
            }
        });
        Self {
            requests,
            updates,
            thread: Some(thread),
        }
    }
    pub fn select(&self, id: Option<String>) {
        let _ = self.requests.send(id);
    }
    pub fn receive(&self) -> Option<LogView> {
        self.updates.try_recv().ok()
    }
}
impl Drop for LogWorker {
    fn drop(&mut self) {
        // Replacing and dropping the sender disconnects the worker before joining it.
        let (sender, _) = std::sync::mpsc::channel();
        drop(std::mem::replace(&mut self.requests, sender));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn format_event(v: &serde_json::Value) -> String {
    let field = |key: &str| {
        v.get(key)
            .and_then(|v| v.as_str())
            .map(clean)
            .unwrap_or_default()
    };
    let reason = || field("reason");
    match v.get("event").and_then(|v| v.as_str()).unwrap_or("") {
        "decided" => {
            let fields = v
                .get("decisions")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| {
                            v.as_str().map(|v| format!("{}: {}", clean(k), clean(v)))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!("Decision: {fields}")
        }
        "build_started" => "Build started".into(),
        "files_changed" => format!(
            "Changed files: {}",
            v.get("files")
                .and_then(|v| v.as_array())
                .map(|a| a
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(clean)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        ),
        "review_verdict" => format!(
            "Review: {} (round {})",
            field("verdict"),
            v.get("round").and_then(|v| v.as_u64()).unwrap_or(0)
        ),
        "checks_result" => format!(
            "Checks: {}",
            v.get("exit")
                .and_then(|v| v.as_i64())
                .map_or("timed out".into(), |n| format!("exit {n}"))
        ),
        "needs_approval" => format!("Needs approval: {}", reason()),
        "blocked" => format!("Blocked: {}", reason()),
        "failed" => format!("Failed: {}", reason()),
        "done" => "Done".into(),
        "merged" => "Merged".into(),
        _ => "Unrecognized event".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{draw, theme::Env};
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn running_reports_show_only_current_valid_interruption_markers() {
        use std::time::{Duration, SystemTime};
        let root = igris_core::testdir::make("interrupted-view");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let mut report = fixture("task-id", &root);
        report.status = Status::Running;
        report.workspace = "workspace".into();
        let path = root.join("tasks/task-id.json");
        std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
        let marker = root.join("runs/task-id/interrupted");
        let render = || {
            let mut s = State::new((120, 30));
            s.screen = super::super::state::Screen::Home;
            s.home_view = HomeUi::load(&root, &root);
            let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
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
            (0..30)
                .map(|y| {
                    (0..120)
                        .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(render().contains("Status: Running"));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "invalid").unwrap();
        assert!(render().contains("Status: Running"));
        std::fs::write(&marker, "1234567890").unwrap();
        let future = SystemTime::now() + Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&marker)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(future))
            .unwrap();
        let view = render();
        assert!(view.contains("> Interrupted"), "{view}");
        assert!(view.contains("Status: Interrupted"), "{view}");
        assert!(view.contains("Home was closed while it ran"), "{view}");
        assert!(view.contains("igris continue task-id"), "{view}");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(future + Duration::from_secs(1)))
            .unwrap();
        assert!(render().contains("Status: Running"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_report_with_neither_workspace_nor_worktree_never_started() {
        let root = igris_core::testdir::make("never-started");
        let mut report = fixture("never", &root);
        report.status = Status::Running;
        assert!(report.never_started());
        report.worktree = root.join("wt");
        assert!(!report.never_started());
        report.worktree = Default::default();
        report.workspace = "w".into();
        assert!(!report.never_started());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_shows_startup_details_even_with_an_interrupted_marker() {
        use super::super::state::{Effect, Screen, update};
        let root = igris_core::testdir::make("checkpoint-view");
        let mut report = fixture("checkpoint", &root);
        report.status = Status::Running;
        report.reason = "Workspace setup incomplete".into();
        report.next = "If the run has stopped, start a new igris run.".into();
        igris_core::orchestrate::save_report(&root, &report).unwrap();
        let mut s = State::new((80, 24));
        s.screen = Screen::Home;

        for marked in [false, true] {
            if marked {
                let marker = root.join("runs/checkpoint/interrupted");
                std::fs::write(marker, "1234567890").unwrap();
            }
            s.home_view = HomeUi::load(&root, &root);
            for show_log in [false, true] {
                if show_log {
                    s.home_view.apply_log(LogView {
                        id: report.id.clone(),
                        report: Some(report.clone()),
                        ..Default::default()
                    });
                    if marked {
                        s.home_view.stopped.insert(
                            report.id.clone(),
                            "igris run stopped (code 7); see igris status".into(),
                        );
                    }
                }
                let view = screen(&s);
                assert!(view.contains("> Running"), "{view}");
                assert!(view.contains("Status: Running"), "{view}");
                assert!(
                    view.contains("Reason: Workspace setup incomplete"),
                    "{view}"
                );
                assert!(
                    view.contains("Next: If the run has stopped, start a new igris run."),
                    "{view}"
                );
                assert!(!view.contains("Interrupted"), "{view}");
                assert!(!view.contains("igris continue"), "{view}");
            }
            assert_eq!(update(&mut s, Action::OpenAgent), Effect::None);
            assert_eq!(
                s.home_view.notice.as_deref(),
                Some("This task has no agent pane.")
            );
        }
    }

    pub(super) fn fixture(id: &str, repo: &Path) -> Report {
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
    fn open_agent_selects_waiting_role_and_rejects_unavailable_tasks() {
        let mut ui = HomeUi::default();
        assert!(ui.open_agent_name().is_err());
        let mut report = fixture("task-123", Path::new("."));
        ui.reports.push(report.clone());
        assert!(ui.open_agent_name().is_err());
        report.panes.builder = Some("pane".into());
        ui.reports[0] = report.clone();
        assert_eq!(ui.open_agent_name().unwrap(), "ib-123");
        report.waiting = Some("reviewer".into());
        report.panes.reviewer = Some("other".into());
        ui.reports[0] = report.clone();
        assert_eq!(ui.open_agent_name().unwrap(), "ir-123");
        report.panes.reviewer = None;
        ui.reports[0] = report.clone();
        assert!(ui.open_agent_name().is_err());
        report.status = Status::Done;
        ui.reports[0] = report;
        assert!(ui.open_agent_name().is_err());
    }

    #[test]
    fn failed_task_opens_only_the_pending_agent() {
        let mut ui = HomeUi::default();
        let mut report = fixture("task-123", Path::new("."));
        report.status = Status::Failed;
        report.panes.builder = Some("builder".into());
        report.panes.reviewer = Some("reviewer".into());
        ui.reports.push(report.clone());
        assert!(ui.open_agent_name().is_err());
        report.waiting = Some("builder".into());
        report.pending = Some("reviewer".into());
        ui.reports[0] = report.clone();
        assert_eq!(ui.open_agent_name().unwrap(), "ir-123");
        report.pending = Some("builder".into());
        ui.reports[0] = report;
        assert_eq!(ui.open_agent_name().unwrap(), "ib-123");
    }

    #[test]
    fn regression_launch_report_selection_and_exit() {
        let root = std::env::temp_dir().join(format!("igris-regression-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let mut ui = HomeUi::default();
        ui.reports.push(fixture("old", &root));
        ui.log = Some(LogView {
            id: "old".into(),
            ..Default::default()
        });
        let job = crate::job::JobId(9);
        ui.starting(job, "new".into(), "task".into());
        let mut report = fixture("new", &root);
        report.status = Status::Running;
        std::fs::write(
            root.join("tasks/new.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        ui.refresh_launches(&root, &root);
        assert_eq!(ui.selected_id(), Some("old"));
        assert_eq!(ui.log.as_ref().unwrap().id, ui.selected_id().unwrap());
        assert!(ui.finish_job(
            job,
            &crate::job::JobEnd {
                code: Some(7),
                tail: vec![],
                timed_out: false,
                started: true
            }
        ));
        assert!(ui.notice.is_none());
        assert!(format!("{ui:?}").contains("igris run stopped (code 7); see igris status"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn report_created_before_exit_is_not_a_start_error() {
        let root = std::env::temp_dir().join(format!("igris-exit-race-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let mut s = State::new((80, 24));
        s.repo = root.clone();
        s.task_home = Some(root.clone());
        let job = crate::job::JobId(0x8000_0000);
        s.home_view.starting(job, "race".into(), "task".into());
        let mut report = fixture("race", &root);
        report.status = Status::Running;
        std::fs::write(
            root.join("tasks/race.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        s.apply(super::super::detect_worker::Msg::Job(
            job,
            crate::job::JobEnd {
                code: Some(9),
                tail: vec!["failure".into()],
                timed_out: false,
                started: true,
            },
        ));
        assert!(s.home_view.notice.is_none());
        assert_eq!(
            s.home_view.stopped.get("race").map(String::as_str),
            Some("igris run stopped (code 9); see igris status")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn regression_input_and_report_hits_stay_within_panel() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        s.home_view.reports.push(fixture("old", Path::new(".")));
        for i in 0..30 {
            s.home_view
                .starting(crate::job::JobId(i), format!("id{i}"), "task".into());
        }
        s.home_view.notice = Some("NOTICE".into());
        s.home_view.input = super::super::input::Input::new(&format!("{}THE-END", "x".repeat(100)));
        s.home_view.focused = true;
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| draw(f, &s, &Theme::detect(&Env::default()), &mut hits))
            .unwrap();
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        let y = rows.iter().position(|r| r.contains("Submit")).unwrap();
        assert!(rows[y].contains("THE-END"), "{}", rows[y]);
        assert!(!matches!(hits.at(1, y as u16), Some(Action::Select(_))));
        assert!(!matches!(hits.at(1, y as u16 - 1), Some(Action::Select(_))));
        assert_eq!(hits.at(3, y as u16), Some(Action::FocusTask));
    }

    #[test]
    fn start_errors_show_clean_child_messages() {
        for (tail, expected) in [
            (
                vec![r#"{"error":"bad\n\u001b[31mconfig\u001b[0m"}"#, ""],
                "Start error: bad config",
            ),
            (
                vec!["older", "igris: bad\tconfig", "  "],
                "Start error: bad config",
            ),
        ] {
            let mut ui = HomeUi::default();
            let id = crate::job::JobId(1);
            ui.starting(id, "id".into(), "task".into());
            ui.finish_job(
                id,
                &crate::job::JobEnd {
                    code: Some(1),
                    tail: tail.into_iter().map(str::to_owned).collect(),
                    timed_out: false,
                    started: true,
                },
            );
            assert_eq!(ui.notice.as_deref(), Some(expected));
        }
    }

    #[test]
    fn launches_are_reconciled_by_id_and_failed_starts_remain_visible() {
        let root = std::env::temp_dir().join(format!("igris-launches-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let mut ui = HomeUi::default();
        ui.starting(
            crate::job::JobId(0x8000_0000),
            "first".into(),
            "same".into(),
        );
        ui.starting(
            crate::job::JobId(0x8000_0001),
            "second".into(),
            "same".into(),
        );
        std::fs::write(
            root.join("tasks/first.json"),
            serde_json::to_vec(&fixture("first", &root)).unwrap(),
        )
        .unwrap();
        ui.refresh_launches(&root, &root);
        assert_eq!(ui.reports[0].id, "first");
        assert_eq!(ui.launches.len(), 2);
        assert_eq!(ui.launches[0].id, "second");
        assert!(ui.finish_job(
            crate::job::JobId(0x8000_0001),
            &crate::job::JobEnd {
                code: Some(1),
                tail: vec!["refused".into()],
                timed_out: false,
                started: true
            }
        ));
        assert!(ui.launches[0].failed);
        std::fs::remove_dir_all(root).unwrap();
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
        // The first row of the panel is the group's header; the first task is under it.
        let action = hits.at(panel.x + 2, panel.y + 2).unwrap();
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
    fn approval_risky_paths_are_shown_in_detail_and_confirmation() {
        use super::super::state::{Overlay, update};
        let sha = "0123456789abcdef0123456789abcdef01234567";
        for paths in [vec![], vec!["auth/a".into(), "auth/b".into()]] {
            let mut s = State::new((80, 24));
            s.screen = super::super::state::Screen::Home;
            let mut report = fixture("id", Path::new("."));
            report.status = Status::NeedsApproval;
            report.head_sha = Some(sha.into());
            report.checks.exit = Some(0);
            report.verdict = Some("approve".into());
            report.risky_paths = paths.clone();
            s.home_view.reports.push(report);
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            if paths.is_empty() {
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
                let text = (0..24)
                    .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    text.contains(
                        "Risky paths: not recorded for this task; read the diff before approving."
                    ),
                    "{text}"
                );
            }
            update(&mut s, Action::ApproveTask);
            assert!(matches!(s.overlay, Some(Overlay::Confirm(_))));
            s.home_view.reports[0].risky_paths.clear();
            terminal
                .draw(|f| {
                    super::super::draw_overlay(
                        f,
                        Rect::new(0, 0, 80, 24),
                        s.overlay.as_ref().unwrap(),
                        &s,
                        &Theme::detect(&Env::default()),
                        &mut HitMap::default(),
                    )
                })
                .unwrap();
            let b = terminal.backend().buffer();
            let text = (0..24)
                .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            // The box keeps what was shown when it opened, even if the report changes under it.
            let expected: &[&str] = if paths.is_empty() {
                &["Risky paths: not recorded; read the diff before approving."]
            } else {
                &["Risky paths (2):", "auth/a", "auth/b"]
            };
            for expected in expected
                .iter()
                .chain(&["Task: first second", sha, "> No     Yes (y)"])
            {
                assert!(text.contains(expected), "{expected}: {text}");
            }
            assert!(!text.contains("listed above"), "{text}");
        }
    }

    #[test]
    fn approval_detail_signals_truncated_paths() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("-id", Path::new("."));
        report.status = Status::NeedsApproval;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        report.head_sha = Some(sha.into());
        report.risky_paths = (0..50)
            .map(|i| format!("auth/very-long-path-{i}/sensitive-file.rs"))
            .collect();
        s.home_view.reports.push(report);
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
        let text = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains(&format!("Commit: {sha}")), "{text}");
        assert!(
            text.contains("auth/very-long-path-0/sensitive-file.rs"),
            "{text}"
        );
        assert!(text.contains("+47 more"), "{text}");
        assert!(!text.contains("auth/very-long-path-49"), "{text}");
    }

    #[test]
    fn approval_requires_room_for_full_commit() {
        use super::super::state::update;
        for (width, allowed) in [(49, false), (60, true), (80, true)] {
            let mut s = State::new((width, 24));
            s.screen = super::super::state::Screen::Home;
            let mut report = fixture("id", Path::new("."));
            report.status = Status::NeedsApproval;
            report.head_sha = Some("a".repeat(40));
            report.checks.exit = Some(0);
            report.verdict = Some("approve".into());
            s.home_view.reports.push(report);
            update(&mut s, Action::ApproveTask);
            assert_eq!(s.overlay.is_some(), allowed, "width {width}");
            if !allowed {
                assert_eq!(
                    s.home_view.notice.as_deref(),
                    Some(
                        "Make the terminal at least 50 columns wide to see the full commit before approving."
                    )
                );
            }
        }
    }

    #[test]
    fn approval_detail_shows_recorded_evidence_at_minimum_size() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("id", Path::new("."));
        report.status = Status::NeedsApproval;
        report.head_sha = Some("0123456789abcdef0123456789abcdef01234567".into());
        report.risky_paths = vec!["auth/config.rs".into()];
        report.reason = "risky change".into();
        s.home_view.reports.push(report);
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
        let text = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("0123456789abcdef0123456789abcdef01234567")
                && text.contains("auth/config.rs")
                && text.contains("risky change"),
            "{text}"
        );
    }

    #[test]
    fn approval_requires_explicit_yes_and_missing_head_is_explained() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("id", Path::new("."));
        report.status = Status::NeedsApproval;
        report.checks.exit = Some(0);
        report.verdict = Some("approve".into());
        s.home_view.reports.push(report);
        // Held before start, and its text has control characters: it cannot be shown exactly, so
        // there is no box and nothing starts.
        assert_eq!(update(&mut s, Action::ApproveTask), Effect::None);
        assert!(s.overlay.is_none());
        assert!(
            s.home_view
                .notice
                .as_ref()
                .unwrap()
                .contains("cannot be shown exactly")
        );
        let sha = "0123456789abcdef0123456789abcdef01234567";
        s.home_view.reports[0].head_sha = Some(sha.into());
        for code in [KeyCode::Esc, KeyCode::Char('n'), KeyCode::Enter] {
            update(&mut s, Action::ApproveTask);
            assert_eq!(s.cursor, 0);
            assert!(matches!(
                s.overlay,
                Some(Overlay::Confirm(Confirm::ApproveTask { .. }))
            ));
            let action = super::super::event_key(&mut s, key(code)).unwrap();
            assert_eq!(update(&mut s, action), Effect::None);
            assert!(s.overlay.is_none());
        }
        update(&mut s, Action::ApproveTask);
        let yes = super::super::event_key(&mut s, key(KeyCode::Char('y'))).unwrap();
        assert_eq!(
            update(&mut s, yes),
            Effect::MergeTask("id".into(), sha.into())
        );
    }

    #[test]
    fn merge_failure_is_cleaned_and_success_is_reported() {
        let mut ui = HomeUi::default();
        let job = crate::job::JobId(0x80000000);
        ui.merging(job);
        let mut end = crate::job::JobEnd {
            code: Some(1),
            tail: vec!["\x1b[31mfailed\x1b[0m; on screen: secret".into()],
            timed_out: false,
            started: true,
        };
        assert!(ui.finish_job(job, &end));
        assert_eq!(ui.notice.as_deref(), Some("failed"));
        ui.merging(job);
        end.code = Some(0);
        ui.finish_job(job, &end);
        assert_eq!(ui.notice.as_deref(), Some("Merged."));
        for cleanup in [
            "worktree left open: \x1b[31mblocked\x1b[0m",
            "branch left: denied",
        ] {
            ui.merging(job);
            end.tail = vec![serde_json::json!({"status":"merged", "cleanup": cleanup}).to_string()];
            ui.finish_job(job, &end);
            let expected = if cleanup.starts_with("worktree") {
                "Merged; cleanup incomplete: worktree left open: blocked"
            } else {
                "Merged; cleanup incomplete: branch left: denied"
            };
            assert_eq!(ui.notice.as_deref(), Some(expected));
        }
        ui.merging(job);
        end.tail = vec![r#"{"status":"merged","cleanup":"ok"}"#.into()];
        ui.finish_job(job, &end);
        assert_eq!(ui.notice.as_deref(), Some("Merged."));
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
        assert!(text.contains("1 file "), "{text}");
        assert!(!text.contains("1 files"), "{text}");
        assert!(text.contains("2 files "), "{text}");
    }

    /// A run ID as `new_run_id` makes it: 36 characters.
    fn real_id(n: u64) -> String {
        super::super::run_id_parts(1_765_312_345, 123_456_789 + n as u32, 4242, n)
    }

    /// Three tasks with real IDs: failed, done, and a running one with a very long task text.
    fn rows_state(size: (u16, u16)) -> State {
        let mut s = State::new(size);
        s.screen = super::super::state::Screen::Home;
        let mut failed = fixture(&real_id(1), Path::new("."));
        failed.task = "Fix the flaky login test".into();
        failed.status = Status::Failed;
        let mut done = fixture(&real_id(2), Path::new("."));
        done.task = "Add pagination to the users list".into();
        done.status = Status::Done;
        let mut running = fixture(&real_id(3), Path::new("."));
        running.task = "Rename every handler so that it matches the new naming rules ".repeat(4);
        running.status = Status::Running;
        s.home_view.reports = vec![failed, done, running];
        s
    }

    fn render_home(s: &State, size: (u16, u16), t: &Theme) -> (Buffer, HitMap) {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        let mut hits = HitMap::default();
        terminal.draw(|f| draw(f, s, t, &mut hits)).unwrap();
        (terminal.backend().buffer().clone(), hits)
    }

    fn row_text(b: &Buffer, y: u16) -> String {
        (0..b.area.width).map(|x| b[(x, y)].symbol()).collect()
    }

    #[test]
    fn list_rows_lead_with_the_state_and_the_task_and_end_with_the_files_and_a_short_id() {
        for size in [(80, 24), (100, 30), (159, 45)] {
            let s = rows_state(size);
            let (b, _) = render_home(&s, size, &Theme::detect(&Env::default()));
            let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
            for (task, word, n) in [
                ("Fix the flaky login test", "Failed", 1),
                ("Add pagination to the users list", "Done", 2),
            ] {
                let row = rows
                    .iter()
                    .find(|r| r.contains(task) && !r.contains("Task:"))
                    .unwrap_or_else(|| panic!("{size:?}: no row for {task}:\n{}", rows.join("\n")));
                let (w, t, f) = (row.find(word), row.find(task), row.find("file"));
                assert!(
                    matches!((w, t, f), (Some(w), Some(t), Some(f)) if w < t && t < f),
                    "{size:?}: want state, then task, then files in {row:?}"
                );
                let id = real_id(n);
                let short = &id[id.len() - 8..];
                assert!(
                    matches!((row.find(short), row.find("file")), (Some(i), Some(f)) if i > f),
                    "{size:?}: the short ID {short} follows the file count in {row:?}"
                );
            }
            // The 36-character ID is in no list row (that keeps room for the task). Only the
            // selected task's detail names its full ID, on the line that says "ID:".
            for n in [2, 3] {
                assert!(
                    !rows.iter().any(|r| r.contains(&real_id(n))),
                    "{size:?}: an unselected task shows its full ID"
                );
            }
            let with_first: Vec<&String> =
                rows.iter().filter(|r| r.contains(&real_id(1))).collect();
            assert!(
                matches!(with_first.as_slice(), [r] if r.contains("ID:")),
                "{size:?}: only the detail has the full ID: {with_first:?}"
            );
            // A very long task is cut with an ellipsis and the right-hand column survives it.
            let long = rows
                .iter()
                .find(|r| r.contains("Rename every handler") && !r.contains("Task:"))
                .unwrap();
            assert!(
                long.contains('\u{2026}') && long.contains("file"),
                "{size:?}: {long:?}"
            );
            // The selected task shows its full ID in the detail.
            assert!(
                rows.join("\n").contains(&real_id(1)),
                "{size:?}: the detail names the full ID"
            );
        }
    }

    #[test]
    fn the_state_word_carries_its_role_and_only_the_selected_task_is_bright() {
        let size = (100, 30);
        let t = Theme {
            depth: super::super::theme::ColorDepth::True,
            glyphs: super::super::theme::Glyphs::Unicode,
            motion: false,
        };
        let s = rows_state(size);
        let (b, _) = render_home(&s, size, &t);
        let cell_fg = |text: &str, needle: &str| {
            let y = (0..size.1)
                .find(|&y| {
                    let r = row_text(&b, y);
                    r.contains(text) && !r.contains("Task:")
                })
                .unwrap();
            let row = row_text(&b, y);
            let x = row[..row.find(needle).unwrap()].chars().count() as u16;
            b[(x, y)].fg
        };
        assert_eq!(
            cell_fg("Fix the flaky", "Failed"),
            t.style(Role::Bad).fg.unwrap()
        );
        assert_eq!(
            cell_fg("Add pagination", "Done"),
            t.style(Role::Ok).fg.unwrap()
        );
        // Selected (first) row's task is plain text; the others are dim.
        assert_eq!(
            cell_fg("Fix the flaky", "Fix the flaky"),
            t.backdrop().fg.unwrap()
        );
        assert_eq!(
            cell_fg("Add pagination", "Add pagination"),
            t.style(Role::Dim).fg.unwrap()
        );
    }

    #[test]
    fn every_list_row_is_one_line_and_clickable_along_its_whole_width() {
        for width in [80u16, 100, 159] {
            let size = (width, 45);
            let s = rows_state(size);
            let (b, hits) = render_home(&s, size, &Theme::detect(&Env::default()));
            // The row rectangle: the panel's inner width, from the layout and not from the hits.
            let t = Theme::detect(&Env::default());
            let panel = super::super::layout::compute(Rect::new(0, 0, size.0, size.1), false).panel;
            let inner = body(&t, panel);
            for (i, task) in ["Fix the flaky", "Add pagination", "Rename every"]
                .iter()
                .enumerate()
            {
                let ys: Vec<u16> = (0..size.1)
                    .filter(|&y| {
                        let r = row_text(&b, y);
                        r.contains(task) && !r.contains("Task:")
                    })
                    .collect();
                assert_eq!(ys.len(), 1, "{size:?}: {task} is on exactly one row");
                for x in inner.x..inner.right() {
                    assert_eq!(
                        hits.at(x, ys[0]),
                        Some(Action::Select(i)),
                        "{size:?} {task} x={x}"
                    );
                }
            }
        }
    }

    #[test]
    fn every_approval_detail_names_the_full_id() {
        let root = igris_core::testdir::make("detail-full-id");
        let id = real_id(7);
        let mut waiting = fixture(&id, Path::new("."));
        waiting.status = Status::NeedsApproval;
        waiting.head_sha = Some(SHA.into());
        let mut held = waiting.clone();
        held.head_sha = None;
        for (label, report, home, state) in [
            ("Needs approval", &waiting, None, "Status: Needs approval"),
            (
                "Held before start",
                &held,
                Some(root.as_path()),
                "Status: Held before start",
            ),
        ] {
            let detail = approval_detail(report, home);
            assert!(detail.contains(&id), "{label}: {detail}");
            assert!(detail.contains(state), "{label}: {detail}");
        }
        claim_start(&root, &id, &real_id(8)).unwrap();
        let detail = approval_detail(&held, Some(&root));
        assert!(detail.contains("Status: Started"), "{detail}");
        assert!(detail.contains(&id), "Started: {detail}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_started_task_is_not_painted_as_one_that_waits_for_you() {
        let root = igris_core::testdir::make("role-started");
        let mut held = fixture(&real_id(7), Path::new("."));
        held.status = Status::NeedsApproval;
        held.head_sha = None;
        assert_eq!(display_status(Some(&root), &held), "Held before start");
        assert_eq!(state_role(Some(&root), &held), Role::Bad);
        claim_start(&root, &held.id, &real_id(8)).unwrap();
        assert_eq!(display_status(Some(&root), &held), "Started");
        assert_ne!(state_role(Some(&root), &held), Role::Bad);
        assert_eq!(state_role(Some(&root), &held), Role::Info);
        std::fs::remove_dir_all(root).unwrap();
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
    fn long_reason_wraps_after_next_and_is_sanitized() {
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
        let end = rows.len();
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
    #[test]
    fn long_reason_keeps_command_and_truncation_hint_visible() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("id", Path::new("."));
        report.reason = "long explanation ".repeat(500);
        report.next = "igris continue id --config '/tmp/team  config.toml'".into();
        s.home_view.reports.push(report);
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
        let text = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Next: igris continue id --config '/tmp/team  config.toml'"),
            "{text}"
        );
        assert!(text.contains("... (full text: igris status id)"), "{text}");
        assert!(text.find("Next:") < text.find("Reason:"));
    }

    #[test]
    fn next_preserves_literal_spaces_and_replaces_control_characters() {
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        let mut report = fixture("id", Path::new("."));
        report.next = "igris run --config '/tmp/team  config.toml'\tthen\u{7}done".into();
        s.home_view.reports.push(report);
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
        let text = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Next: igris run --config '/tmp/team  config.toml' then done"),
            "{text}"
        );
    }

    #[test]
    fn command_removes_osc_escapes_without_leaking_their_contents() {
        assert_eq!(
            clean_command("run \u{1b}]0;hidden\u{7}--flag"),
            "run --flag"
        );
    }

    #[test]
    fn malformed_report_does_not_hide_other_history() {
        let root =
            std::env::temp_dir().join(format!("igris-home-bad-report-{}", std::process::id()));
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::write(
            root.join("tasks/good.json"),
            serde_json::to_vec(&fixture("good", &root)).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join("tasks/bad.json"), "not json").unwrap();
        let mut s = State::new((80, 24));
        s.screen = super::super::state::Screen::Home;
        s.home_view = HomeUi::load(&root, &root);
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
        let text = (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("good"), "{text}");
        assert!(text.contains("1 task file(s) could not be read"), "{text}");
        std::fs::remove_dir_all(root).unwrap();
    }

    const SHA: &str = "3f9c2a1b7d4e8a60c5b1f2e9d7a4c3b8e6f01234";

    /// Home as the app builds it: reports read from a real folder, so the live log is open.
    fn approval_home(
        label: &str,
        size: (u16, u16),
        edit: impl Fn(&mut Report),
    ) -> (State, std::path::PathBuf) {
        let root = igris_core::testdir::make(label);
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let mut report = fixture("t1-risky", &root);
        report.task = "Migrate the users table".into();
        report.status = Status::NeedsApproval;
        report.head_sha = Some(SHA.into());
        report.reviewed_sha = Some(SHA.into());
        report.checks.exit = Some(0);
        report.verdict = Some("approve".into());
        report.reason = "the work touches risky paths: db/migrations/001.sql".into();
        report.risky_paths = vec!["db/migrations/001.sql".into(), ".github/ci.yml".into()];
        edit(&mut report);
        std::fs::write(
            root.join("tasks/t1-risky.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        let mut s = State::new(size);
        s.screen = super::super::state::Screen::Home;
        s.home_view = HomeUi::load(&root, &root);
        // The app's log worker follows the selected task: with it the log takes the room below.
        let report = s.home_view.reports[0].clone();
        s.home_view.apply_log(LogView {
            id: report.id.clone(),
            report: Some(report),
            ..Default::default()
        });
        (s, root)
    }

    /// A held task (no commit) with this text, in a Home of the given size.
    fn held_home(label: &str, size: (u16, u16), task: &str) -> (State, std::path::PathBuf) {
        approval_home(label, size, |r| {
            r.head_sha = None;
            r.reviewed_sha = None;
            r.checks.exit = None;
            r.verdict = None;
            r.risky_paths.clear();
            r.task = task.into();
            r.reason = "the task text has the risky word 'migrat'".into();
        })
    }

    #[test]
    fn the_start_box_defaults_to_no_and_only_an_explicit_yes_starts_exactly_the_shown_text() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let (mut s, root) = held_home("start-yes", (80, 24), "Migrate the users table");
        for code in [KeyCode::Esc, KeyCode::Char('n'), KeyCode::Enter] {
            update(&mut s, Action::ApproveTask);
            assert_eq!(s.cursor, 0, "No is selected first");
            assert!(matches!(
                s.overlay,
                Some(Overlay::Confirm(Confirm::ApproveStart(_)))
            ));
            let action = super::super::event_key(&mut s, key(code)).unwrap();
            assert_eq!(
                update(&mut s, action),
                Effect::None,
                "{code:?} starts nothing"
            );
            assert!(s.overlay.is_none());
        }
        update(&mut s, Action::ApproveTask);
        let yes = super::super::event_key(&mut s, key(KeyCode::Char('y'))).unwrap();
        match update(&mut s, yes) {
            Effect::StartApproved(a) => {
                assert_eq!(a.id, "t1-risky");
                assert_eq!(
                    a.task, "Migrate the users table",
                    "the shown text, unchanged"
                );
            }
            other => panic!("expected a start, got {other:?}"),
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_task_that_does_not_fit_whole_or_cannot_be_shown_exactly_is_not_offered_for_approval() {
        use super::super::state::{Effect, update};
        let long = "word ".repeat(400).trim_end().to_owned();
        for (label, task) in [
            ("long", long.as_str()),
            ("control", "do it\u{1b}[31m now"),
            ("newline", "first\nsecond"),
            ("spaces", "two  spaces"),
            ("bidi", "refund \u{202e}tpircs\u{202c}"),
            ("zero-width", "mig\u{200b}rate"),
            ("empty", ""),
        ] {
            let (mut s, root) = held_home(&format!("start-no-{label}"), (80, 24), task);
            assert_eq!(update(&mut s, Action::ApproveTask), Effect::None, "{label}");
            assert!(
                s.overlay.is_none(),
                "{label}: no box for text that cannot be shown whole"
            );
            assert!(s.home_view.notice.is_some(), "{label}: it says why");
            std::fs::remove_dir_all(root).unwrap();
        }
        // The same long task fits in a taller window, and is then shown to its last word.
        let (mut s, root) = held_home(
            "start-tall",
            (120, 60),
            "word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word",
        );
        let task = s.home_view.reports[0].task.clone();
        update(&mut s, Action::ApproveTask);
        assert!(s.overlay.is_some());
        let confirm = screen(&s);
        assert!(confirm.contains("Start this task?"), "{confirm}");
        assert!(wrap_all(&task, 72).unwrap().len() > 1, "it wraps");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wrap_all_never_splits_a_word_so_a_row_break_is_always_one_space() {
        use unicode_width::UnicodeWidthStr;
        for (text, width) in [
            ("a b c", 1),
            ("short words wrap at the width given", 12),
            ("wide 日本語の文字 mixed", 14),
        ] {
            let rows = wrap_all(text, width).unwrap();
            assert!(rows.iter().all(|r| r.width() <= width), "{text}: {rows:?}");
            assert_eq!(rows.join(" "), text, "rows joined by a space are the text");
        }
        // A word wider than a row cannot be shown without hiding where it is cut.
        assert_eq!(wrap_all("averyveryverylongword and more", 10), None);
        // The two texts that used to look the same: now only one of them can be shown.
        let spaced = format!("{} b", "a".repeat(70));
        let joined = format!("{}b", "a".repeat(70));
        assert_eq!(wrap_all(&spaced, 70).unwrap().len(), 2);
        assert_eq!(wrap_all(&joined, 70), None);
        let approval = |task: &str| StartApproval {
            id: "t1-x".into(),
            task: task.into(),
            reason: String::new(),
            config: None,
        };
        assert!(start_approval_fits(&approval(&spaced), 72, 40));
        assert!(!start_approval_fits(&approval(&joined), 72, 40));
    }

    #[test]
    fn only_text_whose_appearance_can_be_checked_is_shown_exactly() {
        for ok in [
            "Migrate the users table",
            "Fix the café menu (see “docs” — 2 items…)",
            "日本語のタスク 123",
            "rm -rf ./build; echo 'done'",
        ] {
            assert!(shown_exactly(ok), "{ok}");
        }
        for bad in [
            "soft\u{ad}hyphen",
            "arabic\u{61c}mark",
            "zero\u{200b}width",
            "bidi \u{202e}override",
            "no\u{a0}break space",
            "wide\u{3000}space",
            "tab\there",
            "combining e\u{301}",
            "emoji 🐛",
            "hangul\u{3164}filler",
            "alef\u{5d0}\u{5b0}vowel",
            "greek\u{345}iota",
            "cyrillic\u{483}mark",
            "khmer\u{17b4}",
            "greek question\u{37e}",
            "isolate \u{2066}x\u{2069}",
            "bom\u{feff}",
            " leading",
            "trailing ",
            "two  spaces",
            "",
        ] {
            assert!(!shown_exactly(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_held_task_can_be_claimed_for_a_start_only_once_and_the_claim_can_be_given_back() {
        let (s, root) = held_home("start-claim", (80, 24), "Migrate the users table");
        assert!(s.home_view.selected_held());
        let approval = s.home_view.start_approval().unwrap();
        assert!(claim_start(&root, "t1-risky", "t2-new").is_ok());
        assert!(
            claim_start(&root, "t1-risky", "t3-other").is_err(),
            "a second start of the same task is refused"
        );
        assert_eq!(started_as(&root, "t1-risky").as_deref(), Some("t2-new"));
        // A second Home that still shows the box must not start it again.
        assert!(!s.home_view.start_approval_still_holds(&root, &approval));
        // Reloaded, the task reads as started and cannot be approved again.
        let reloaded = HomeUi::load(&root, &root);
        assert!(!reloaded.selected_held());
        assert!(
            reloaded
                .start_approval()
                .unwrap_err()
                .contains("already started")
        );
        assert_eq!(display_status(Some(&root), &reloaded.reports[0]), "Started");
        assert!(approval_detail(&reloaded.reports[0], Some(&root)).contains("t2-new"));
        // A run that could not be started gives the right back.
        release_start(&root, "t1-risky", "t2-new");
        assert!(HomeUi::load(&root, &root).selected_held());
        assert!(
            claim_start(&root, "../escape", "t2-new").is_err(),
            "ids are checked"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_start_yes_runs_only_while_the_task_is_still_held_with_the_same_text() {
        let (s, root) = held_home("start-holds", (80, 24), "Migrate the users table");
        let approval = s.home_view.start_approval().unwrap();
        assert!(s.home_view.start_approval_still_holds(&root, &approval));
        // The text changed after the box opened.
        let mut changed = approval.clone();
        changed.task = "Migrate the users table and drop it".into();
        assert!(!s.home_view.start_approval_still_holds(&root, &changed));
        // The task is not held any more (it finished, or another run took it).
        let mut r = s.home_view.reports[0].clone();
        r.status = Status::Done;
        std::fs::write(
            root.join("tasks/t1-risky.json"),
            serde_json::to_vec(&r).unwrap(),
        )
        .unwrap();
        assert!(!s.home_view.start_approval_still_holds(&root, &approval));
        // A task that was never saved holds nothing.
        let mut other = approval;
        other.id = "t9-none".into();
        assert!(!s.home_view.start_approval_still_holds(&root, &other));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_choices_of_both_approval_boxes_can_be_clicked_and_match_the_keys() {
        use super::super::state::{Effect, update};
        for held in [true, false] {
            let (mut s, root) = if held {
                held_home("click-start", (80, 24), "Migrate the users table")
            } else {
                approval_home("click-merge", (80, 24), |_| {})
            };
            update(&mut s, Action::ApproveTask);
            assert!(s.overlay.is_some(), "held={held}");
            let theme = Theme::detect(&Env::default());
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            let mut hits = HitMap::default();
            terminal.draw(|f| draw(f, &s, &theme, &mut hits)).unwrap();
            let buf = terminal.backend().buffer().clone();
            let find = |want: Action| -> Vec<(u16, u16)> {
                (0..24u16)
                    .flat_map(|y| (0..80u16).map(move |x| (x, y)))
                    .filter(|&(x, y)| hits.at(x, y) == Some(want))
                    .collect()
            };
            // The choice row is the one that says "Yes (y)"; the footer has its own hints.
            let row = (0..24u16)
                .find(|&y| {
                    let l: String = (0..80u16).map(|x| buf[(x, y)].symbol()).collect();
                    l.contains("Yes (y)")
                })
                .expect("the choice row is drawn");
            let (no, yes): (Vec<_>, Vec<_>) = (
                find(Action::No)
                    .into_iter()
                    .filter(|c| c.1 == row)
                    .collect(),
                find(Action::Yes)
                    .into_iter()
                    .filter(|c| c.1 == row)
                    .collect(),
            );
            assert!(
                !no.is_empty() && !yes.is_empty(),
                "held={held}: both are clickable on the choice row"
            );
            let at = |c: &(u16, u16)| buf[(c.0, c.1)].symbol().to_owned();
            assert!(
                no.iter().any(|c| at(c) == "N"),
                "the word No is a No target"
            );
            assert!(
                yes.iter().any(|c| at(c) == "Y"),
                "the word Yes is a Yes target"
            );
            assert!(
                no.iter().all(|c| at(c) != "Y"),
                "no target of No sits on Yes"
            );
            // A click does what the key does: No closes, Yes starts (or merges) the shown task.
            let mut no_click = s.clone();
            assert_eq!(update(&mut no_click, Action::No), Effect::None);
            assert!(no_click.overlay.is_none());
            match update(&mut s, Action::Yes) {
                Effect::StartApproved(a) if held => assert_eq!(a.task, "Migrate the users table"),
                Effect::MergeTask(id, sha) if !held => {
                    assert_eq!((id.as_str(), sha.as_str()), ("t1-risky", SHA))
                }
                other => panic!("held={held}: {other:?}"),
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_approved_run_keeps_the_config_the_held_task_had_and_the_box_says_so() {
        use super::super::state::{Effect, update};
        let (mut s, root) = approval_home("start-config", (80, 24), |r| {
            r.head_sha = None;
            r.reviewed_sha = None;
            r.checks.exit = None;
            r.verdict = None;
            r.risky_paths.clear();
            r.task = "Migrate the users table".into();
            r.config = Some(PathBuf::from("/work/team/igris-strict.toml"));
        });
        update(&mut s, Action::ApproveTask);
        let confirm = screen(&s);
        assert!(
            confirm.contains("Config: /work/team/igris-strict.toml"),
            "{confirm}"
        );
        match update(&mut s, Action::Yes) {
            Effect::StartApproved(a) => {
                assert_eq!(
                    a.config,
                    Some(PathBuf::from("/work/team/igris-strict.toml"))
                );
                // A report whose config changed since the box opened is not what was shown.
                let mut other = a.clone();
                other.config = None;
                assert!(!s.home_view.start_approval_still_holds(&root, &other));
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    fn ended(started: bool) -> crate::job::JobEnd {
        crate::job::JobEnd {
            code: Some(1),
            tail: vec!["igris: boom".into()],
            timed_out: false,
            started,
        }
    }

    #[test]
    fn only_a_program_that_could_not_start_gives_the_claim_back() {
        let (mut s, root) = held_home("start-release", (80, 24), "Migrate the users table");
        let task = "Migrate the users table";
        // The program ran (it may have saved a report, or have been killed first): the claim stays,
        // with no report, with a good one and with one that cannot be read.
        for (n, report) in [(1, None), (2, Some("{}")), (3, Some("{ not a report"))] {
            let run = format!("t{n}-ran");
            claim_start(&root, "t1-risky", &run).unwrap();
            let job = crate::job::JobId(0x8000_0010 + n);
            s.home_view
                .starting_held(job, run.clone(), task.into(), "t1-risky".into());
            if let Some(text) = report {
                std::fs::write(root.join(format!("tasks/{run}.json")), text).unwrap();
            }
            assert!(s.home_view.finish_job(job, &ended(true)));
            assert_eq!(started_as(&root, "t1-risky").as_deref(), Some(run.as_str()));
            release_start(&root, "t1-risky", "someone-else");
            assert!(
                started_as(&root, "t1-risky").is_some(),
                "not another run's to take"
            );
            std::fs::remove_file(root.join("runs/t1-risky/started-as")).unwrap();
        }
        // The program could not be started at all: nothing ran, so it is given back.
        claim_start(&root, "t1-risky", "t4-spawn").unwrap();
        let job = crate::job::JobId(0x8000_0020);
        s.home_view
            .starting_held(job, "t4-spawn".into(), task.into(), "t1-risky".into());
        assert!(s.home_view.finish_job(job, &ended(false)));
        assert_eq!(started_as(&root, "t1-risky"), None);
        assert!(s.home_view.selected_held() || HomeUi::load(&root, &root).selected_held());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_claim_is_whole_or_absent_and_nothing_takes_it_over() {
        let (_s, root) = held_home("start-whole", (80, 24), "Migrate the users table");
        let marker = root.join("runs/t1-risky/started-as");
        claim_start(&root, "t1-risky", "t2-a").unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "t2-a");
        assert!(claim_start(&root, "t1-risky", "t3-b").is_err());
        let left: Vec<_> = std::fs::read_dir(root.join("runs/t1-risky"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["started-as"], "no temporary file is left behind");
        // However old it is, and whatever state it is in, it still counts as a start.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&marker)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(started_as(&root, "t1-risky").as_deref(), Some("t2-a"));
        assert!(claim_start(&root, "t1-risky", "t4-c").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(
                started_as(&root, "t1-risky").is_some(),
                "unreadable still counts"
            );
            assert!(claim_start(&root, "t1-risky", "t5-d").is_err());
            std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::remove_file(&marker).unwrap();
            // A dangling link in its place is a marker too, and is not replaced.
            std::os::unix::fs::symlink(root.join("nowhere"), &marker).unwrap();
            assert!(started_as(&root, "t1-risky").is_some());
            assert!(claim_start(&root, "t1-risky", "t6-e").is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_the_box_shows_is_what_the_child_parses_as_its_task() {
        use clap::Parser;
        for task in [
            "Migrate the users table",
            "--approved migrate the users table",
            "-fix the bug; rm -rf x",
            "日本語のタスク 123 “quoted” — dash…",
        ] {
            let (mut s, root) = held_home("start-argv", (120, 60), task);
            super::super::state::update(&mut s, Action::ApproveTask);
            assert!(s.overlay.is_some(), "{task}");
            let shown = screen(&s);
            // Every word of the task is on the screen, in order, and the effect carries the text.
            // (A wide character takes two cells, so compare without the blanks between cells.)
            let flat = |t: &str| t.replace(' ', "");
            for word in task.split(' ') {
                assert!(
                    flat(&shown).contains(&flat(word)),
                    "{task}: {word} not shown"
                );
            }
            let super::super::state::Effect::StartApproved(a) =
                super::super::state::update(&mut s, Action::Yes)
            else {
                panic!("{task}: no start");
            };
            let args = std::iter::once(std::ffi::OsString::from("igris")).chain(
                crate::job::task_args(&a.task, Path::new("."), "t9-run", true, a.config.as_deref()),
            );
            let cli = crate::Cli::try_parse_from(args).unwrap();
            assert!(
                matches!(cli.cmd, Some(crate::Cmd::Run { task: parsed, approved: true, .. }) if parsed == task),
                "{task}: the child must parse exactly the shown text"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_confirmation_hidden_by_a_window_below_the_minimum_cannot_be_answered() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        let (mut s, root) = held_home("start-tiny", (80, 24), "Migrate the users table");
        update(&mut s, Action::ApproveTask);
        assert!(matches!(
            s.overlay,
            Some(Overlay::Confirm(Confirm::ApproveStart(_)))
        ));
        for size in [(79, 24), (80, 23), (40, 10)] {
            s.size = size;
            s.cursor = 1;
            assert_eq!(update(&mut s, Action::Yes), Effect::None, "{size:?}");
            assert!(
                matches!(s.overlay, Some(Overlay::Confirm(Confirm::ApproveStart(_)))),
                "{size:?}: the box stays, nothing started"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_resize_that_hides_part_of_the_task_keeps_the_start_from_being_answered() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        let task = "word ".repeat(300).trim_end().to_owned();
        let (mut s, root) = held_home("start-resize", (120, 60), &task);
        update(&mut s, Action::ApproveTask);
        assert!(matches!(
            s.overlay,
            Some(Overlay::Confirm(Confirm::ApproveStart(_)))
        ));
        s.size = (80, 24);
        s.cursor = 1;
        assert_eq!(update(&mut s, Action::Yes), Effect::None);
        assert!(
            matches!(s.overlay, Some(Overlay::Confirm(Confirm::ApproveStart(_)))),
            "the box stays until it can show everything"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn screen(s: &State) -> String {
        let (w, h) = s.size;
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| {
                draw(
                    f,
                    s,
                    &Theme::detect(&Env::default()),
                    &mut HitMap::default(),
                )
            })
            .unwrap();
        let b = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_approval_screen_shows_reason_commit_and_risky_paths_before_asking() {
        use super::super::state::{Effect, Overlay, update};
        for size in [(80, 24), (100, 30), (120, 50), (160, 45), (200, 50)] {
            let (mut s, root) = approval_home("approval-screen", size, |_| {});
            // The list's own detail already says what is being approved.
            let list = screen(&s);
            for needed in [
                "Reason: the work touches risky paths: db/migrations/001.sql",
                &format!("Commit: {SHA}"),
                "db/migrations/001.sql",
                ".github/ci.yml",
            ] {
                assert!(
                    list.contains(needed),
                    "{size:?} list lacks {needed}:\n{list}"
                );
            }
            // The confirmation shows it again, with the choice, and asks nothing before.
            assert_eq!(update(&mut s, Action::ApproveTask), Effect::None);
            assert!(matches!(s.overlay, Some(Overlay::Confirm(_))), "{size:?}");
            let confirm = screen(&s);
            for needed in [
                "Approve merge?",
                "Task: Migrate the users table",
                "Reason: the work touches risky paths: db/migrations/001.sql",
                &format!("Commit: {SHA}"),
                "Risky paths (2)",
                "db/migrations/001.sql",
                ".github/ci.yml",
                "> No     Yes (y)",
            ] {
                assert!(
                    confirm.contains(needed),
                    "{size:?} box lacks {needed}:\n{confirm}"
                );
            }
            assert!(!confirm.contains("listed above"), "{size:?}:\n{confirm}");
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn approval_waits_until_the_confirmation_fits_after_resize() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        let (mut s, root) = approval_home("approval-resize", (80, 24), |_| {});
        assert_eq!(update(&mut s, Action::ApproveTask), Effect::None);
        assert!(matches!(
            s.overlay,
            Some(Overlay::Confirm(Confirm::ApproveTask(_)))
        ));
        let confirmation = s.overlay.clone();

        for size in [(79, 23), (80, 23), (79, 24)] {
            s.size = size;
            assert_eq!(update(&mut s, Action::Yes), Effect::None, "{size:?}");
            assert_eq!(s.overlay, confirmation, "{size:?}");
        }

        s.size = (80, 24);
        assert_eq!(
            update(&mut s, Action::Yes),
            Effect::MergeTask("t1-risky".into(), SHA.into())
        );
        assert!(s.overlay.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn approval_reason_wrap_shortens_an_oversized_word_before_the_last_row() {
        use unicode_width::UnicodeWidthStr;

        let width = 10;
        let rows = wrap("理由理由理由 short words", width, 3);

        assert!(rows.iter().all(|row| row.width() <= width), "{rows:?}");
        assert_eq!(rows, ["理由理由…", "short", "words"]);
    }

    #[test]
    fn approval_reason_wrap_returns_no_rows_at_zero_width() {
        assert!(wrap("a reason", 0, 3).is_empty());
    }

    #[test]
    fn approval_reason_wrap_respects_widths_below_eight() {
        use unicode_width::UnicodeWidthStr;

        for width in 1..8 {
            let rows = wrap("abcdefgh short words", width, 3);
            assert!(!rows.is_empty(), "{width}");
            assert!(
                rows.iter().all(|row| row.width() <= width),
                "{width}: {rows:?}"
            );
        }
    }

    #[test]
    fn approval_reason_wrap_uses_one_omission_marker() {
        assert_eq!(wrap("… abcdefgh", 8, 1), ["…"]);
    }

    #[test]
    fn approval_reason_keeps_its_label_when_there_is_no_room_for_text() {
        let approval = Approval {
            id: "task-id".into(),
            sha: SHA.into(),
            task: "a task".into(),
            reason: "a reason".into(),
            paths: Vec::new(),
        };
        let theme = Theme::detect(&Env::default());
        for inner in 1..=8 {
            let lines = approval_lines(&theme, &approval, false, inner, 24);
            assert_eq!(lines[1].to_string(), "Reason:", "{inner}");
        }
    }

    #[test]
    fn a_long_list_of_risky_paths_still_fits_the_box_and_says_how_many_are_left() {
        use super::super::state::update;
        let (mut s, root) = approval_home("approval-many", (80, 24), |r| {
            r.risky_paths = (0..40).map(|i| format!("auth/file-{i}.rs")).collect();
            r.reason = "word ".repeat(40);
        });
        update(&mut s, Action::ApproveTask);
        let confirm = screen(&s);
        for needed in [
            "word wor…",
            "Risky paths (40)",
            "auth/file-0.rs",
            "more",
            &format!("Commit: {SHA}"),
            "> No     Yes (y)",
        ] {
            assert!(confirm.contains(needed), "box lacks {needed}:\n{confirm}");
        }
        assert!(!confirm.contains("auth/file-39.rs"), "{confirm}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_commit_with_no_recorded_paths_says_so_and_still_names_the_commit() {
        use super::super::state::update;
        let (mut s, root) = approval_home("approval-none", (80, 24), |r| r.risky_paths.clear());
        update(&mut s, Action::ApproveTask);
        let confirm = screen(&s);
        for needed in [
            "Risky paths: not recorded",
            "read the diff",
            &format!("Commit: {SHA}"),
        ] {
            assert!(confirm.contains(needed), "box lacks {needed}:\n{confirm}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_task_held_before_start_opens_the_start_box_from_the_key_a() {
        use super::super::state::{Confirm, Effect, Overlay, update};
        for size in [(80, 24), (120, 40)] {
            let (mut s, root) = approval_home("approval-held", size, |r| {
                r.head_sha = None;
                r.reviewed_sha = None;
                r.checks.exit = None;
                r.verdict = None;
                r.risky_paths.clear();
                r.reason = "the task text has the risky word 'migrat'".into();
            });
            let list = screen(&s);
            assert!(!list.contains("task box"), "{size:?}:\n{list}");
            for needed in [
                "Status: Held before start",
                "Nothing has run",
                "Press a to read the task and approve starting it",
                "the risky word 'migrat'",
            ] {
                assert!(list.contains(needed), "{size:?} lacks {needed}:\n{list}");
            }
            // `a` opens the start box: the whole task, why it was held, and No selected.
            assert_eq!(update(&mut s, Action::ApproveTask), Effect::None);
            assert!(
                matches!(s.overlay, Some(Overlay::Confirm(Confirm::ApproveStart(_)))),
                "{size:?}"
            );
            let confirm = screen(&s);
            for needed in [
                "Start this task?",
                "Task (the exact text that will run):",
                "Migrate the users table",
                "the risky word 'migrat'",
                "> No     Yes (y)",
            ] {
                assert!(
                    confirm.contains(needed),
                    "{size:?} box lacks {needed}:\n{confirm}"
                );
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    // ---- U1b: the reason and the next action are separate parts; tasks are grouped ----

    /// Home with one task selected. `home` is the folder the markers live in; `log` opens the
    /// live log under the detail, as the app does for the selected task.
    fn detail_state(size: (u16, u16), home: Option<&Path>, report: Report, log: bool) -> State {
        let mut s = State::new(size);
        s.screen = super::super::state::Screen::Home;
        s.home_view.home = home.map(Path::to_path_buf);
        s.home_view.reports = vec![report.clone()];
        if log {
            s.home_view.apply_log(LogView {
                id: report.id.clone(),
                report: Some(report),
                ..Default::default()
            });
        }
        s
    }

    /// The reason and the next action are on two different rows, and each says `want`.
    fn assert_reason_and_next(label: &str, s: &State, reason: &str, next: &str) {
        let text = screen(s);
        let rows: Vec<&str> = text.lines().collect();
        let find = |key: &str, want: &str| {
            let y = rows
                .iter()
                .position(|r| r.contains(key))
                .unwrap_or_else(|| panic!("{label} {:?}: no {key} row:\n{text}", s.size));
            assert!(
                rows[y].contains(want),
                "{label} {:?}: {key} lacks {want:?}:\n{text}",
                s.size
            );
            y
        };
        let (r, n) = (find("Reason: ", reason), find("Next: ", next));
        assert_ne!(r, n, "{label} {:?}: reason and next share a row", s.size);
    }

    /// Run `check` for a task at every size that matters, with and without the live log.
    fn at_every_size(check: impl Fn(&str, (u16, u16), bool)) {
        for size in [(80, 24), (100, 30), (159, 45), (160, 45)] {
            for log in [false, true] {
                check("", size, log);
            }
        }
    }

    fn quiet(mut r: Report) -> Report {
        r.reason.clear();
        r.next.clear();
        r
    }

    #[test]
    fn a_held_task_shows_why_it_is_held_and_how_to_start_it() {
        let root = igris_core::testdir::make("detail-held");
        let mut held = fixture(&real_id(7), &root);
        held.status = Status::NeedsApproval;
        held.head_sha = None;
        held.reason = "the task text has the risky word 'migrat'".into();
        at_every_size(|_, size, log| {
            let s = detail_state(size, Some(&root), held.clone(), log);
            assert_reason_and_next(
                "held",
                &s,
                "the task text has the risky word 'migrat'",
                "Press a to read the task and approve starting it",
            );
            let s = detail_state(size, Some(&root), quiet(held.clone()), log);
            assert_reason_and_next(
                "held, nothing recorded",
                &s,
                "no reason recorded",
                "Press a",
            );
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_started_task_says_it_runs_as_a_new_task() {
        let root = igris_core::testdir::make("detail-started");
        let mut held = fixture(&real_id(7), &root);
        held.status = Status::NeedsApproval;
        held.head_sha = None;
        held.reason = "risky word".into();
        claim_start(&root, &held.id, &real_id(8)).unwrap();
        at_every_size(|_, size, log| {
            let s = detail_state(size, Some(&root), held.clone(), log);
            assert_reason_and_next(
                "started",
                &s,
                "You approved its start",
                "It runs as a new task",
            );
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_task_waiting_for_approval_shows_its_reason_and_what_to_press() {
        let mut waiting = fixture(&real_id(7), Path::new("."));
        waiting.status = Status::NeedsApproval;
        waiting.head_sha = Some(SHA.into());
        waiting.reason = "risky change".into();
        waiting.risky_paths = (0..20).map(|i| format!("auth/long-path-{i}.rs")).collect();
        at_every_size(|_, size, log| {
            let s = detail_state(size, None, waiting.clone(), log);
            assert_reason_and_next("needs approval", &s, "risky change", "Press a to review");
            let s = detail_state(size, None, quiet(waiting.clone()), log);
            assert_reason_and_next(
                "needs approval, nothing recorded",
                &s,
                "no reason recorded",
                "Press a",
            );
        });
    }

    #[test]
    fn a_blocked_task_shows_what_it_waits_for_and_how_to_open_the_agent() {
        let mut blocked = fixture(&real_id(7), Path::new("."));
        blocked.status = Status::Blocked;
        blocked.reason = "the builder asked a question".into();
        blocked.next = "answer it in the builder pane".into();
        at_every_size(|_, size, log| {
            let s = detail_state(size, None, blocked.clone(), log);
            assert_reason_and_next(
                "blocked",
                &s,
                "the builder asked a question",
                "answer it in the builder pane",
            );
            let s = detail_state(size, None, quiet(blocked.clone()), log);
            assert_reason_and_next(
                "blocked, nothing recorded",
                &s,
                "The agent is waiting for you",
                "Press o to open the agent",
            );
        });
    }

    #[test]
    fn a_running_task_shows_its_step_and_what_you_can_do() {
        let mut running = fixture(&real_id(7), Path::new("."));
        running.status = Status::Running;
        running.reason = "the reviewer is reading the diff".into();
        running.next = "wait for the review".into();
        at_every_size(|_, size, log| {
            let s = detail_state(size, None, running.clone(), log);
            assert_reason_and_next(
                "running",
                &s,
                "the reviewer is reading the diff",
                "wait for the review",
            );
            let s = detail_state(size, None, quiet(running.clone()), log);
            assert_reason_and_next(
                "running, nothing recorded",
                &s,
                "Working on the build stage",
                "Wait, or press o",
            );
        });
    }

    #[test]
    fn a_failed_task_shows_what_failed_and_what_to_do() {
        let mut failed = fixture(&real_id(7), Path::new("."));
        failed.status = Status::Failed;
        failed.reason = "the check timed out".into();
        failed.next = "igris continue it".into();
        at_every_size(|_, size, log| {
            let s = detail_state(size, None, failed.clone(), log);
            assert_reason_and_next("failed", &s, "the check timed out", "igris continue it");
            let s = detail_state(size, None, quiet(failed.clone()), log);
            assert_reason_and_next(
                "failed, nothing recorded",
                &s,
                "no reason recorded",
                "Read igris status",
            );
        });
    }

    #[test]
    fn an_interrupted_task_shows_that_home_was_closed_and_the_command_to_continue() {
        let root = igris_core::testdir::make("detail-interrupted");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let id = real_id(7);
        let mut r = fixture(&id, &root);
        r.status = Status::Running;
        r.workspace = "workspace".into();
        std::fs::write(
            root.join("tasks").join(format!("{id}.json")),
            serde_json::to_vec(&r).unwrap(),
        )
        .unwrap();
        std::fs::create_dir_all(root.join("runs").join(&id)).unwrap();
        std::fs::write(
            root.join("runs").join(&id).join("interrupted"),
            "1234567890",
        )
        .unwrap();
        assert!(interrupted(Some(&root), &r));
        at_every_size(|_, size, log| {
            let s = detail_state(size, Some(&root), r.clone(), log);
            assert_reason_and_next(
                "interrupted",
                &s,
                "Home was closed while it ran",
                &format!("igris continue {id}"),
            );
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_finished_task_still_shows_a_reason_and_a_next_line() {
        for status in [Status::Done, Status::Merged] {
            let mut done = fixture(&real_id(7), Path::new("."));
            done.status = status;
            done.reason = "all checks passed".into();
            done.next = "nothing more".into();
            let s = detail_state((80, 24), None, done, false);
            assert_reason_and_next("finished", &s, "all checks passed", "nothing more");
        }
    }

    /// Eight tasks in the three groups, with real IDs, read from a real folder like the app does.
    fn grouped_home(label: &str, size: (u16, u16)) -> (State, std::path::PathBuf) {
        let root = igris_core::testdir::make(label);
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        let tasks = [
            ("Merged the docs change", Status::Merged, 1),
            ("Running the first build", Status::Running, 2),
            ("Failed the flaky check", Status::Failed, 3),
            ("Done the small fix", Status::Done, 4),
            ("Blocked on a question", Status::Blocked, 5),
            ("Running the second build", Status::Running, 6),
            ("Approval of a risky merge", Status::NeedsApproval, 7),
            ("Done the other fix", Status::Done, 8),
        ];
        for (task, status, n) in tasks {
            let mut r = fixture(&real_id(n), &root);
            r.task = task.into();
            r.status = status;
            r.workspace = "w".into();
            if status == Status::NeedsApproval {
                r.head_sha = Some(SHA.into());
            }
            std::fs::write(
                root.join("tasks").join(format!("{}.json", r.id)),
                serde_json::to_vec(&r).unwrap(),
            )
            .unwrap();
        }
        let mut s = State::new(size);
        s.screen = super::super::state::Screen::Home;
        s.home_view = HomeUi::load(&root, &root);
        (s, root)
    }

    fn task_row(rows: &[String], task: &str) -> usize {
        let hits: Vec<usize> = (0..rows.len())
            .filter(|&y| rows[y].contains(task) && !rows[y].contains("Task:"))
            .collect();
        assert_eq!(hits.len(), 1, "{task}:\n{}", rows.join("\n"));
        hits[0]
    }

    #[test]
    fn tasks_are_grouped_as_needs_you_running_and_recent() {
        let (mut s, root) = grouped_home("grouped", (100, 40));
        let (b, hits) = render_home(&s, (100, 40), &Theme::detect(&Env::default()));
        let rows: Vec<String> = (0..40).map(|y| row_text(&b, y)).collect();
        let header = |word: &str| {
            let ys: Vec<usize> = (0..rows.len())
                .filter(|&y| rows[y].contains(&format!("│ {word}")))
                .collect();
            assert_eq!(ys.len(), 1, "{word}:\n{}", rows.join("\n"));
            ys[0]
        };
        let (need, run, recent) = (header("Needs you"), header("Running ("), header("Recent"));
        assert!(need < run && run < recent, "{}", rows.join("\n"));
        for (task, lo, hi) in [
            ("Failed the flaky check", need, run),
            ("Blocked on a question", need, run),
            ("Approval of a risky merge", need, run),
            ("Running the first build", run, recent),
            ("Running the second build", run, recent),
            ("Done the small fix", recent, rows.len()),
            ("Done the other fix", recent, rows.len()),
            ("Merged the docs change", recent, rows.len()),
        ] {
            let y = task_row(&rows, task);
            assert!(lo < y && y < hi, "{task} at {y} is outside {lo}..{hi}");
        }
        for (word, n) in [("Needs you", 3), ("Running (", 2), ("Recent", 3)] {
            assert!(
                rows[header(word)].contains(&format!("({n})")),
                "{word} counts {n}: {}",
                rows[header(word)]
            );
        }
        // The list order is the order on screen, so the keys and the clicks agree.
        let order: Vec<usize> = s
            .home_view
            .reports
            .iter()
            .map(|r| task_row(&rows, &r.task))
            .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
        // A header is not a task: nothing selects through it.
        for y in [need, run, recent] {
            let x = 30; // inside the panel, right of the rail
            assert_eq!(hits.at(x, y as u16), None, "header row {y}");
        }
        // The first selected task is the newest one that needs you.
        assert_eq!(s.home_view.reports[0].task, "Approval of a risky merge");
        s.home_view.update(Action::Down);
        assert_eq!(s.home_view.reports[1].task, "Blocked on a question");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_task_that_changes_group_moves_and_stays_selected() {
        let (mut s, root) = grouped_home("regroup", (100, 40));
        let id = real_id(2); // Running the first build
        let at = s.home_view.reports.iter().position(|r| r.id == id).unwrap();
        s.home_view.update(Action::Select(at));
        let mut done = s.home_view.reports[at].clone();
        done.status = Status::Done;
        s.home_view.apply_log(LogView {
            id: id.clone(),
            report: Some(done),
            ..Default::default()
        });
        assert_eq!(s.home_view.selected_id(), Some(id.as_str()));
        let groups: Vec<Status> = s.home_view.reports.iter().map(|r| r.status).collect();
        let last_running = groups.iter().rposition(|g| *g == Status::Running).unwrap();
        let first_done = groups.iter().position(|g| *g == Status::Done).unwrap();
        assert!(last_running < first_done, "{groups:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A fixed state with the three groups, the running task selected and its live log open.
    /// No folder is read, so the same call gives the same screen on every machine.
    fn fixed_state(size: (u16, u16), log: bool) -> State {
        let mut s = State::new(size);
        s.screen = super::super::state::Screen::Home;
        let mut list = Vec::new();
        for (task, status, n) in [
            ("Approval of a risky merge", Status::NeedsApproval, 1),
            ("Failed the flaky check", Status::Failed, 2),
            ("Running the first build", Status::Running, 3),
            ("Done the small fix", Status::Done, 4),
            ("Merged the docs change", Status::Merged, 5),
        ] {
            let mut r = fixture(&real_id(n), Path::new("."));
            r.task = task.into();
            r.status = status;
            r.workspace = "w".into();
            if status == Status::NeedsApproval {
                r.head_sha = Some(SHA.into());
            }
            list.push(r);
        }
        s.home_view.reports = list;
        s.home_view.selected = 2;
        if log {
            s.home_view.log = Some(LogView {
                id: real_id(3),
                report: Some(s.home_view.reports[2].clone()),
                lines: ["build started", "edited 2 files", "checks running"]
                    .map(String::from)
                    .into(),
                ..Default::default()
            });
        }
        s
    }

    /// The panel's inner area for a window, from the layout and not from the hits.
    fn inner_of(size: (u16, u16), t: &Theme) -> Rect {
        let big = size.1 >= super::super::layout::TALL_HEIGHT
            && t.glyphs == super::super::theme::Glyphs::Unicode;
        let panel = super::super::layout::compute(Rect::new(0, 0, size.0, size.1), big).panel;
        body(t, panel)
    }

    /// The column of `needle` in a row, counted in cells.
    fn col(row: &str, needle: &str) -> Option<u16> {
        row.find(needle).map(|i| row[..i].chars().count() as u16)
    }

    /// What a list row always shows of a task, even in the narrow list beside the detail.
    fn key(task: &str) -> String {
        task.chars().take(14).collect()
    }

    /// The column of the rule between the list and the detail.
    fn rule_col(inner: Rect) -> u16 {
        inner.x + LIST_WIDTH + 1
    }

    /// The screen rows that show a task in the list (not the detail's heading).
    fn list_rows_of(rows: &[String], task: &str) -> Vec<usize> {
        (0..rows.len())
            .filter(|&y| rows[y].contains(&key(task)) && !rows[y].contains("Task:"))
            .collect()
    }

    const SIZES: [(u16, u16); 5] = [(80, 24), (100, 30), (159, 45), (160, 45), (200, 50)];

    /// One column below the wide width the list is above the detail, as it always was: the detail
    /// starts on a row below the list's header and shares no row with it.
    #[test]
    fn below_the_wide_width_the_list_is_above_the_detail() {
        let t = Theme::detect(&Env::default());
        assert_eq!(WIDE_MIN_WIDTH, 160, "the sizes below sit just under it");
        for size in [(159, 45), (159, 30)] {
            let (b, _) = render_home(&fixed_state(size, size.1 > 40), size, &t);
            let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
            let header = rows
                .iter()
                .position(|r| r.contains("Needs you ("))
                .expect("list header");
            let detail = rows
                .iter()
                .position(|r| r.contains("Status:"))
                .expect("detail");
            assert!(
                detail > header,
                "{size:?}: the detail is not below the list:\n{}",
                rows.join("\n")
            );
            assert!(
                !rows[header].contains("Status:") && !rows[detail].contains("Needs you ("),
                "{size:?}: list and detail share a row"
            );
        }
    }

    #[test]
    fn at_the_wide_width_the_list_is_beside_the_detail_and_the_log_and_input_span_the_bottom() {
        let t = Theme::detect(&Env::default());
        for size in [(160, 45), (200, 50)] {
            let (b, _) = render_home(&fixed_state(size, true), size, &t);
            let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
            let text = rows.join("\n");
            let inner = inner_of(size, &t);
            let find = |needle: &str| {
                let hits: Vec<usize> = (0..rows.len())
                    .filter(|&y| rows[y].contains(needle))
                    .collect();
                assert_eq!(hits.len(), 1, "{size:?} {needle}:\n{text}");
                hits[0]
            };
            let sep = rule_col(inner);
            let (header, task, log, input) = (
                find("Needs you ("),
                find("Task: Running the first build"),
                find("Live log"),
                find("Task >"),
            );
            // The list and the detail start on the same row, the list left of the detail.
            assert_eq!((header as u16, task as u16), (inner.y, inner.y), "{text}");
            assert_eq!(col(&rows[header], "Needs you ("), Some(inner.x), "{text}");
            assert!(col(&rows[task], "Task:").unwrap() > sep, "{text}");
            assert!(rows[header].contains("Needs you (2)"), "{text}");
            // Every task is in the left column, above the log.
            for name in [
                "Approval of a",
                "Failed the fl",
                "> Running",
                "Done the sma",
                "Merged the d",
            ] {
                let y = find(name);
                assert!(col(&rows[y], name).unwrap() < sep, "{name} at {y}:\n{text}");
                assert!(y < log, "{name} is above the log:\n{text}");
            }
            // A row leads with the state, then the task (cut with an ellipsis here), then goes
            // on no further than the list.
            let row = &rows[find("Approval of a")];
            assert!(
                matches!((col(row, "Needs approval"), col(row, "Approval of"), col(row, "\u{2026}")),
                    (Some(a), Some(b), Some(c)) if a < b && b < c && c < sep),
                "{row}"
            );
            // The full ID is in the detail only.
            assert_eq!(text.matches(&real_id(3)).count(), 1, "{text}");
            // A rule between the two, as tall as both; colour is not what separates them.
            let rule = if t.glyphs == super::super::theme::Glyphs::Ascii {
                "|"
            } else {
                "│"
            };
            for y in inner.y..log as u16 {
                assert_eq!(b[(sep, y)].symbol(), rule, "{size:?} row {y}:\n{text}");
            }
            // The log and the input run the whole width, below both.
            assert_eq!(col(&rows[log], "Live log"), Some(inner.x), "{text}");
            assert!(task < log && log < input, "{text}");
            assert_eq!(input as u16, inner.bottom() - 1, "{text}");
            assert!(rows[log + 1].contains("build started"), "{text}");
            assert!(rows[input].contains("[ Submit ]"), "{text}");
            // The detail is the one the stacked layout shows.
            assert!(rows[task + 1].contains("Status: Running  ID: "), "{text}");
            assert!(rows[task + 2].contains("Next: try again"), "{text}");
            assert!(rows[task + 3].contains("Reason: bad reason"), "{text}");
        }
    }

    /// The lines of a task's detail, each cut to the columns `from..to` of its row.
    fn detail_lines(b: &Buffer, from: u16, to: u16) -> Vec<String> {
        let labels = [
            "Task: ",
            "Status: ",
            "Next: ",
            "Reason: ",
            "Commit: ",
            "Risky paths: ",
        ];
        (0..b.area.height)
            .filter_map(|y| {
                let cells: String = (from..to).map(|x| b[(x, y)].symbol()).collect();
                let line = cells.trim().to_owned();
                labels.iter().any(|l| line.starts_with(l)).then_some(line)
            })
            .collect()
    }

    #[test]
    fn the_detail_says_the_same_beside_the_list_as_under_it() {
        let t = Theme::detect(&Env::default());
        for n in 0..5 {
            let mut lines = Vec::new();
            for size in [(159, 45), (160, 45)] {
                let mut s = fixed_state(size, false);
                s.home_view.selected = n;
                let (b, _) = render_home(&s, size, &t);
                let inner = inner_of(size, &t);
                let from = if size.0 >= WIDE_MIN_WIDTH {
                    rule_col(inner) + 1
                } else {
                    inner.x
                };
                lines.push(detail_lines(&b, from, inner.right()));
            }
            assert!(lines[0].len() >= 4, "task {n}: {:?}", lines[0]);
            assert_eq!(lines[0], lines[1], "task {n}");
        }
    }

    #[test]
    fn every_size_keeps_rows_on_one_line_inside_the_panel_and_every_row_and_hint_clickable() {
        let t = Theme::detect(&Env::default());
        for size in SIZES {
            for log in [false, true] {
                let (b, hits) = render_home(&fixed_state(size, log), size, &t);
                let s = fixed_state(size, log);
                let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
                let text = rows.join("\n");
                let inner = inner_of(size, &t);
                let wide = size.0 >= WIDE_MIN_WIDTH;
                let list_right = if wide {
                    inner.x + LIST_WIDTH
                } else {
                    inner.right()
                };
                // The task rows: one line each, every column of the list a click target.
                for (i, r) in s.home_view.reports.iter().enumerate() {
                    let ys = list_rows_of(&rows, &r.task);
                    assert!(ys.len() <= 1, "{size:?}: {} wraps:\n{text}", r.task);
                    if size.1 >= 30 && (wide || !log) {
                        assert_eq!(ys.len(), 1, "{size:?} log={log}: {} shows:\n{text}", r.task);
                    }
                    for y in ys {
                        for x in inner.x..list_right {
                            assert_eq!(
                                hits.at(x, y as u16),
                                Some(Action::Select(i)),
                                "{size:?} log={log} {} x={x}",
                                r.task
                            );
                        }
                        // Nothing right of the list selects a task.
                        for x in list_right..inner.right() {
                            assert_eq!(hits.at(x, y as u16), None, "{size:?} {} x={x}", r.task);
                        }
                    }
                }
                // The headers are not targets.
                for y in (0..rows.len()).filter(|&y| rows[y].contains("Needs you (")) {
                    assert_eq!(hits.at(inner.x + 2, y as u16), None, "{size:?}");
                }
                // The task input and its button.
                let input = (0..rows.len())
                    .find(|&y| rows[y].contains("Task >"))
                    .unwrap();
                let button = col(&rows[input], "[ Submit ]").unwrap();
                for x in inner.x..button {
                    assert_eq!(
                        hits.at(x, input as u16),
                        Some(Action::FocusTask),
                        "{size:?}"
                    );
                }
                for x in button..button + 10 {
                    assert_eq!(
                        hits.at(x, input as u16),
                        Some(Action::SubmitTask),
                        "{size:?}"
                    );
                }
                // Each key hint on the last row, along its whole width. A hint that does not
                // fit is left out, so "help" may be missing at 80 columns.
                let foot = &rows[size.1 as usize - 1];
                for hint in [
                    "o open agent",
                    "previous task",
                    "next task",
                    "quit",
                    "Home",
                    "help",
                ] {
                    let Some(x) = col(foot, hint) else {
                        assert!(hint == "help" && size.0 < 100, "{size:?}: {hint}: {foot}");
                        continue;
                    };
                    for x in x..x + hint.chars().count() as u16 {
                        assert!(hits.at(x, size.1 - 1).is_some(), "{size:?} {hint} x={x}");
                    }
                }
                // Nothing is drawn over the panel's frame.
                for y in inner.y..inner.bottom() {
                    assert_eq!(b[(inner.right() + 1, y)].symbol(), "│", "{size:?} row {y}");
                }
            }
        }
    }

    #[test]
    fn a_long_list_keeps_its_selection_beside_the_detail() {
        let t = Theme::detect(&Env::default());
        for size in [(160, 30), (200, 50)] {
            let mut s = fixed_state(size, false);
            for n in 10..50 {
                let mut r = fixture(&real_id(n), Path::new("."));
                r.task = format!("n{n} old task");
                r.status = Status::Done;
                s.home_view.reports.push(r);
            }
            s.home_view.update(Action::End);
            let (b, _) = render_home(&s, size, &t);
            let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
            let text = rows.join("\n");
            let ys = list_rows_of(&rows, "n49 old task");
            assert!(
                matches!(ys.as_slice(), [y] if rows[*y].contains("> ")),
                "{size:?}:\n{text}"
            );
            assert!(text.contains("Task: n49 old task"), "{size:?}:\n{text}");
            // Scrolled down, the list still shows every row on one line.
            let shown = (0..rows.len())
                .filter(|&y| rows[y].contains(" old task"))
                .count();
            assert!(shown > 5, "{size:?}:\n{text}");
        }
    }

    #[test]
    fn a_very_long_task_and_path_wrap_nothing_and_overflow_nothing() {
        let t = Theme::detect(&Env::default());
        let path = "/home/someone/projects/a-very-long-project-name/src/deeply/nested/".repeat(6);
        for size in [(160, 45), (200, 50)] {
            // The running task has a heading of one row. A task that waits for approval shows
            // its whole text on purpose, so it may take rows; it still stays in its column.
            for selected in [2, 0] {
                let mut s = fixed_state(size, selected == 2);
                let long = format!("Rename every handler in {path}file.rs ").repeat(3);
                for r in &mut s.home_view.reports {
                    r.task = long.clone();
                    r.reason = format!("see {path}file.rs");
                    r.risky_paths = vec![format!("{path}secrets.rs")];
                }
                s.home_view.selected = selected;
                let (b, _) = render_home(&s, size, &t);
                let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
                let text = rows.join("\n");
                let inner = inner_of(size, &t);
                let sep = rule_col(inner);
                let list_rows = rows
                    .iter()
                    .filter(|r| {
                        let list: String = r
                            .chars()
                            .skip(inner.x as usize)
                            .take(LIST_WIDTH as usize)
                            .collect();
                        list.contains("Rename every")
                    })
                    .count();
                assert_eq!(list_rows, 5, "{size:?} one row for each task:\n{text}");
                if selected == 2 {
                    let heading = rows.iter().filter(|r| r.contains("Task: ")).count();
                    assert_eq!(heading, 1, "{size:?}:\n{text}");
                    for r in rows.iter().filter(|r| r.contains("Rename every")) {
                        assert!(r.contains('\u{2026}'), "{size:?}: {r}");
                    }
                }
                // Nothing crosses the rule, the frame or the footer.
                let input = (0..size.1)
                    .find(|&y| row_text(&b, y).contains("Task >"))
                    .unwrap();
                let list_end = (inner.y..input)
                    .find(|&y| row_text(&b, y).contains("Live log"))
                    .unwrap_or(input);
                for y in inner.y..list_end {
                    assert_eq!(b[(sep, y)].symbol(), "│", "{size:?} row {y}:\n{text}");
                    assert_eq!(b[(sep - 1, y)].symbol(), " ", "{size:?} row {y}:\n{text}");
                }
                for y in inner.y..inner.bottom() {
                    assert_eq!(b[(inner.right() + 1, y)].symbol(), "│", "{size:?} row {y}");
                }
                assert!(rows[size.1 as usize - 1].contains("quit"), "{text}");
            }
        }
    }

    #[test]
    fn the_wide_screen_does_not_panic_in_a_short_window() {
        let t = Theme::detect(&Env::default());
        for size in [(160, 24), (200, 24), (160, 12), (300, 40)] {
            for log in [false, true] {
                let (b, _) = render_home(&fixed_state(size, log), size, &t);
                assert!(row_text(&b, size.1 - 1).contains("quit") || size.1 < 24);
            }
        }
    }

    #[test]
    fn grouped_home_is_usable_and_clickable_at_every_size() {
        let t = Theme::detect(&Env::default());
        for (size, log) in [(80, 24), (100, 30), (159, 45)]
            .into_iter()
            .flat_map(|size| [(size, false), (size, true)])
        {
            let (mut s, root) = grouped_home("grouped-sizes", size);
            // The last task selected: the list scrolls and still shows it.
            s.home_view.update(Action::End);
            let last = s.home_view.reports.len() - 1;
            // The app follows the selected task: its live log takes room under the detail.
            if log {
                let report = s.home_view.reports[last].clone();
                s.home_view.apply_log(LogView {
                    id: report.id.clone(),
                    report: Some(report),
                    ..Default::default()
                });
            }
            let (b, hits) = render_home(&s, size, &t);
            let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
            let text = rows.join("\n");
            assert!(
                rows[size.1 as usize - 1].contains("quit"),
                "{size:?}:\n{text}"
            );
            let selected = s.home_view.reports[last].task.clone();
            let y = task_row(&rows, &selected);
            assert!(rows[y].contains("> "), "{size:?} selected row:\n{text}");
            // The header of the selected task's group is still above it.
            // (With the log open at 80x24 the list has only two lines: no room for the header.)
            assert!(
                log && size == (80, 24) || text.contains("Recent ("),
                "{size:?} log={log}:\n{text}"
            );
            // The detail of the selected task keeps its reason and its next action.
            assert!(
                text.contains("Reason: ") && text.contains("Next: "),
                "{size:?}:\n{text}"
            );
            // Every task row that is shown is one line, and all of its columns are a click target.
            let panel = super::super::layout::compute(Rect::new(0, 0, size.0, size.1), false).panel;
            let inner = super::super::widgets::panel(&t, "", false).inner(panel);
            for (i, r) in s.home_view.reports.iter().enumerate() {
                let ys: Vec<usize> = (0..rows.len())
                    .filter(|&y| rows[y].contains(&r.task) && !rows[y].contains("Task:"))
                    .collect();
                assert!(ys.len() <= 1, "{size:?}: {} wraps:\n{text}", r.task);
                for y in ys {
                    for x in inner.x..inner.right() {
                        assert_eq!(
                            hits.at(x, y as u16),
                            Some(Action::Select(i)),
                            "{size:?} {} x={x}",
                            r.task
                        );
                    }
                }
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    // ---- Depth (decision 0022, step U2): Surface, Raised and the selection stripe ----

    use super::super::style::{RAISED, SURFACE, VIOLET, contrast, rgb};
    use super::super::theme::{ColorDepth, Glyphs};
    use ratatui::style::{Color, Modifier};

    const MATRIX: [(ColorDepth, Glyphs); 6] = [
        (ColorDepth::True, Glyphs::Unicode),
        (ColorDepth::True, Glyphs::Ascii),
        (ColorDepth::Ansi16, Glyphs::Unicode),
        (ColorDepth::Ansi16, Glyphs::Ascii),
        (ColorDepth::None, Glyphs::Unicode),
        (ColorDepth::None, Glyphs::Ascii),
    ];

    fn theme_of(depth: ColorDepth, glyphs: Glyphs) -> Theme {
        Theme {
            depth,
            glyphs,
            motion: false,
        }
    }

    /// The screen row of a task in the list (not the detail's heading).
    fn task_y(b: &Buffer, task: &str) -> u16 {
        (0..b.area.height)
            .find(|&y| {
                let r = row_text(b, y);
                r.contains(&key(task)) && !r.contains("Task:")
            })
            .unwrap_or_else(|| panic!("no list row for {task}"))
    }

    /// The right end of the list: the panel's inner width, or the list column beside the detail.
    fn list_right_of(size: (u16, u16), inner: Rect) -> u16 {
        if size.0 >= WIDE_MIN_WIDTH {
            inner.x + LIST_WIDTH
        } else {
            inner.right()
        }
    }

    #[test]
    fn in_truecolor_home_sits_on_surface_and_only_the_selected_row_is_raised_with_a_stripe() {
        for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
            let t = theme_of(ColorDepth::True, glyphs);
            for size in [(100, 30), (160, 45)] {
                let (b, _) = render_home(&fixed_state(size, true), size, &t);
                let inner = inner_of(size, &t);
                let right = list_right_of(size, inner);
                let selected = task_y(&b, "Running the first build");
                let marker = if glyphs == Glyphs::Unicode {
                    "▎"
                } else {
                    ">"
                };
                assert_eq!(
                    b[(inner.x, selected)].symbol(),
                    marker,
                    "{size:?} {glyphs:?}"
                );
                if glyphs == Glyphs::Unicode {
                    assert_eq!(
                        b[(inner.x, selected)].fg,
                        rgb(VIOLET),
                        "the stripe is BorderFocus"
                    );
                }
                for x in inner.x..right {
                    assert_eq!(b[(x, selected)].bg, rgb(RAISED), "{size:?} selected x={x}");
                }
                // Every other cell of the panel (list, detail, log, input) is on Surface.
                for y in inner.y..inner.bottom() {
                    for x in inner.x..inner.right() {
                        if y == selected && x < right {
                            continue;
                        }
                        assert_eq!(b[(x, y)].bg, rgb(SURFACE), "{size:?} {glyphs:?} ({x},{y})");
                    }
                }
                // The other rows carry no stripe and no marker (some may be scrolled out of view).
                let mut others = 0;
                for task in [
                    "Approval of a risky merge",
                    "Failed the flaky check",
                    "Done the small fix",
                ] {
                    let found = (0..b.area.height).find(|&y| {
                        let r = row_text(&b, y);
                        r.contains(&key(task)) && !r.contains("Task:")
                    });
                    if let Some(y) = found {
                        others += 1;
                        assert_eq!(b[(inner.x, y)].symbol(), " ", "{size:?} {task}");
                    }
                }
                assert!(others > 0, "{size:?}: no other row was checked");
                // The panel's padding and frame are on Surface too, so the card has one edge.
                assert_eq!(b[(inner.x - 1, inner.y)].bg, rgb(SURFACE));
            }
        }
    }

    #[test]
    fn below_truecolor_there_is_no_shade_and_the_selected_row_is_bold_with_a_marker() {
        for (depth, glyphs) in MATRIX {
            if depth == ColorDepth::True {
                continue;
            }
            let t = theme_of(depth, glyphs);
            for size in [(80, 24), (100, 30), (159, 45), (160, 45), (200, 50)] {
                let (b, _) = render_home(&fixed_state(size, true), size, &t);
                let inner = inner_of(size, &t);
                for y in inner.y..inner.bottom() {
                    for x in inner.x..inner.right() {
                        assert_eq!(
                            b[(x, y)].bg,
                            Color::Reset,
                            "{depth:?} {size:?} ({x},{y}) has a background"
                        );
                        assert_ne!(b[(x, y)].symbol(), "▎");
                    }
                }
                let Some(y) = (inner.y..inner.bottom()).find(|&y| {
                    let r = row_text(&b, y);
                    r.contains("Running the first") && !r.contains("Task:")
                }) else {
                    // At 80x24 with the log open the selected row may be scrolled out of the
                    // fixed list; every larger size must show it.
                    assert!(
                        size.1 < 30,
                        "{depth:?} {size:?}: the selected row is missing"
                    );
                    continue;
                };
                // The marker and the task text are bold; the rows around them are not.
                assert_eq!(b[(inner.x, y)].symbol(), ">", "{depth:?} {size:?}");
                assert!(
                    b[(inner.x, y)].modifier.contains(Modifier::BOLD),
                    "{depth:?} {size:?}"
                );
                let task_x = col(&row_text(&b, y), "Running the first").unwrap();
                assert!(
                    b[(task_x, y)].modifier.contains(Modifier::BOLD),
                    "{depth:?} {size:?}"
                );
                assert!(!b[(task_x, y)].modifier.contains(Modifier::DIM));
                for other in ["Failed the flaky check", "Done the small fix"] {
                    if let Some(oy) = (inner.y..inner.bottom()).find(|&oy| {
                        row_text(&b, oy).contains(other) && !row_text(&b, oy).contains("Task:")
                    }) {
                        assert_eq!(b[(inner.x, oy)].symbol(), " ");
                        let ox = col(&row_text(&b, oy), other).unwrap();
                        assert!(!b[(ox, oy)].modifier.contains(Modifier::BOLD));
                        assert!(b[(ox, oy)].modifier.contains(Modifier::DIM));
                    }
                }
            }
        }
    }

    #[test]
    fn without_truecolor_the_regions_of_home_are_told_apart_by_border_rules() {
        // Stacked: a rule runs between the list and the detail (the row that was blank). Beside each
        // other the vertical rule already does it. The live log's heading is a rule too.
        for depth in [ColorDepth::Ansi16, ColorDepth::None] {
            for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
                let t = theme_of(depth, glyphs);
                let rule = if glyphs == Glyphs::Ascii { "-" } else { "─" };
                let size = (100, 30);
                let (b, _) = render_home(&fixed_state(size, true), size, &t);
                let inner = inner_of(size, &t);
                let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
                let detail = rows
                    .iter()
                    .position(|r| r.contains("Task: Running"))
                    .unwrap();
                // The row that was blank between the list and the detail is a rule now.
                let y = (detail - 1) as u16;
                assert_eq!(
                    b[(inner.x + 3, y)].symbol(),
                    rule,
                    "{depth:?} {glyphs:?}:\n{}",
                    rows.join("\n")
                );
                assert_eq!(
                    b[(inner.right() - 1, y)].symbol(),
                    rule,
                    "{depth:?} {glyphs:?}"
                );
                assert_eq!(
                    b[(inner.x + 3, y)].modifier,
                    t.style(Role::Border).add_modifier,
                    "{depth:?}"
                );
                let log = rows.iter().position(|r| r.contains("Live log")).unwrap() as u16;
                assert_eq!(
                    b[(inner.right() - 2, log)].symbol(),
                    rule,
                    "{depth:?} {glyphs:?}"
                );
            }
        }
        // In truecolor the shade does that job and no rule is drawn there.
        let t = theme_of(ColorDepth::True, Glyphs::Unicode);
        let (b, _) = render_home(&fixed_state((100, 30), true), (100, 30), &t);
        let inner = inner_of((100, 30), &t);
        let log = (0..30)
            .find(|&y| row_text(&b, y).contains("Live log"))
            .unwrap();
        assert_ne!(b[(inner.right() - 2, log)].symbol(), "─");
    }

    #[test]
    fn focus_on_the_task_box_is_visible_without_colour_and_raised_in_truecolor() {
        for (depth, glyphs) in MATRIX {
            let t = theme_of(depth, glyphs);
            let size = (100, 30);
            let at = |focused: bool| {
                let mut s = fixed_state(size, true);
                s.home_view.focused = focused;
                let (b, _) = render_home(&s, size, &t);
                let inner = inner_of(size, &t);
                let y = (inner.y..inner.bottom())
                    .find(|&y| row_text(&b, y).contains("Task >"))
                    .unwrap();
                (b, inner, y)
            };
            let (off, inner, y) = at(false);
            let (on, _, _) = at(true);
            let x = col(&row_text(&off, y), "Task >").unwrap();
            if depth == ColorDepth::True {
                assert_eq!(on[(x, y)].bg, rgb(RAISED), "{glyphs:?}");
                assert_eq!(off[(x, y)].bg, rgb(SURFACE), "{glyphs:?}");
            } else {
                // The label is bold with focus and plain without it, and the words differ too.
                let x = col(&row_text(&on, y), "Task >").unwrap();
                assert!(on[(x, y)].modifier.contains(Modifier::BOLD), "{depth:?}");
                assert!(
                    !off[(inner.x + 3, y)].modifier.contains(Modifier::BOLD),
                    "{depth:?}"
                );
                assert!(row_text(&off, y).contains("n: Task >"));
                assert!(!row_text(&on, y).contains("n: Task >"));
            }
            assert_ne!(row_text(&on, y), row_text(&off, y), "{depth:?} {glyphs:?}");
        }
    }

    #[test]
    fn every_text_cell_of_home_keeps_its_contrast_on_surface_and_raised() {
        let t = theme_of(ColorDepth::True, Glyphs::Unicode);
        let rgb_of = |c: Color| match c {
            Color::Rgb(r, g, b) => (r, g, b),
            other => panic!("not a truecolor colour: {other:?}"),
        };
        for size in SIZES {
            let mut screens = vec![fixed_state(size, true), rows_state(size)];
            let mut focused = fixed_state(size, false);
            focused.home_view.focused = true;
            screens.push(focused);
            for s in screens {
                let (b, _) = render_home(&s, size, &t);
                let inner = inner_of(size, &t);
                let mut worst = f64::MAX;
                for y in inner.y..inner.bottom() {
                    for x in inner.x..inner.right() {
                        let c = &b[(x, y)];
                        if !c.symbol().chars().any(char::is_alphanumeric) {
                            continue;
                        }
                        let ratio = contrast(rgb_of(c.fg), rgb_of(c.bg));
                        worst = worst.min(ratio);
                        assert!(
                            ratio >= 5.0,
                            "{size:?} ({x},{y}) {:?}: {ratio:.2}:1",
                            c.symbol()
                        );
                    }
                }
                assert!(worst < f64::MAX, "{size:?}: some text was measured");
                let on = |shade| {
                    (inner.y..inner.bottom())
                        .flat_map(|y| (inner.x..inner.right()).map(move |x| (x, y)))
                        .filter(|&(x, y)| b[(x, y)].bg == rgb(shade) && b[(x, y)].symbol() != " ")
                        .count()
                };
                assert!(
                    on(SURFACE) > 0 && on(RAISED) > 0,
                    "{size:?}: text sits on both shades"
                );
            }
        }
    }

    /// The box of an overlay: the rows of its frame, from the layout's own width.
    fn dialog_box(b: &Buffer, title: &str, size: (u16, u16)) -> Rect {
        let w = super::super::approval_overlay_width(size.0);
        let x = (size.0 - w) / 2;
        let top = (0..size.1)
            .find(|&y| row_text(b, y).contains(title))
            .unwrap_or_else(|| panic!("no {title} box"));
        let bottom = (top + 1..size.1)
            .find(|&y| {
                let s = b[(x, y)].symbol();
                s == "╰" || s == "+" && b[(x + w - 1, y)].symbol() == "+"
            })
            .expect("the bottom of the box");
        Rect::new(x, top, w, bottom - top + 1)
    }

    #[test]
    fn both_approval_boxes_stay_framed_and_legible_at_every_depth_and_size() {
        use super::super::state::{Effect, update};
        for (depth, glyphs) in MATRIX {
            let t = theme_of(depth, glyphs);
            let (tl, tr, bl, br, side) = if glyphs == Glyphs::Ascii {
                ("+", "+", "+", "+", "|")
            } else {
                ("╭", "╮", "╰", "╯", "│")
            };
            for size in [(80, 24), (100, 30), (159, 45), (160, 45), (200, 50)] {
                for start in [false, true] {
                    let (mut s, root) = if start {
                        held_home("depth-start", size, "Migrate the users table")
                    } else {
                        approval_home("depth-merge", size, |_| {})
                    };
                    assert_eq!(update(&mut s, Action::ApproveTask), Effect::None);
                    let (b, hits) = render_home(&s, size, &t);
                    let title = if start {
                        "Start this task?"
                    } else {
                        "Approve merge?"
                    };
                    let r = dialog_box(&b, title, size);
                    let ctx = format!("{depth:?} {glyphs:?} {size:?} start={start}");
                    // Framed: four corners and both sides, in the focus border style.
                    assert_eq!(b[(r.x, r.y)].symbol(), tl, "{ctx}");
                    assert_eq!(b[(r.right() - 1, r.y)].symbol(), tr, "{ctx}");
                    assert_eq!(b[(r.x, r.bottom() - 1)].symbol(), bl, "{ctx}");
                    assert_eq!(b[(r.right() - 1, r.bottom() - 1)].symbol(), br, "{ctx}");
                    let frame = t.style(Role::BorderFocus);
                    for y in r.y + 1..r.bottom() - 1 {
                        assert_eq!(b[(r.x, y)].symbol(), side, "{ctx} y={y}");
                        assert_eq!(b[(r.right() - 1, y)].symbol(), side, "{ctx} y={y}");
                        assert_eq!(b[(r.x, y)].fg, frame.fg.unwrap_or(Color::Reset), "{ctx}");
                    }
                    // Legible: the exact commit or task, the paths, and No as the default.
                    let body: Vec<String> = (r.y..r.bottom()).map(|y| row_text(&b, y)).collect();
                    let body = body.join("\n");
                    let needed: &[&str] = if start {
                        &["Migrate the users table", "Reason:", "> No     Yes (y)"]
                    } else {
                        &[
                            SHA,
                            "Risky paths (2)",
                            "db/migrations/001.sql",
                            ".github/ci.yml",
                            "> No     Yes (y)",
                        ]
                    };
                    for n in needed {
                        assert!(body.contains(n), "{ctx}: the box lacks {n}:\n{body}");
                    }
                    // The No and Yes answers are still the two click targets of the last row.
                    let row = r.bottom() - 2;
                    assert_eq!(hits.at(r.x + 2, row), Some(Action::No), "{ctx}");
                    assert_eq!(hits.at(r.x + 9, row), Some(Action::Yes), "{ctx}");
                    // On Surface in truecolor, nothing behind it shows through; no shade below.
                    for y in r.y..r.bottom() {
                        for x in r.x..r.right() {
                            let want = if depth == ColorDepth::True {
                                rgb(SURFACE)
                            } else {
                                Color::Reset
                            };
                            assert_eq!(b[(x, y)].bg, want, "{ctx} ({x},{y})");
                        }
                    }
                    if depth == ColorDepth::True {
                        // The commit (or the task) is read at the text standard of decision 0017.
                        let needle = if start { "Migrate" } else { SHA };
                        let cy =
                            r.y + body.lines().position(|l| l.contains(needle)).unwrap() as u16;
                        let cx = col(&row_text(&b, cy), needle).unwrap();
                        let c = &b[(cx, cy)];
                        let (Color::Rgb(a, g, h), Color::Rgb(i, j, k)) = (c.fg, c.bg) else {
                            panic!("{ctx}: not truecolor")
                        };
                        assert!(contrast((a, g, h), (i, j, k)) >= 6.2, "{ctx}");
                    }
                    std::fs::remove_dir_all(root).unwrap();
                }
            }
        }
    }

    #[test]
    fn the_capability_matrix_keeps_one_hit_map_and_the_same_task_rows_for_home() {
        // Below truecolor, colour never moves a click target or changes a row's words. The ASCII fallback has its own
        // layout (no tall wordmark), so each glyph set is compared with itself.
        for size in SIZES {
            for log in [false, true] {
                let s = fixed_state(size, log);
                for glyphs in [Glyphs::Unicode, Glyphs::Ascii] {
                    let base_theme = theme_of(ColorDepth::Ansi16, glyphs);
                    let (base, base_hits) = render_home(&s, size, &base_theme);
                    let inner = inner_of(size, &base_theme);
                    // Truecolor has no frame, so its rows sit elsewhere; its targets are pinned by
                    // `in_truecolor_every_row_hint_and_click_target_follows_the_larger_body`.
                    for depth in [ColorDepth::Ansi16, ColorDepth::None] {
                        let (b, hits) = render_home(&s, size, &theme_of(depth, glyphs));
                        let ctx = format!("{depth:?} {glyphs:?} {size:?} log={log}");
                        for y in 0..size.1 {
                            for x in 0..size.0 {
                                assert_eq!(hits.at(x, y), base_hits.at(x, y), "{ctx} ({x},{y})");
                            }
                        }
                        for r in &s.home_view.reports {
                            let Some(y) = (inner.y..inner.bottom()).find(|&y| {
                                let t = row_text(&base, y);
                                t.contains(&key(&r.task)) && !t.contains("Task:")
                            }) else {
                                continue;
                            };
                            let marker = |t: String| t.replace('▎', ">");
                            assert_eq!(
                                marker(row_text(&b, y)),
                                marker(row_text(&base, y)),
                                "{ctx}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// The panel of Home for a window, before any frame or padding.
    fn panel_of(size: (u16, u16), t: &Theme) -> Rect {
        let big = size.1 >= super::super::layout::TALL_HEIGHT && t.glyphs == Glyphs::Unicode;
        super::super::layout::compute(Rect::new(0, 0, size.0, size.1), big).panel
    }

    /// The cells of one row inside the panel (the rail beside it also says "Home").
    fn panel_row(b: &Buffer, panel: Rect, y: u16) -> String {
        (panel.x..panel.right())
            .map(|x| b[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn in_truecolor_home_has_no_outer_frame_and_below_truecolor_the_frame_stays() {
        for size in SIZES {
            for (depth, glyphs) in MATRIX {
                let t = theme_of(depth, glyphs);
                let panel = panel_of(size, &t);
                let (b, hits) = render_home(&fixed_state(size, true), size, &t);
                let ctx = format!("{depth:?} {glyphs:?} {size:?}");
                let (left, right) = (panel.x, panel.right() - 1);
                let (top, bottom) = (panel.y, panel.bottom() - 1);
                let corners = [
                    (left, top, ["╭", "+"]),
                    (right, top, ["╮", "+"]),
                    (left, bottom, ["╰", "+"]),
                    (right, bottom, ["╯", "+"]),
                ];
                if depth == ColorDepth::True {
                    // No frame: not a corner, not an edge, no title on the top row.
                    for (x, y, glyphs) in corners {
                        assert!(
                            !glyphs.contains(&b[(x, y)].symbol()),
                            "{ctx}: a corner at ({x},{y})"
                        );
                    }
                    for y in top..=bottom {
                        for x in [left, right] {
                            assert_eq!(b[(x, y)].symbol(), " ", "{ctx}: an edge at ({x},{y})");
                            assert_eq!(
                                b[(x, y)].bg,
                                rgb(SURFACE),
                                "{ctx}: ({x},{y}) is a card edge"
                            );
                        }
                    }
                    assert!(
                        !panel_row(&b, panel, top).contains("Home"),
                        "{ctx}: the title"
                    );
                    // The rows the frame took are Home's now: the body is the panel less one
                    // column of padding on each side.
                    assert_eq!(
                        inner_of(size, &t),
                        Rect::new(panel.x + 1, panel.y, panel.width - 2, panel.height),
                        "{ctx}"
                    );
                    // The first body row, where the frame's top row was, has content.
                    let body = inner_of(size, &t);
                    let first = row_text(&b, body.y);
                    assert!(
                        first.chars().skip(body.x as usize).any(|c| c != ' '),
                        "{ctx}: the first body row is empty: {first}"
                    );
                    let _ = &hits;
                } else {
                    let (tl, tr, bl, br) = if glyphs == Glyphs::Ascii {
                        ("+", "+", "+", "+")
                    } else {
                        ("╭", "╮", "╰", "╯")
                    };
                    let side = if glyphs == Glyphs::Ascii { "|" } else { "│" };
                    assert_eq!(b[(left, top)].symbol(), tl, "{ctx}");
                    assert_eq!(b[(right, top)].symbol(), tr, "{ctx}");
                    assert_eq!(b[(left, bottom)].symbol(), bl, "{ctx}");
                    assert_eq!(b[(right, bottom)].symbol(), br, "{ctx}");
                    for y in top + 1..bottom {
                        assert_eq!(b[(left, y)].symbol(), side, "{ctx}");
                        assert_eq!(b[(right, y)].symbol(), side, "{ctx}");
                    }
                    assert!(
                        panel_row(&b, panel, top).contains(" Home "),
                        "{ctx}: the title"
                    );
                    assert_eq!(
                        inner_of(size, &t),
                        Rect::new(panel.x + 2, panel.y + 1, panel.width - 4, panel.height - 2),
                        "{ctx}"
                    );
                }
            }
        }
    }

    #[test]
    fn in_truecolor_every_row_hint_and_click_target_follows_the_larger_body() {
        // Without the frame the body is 2 columns and 2 rows larger. Every task row is one line and a
        // click target along the whole body width, the task input and its button are targets, and
        // the body ends at the panel (nothing is drawn outside it).
        for size in SIZES {
            for log in [false, true] {
                let t = theme_of(ColorDepth::True, Glyphs::Unicode);
                let s = fixed_state(size, log);
                let (b, hits) = render_home(&s, size, &t);
                let rows: Vec<String> = (0..size.1).map(|y| row_text(&b, y)).collect();
                let body = inner_of(size, &t);
                let list_right = list_right_of(size, body);
                for (i, r) in s.home_view.reports.iter().enumerate() {
                    let ys = list_rows_of(&rows, &r.task);
                    assert!(ys.len() <= 1, "{size:?}: {} wraps", r.task);
                    for y in ys {
                        assert!(y as u16 >= body.y && (y as u16) < body.bottom());
                        for x in body.x..list_right {
                            assert_eq!(
                                hits.at(x, y as u16),
                                Some(Action::Select(i)),
                                "{size:?} x={x}"
                            );
                        }
                        for x in list_right..body.right() {
                            assert_eq!(hits.at(x, y as u16), None, "{size:?} x={x}");
                        }
                    }
                }
                let input = (0..rows.len())
                    .find(|&y| rows[y].contains("Task >"))
                    .unwrap();
                assert_eq!(
                    input as u16,
                    body.bottom() - 1,
                    "{size:?}: the input is the last body row"
                );
                let button = col(&rows[input], "[ Submit ]").unwrap();
                assert_eq!(hits.at(body.x, input as u16), Some(Action::FocusTask));
                assert_eq!(hits.at(button, input as u16), Some(Action::SubmitTask));
                // Nothing leaves the body: the padding columns and the rows around it carry no target.
                for y in body.y..body.bottom() {
                    assert_eq!(hits.at(body.x - 1, y), None, "{size:?} row {y}");
                    assert_eq!(hits.at(body.right(), y), None, "{size:?} row {y}");
                }
                // The key hints on the last row still work.
                let foot = &rows[size.1 as usize - 1];
                let x = col(foot, "quit").unwrap();
                assert!(hits.at(x, size.1 - 1).is_some(), "{size:?} quit");
            }
        }
    }

    #[test]
    fn a_hovered_row_keeps_the_contrast_of_every_text_cell() {
        // Hover is a third background of text. Every drawn cell of a hovered Home row, selected or
        // not, measures at least 5.7:1 (decision 0017's lowest role, red) against the fill it sits on.
        let t = theme_of(ColorDepth::True, Glyphs::Unicode);
        let hover = rgb_of(t.style(Role::Hover).bg);
        let text = rgb_of(t.backdrop().fg);
        for size in SIZES {
            let s = fixed_state(size, false);
            let inner = inner_of(size, &t);
            let (plain, _) = render_home(&s, size, &t);
            let mut checked = 0;
            for task in [
                "Approval of a risky merge",
                "Failed the flaky check",
                "Running the first build",
                "Done the small fix",
            ] {
                // At 80x24 the list is short and some rows are scrolled out of view.
                let Some(y) = (inner.y..inner.bottom()).find(|&y| {
                    let r = row_text(&plain, y);
                    r.contains(&key(task)) && !r.contains("Task:")
                }) else {
                    assert!(size.1 < 30, "{size:?}: {task} is missing");
                    continue;
                };
                checked += 1;
                let mut s = fixed_state(size, false);
                s.hover = Some((inner.x + 5, y));
                let (b, hits) = render_home(&s, size, &t);
                let Some(Action::Select(_)) = hits.at(inner.x + 5, y) else {
                    panic!("{size:?} {task}: the row is not a target");
                };
                let mut measured = 0;
                for x in inner.x..list_right_of(size, inner) {
                    let c = &b[(x, y)];
                    assert_eq!(
                        rgb_of(Some(c.bg)),
                        hover,
                        "{size:?} {task} x={x}: not hovered"
                    );
                    if c.symbol() != " " {
                        let fg = if c.fg == Color::Reset {
                            text
                        } else {
                            rgb_of(Some(c.fg))
                        };
                        let ratio = contrast(fg, hover);
                        assert!(
                            ratio >= 5.7,
                            "{size:?} {task} x={x} {:?}: {ratio:.2}:1",
                            c.symbol()
                        );
                        measured += 1;
                    }
                }
                assert!(measured > 5, "{size:?} {task}: no text measured");
            }
            assert!(checked >= 2, "{size:?}: only {checked} rows were hovered");
        }
    }

    fn rgb_of(c: Option<Color>) -> (u8, u8, u8) {
        match c {
            Some(Color::Rgb(r, g, b)) => (r, g, b),
            other => panic!("not an RGB colour: {other:?}"),
        }
    }
}

#[cfg(test)]
mod follower_tests {
    use super::*;
    use std::io::Write;

    fn report_setup(name: &str) -> (PathBuf, PathBuf, PathBuf, Report) {
        let root = igris_core::testdir::make(name);
        let repo = root.join("repo");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let mut report = super::tests::fixture("task", &repo);
        report.status = Status::Done;
        let path = root.join("tasks/task.json");
        std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
        (root, repo, path, report)
    }

    #[test]
    fn missing_selected_report_removes_cached_task_and_clamps_selection() {
        for (ids, selected, expected) in [
            (vec!["first", "middle", "last"], 1, Some("last")),
            (vec!["first", "last"], 1, Some("first")),
            (vec!["only"], 0, None),
        ] {
            let mut ui = HomeUi {
                reports: ids
                    .iter()
                    .map(|id| super::tests::fixture(id, Path::new(".")))
                    .collect(),
                selected,
                ..Default::default()
            };
            let removed = ids[selected];
            ui.apply_log(LogView {
                id: removed.into(),
                ..Default::default()
            });
            assert!(ui.reports.iter().all(|report| report.id != removed));
            assert_eq!(ui.selected_id(), expected);
            assert!(ui.selected <= ui.reports.len().saturating_sub(1));
        }
    }

    #[test]
    fn grace_waits_until_log_reaches_eof() {
        let (root, repo, _, _) = report_setup("follow-eof");
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut bytes = vec![b'x'; BATCH * (crate::log::GRACE_PASSES as usize + 1)];
        bytes.extend_from_slice(b"\n{\"event\":\"done\"}\n");
        std::fs::write(&file, bytes).unwrap();
        let mut follower = Follower::new(root.clone(), "task".into());
        while follower.offset < std::fs::metadata(&file).unwrap().len() {
            assert!(follower.poll(&repo).message.is_none());
        }
        assert_eq!(follower.last_event.as_deref(), Some("done"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn status_change_restarts_final_event_grace() {
        let (root, repo, path, mut report) = report_setup("follow-status-change");
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"").unwrap();
        let mut follower = Follower::new(root.clone(), "task".into());
        assert!(follower.poll(&repo).message.is_none());
        for _ in 0..crate::log::GRACE_PASSES - 1 {
            assert!(follower.poll(&repo).message.is_none());
        }
        report.status = Status::Failed;
        std::fs::write(path, serde_json::to_vec(&report).unwrap()).unwrap();
        for _ in 0..crate::log::GRACE_PASSES - 1 {
            assert!(follower.poll(&repo).message.is_none());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejected_report_clears_cached_log_lines() {
        let (root, repo, path, report) = report_setup("follow-rejected");
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"{\"event\":\"done\"}\n").unwrap();
        for unreadable in [false, true] {
            std::fs::write(&path, serde_json::to_vec(&report).unwrap()).unwrap();
            let mut follower = Follower::new(root.clone(), "task".into());
            assert!(!follower.poll(&repo).lines.is_empty());
            if unreadable {
                std::fs::write(&path, b"invalid").unwrap();
            }
            let view = follower.poll(if unreadable { &repo } else { &root });
            assert!(view.report.is_none());
            assert!(view.lines.is_empty());
            assert!(follower.lines.is_empty());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn follows_partial_utf8_and_json_and_skips_bad_lines() {
        let root = igris_core::testdir::make("follow");
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut output = std::fs::File::create(&file).unwrap();
        let mut follower = Follower::new(root.clone(), "task".into());
        output
            .write_all(b"bad\n{\"event\":\"files_changed\",\"files\":[\"caf\xc3")
            .unwrap();
        follower.poll_log();
        assert!(follower.lines.is_empty());
        output.write_all(b"\xa9\"]}\n").unwrap();
        follower.poll_log();
        assert_eq!(follower.lines.back().unwrap(), "Changed files: café");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn replacement_truncation_and_large_logs_keep_following() {
        let root = igris_core::testdir::make("follow-large");
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let record = b"{\"event\":\"build_started\"}\n";
        let mut bytes = record.repeat(50000);
        bytes.extend_from_slice(b"{\"event\":\"done\"}\n");
        std::fs::write(&file, bytes).unwrap();
        let mut follower = Follower::new(root.clone(), "task".into());
        for _ in 0..30 {
            follower.poll_log();
        }
        assert!(follower.offset > 1024 * 1024);
        assert_eq!(follower.lines.len(), HISTORY);
        assert!(follower.omitted);
        assert_eq!(follower.lines.back().unwrap(), "Done");
        std::fs::write(
            &file,
            b"{\"event\":\"failed\",\"reason\":\"safe; on screen: secret\"}\n",
        )
        .unwrap();
        follower.poll_log();
        assert_eq!(follower.lines.back().unwrap(), "Failed: safe");
        let replacement = file.with_extension("new");
        std::fs::write(&replacement, b"{\"event\":\"merged\"}\n").unwrap();
        std::fs::rename(replacement, &file).unwrap();
        follower.poll_log();
        assert_eq!(follower.lines.back().unwrap(), "Merged");
        assert_eq!(follower.lines.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_and_unknown_events_are_explained_without_raw_data() {
        let root = igris_core::testdir::make("follow-missing");
        let mut follower = Follower::new(root.clone(), "task".into());
        follower.poll_log();
        assert!(follower.message.as_ref().unwrap().contains("No event log"));
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, b"{\"event\":\"future\",\"screen\":\"secret\"}\n").unwrap();
        follower.poll_log();
        assert_eq!(follower.lines.back().unwrap(), "Unrecognized event");
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn report_status_waits_for_matching_final_event_and_is_repository_scoped() {
        let root = igris_core::testdir::make("follow-report");
        let repo = root.join("repo");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        let mut report = super::tests::fixture("task", &repo);
        report.status = Status::Done;
        std::fs::write(
            root.join("tasks/task.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        let file = igris_core::events::path(&root, "task");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"{\"event\":\"blocked\"}\n").unwrap();
        let mut follower = Follower::new(root.clone(), "task".into());
        assert_eq!(follower.poll(&repo).report.unwrap().status, Status::Done);
        for _ in 0..crate::log::GRACE_PASSES - 1 {
            assert!(follower.poll(&repo).message.is_none());
        }
        assert!(
            follower
                .poll(&repo)
                .message
                .unwrap()
                .contains("final event was not recorded")
        );
        std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(b"{\"event\":\"done\"}\n")
            .unwrap();
        assert!(follower.poll(&repo).message.is_none());
        let wrong_repo = root.join("other");
        assert!(follower.poll(&wrong_repo).report.is_none());
        assert!(follower.message.as_ref().unwrap().contains("repository"));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn live_log_and_selection_fit_at_minimum_size() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut state = super::super::state::State::new((80, 24));
        state.screen = super::super::state::Screen::Home;
        state.home_view.reports = vec![super::tests::fixture("task", Path::new("."))];
        state.home_view.apply_log(LogView {
            id: "task".into(),
            report: Some(super::tests::fixture("task", Path::new("."))),
            lines: [
                format_event(
                    &serde_json::json!({"event": "decided", "decisions": {"risk": "low"}}),
                ),
                format_event(&serde_json::json!({"event": "build_started"})),
                format_event(
                    &serde_json::json!({"event": "files_changed", "files": ["src/main.rs"]}),
                ),
                format_event(&serde_json::json!({"event": "unknown"})),
            ]
            .into(),
            ..Default::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut hits = HitMap::default();
        terminal
            .draw(|f| {
                super::super::draw(
                    f,
                    &state,
                    &Theme::detect(&super::super::theme::Env::default()),
                    &mut hits,
                )
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..24)
            .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Live log")
                && text.contains("Build started")
                && text.contains("Decision: risk: low")
                && text.contains("Changed files: src/main.rs")
                && text.contains("Unrecognized event")
                && !text.contains("older events omitted")
                && text.contains("task")
                && text.contains("quit"),
            "{text}"
        );
    }
}
