//! Cards (T§7): above the input, newest last. A card answers only with focus, a picked button
//! and Enter (D08); nothing is preselected, and a letter only picks. Every agent or repo
//! string is cleaned before it is drawn.

use igris_contracts::{
    Answer, Card, CardKind, ClientMsg, LandView, Overall, PermissionRequest, TaskState, ToolKind,
};
use igris_core::text::{clean, clean_clip};

use crate::app::{Cmd, Focus, Model, Overlay};
use crate::diff::Diff;

/// A subject or branch name is cut to this many characters on a card.
const SUBJECT_MAX: usize = 64;

/// A card as shown: one from the core, or IGris's own "nothing to land" for a Ready task
/// without a commit (never dropped by itself, D113).
#[derive(Clone, Copy, Debug)]
pub enum Shown<'a> {
    Core(&'a Card),
    Nothing(&'a str),
}

/// A shown card copied out of the model, so an action can change the model.
#[derive(Clone, Debug)]
pub enum Owned {
    Core(Card),
    Nothing(String),
}

impl Shown<'_> {
    pub fn owned(&self) -> Owned {
        match self {
            Shown::Core(c) => Owned::Core((*c).clone()),
            Shown::Nothing(t) => Owned::Nothing((*t).to_owned()),
        }
    }

    pub fn id(&self) -> String {
        match self {
            Shown::Core(c) => c.id.clone(),
            Shown::Nothing(t) => format!("nothing:{t}"),
        }
    }

    pub fn task(&self) -> &str {
        match self {
            Shown::Core(c) => &c.task,
            Shown::Nothing(t) => t,
        }
    }

    /// Whether an agent stands still until this card is answered.
    pub fn holds_an_agent(&self) -> bool {
        matches!(self, Shown::Core(c) if matches!(c.kind, CardKind::Permission(_)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    AllowOnce,
    AllowForTask,
    Deny,
    Cancel,
    Land,
    LandAnyway,
    Fix,
    Resolve,
    Drop,
    ViewDiff,
    Review,
    Approve,
}

/// What **Have it fixed** says to the agent; the core adds how the check went.
const FIX: &str = "Fix what makes the check fail.";

impl Button {
    /// Every key that answers some card.
    pub const KEYS: &str = "atdclfvr";

    pub fn label(self) -> &'static str {
        match self {
            Button::AllowOnce => "Allow once",
            Button::AllowForTask => "Allow this command for this task",
            Button::Deny => "Deny",
            Button::Cancel => "Cancel task",
            Button::Land => "Land",
            Button::LandAnyway => "Land anyway",
            Button::Fix => "Have it fixed",
            Button::Resolve => "Have it resolved",
            Button::Drop => "Drop",
            Button::ViewDiff => "View diff",
            Button::Review => "Review automation changes",
            Button::Approve => "Approve these automation changes",
        }
    }

    /// The letter that picks it (never confirms).
    pub fn key(self) -> char {
        match self {
            Button::AllowOnce => 'a',
            Button::AllowForTask => 't',
            Button::Deny | Button::Drop => 'd',
            Button::Cancel => 'c',
            Button::Land | Button::LandAnyway => 'l',
            Button::Fix => 'f',
            Button::ViewDiff => 'v',
            Button::Review | Button::Resolve => 'r',
            Button::Approve => 'a',
        }
    }
}

/// The cards of the tab shown: every task's on Home, one task's in its tab. Oldest first.
pub fn visible(m: &Model) -> Vec<Shown<'_>> {
    shown(m, |task| m.active.as_deref().is_none_or(|a| a == task))
}

/// Of the `visible` cards, the one that shows before any has focus:
/// on Home the selected task's, so it belongs to the details beside it; else the longest open.
pub fn lead(m: &Model, visible: &[Shown]) -> usize {
    let selected = m.active.is_none().then(|| m.selected_task()).flatten();
    selected
        .and_then(|t| visible.iter().position(|c| c.task() == t.s.id))
        .unwrap_or(0)
}

/// How many tasks have a card open while Home's selected one has none, and none is in focus.
pub fn elsewhere(m: &Model) -> usize {
    let selected = m.selected_task().map_or("", |t| &t.s.id);
    if matches!(m.focus, Focus::Card(_)) || waiting(m, selected) {
        return 0;
    }
    let shown = visible(m);
    let tasks: std::collections::HashSet<&str> = shown.iter().map(Shown::task).collect();
    tasks.len()
}

/// The land card this task shows, and its view: the diff and its size are the task's.
pub fn land<'a>(m: &'a Model, task: &str) -> Option<(&'a Card, &'a LandView)> {
    shown(m, |t| t == task).into_iter().find_map(|s| match s {
        Shown::Core(c) => match &c.kind {
            CardKind::Land { view, .. } => Some((c, view.as_ref())),
            _ => None,
        },
        Shown::Nothing(_) => None,
    })
}

