//! The land card and `Land`. The card is bound to both sides of the merge: the task branch
//! and its commit, the target branch and its commit, and the merge commit IGris built from
//! them. `Land` fast-forwards the target to exactly that merge; a move on either side makes
//! the card stale and replaces it.

use std::path::Path;
use std::sync::Arc;

use igris_contracts::{
    Answer, Card, CardKind, CoreMsg, DIFF_MAX, LandView, Overall, Problem, TaskEvent, TaskState,
    Worktree,
};
use igris_store::TaskRecord;
use igris_workspace as ws;
use tokio::sync::watch;

use crate::engine::{Reply, Shared, blocking, not_found, problem, store_err};
use crate::util::now;

type Refusal = (String, Problem);

fn refusal(code: &str, what: impl Into<String>, why: impl Into<String>, fix: &str) -> Refusal {
    (code.into(), problem(what, why, fix))
}

fn git_refusal(e: impl std::fmt::Display) -> Refusal {
    refusal(
        "git",
        "IGris couldn't read the repo to prepare the land.",
        e.to_string(),
        "Check that the repo and the task's branch are still there.",
    )
}

/// Files that run code or configure what does (D110). Compared case-blind, because on a
/// case-insensitive disk `.GitHub/Workflows` is the same folder.
fn automation(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let (dir, name) = p.rsplit_once('/').unwrap_or(("", &p));
    let lefthook = || {
        let n = name.strip_prefix('.').unwrap_or(name);
        n.rsplit_once('.').is_some_and(|(stem, ext)| {
            matches!(stem, "lefthook" | "lefthook-local")
                && matches!(ext, "yml" | "yaml" | "toml" | "json" | "jsonc")
        })
    };
    [
        ".github/workflows/",
        ".circleci/",
        ".husky/",
        ".devcontainer/",
        ".claude/",
        ".codex/",
    ]
    .iter()
    .any(|d| p.starts_with(d))
        || matches!(
            p.as_str(),
            ".gitlab-ci.yml"
                | ".pre-commit-config.yaml"
                | ".devcontainer.json"
                | ".vscode/tasks.json"
                | ".mcp.json"
        )
        || matches!(
            name,
            "action.yml" | "action.yaml" | "package.json" | "binding.gyp"
        )
        || (matches!(dir, "" | ".config") && lefthook())
}

/// The flagged changes, decided only by IGris's own rule (D110), never by the agent or the
/// project's config: (path, flag text).
fn flagged(changes: &[ws::Change]) -> Vec<(String, String)> {
    changes
        .iter()
        .filter_map(|c| {
            if automation(&c.path) {
                Some((c.path.clone(), format!("automation changed: {}", c.path)))
            } else if c.mode_changed {
                // A file that became a link is a mode change too, not an executable bit.
                Some((c.path.clone(), format!("mode changed: {}", c.path)))
            } else {
                None
            }
        })
        .collect()
}

fn flags(changes: &[ws::Change]) -> Vec<String> {
    flagged(changes).into_iter().map(|(_, f)| f).collect()
}

/// Cuts a diff to what a card carries, saying where to see it whole.
fn cut(mut diff: String, whole: &str) -> String {
    if diff.len() > DIFF_MAX {
        let mut at = DIFF_MAX;
        while !diff.is_char_boundary(at) {
            at -= 1;
        }
        diff.truncate(at);
        diff.push_str(&format!(
            "\n… cut at {} KiB; see all of it: {whole}",
            DIFF_MAX / 1024
        ));
    }
    diff
}

/// The target branch, merged into a task's worktree for the agent to resolve.
pub(crate) struct Merge {
    /// The target's commit that is merged in.
    pub(crate) theirs: String,
    /// What the agent's own git starts from.
    pub(crate) start: String,
    /// For the task's log.
    pub(crate) note: String,
    /// For the agent.
    pub(crate) told: String,
}

