//! The land card and `Land`. The card is bound to both sides of the merge: the task branch
//! and its commit, the target branch and its commit, and the merge commit IGris built from
//! them. `Land` fast-forwards the target to exactly that merge; a move on either side makes
//! the card stale and replaces it.

use std::path::Path;
use std::sync::Arc;

use igris_contracts::{
    Answer, Card, CardKind, CoreMsg, LandView, Overall, Problem, TaskEvent, TaskState,
};
use igris_store::TaskRecord;
use igris_workspace as ws;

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

fn flags(changes: &[ws::Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| {
            if automation(&c.path) {
                Some(format!("automation changed: {}", c.path))
            } else if c.mode_changed {
                Some(format!("executable bit changed: {}", c.path))
            } else {
                None
            }
        })
        .collect()
}

/// The land card's binding, from the repo as it is now. Blocking (git).
fn binding(t: &TaskRecord) -> Result<CardKind, Refusal> {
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
            "conflict",
            format!("Task {} conflicts with {target_branch}.", t.id),
            "git can't merge the two without someone resolving the conflict.",
            "Resolve it on the task's branch or drop the task.",
        ));
    };
    let changes = ws::changes(repo, base, &task_commit).map_err(git_refusal)?;
    let view = Box::new(LandView {
        merge: ws::commit_view(repo, &commit).map_err(git_refusal)?,
        task: ws::commit_view(repo, &task_commit).map_err(git_refusal)?,
        target: ws::commit_view(repo, &target_commit).map_err(git_refusal)?,
        stat: ws::diff_stat(repo, &target_commit, &commit).map_err(git_refusal)?,
    });
    Ok(CardKind::Land {
        commit,
        task_branch: task_branch.clone(),
        task_commit,
        target_branch,
        target_commit,
        overall: Overall::Unverified,
        flags: flags(&changes),
        view,
    })
}

async fn binding_now(t: TaskRecord) -> Result<CardKind, Refusal> {
    tokio::task::spawn_blocking(move || binding(&t))
        .await
        .map_err(git_refusal)?
}

/// Opens a land card bound to the repo as it is now.
pub(crate) async fn open_card(sh: &Arc<Shared>, task: &str) -> Result<Card, Refusal> {
    let t = sh.store().task(task).map_err(|_| not_found(task))?;
    let kind = binding_now(t).await?;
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

/// Closes the task's open land card, recording who and why: replaced by IGris, or dropped
/// by the user.
pub(crate) fn close_card(sh: &Shared, task: &str, by: &str, why: &str) -> Result<(), Refusal> {
    if let Some(card) = land_card(sh, task)? {
        sh.store()
            .answer_card(&card.id, Answer::Deny, by, why, &now())
            .map_err(store_err)?;
        let _ = sh.tx.send(CoreMsg::CardClosed { card: card.id });
    }
    Ok(())
}

fn stale(why: &str) -> Refusal {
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
        open_card(sh, task).await?;
        return Err(stale("The task had no land card; a new one is open."));
    };
    let CardKind::Land {
        commit: card_commit,
        task_commit,
        target_branch,
        target_commit,
        flags,
        ..
    } = &card.kind
    else {
        unreachable!("land_card returns land cards")
    };
    if commit != card_commit {
        return Err(stale("The commit named isn't the one on the land card."));
    }
    let now_kind = binding_now(t.clone()).await?;
    if let CardKind::Land {
        task_commit: tc,
        target_branch: tb,
        target_commit: tt,
        ..
    } = &now_kind
        && (tc, tb, tt) != (task_commit, target_branch, target_commit)
    {
        close_card(sh, task, "igris", "replaced: a side of the merge moved")?;
        open_card(sh, task).await?;
        return Err(stale(
            "The task's branch, the target branch or its commit changed since the card was shown.",
        ));
    }
    if !flags.is_empty() {
        return Err(refusal(
            "automation",
            format!(
                "Task {task} changes files that run code: {}.",
                flags.join("; ")
            ),
            "Automation changes need their own approval, which this version of IGris doesn't have yet.",
            "Drop the task, or make those changes yourself.",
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
    // Before M5 there are no checks, so `anyway` overrides nothing (D115).
    let anyway = if anyway {
        " Land anyway was asked; nothing blocked the land."
    } else {
        ""
    };
    sh.emit(
        task,
        TaskEvent::Note(format!("Landed: {target_branch} is now at {head}.{anyway}")),
    )
    .map_err(store_err)?;
    sh.set_state(task, TaskState::Landed).map_err(store_err)?;
    remove_worktree(sh, &t).await;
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
            [
                "executable bit changed: run.sh",
                "automation changed: .mcp.json"
            ]
        );
    }
}
