//! Cards (T§7): above the input, newest last. A card answers only with focus, a picked button
//! and Enter (D08); nothing is preselected, and a letter only picks. Every agent or repo
//! string is cleaned before it is drawn.

use igris_contracts::{Answer, Card, CardKind, ClientMsg, PermissionRequest, TaskState, ToolKind};
use igris_core::text::{clean, clean_clip};

use crate::app::{Cmd, Focus, Model, Overlay};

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    AllowOnce,
    AllowForTask,
    Deny,
    Cancel,
    Land,
    Drop,
    ViewDiff,
    Review,
    Approve,
}

impl Button {
    pub fn label(self) -> &'static str {
        match self {
            Button::AllowOnce => "Allow once",
            Button::AllowForTask => "Allow this command for this task",
            Button::Deny => "Deny",
            Button::Cancel => "Cancel task",
            Button::Land => "Land",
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
            Button::Land => 'l',
            Button::ViewDiff => 'v',
            Button::Review => 'r',
            Button::Approve => 'a',
        }
    }
}

/// The cards of the tab shown: every task's on Home, one task's in its tab. Oldest first.
pub fn visible(m: &Model) -> Vec<Shown<'_>> {
    let here = |task: &str| m.active.as_deref().is_none_or(|a| a == task);
    let mut v: Vec<Shown> = m
        .cards
        .iter()
        .filter(|c| here(&c.task) && !buttons_of(m, c).is_empty())
        .map(Shown::Core)
        .collect();
    v.extend(
        m.tasks
            .iter()
            .filter(|t| {
                t.s.state == TaskState::Ready && t.s.final_commit.is_none() && here(&t.s.id)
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
        CardKind::Land { .. } if automation_open(m, &c.task).is_some() => {
            vec![Button::Review, Button::Drop, Button::ViewDiff]
        }
        CardKind::Land { .. } => vec![Button::Land, Button::Drop, Button::ViewDiff],
        CardKind::Automation { .. } => vec![Button::Approve, Button::ViewDiff],
        _ => vec![],
    }
}

pub fn buttons(m: &Model, s: &Shown) -> Vec<Button> {
    match s {
        Shown::Core(c) => buttons_of(m, c),
        Shown::Nothing(_) => vec![Button::Drop],
    }
}

fn answer(card: &Card, a: Answer) -> Option<Cmd> {
    Some(Cmd::Send(ClientMsg::Answer {
        card: card.id.clone(),
        answer: a,
        from: "tui".into(),
    }))
}

fn diff_overlay(title: String, diff: &str) -> Overlay {
    Overlay {
        title,
        lines: diff.lines().map(clean).collect(),
        top: 0,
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
        (Button::Land, CardKind::Land { commit, .. }) => Some(Cmd::Send(ClientMsg::Land {
            task,
            commit: commit.clone(),
            anyway: false,
        })),
        (Button::Drop, _) => Some(Cmd::Send(ClientMsg::Drop { task })),
        (Button::ViewDiff, CardKind::Land { view, .. }) => {
            let (t, mg) = (clean(&view.target.short), clean(&view.merge.short));
            m.overlay = Some(diff_overlay(format!("git diff {t} {mg}"), &view.diff));
            None
        }
        (Button::ViewDiff, CardKind::Automation { diff, .. }) => {
            m.overlay = Some(diff_overlay("the automation changes".into(), diff));
            None
        }
        (Button::Review, _) => {
            let auto = automation_open(m, &task)?.clone();
            if let CardKind::Automation { diff, .. } = &auto.kind {
                m.overlay = Some(diff_overlay("the automation changes".into(), diff));
            }
            m.focus = Focus::Card(auto.id);
            None
        }
        _ => None,
    }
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

fn permission(m: &Model, r: &PermissionRequest) -> Vec<String> {
    let mut v = vec![];
    match &r.command {
        Some(c) => v.push(clean(c)),
        None => v.extend(
            r.paths
                .iter()
                .map(|p| format!("path {}", clean(&p.display().to_string()))),
        ),
    }
    v.push(format!("in   {}", clean(&r.cwd.display().to_string())));
    let place = (m.runs_where)(&crate::app::agent());
    let mut iso = if place.contains("no isolation") {
        "runs on the host (no isolation yet)".to_owned()
    } else {
        "runs inside isolation".to_owned()
    };
    if !r.network_hosts.is_empty() {
        let hosts: Vec<String> = r.network_hosts.iter().map(|h| clean(h)).collect();
        iso.push_str(&format!(" · network: {} asked", hosts.join(", ")));
    }
    v.push(iso);
    v.push("\"for this task\": this exact request, in this folder, for this task only.".into());
    v
}

/// The card's title and body lines, cleaned.
pub fn content(m: &Model, s: &Shown) -> (String, Vec<String>) {
    let task = s.task();
    let c = match s {
        Shown::Nothing(_) => {
            return (
                format!(" ✓ {task} · nothing to land "),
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
            format!(" ! {task} · wants to {} ", verb(r.kind)),
            permission(m, r),
        ),
        CardKind::Land {
            task_branch,
            target_branch,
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
            v.extend(flags.iter().map(|f| format!("Flag: {}", clean(f))));
            v.push(format!(
                "See exactly what lands: git diff {} {}",
                clean(&view.target.short),
                clean(&view.merge.short)
            ));
            (format!(" ✓ {task} · ready to land "), v)
        }
        CardKind::Automation { files, .. } => {
            let mut v = vec![
                "Before this task can land, approve its changes to files that run code:".into(),
            ];
            v.extend(files.iter().map(|f| format!("  {}", clean(f))));
            v.push("Approving lands nothing: Land stays its own answer, after this.".into());
            (
                format!(" ! {task} · automation changes need your approval "),
                v,
            )
        }
        _ => (format!(" {task} "), vec![]),
    }
}