/// Merges the target into a task's worktree when the two conflict, or takes up such a merge an
/// earlier reply didn't finish. Blocking (git).
pub(crate) fn merge_target(repo: &Path, wt: &Worktree) -> ws::Result<Option<Merge>> {
    let current = ws::current_branch(repo)?;
    if !ws::is_merging(&wt.path)? {
        let Some((_, target)) = &current else {
            return Ok(None);
        };
        if !ws::is_ancestor(repo, &wt.base, target)?
            || ws::conflicts(repo, target, &ws::tip(repo, &wt.branch)?)?.is_empty()
        {
            return Ok(None);
        }
    }
    let target = current.as_ref().map_or("MERGE_HEAD", |(_, commit)| commit);
    let merge = ws::merge_into(wt, target)?;
    // An unfinished merge can be of a branch the user has left since.
    let branch = match current {
        Some((branch, target)) if ws::is_ancestor(repo, &merge.theirs, &target)? => branch,
        _ => "the branch it was to land on".into(),
    };
    let files: Vec<String> = merge.files.iter().map(|f| crate::text::clean(f)).collect();
    let files = files.join("\n");
    Ok(Some(Merge {
        note: format!("IGris merged {branch} into the task's worktree. In conflict:\n{files}"),
        told: format!(
            "Your change conflicts with {branch}, which has moved on. IGris has merged {branch} \
             into your worktree; these files are still in conflict:\n{files}\n\nIn each, your \
             work is above the ======= line and theirs is below it. Resolve every conflict so \
             that both changes keep working, and leave no conflict markers. The other changes \
             of the merge are already in place. Edit the files only: IGris commits the merge."
        ),
        theirs: merge.theirs,
        start: merge.start,
    }))
}

/// The land card's binding, from the repo as it is now. `passed` is the tree the user's check
/// has just passed on, if it has. Blocking (git).
fn binding(t: &TaskRecord, passed: Option<&str>) -> Result<CardKind, Refusal> {
    let (Some(base), Some(task_branch), Some(_)) = (&t.base_commit, &t.branch, &t.final_commit)
    else {
        return Err(refusal(
            "nothing_to_land",
            format!("Task {} has no commit to land.", t.id),
            "The agent changed nothing.",
            "Drop the task.",
        ));
    };
    let repo = t.repo.as_path();
    let task_commit = ws::tip(repo, task_branch).map_err(git_refusal)?;
    let Some((target_branch, target_commit)) = ws::current_branch(repo).map_err(git_refusal)?
    else {
        return Err(refusal(
            "detached",
            "Your checkout isn't on a branch.",
            "IGris lands only onto the branch you have checked out, and HEAD is detached.",
            "Check out the branch to land onto, then land again.",
        ));
    };
    if !ws::is_ancestor(repo, base, &target_commit).map_err(git_refusal)? {
        return Err(refusal(
            "off_base",
            format!(
                "{target_branch} doesn't contain the commit task {} started from.",
                t.id
            ),
            "The checkout is on a branch that didn't grow from the task's base.",
            "Check out the branch the task started from, then land again.",
        ));
    }
    let subject = t.text.lines().next().unwrap_or("").trim();
    let message = format!("Merge {task_branch} into {target_branch}\n\n{subject}");
    let Some(commit) =
        ws::merge_commit(repo, &target_commit, &task_commit, &message).map_err(git_refusal)?
    else {
        return Err(refusal(
            CONFLICT,
            format!("Task {} conflicts with {target_branch}.", t.id),
            "Both changed the same things, so git can't merge them by itself.",
            "Reply to the task to have its agent resolve it, or drop the task.",
        ));
    };
    // What lands, not what the task's branch holds: the merge can carry a change to another path.
    let changes = ws::changes(repo, &target_commit, &commit).map_err(git_refusal)?;
    let view = Box::new(LandView {
        merge: ws::commit_view(repo, &commit).map_err(git_refusal)?,
        task: ws::commit_view(repo, &task_commit).map_err(git_refusal)?,
        target: ws::commit_view(repo, &target_commit).map_err(git_refusal)?,
        stat: ws::diff_stat(repo, &target_commit, &commit).map_err(git_refusal)?,
        diff: cut(
            ws::diff(repo, &target_commit, &commit, &[]).map_err(git_refusal)?,
            &format!("git diff {target_commit} {commit}"),
        ),
    });
    // What lands is the merge, so a pass counts only for exactly its files.
    let overall = match t.overall {
        None => Overall::Unverified,
        Some(Overall::Verified)
            if passed != Some(&ws::tree(repo, &commit).map_err(git_refusal)?) =>
        {
            Overall::PartlyVerified
        }
        Some(o) => o,
    };
    Ok(CardKind::Land {
        commit,
        task_branch: task_branch.clone(),
        task_commit,
        target_branch,
        target_commit,
        overall,
        flags: flags(&changes),
        view,
    })
}