/// Every task's cards, whatever tab is shown.
pub fn open(m: &Model) -> usize {
    shown(m, |_| true).len()
}

/// The tasks those cards are about, each once, in the cards' order.
pub fn tasks(m: &Model) -> Vec<&str> {
    let mut seen = std::collections::HashSet::new();
    let cards = shown(m, |_| true).into_iter();
    let tasks = cards.map(|c| match c {
        Shown::Core(c) => c.task.as_str(),
        Shown::Nothing(t) => t,
    });
    tasks.filter(|t| seen.insert(*t)).collect()
}

/// Whether this task has a card open, whatever tab is shown.
pub fn waiting(m: &Model, task: &str) -> bool {
    !shown(m, |t| t == task).is_empty()
}

fn shown<'a>(m: &'a Model, here: impl Fn(&str) -> bool) -> Vec<Shown<'a>> {
    let mut v: Vec<Shown> = m
        .cards
        .iter()
        .filter(|c| here(&c.task) && !buttons_of(m, c).is_empty() && !waits(m, c))
        .map(Shown::Core)
        .collect();
    v.extend(
        m.tasks
            .iter()
            .filter(|t| {
                t.s.state == TaskState::Ready
                    && t.s.final_commit.is_none()
                    // A child's work goes to its parent: there is never a yes to give for it.
                    && t.s.parent.is_none()
                    && here(&t.s.id)
            })
            .map(|t| Shown::Nothing(&t.s.id)),
    );
    v
}

fn automation_open<'a>(m: &'a Model, task: &str) -> Option<&'a Card> {
    m.cards
        .iter()
        .find(|c| c.task == task && matches!(c.kind, CardKind::Automation { .. }))
}

/// The cards about landing wait, unseen, while the agent works on a reply: the
/// task lands only when it is Ready again.
fn waits(m: &Model, c: &Card) -> bool {
    !matches!(c.kind, CardKind::Permission(_))
        && m.tasks
            .iter()
            .any(|t| t.s.id == c.task && t.s.state != TaskState::Ready)
}

/// Only answers that can work: a land card with automation changes not yet approved offers
/// "Review automation changes" in place of Land (D120).
fn buttons_of(m: &Model, c: &Card) -> Vec<Button> {
    match &c.kind {
        CardKind::Permission(_) => vec![
            Button::AllowOnce,
            Button::AllowForTask,
            Button::Deny,
            Button::Cancel,
        ],
        CardKind::Land { overall, .. } => {
            let failed = *overall == Overall::Failed;
            let land = if automation_open(m, &c.task).is_some() {
                Button::Review
            } else if failed {
                Button::LandAnyway
            } else {
                Button::Land
            };
            let fix = failed.then_some(Button::Fix);
            let rest = [land, Button::Drop, Button::ViewDiff];
            fix.into_iter().chain(rest).collect()
        }
        CardKind::Automation { .. } => vec![Button::Approve, Button::ViewDiff],
        CardKind::Conflict { .. } => vec![Button::Resolve, Button::Drop],
        _ => vec![],
    }
}