async fn binding_now(t: TaskRecord, passed: Option<String>) -> Result<CardKind, Refusal> {
    tokio::task::spawn_blocking(move || binding(&t, passed.as_deref()))
        .await
        .map_err(git_refusal)?
}

/// The automation card the land card `land` with flags needs, bound to its task commit and files.
fn automation_card(repo: &Path, land: &CardKind) -> Result<Option<CardKind>, Refusal> {
    let CardKind::Land {
        commit,
        task_commit,
        target_commit: target,
        ..
    } = land
    else {
        return Ok(None);
    };
    let changes = ws::changes(repo, target, commit).map_err(git_refusal)?;
    let files: Vec<String> = flagged(&changes).into_iter().map(|(p, _)| p).collect();
    if files.is_empty() {
        return Ok(None);
    }
    let diff = ws::diff(repo, target, commit, &files).map_err(git_refusal)?;
    Ok(Some(CardKind::Automation {
        task_commit: task_commit.clone(),
        base_commit: target.clone(),
        diff: cut(diff, &format!("git diff {target} {commit} -- <the files>")),
        files,
    }))
}

/// Whether the user approved exactly what the automation card `auto` shows: the task commit, the
/// files and their changes (D112); a diff too long to show names both commits where it is cut. An approval of anything else doesn't count; that the target
/// moved elsewhere doesn't matter.
fn approved(sh: &Shared, task: &str, auto: &CardKind) -> Result<bool, Refusal> {
    let shows = |card: &CardKind| match card {
        CardKind::Automation {
            task_commit,
            files,
            diff,
            ..
        } => Some((task_commit.clone(), files.clone(), diff.clone())),
        _ => None,
    };
    let wanted = shows(auto);
    let answered = sh.store().answered_cards(task).map_err(store_err)?;
    Ok(answered.into_iter().any(|(c, answer, by)| {
        wanted.is_some() && shows(&c.kind) == wanted && answer == Answer::AllowOnce && by == "user"
    }))
}

/// Says which files keep the task from landing, on a card of its own.
async fn open_conflict_card(sh: &Arc<Shared>, t: TaskRecord, why: &Problem) -> Result<(), Refusal> {
    let task = t.id.clone();
    let kind = blocking(move || {
        let (branch, target) = ws::current_branch(&t.repo)?.unwrap_or_default();
        let tip = ws::tip(&t.repo, &t.branch.unwrap_or_default())?;
        Ok::<_, ws::WorkspaceError>(CardKind::Conflict {
            files: ws::conflicts(&t.repo, &target, &tip)?,
            target_branch: branch,
        })
    })
    .await
    .map_err(git_refusal)?;
    let note = format!("{} {} {}", why.what, why.why, why.fix);
    let seq = sh.emit(&task, TaskEvent::Note(note)).map_err(store_err)?;
    let id = format!("{task}:{seq}");
    sh.open_card(Card { id, task, kind }).map_err(store_err)
}

/// Opens a land card bound to the repo as it is now, and, when it has flags not yet
/// approved for this exact commit, the automation card before it.
pub(crate) async fn open_card(
    sh: &Arc<Shared>,
    task: &str,
    passed: Option<String>,
) -> Result<Card, Refusal> {
    let t = sh.store().task(task).map_err(|_| not_found(task))?;
    let kind = match binding_now(t.clone(), passed).await {
        Err(why) if why.0 == CONFLICT => {
            open_conflict_card(sh, t, &why.1).await?;
            return Err(why);
        }
        kind => kind?,
    };
    if let CardKind::Land { flags, .. } = &kind
        && !flags.is_empty()
    {
        let land = kind.clone();
        let auto = tokio::task::spawn_blocking(move || automation_card(&t.repo, &land))
            .await
            .map_err(git_refusal)??;
        if let Some(auto) = auto
            && !approved(sh, task, &auto)?
        {
            let seq = sh
                .emit(
                    task,
                    TaskEvent::Note(format!(
                        "Automation changes need your approval before this task can land: {}.",
                        flags.join("; ")
                    )),
                )
                .map_err(store_err)?;
            sh.open_card(Card {
                id: format!("{task}:{seq}"),
                task: task.to_owned(),
                kind: auto,
            })
            .map_err(store_err)?;
        }
    }
    open_land_card(sh, task, kind)
}

/// Runs the user's check on the merge that would land now, and returns the files it ran on.
/// While the task can't be merged, its own commit is checked: that still says something.
pub(crate) async fn check(
    sh: &Arc<Shared>,
    task: &str,
    check: ws::UserCheck,
    stop: watch::Receiver<bool>,
) -> Result<Option<String>, String> {
    let t = sh.store().task(task).map_err(|e| e.to_string())?;
    let commit = match binding_now(t.clone(), None).await {
        Ok(CardKind::Land { commit, .. }) => commit,
        _ => {
            let (repo, branch) = (t.repo.clone(), t.branch.ok_or("the task has no branch")?);
            blocking(move || ws::tip(&repo, &branch)).await?
        }
    };
    // The task is recorded as not passed, so it still gets a card whatever goes wrong here.
    if let Err(why) = crate::checks::verify(sh, task, &t.repo, &commit, check, stop).await {
        sh.emit(
            task,
            TaskEvent::Note(format!("Your check couldn't run: {why}.")),
        )?;
    }
    blocking(move || ws::tree(&t.repo, &commit)).await.map(Some)
}

/// At core start: a Ready task whose land card is missing gets one. The last core may have
/// died while replacing it or before it recorded the commit, or the repo wasn't landable then.
pub(crate) async fn reopen_cards(sh: Arc<Shared>) {
    let Ok(tasks) = sh.store().tasks() else {
        return;
    };
    for id in tasks.into_iter().map(|t| t.id) {
        // Read under the guard: a Ready task stays Ready while it is held.
        let _guard = sh.landing.lock().await;
        let task = sh.store().task(&id);
        let Ok(t) = task else { continue };
        // A child never lands itself; one whose parent ended while no core ran ends now.
        if let Some(parent) = &t.parent {
            crate::child::settle(&sh, parent).await;
            continue;
        }
        if t.state == TaskState::Ready
            && lacks_card(&sh, &id).await
            && close_card(&sh, &id, "igris", "replaced at core start").is_ok()
        {
            // A repo that still can't take it isn't news: the task's log already says why.
            let _ = open_card(&sh, &id, None).await;
        }
    }
}