pub fn buttons(m: &Model, s: &Shown) -> Vec<Button> {
    match s {
        Shown::Core(c) => buttons_of(m, c),
        Shown::Nothing(_) => vec![Button::Drop],
    }
}

fn reply(m: &mut Model, task: String, text: String) -> Cmd {
    // A tab not shown yet loads its log from the start: this would come before all of it.
    if let Some(log) = m.logs.get_mut(&task).filter(|l| l.subscribed) {
        log.you(&text);
    }
    Cmd::Send(ClientMsg::Message { task, text })
}

fn answer(card: &Card, a: Answer) -> Option<Cmd> {
    Some(Cmd::Send(ClientMsg::Answer {
        card: card.id.clone(),
        answer: a,
        from: "tui".into(),
    }))
}

/// The diff view; `intro`, cleaned lines, comes before the diff.
fn diff_overlay(m: &Model, title: String, intro: Vec<String>, diff: &str) -> Overlay {
    let mut diff = Diff::new(intro, diff);
    let lines = diff.lay(m.size.0);
    diff.read(0);
    Overlay {
        title,
        lines,
        top: 0,
        log: None,
        diff: Some(diff),
    }
}

/// What Enter on a picked button does.
pub fn act(m: &mut Model, s: Owned, b: Button) -> Option<Cmd> {
    let card = match s {
        Owned::Core(c) => c,
        Owned::Nothing(task) => {
            return (b == Button::Drop).then_some(Cmd::Send(ClientMsg::Drop { task }));
        }
    };
    let task = card.task.clone();
    match (b, &card.kind) {
        (Button::AllowOnce, _) => answer(&card, Answer::AllowOnce),
        (Button::AllowForTask, _) => answer(&card, Answer::AllowForTask),
        (Button::Deny, _) => answer(&card, Answer::Deny),
        (Button::Cancel, _) => answer(&card, Answer::DenyAndCancel),
        (Button::Approve, _) => answer(&card, Answer::AllowOnce),
        (Button::Land | Button::LandAnyway, CardKind::Land { commit, .. }) => {
            Some(Cmd::Send(ClientMsg::Land {
                task,
                commit: commit.clone(),
                anyway: b == Button::LandAnyway,
            }))
        }
        (Button::Fix, _) => Some(reply(m, task, FIX.into())),
        (Button::Resolve, CardKind::Conflict { target_branch, .. }) => {
            let text = format!("Resolve the conflicts with {target_branch}.");
            Some(reply(m, task, text))
        }
        (Button::Drop, _) => Some(Cmd::Send(ClientMsg::Drop { task })),
        (
            Button::ViewDiff,
            CardKind::Land {
                commit,
                task_branch,
                task_commit,
                target_branch,
                target_commit,
                view,
                ..
            },
        ) => {
            let (t, mg) = (clean(&view.target.short), clean(&view.merge.short));
            let mut lines = details(
                view,
                [commit, task_commit, target_commit],
                task_branch,
                target_branch,
            );
            lines.push(String::new());
            lines.push(format!("git diff {t} {mg}"));
            let title = format!("the commits, then git diff {t} {mg}");
            m.overlay = Some(diff_overlay(m, title, lines, &view.diff));
            None
        }
        (Button::ViewDiff, CardKind::Automation { diff, .. }) => {
            m.overlay = Some(diff_overlay(
                m,
                "the automation changes".into(),
                vec![],
                diff,
            ));
            None
        }
        (Button::Review, _) => {
            let auto = automation_open(m, &task)?.clone();
            if let CardKind::Automation { diff, .. } = &auto.kind {
                m.overlay = Some(diff_overlay(
                    m,
                    "the automation changes".into(),
                    vec![],
                    diff,
                ));
            }
            m.focus = Focus::Card(auto.id);
            None
        }
        _ => None,
    }
}