/// Whether the task's branch has a commit and no land card for it. One the last core didn't
/// record is recorded first. The caller holds `landing`, or the task is its own run's.
pub(crate) async fn lacks_card(sh: &Arc<Shared>, id: &str) -> bool {
    let Ok(t) = sh.store().task(id) else {
        return false;
    };
    if !matches!(land_card(sh, id), Ok(None)) {
        return false;
    }
    if t.final_commit.is_none() {
        let (Some(base), Some(branch)) = (t.base_commit, t.branch) else {
            return false;
        };
        let repo = t.repo.clone();
        let tip = tokio::task::spawn_blocking(move || ws::tip(&repo, &branch)).await;
        let Ok(Ok(tip)) = tip else { return false };
        if tip == base {
            return false;
        }
        // No check ran on it: with one set, that is not a pass.
        let check = tokio::task::spawn_blocking(move || ws::user_check(&t.repo)).await;
        let overall = (!matches!(check, Ok(Ok(None)))).then_some(Overall::Failed);
        let recorded = sh.store().set_final_commit(id, &tip, overall, &now());
        if let Err(e) = recorded {
            eprintln!("IGris could not record the commit of task {id}: {e}");
            return false;
        }
        // Clients already connected must learn there is something to land.
        if let Ok(s) = sh.summary(id) {
            let _ = sh.tx.send(CoreMsg::Task(s));
        }
    }
    true
}

fn open_land_card(sh: &Arc<Shared>, task: &str, kind: CardKind) -> Result<Card, Refusal> {
    let CardKind::Land {
        task_branch,
        target_branch,
        view,
        ..
    } = &kind
    else {
        unreachable!("binding builds a land card")
    };
    let (merge, target) = (&view.merge.short, &view.target.short);
    let note = format!(
        "Ready to land {task_branch} into {target_branch} as proposed merge {merge}. \
         See exactly what lands: git diff {target} {merge}"
    );
    let seq = sh.emit(task, TaskEvent::Note(note)).map_err(store_err)?;
    let card = Card {
        id: format!("{task}:{seq}"),
        task: task.to_owned(),
        kind,
    };
    sh.open_card(card.clone()).map_err(store_err)?;
    Ok(card)
}

/// The task's open land card, if any.
fn land_card(sh: &Shared, task: &str) -> Result<Option<Card>, Refusal> {
    Ok(sh
        .store()
        .open_cards(task)
        .map_err(store_err)?
        .into_iter()
        .find(|c| matches!(c.kind, CardKind::Land { .. })))
}

/// Closes the task's open cards about landing, recording who and why: replaced by
/// IGris, or dropped by the user. A closed automation card approves nothing.
pub(crate) fn close_card(sh: &Shared, task: &str, by: &str, why: &str) -> Result<(), Refusal> {
    let open = sh.store().open_cards(task).map_err(store_err)?;
    for card in open
        .into_iter()
        .filter(|c| !matches!(c.kind, CardKind::Permission(_)))
    {
        sh.store()
            .answer_card(&card.id, Answer::Deny, by, why, &now())
            .map_err(store_err)?;
        let _ = sh.tx.send(CoreMsg::CardClosed { card: card.id });
    }
    Ok(())
}

/// The answer to an automation card: only approval, and only by the user (D112). Approving
/// lands nothing.
pub(crate) fn approve(sh: &Shared, card: &Card, answer: Answer, from: &str) -> Reply {
    let CardKind::Automation {
        task_commit, files, ..
    } = &card.kind
    else {
        unreachable!("called for automation cards")
    };
    if answer != Answer::AllowOnce {
        return Err(refusal(
            "bad_answer",
            "An automation card takes only approval.",
            "To refuse the changes, drop the task; to wait, leave the card open.",
            "Approve the automation changes, or drop the task.",
        ));
    }
    if !sh
        .store()
        .answer_card(&card.id, answer, "user", from, &now())
        .map_err(store_err)?
    {
        return Err(refusal(
            "answered",
            "That card was already answered.",
            "Each card takes one answer.",
            "Nothing to do.",
        ));
    }
    let _ = sh.tx.send(CoreMsg::CardClosed {
        card: card.id.clone(),
    });
    let short: String = task_commit.chars().take(12).collect();
    sh.emit(
        &card.task,
        TaskEvent::Note(format!(
            "Automation changes approved for task commit {short}: {}. Landing is still its own answer.",
            files.join(", ")
        )),
    )
    .map_err(store_err)?;
    Ok(vec![])
}