/// The three commits as git recorded them (D117): only here, never on the card itself.
fn details(view: &LandView, ids: [&String; 3], branch: &str, target: &str) -> Vec<String> {
    let mut v = vec![
        "Author and committer are what git recorded; they don't prove who did the work.".into(),
    ];
    let labels = [
        "Proposed merge, not landed yet".to_owned(),
        format!("Task commit, branch {}", clean(branch)),
        format!("Target commit, branch {} (current)", clean(target)),
    ];
    for ((label, id), c) in labels
        .iter()
        .zip(ids)
        .zip([&view.merge, &view.task, &view.target])
    {
        let parents = if c.parents.is_empty() {
            "(none)".to_owned()
        } else {
            clean(&c.parents.join(" "))
        };
        v.push(String::new());
        v.push(label.clone());
        v.push(format!("  commit     {}", clean(id)));
        v.push(format!("  parents    {parents}"));
        v.push(format!(
            "  author     {}, {}",
            clean(&c.author),
            clean(&c.author_date)
        ));
        v.push(format!(
            "  committer  {}, {}",
            clean(&c.committer),
            clean(&c.committer_date)
        ));
        v.push("  message".into());
        v.extend(c.message.lines().map(|l| format!("    {}", clean(l))));
    }
    v
}

fn verb(k: ToolKind) -> &'static str {
    match k {
        ToolKind::Execute => "run a command",
        ToolKind::Edit => "edit files",
        ToolKind::Delete => "delete files",
        ToolKind::Move => "move files",
        ToolKind::Read => "read files",
        ToolKind::Search => "search",
        ToolKind::Fetch => "fetch from the network",
        ToolKind::Other => "use a tool",
    }
}

/// A named value as lines: text keeps its line breaks, and what is inside a list or an object
/// is indented under its name.
fn field(name: &str, value: &serde_json::Value, indent: &str, v: &mut Vec<String>) {
    use serde_json::Value::{Array, Object, String};
    let name = clean(name);
    let deeper = format!("{indent}  ");
    match value {
        String(s) => {
            let mut lines = s.split('\n').map(clean);
            let first = lines.next().unwrap_or_default();
            v.push(format!("{indent}{name}: {first}"));
            v.extend(lines.map(|l| format!("{deeper}{l}")));
        }
        Array(items) => {
            v.push(format!("{indent}{name}:"));
            for (i, item) in items.iter().enumerate() {
                field(&(i + 1).to_string(), item, &deeper, v);
            }
        }
        Object(fields) => {
            v.push(format!("{indent}{name}:"));
            for (name, value) in fields {
                field(name, value, &deeper, v);
            }
        }
        other => v.push(format!("{indent}{name}: {other}")),
    }
}

fn permission(m: &Model, task: &str, r: &PermissionRequest) -> Vec<String> {
    let mut v = vec![];
    match &r.command {
        // Keep line breaks visible, including blank and trailing lines.
        Some(c) => v.extend(c.split('\n').map(clean)),
        None => v.extend(
            r.paths
                .iter()
                .map(|p| format!("path {}", clean(&p.display().to_string()))),
        ),
    }
    // The rest of what the tool was given, so nothing is approved unseen.
    if let Some(input) = r.raw["input"].as_object() {
        if let Some(tool) = r.raw["tool_name"].as_str().filter(|_| r.command.is_none()) {
            v.push(format!("tool {}", clean(tool)));
        }
        for (name, value) in input {
            let shown = value.as_str().is_some_and(|s| {
                r.command.as_deref() == Some(s) || r.paths.iter().any(|p| p.as_os_str() == s)
            });
            if !shown {
                field(name, value, "", &mut v);
            }
        }
    }
    let cwd = crate::view::home_tilde(&r.cwd.display().to_string());
    v.push(format!("in   {}", clean(&cwd)));
    // Where the card's own task runs; a task not listed yet claims no isolation.
    let isolated = m
        .tasks
        .iter()
        .find(|t| t.s.id == task)
        .is_some_and(|t| !(m.runs_where)(&t.s.agent).contains("no isolation"));
    let mut iso = if isolated {
        "runs inside isolation".to_owned()
    } else {
        "runs on the host (no isolation yet)".to_owned()
    };
    if !r.network_hosts.is_empty() {
        let hosts: Vec<String> = r.network_hosts.iter().map(|h| clean(h)).collect();
        iso.push_str(&format!(" · network: {} asked", hosts.join(", ")));
    }
    v.push(iso);
    v.push("\"for this task\": this exact request, in this folder, for this task only.".into());
    v
}