/// The refusal of a task whose changes git can't merge with the target's.
pub(crate) const CONFLICT: &str = "conflict";

const MOVED: &str =
    "The task's branch, the target branch or its commit changed since the card was shown.";

fn stale(why: impl Into<String>) -> Refusal {
    refusal(
        "stale",
        "That land card is out of date.",
        why,
        "Review the new land card, then land its commit.",
    )
}

pub(crate) async fn land(sh: &Arc<Shared>, task: &str, commit: &str, anyway: bool) -> Reply {
    // One land at a time: the checks below and the fast-forward must not interleave.
    let _guard = sh.landing.lock().await;
    crate::engine::not_a_child(sh, task)?;
    let t = sh.store().task(task).map_err(|_| not_found(task))?;
    match t.state {
        TaskState::Ready => {}
        TaskState::Landed => {
            return Err(refusal(
                "landed",
                format!("Task {task} has already landed."),
                "A task lands once.",
                "Nothing to do.",
            ));
        }
        s => {
            return Err(refusal(
                "not_ready",
                format!("Task {task} isn't ready to land."),
                format!("It is {s:?}; only a Ready task lands."),
                "Wait until it is Ready.",
            ));
        }
    }
    let Some(card) = land_card(sh, task)? else {
        // None yet (the repo wasn't landable at Ready): try again now.
        close_card(sh, task, "igris", "replaced: asked to land again")?;
        open_card(sh, task, None).await?;
        return Err(stale("The task had no land card; a new one is open."));
    };
    let CardKind::Land {
        commit: card_commit,
        task_commit,
        target_branch,
        target_commit,
        flags,
        overall,
        ..
    } = &card.kind
    else {
        unreachable!("land_card returns land cards")
    };
    if commit != card_commit {
        return Err(stale("The commit named isn't the one on the land card."));
    }
    let now_kind = match binding_now(t.clone(), None).await {
        Err(why) if why.0 == CONFLICT => {
            close_card(sh, task, "igris", "replaced: it conflicts now")?;
            return Err(open_card(sh, task, None).await.err().unwrap_or(why));
        }
        kind => kind?,
    };
    let moved = matches!(&now_kind, CardKind::Land {
        task_commit: tc,
        target_branch: tb,
        target_commit: tt,
        ..
    } if (tc, tb, tt) != (task_commit, target_branch, target_commit));
    if moved || (*overall == Overall::PartlyVerified && !anyway) {
        let repo = t.repo.clone();
        let check = blocking(move || ws::user_check(&repo))
            .await
            .map_err(git_refusal)?;
        close_card(sh, task, "igris", "replaced: a side of the merge moved")?;
        let Some(check) = check else {
            // No check is set any more, so there is no result to hold the task to.
            sh.store()
                .set_overall(task, None, &now())
                .map_err(store_err)?;
            open_card(sh, task, None).await?;
            return Err(stale(MOVED));
        };
        crate::engine::recheck(sh, &t, check).map_err(store_err)?;
        return Err(stale(format!(
            "{MOVED} IGris is running your check on what would land now."
        )));
    }
    if !flags.is_empty() {
        let (repo, land) = (t.repo.clone(), card.kind.clone());
        let auto = tokio::task::spawn_blocking(move || automation_card(&repo, &land))
            .await
            .map_err(git_refusal)??;
        let approved = match &auto {
            Some(auto) => approved(sh, task, auto)?,
            None => false,
        };
        if !approved {
            return Err(refusal(
                "automation",
                format!(
                    "Task {task} changes files that run code: {}.",
                    flags.join("; ")
                ),
                "Automation changes need their own approval, for exactly what lands, before they land.",
                "Review the automation changes on the task's card and approve them, or drop the task.",
            ));
        }
    }
    let unchecked = matches!(overall, Overall::Failed | Overall::PartlyVerified);
    if unchecked && !anyway {
        return Err(refusal(
            "check_not_passed",
            format!("Your check hasn't passed on what task {task} would land."),
            "It failed or didn't finish, or a branch has moved since it ran; the card says which.",
            "Reply to the task to have it fixed, drop it, or choose Land anyway.",
        ));
    }
    let (repo, merge) = (t.repo.clone(), commit.to_owned());
    let head = blocking(move || ws::fast_forward(&repo, &merge))
        .await
        .map_err(|why| {
            refusal(
                "merge_refused",
                format!("git refused to land task {task}."),
                why,
                "Commit or move your local changes to the files it touches, then land again.",
            )
        })?;
    sh.store()
        .answer_card(&card.id, Answer::AllowOnce, "user", "land", &now())
        .map_err(store_err)?;
    let _ = sh.tx.send(CoreMsg::CardClosed {
        card: card.id.clone(),
    });
    let anyway = if unchecked {
        " You chose to land it although your check hasn't passed."
    } else if anyway {
        " Land anyway was asked; nothing blocked the land."
    } else {
        ""
    };
    sh.emit(
        task,
        TaskEvent::Note(format!("Landed: {target_branch} is now at {head}.{anyway}")),
    )
    .map_err(store_err)?;
    // What landed is the merge, so its record says what the card said of it.
    if t.overall.is_some() {
        sh.store()
            .set_overall(task, Some(*overall), &now())
            .map_err(store_err)?;
    }
    sh.set_state(task, TaskState::Landed).map_err(store_err)?;
    remove_worktree(sh, &t).await;
    crate::child::settle(sh, task).await;
    Ok(vec![])
}

/// Landed worktrees go at once (D39). A failure leaves a note; the land itself stands.
async fn remove_worktree(sh: &Arc<Shared>, t: &TaskRecord) {
    if t.worktree.is_none() {
        return;
    }
    let (repo, id) = (t.repo.clone(), t.id.clone());
    if let Err(e) = blocking(move || ws::remove(Path::new(&repo), &id)).await {
        let _ = sh.emit(
            &t.id,
            TaskEvent::Note(format!("The worktree couldn't be removed: {e}")),
        );
    }
    let (cfg, id) = (sh.cfg.clone(), t.id.clone());
    if let Err(e) = blocking(move || crate::claude::remove_task_dir(&cfg, &id)).await {
        let _ = sh.emit(
            &t.id,
            TaskEvent::Note(format!("The task's folder couldn't be removed: {e}")),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_files_by_d110() {
        for p in [
            ".github/workflows/ci.yml",
            ".GitHub/Workflows/ci.yml",
            "tools/deploy/action.yml",
            "action.yaml",
            ".gitlab-ci.yml",
            ".circleci/config.yml",
            "package.json",
            "web/package.json",
            "native/binding.gyp",
            ".husky/pre-commit",
            ".pre-commit-config.yaml",
            "lefthook.yml",
            ".lefthook.toml",
            ".config/lefthook.jsonc",
            "lefthook-local.yaml",
            ".devcontainer/devcontainer.json",
            ".devcontainer.json",
            ".vscode/tasks.json",
            ".claude/settings.json",
            ".mcp.json",
            ".codex/config.toml",
        ] {
            assert!(automation(p), "{p} should count as automation");
        }
        for p in [
            "src/main.rs",
            "README.md",
            ".github/CODEOWNERS",
            ".github/dependabot.yml",
            "docs/lefthook.yml",
            "package.json.bak",
            ".vscode/settings.json",
            "AGENTS.md",
        ] {
            assert!(!automation(p), "{p} shouldn't count as automation");
        }
    }

    #[test]
    fn flags_name_automation_and_mode_changes() {
        let c = |path: &str, mode_changed| ws::Change {
            path: path.into(),
            mode_changed,
        };
        assert_eq!(
            flags(&[
                c("src/lib.rs", false),
                c("run.sh", true),
                c(".mcp.json", true)
            ]),
            ["mode changed: run.sh", "automation changed: .mcp.json"]
        );
    }
}