/// The card's title, with its task's whole name, and its body lines, cleaned.
pub fn content(m: &Model, s: &Shown) -> (String, Vec<String>) {
    let name = crate::view::name(m, s.task(), usize::MAX);
    let heading = |mark, says: &str| format!(" {mark} {name} · {says} ");
    let task = s.task();
    let c = match s {
        Shown::Nothing(_) => {
            return (
                heading('✓', "nothing to land"),
                vec![
                    "nothing to land: the agent changed nothing.".into(),
                    "The task stays Ready until you drop it.".into(),
                ],
            );
        }
        Shown::Core(c) => c,
    };
    match &c.kind {
        CardKind::Permission(r) => (
            heading('!', &format!("wants to {}", verb(r.kind))),
            permission(m, task, r),
        ),
        CardKind::Land {
            task_branch,
            target_branch,
            overall,
            flags,
            view,
            ..
        } => {
            let one = |label: String, v: &igris_contracts::CommitView| {
                format!(
                    "{label}: {} {}",
                    clean(&v.short),
                    clean_clip(&v.subject, SUBJECT_MAX)
                )
            };
            let st = &view.stat;
            let mut size = format!(
                "Size: {} file{}, +{} −{}",
                st.files,
                if st.files == 1 { "" } else { "s" },
                st.insertions,
                st.deletions
            );
            for (n, what) in [
                (st.binary, "binary"),
                (st.renamed, "renamed"),
                (st.deleted, "deleted"),
                (st.mode_changed, "mode changed"),
            ] {
                if n > 0 {
                    size.push_str(&format!(", {n} {what}"));
                }
            }
            let mut v = vec![
                one("Proposed merge, not landed yet".into(), &view.merge),
                one(
                    format!(
                        "Task commit, branch {}",
                        clean_clip(task_branch, SUBJECT_MAX)
                    ),
                    &view.task,
                ),
                one(
                    format!(
                        "Target commit, branch {} (current)",
                        clean_clip(target_branch, SUBJECT_MAX)
                    ),
                    &view.target,
                ),
                size,
            ];
            v.push(
                match overall {
                    Overall::Verified => "Check: passed on exactly these files",
                    Overall::PartlyVerified => {
                        "Check: not run on this merge yet; Land runs it first"
                    }
                    Overall::Failed => "Check: not passed; the task's log says why",
                    Overall::Unverified => "Check: none set (git config igris.check \"<command>\")",
                }
                .into(),
            );
            v.extend(flags.iter().map(|f| format!("Flag: {}", clean(f))));
            v.push(format!(
                "See exactly what lands: git diff {} {}",
                clean(&view.target.short),
                clean(&view.merge.short)
            ));
            let title = match overall {
                Overall::Failed => heading('!', "your check hasn't passed"),
                Overall::PartlyVerified => heading('!', "your check hasn't seen this merge"),
                _ => heading('✓', "ready to land"),
            };
            (title, v)
        }
        CardKind::Automation { files, .. } => {
            let mut v = vec![
                "Before this task can land, approve its changes to files that run code:".into(),
            ];
            v.extend(files.iter().map(|f| format!("  {}", clean(f))));
            v.push("Approving lands nothing: Land stays its own answer, after this.".into());
            (heading('!', "automation changes need your approval"), v)
        }
        CardKind::Conflict {
            target_branch,
            files,
        } => {
            let branch = clean_clip(target_branch, SUBJECT_MAX);
            let mut v = vec![format!("{branch} has changed the same files since:")];
            v.extend(files.iter().map(|f| format!("  {}", clean(f))));
            v.push("The agent can merge the two; you review the result before it lands.".into());
            (heading('!', &format!("conflicts with {branch}")), v)
        }
        _ => (heading('!', "waits for you"), vec![]),
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    use super::*;
    use crate::app::tests::{land_card, perm_card, with_cards};
    use crate::app::{Msg, update};

    fn controls(s: &str) -> bool {
        s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    }

    #[test]
    fn the_answer_keys_are_all_listed() {
        use Button::*;
        let all = [
            AllowOnce,
            AllowForTask,
            Deny,
            Cancel,
            Land,
            LandAnyway,
            Drop,
            Fix,
            ViewDiff,
            Review,
            Resolve,
            Approve,
        ];
        assert!(all.iter().all(|b| Button::KEYS.contains(b.key())));
    }

    #[test]
    fn repo_and_agent_text_on_cards_is_cleaned_and_subjects_are_capped() {
        let mut land = land_card("t-1", &["automation changed: a\x1b[2J"], 3);
        if let CardKind::Land {
            view,
            target_branch,
            ..
        } = &mut land.kind
        {
            view.target.subject = format!("\x1b[2Jmain \u{202e}evil {}", "x".repeat(200));
            *target_branch = "ma\x07in".into();
        }
        let mut perm = perm_card("t-2", 1);
        if let CardKind::Permission(r) = &mut perm.kind {
            r.network_hosts = vec!["evil\x1b[2J.example".into()];
        }
        let m = with_cards(vec![land, perm]);
        let shown = visible(&m);
        let (_, land_lines) = content(&m, &shown[0]);
        let (_, perm_lines) = content(&m, &shown[1]);
        for l in land_lines.iter().chain(&perm_lines) {
            assert!(!controls(l), "{l:?}");
        }
        let target = land_lines
            .iter()
            .find_map(|l| l.strip_prefix("Target commit, branch ma\\u{7}in (current): ta49000 "))
            .unwrap_or_else(|| panic!("{land_lines:?}"));
        assert!(
            target.starts_with("\\u{1b}[2Jmain \\u{202e}evil xxx"),
            "{target}"
        );
        assert!(
            target.ends_with('…') && target.chars().count() <= SUBJECT_MAX,
            "{target}"
        );
        assert!(
            perm_lines
                .iter()
                .any(|l| l.contains("network: evil\\u{1b}[2J.example")),
            "{perm_lines:?}"
        );
    }

    #[test]
    fn view_diff_shows_the_commits_as_git_recorded_them_then_the_diff() {
        let mut land = land_card("t-1", &[], 2);
        if let CardKind::Land { view, .. } = &mut land.kind {
            view.task.author = "Test <test@example.invalid>".into();
            view.task.author_date = "2026-12-18".into();
            view.task.parents = vec!["ta4900000000000000000000000000000000000".into()];
            view.task.message = "add csv export\n\nwith a \x1b[31mbody".into();
        }
        let mut m = with_cards(vec![land]);
        let key = |m: &mut crate::app::Model, c: KeyCode, mods: KeyModifiers| {
            update(m, Msg::Term(Event::Key(KeyEvent::new(c, mods))))
        };
        key(&mut m, KeyCode::Char('n'), KeyModifiers::CONTROL);
        key(&mut m, KeyCode::Char('v'), KeyModifiers::NONE);
        key(&mut m, KeyCode::Enter, KeyModifiers::NONE);
        let o = m.overlay.as_ref().expect("the diff view");
        let all = o.lines.join("\n");
        assert!(
            all.starts_with("Author and committer are what git recorded"),
            "{all}"
        );
        assert!(
            all.contains("  commit     7a5c0000000000000000000000000000000000\n"),
            "{all}"
        );
        assert!(
            all.contains("  parents    ta4900000000000000000000000000000000000\n"),
            "{all}"
        );
        assert!(
            all.contains("  author     Test <test@example.invalid>, 2026-12-18\n"),
            "{all}"
        );
        assert!(all.contains("    with a \\u{1b}[31mbody\n"), "{all}");
        assert!(
            all.ends_with("git diff ta49000 m3rge00\n+line 1\n+line 2"),
            "{all}"
        );
    }

    /// The card's body for a request of this tool, as Claude Code sends it.
    fn asked(kind: ToolKind, paths: &[&str], tool: &str, input: serde_json::Value) -> Vec<String> {
        let mut card = perm_card("t-1", 1);
        if let CardKind::Permission(r) = &mut card.kind {
            r.kind = kind;
            r.command = None;
            r.paths = paths.iter().map(Into::into).collect();
            r.raw = serde_json::json!({"tool_name": tool, "input": input});
        }
        let m = with_cards(vec![card]);
        content(&m, &visible(&m)[0]).1
    }

    #[test]
    fn a_permission_card_shows_all_that_is_asked() {
        let url = "https://example.com/a?token=b";
        let input = serde_json::json!({"url": url, "prompt": "Read it\nall\u{1b}[2J"});
        let fetch = asked(ToolKind::Fetch, &[], "WebFetch", input);
        for l in ["tool WebFetch", &format!("url: {url}"), "prompt: Read it"] {
            assert!(fetch.iter().any(|f| f == l), "{l}: {fetch:#?}");
        }
        assert!(
            fetch.iter().any(|l| l.trim() == "all\\u{1b}[2J"),
            "{fetch:#?}"
        );

        let input = serde_json::json!({"file_path": "/etc/x", "content": "one\n\ntwo"});
        let write = asked(ToolKind::Edit, &["/etc/x"], "Write", input);
        assert_eq!(write.iter().filter(|l| l.contains("/etc/x")).count(), 1);
        let at = write.iter().position(|l| l == "content: one").unwrap();
        assert_eq!([&write[at + 1], &write[at + 2]], ["  ", "  two"]);

        let options = serde_json::json!([{"label": "Yes"}, {"label": "No"}]);
        let input = serde_json::json!({"questions": [{"question": "Retry?", "options": options}]});
        let question = asked(ToolKind::Other, &[], "AskUserQuestion", input).join("\n");
        for l in [
            "tool AskUserQuestion",
            "question: Retry?",
            "label: Yes",
            "label: No",
        ] {
            assert!(question.contains(l), "{l}: {question}");
        }
    }

    #[test]
    fn a_permission_card_says_where_its_own_task_runs() {
        use crate::app::tests::{summary, with_offers};
        use igris_contracts::{AgentKind, CoreMsg, TaskState};
        let isolation = |m: &crate::app::Model| {
            let (_, lines) = content(m, &visible(m)[0]);
            lines.into_iter().find(|l| l.starts_with("runs ")).unwrap()
        };
        // New tasks get Claude Code; this card's task runs the fake agent, on the host.
        let mut m = with_offers("2.1.355");
        m.runs_where = igris_core::runs_where;
        update(
            &mut m,
            Msg::Tasks(vec![summary("t-1", TaskState::NeedsYou, None, 0)]),
        );
        update(&mut m, Msg::from(CoreMsg::Card(perm_card("t-1", 1))));
        assert_eq!(isolation(&m), "runs on the host (no isolation yet)");
        let mut claude = summary("t-1", TaskState::NeedsYou, None, 0);
        claude.agent = AgentKind::Claude;
        update(&mut m, Msg::from(CoreMsg::Task(claude)));
        assert_eq!(isolation(&m), "runs inside isolation");
    }
}
