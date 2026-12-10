//! `igris merge <id>`: the human's yes. Only an approved, green task merges, and only as a
//! fast-forward of the very commit that was reviewed and checked, so the reviewed commits are
//! exactly what lands.

use crate::herdr_of;
use igris_core::config::Config;
use igris_core::decide::log_outcome;
use igris_core::git;
use igris_core::herdr::Herdr;
use igris_core::orchestrate::{Status, load_report, save_report};
use serde_json::{Value, json};
use std::error::Error;
use std::path::Path;

pub fn run(
    home: &Path,
    id: &str,
    approved: bool,
    config: Option<&Path>,
    expect_commit: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let mut r = load_report(home, id)?;
    // A task that finished but touches risky paths waits for the owner's yes, given with --approved.
    let waits = r.status == Status::NeedsApproval && r.head_sha.is_some();
    let ready = (r.status == Status::Done || waits)
        && r.checks.exit == Some(0)
        && r.verdict.as_deref() == Some("approve");
    if !ready {
        return Err(format!(
            "task {id} is not mergeable: it needs status done, checks exit 0 and a reviewer approval (it has status {:?}, checks exit {:?}, verdict {:?})",
            r.status, r.checks.exit, r.verdict
        )
        .into());
    }
    if waits && !approved {
        return Err(format!(
            "task {id} finished but needs your yes ({}): read the diff, then run `igris merge {id} --approved`",
            r.reason
        )
        .into());
    }
    if let Some(expected) = expect_commit
        && r.head_sha.as_deref() != Some(expected)
    {
        let expected: String = expected.chars().take(8).collect();
        let actual: String = r
            .head_sha
            .as_deref()
            .unwrap_or("missing")
            .chars()
            .take(8)
            .collect();
        return Err(
            format!("task {id}: expected commit {expected}, but the report has {actual}").into(),
        );
    }
    // Reviewed and checked is a statement about one commit: land that one or nothing.
    if let (Some(reviewed), Some(done)) = (r.reviewed_sha.as_deref(), r.head_sha.as_deref())
        && reviewed != done
    {
        return Err(format!(
            "task {id}: the reviewed commit ({}) is not the final commit ({}): run the task again",
            &reviewed[..reviewed.len().min(8)],
            &done[..done.len().min(8)]
        )
        .into());
    }
    let tip = git::run(&r.repo, &["rev-parse", &format!("refs/heads/{}", r.branch)])
        .map(|t| t.trim().to_string())
        .map_err(|e| format!("cannot read branch {}: {e}", r.branch))?;
    match r.head_sha.as_deref() {
        Some(done) if done == tip => {}
        Some(done) => {
            return Err(format!(
                "branch {} moved after the task was done (done at {}, now at {}): run the task again or review the new commits before merging",
                r.branch,
                &done[..done.len().min(8)],
                &tip[..tip.len().min(8)]
            )
            .into());
        }
        None => {
            return Err(format!(
                "task {id} has no recorded final commit (it finished before igris recorded one): run it again"
            )
            .into());
        }
    }
    // Read before the merge: the merged branch may change igris.toml, and `herdr.bin` in it must not run.
    let herdr = match Config::load(&r.repo, config) {
        Ok(c) => herdr_of(&c)?,
        Err(_) => Herdr::local(),
    };
    let on = git::current_branch(&r.repo)?;
    if on != r.base {
        return Err(format!("the repo is on '{on}': switch to {} before merging", r.base).into());
    }
    if git::is_dirty(&r.repo)? {
        return Err("the repo has uncommitted changes: commit or stash them before merging".into());
    }
    git::run(&r.repo, &["merge", "--ff-only", &tip]).map_err(|e| {
        format!("cannot fast-forward {} onto {}: {e}. The base moved: run the task again on the new base (a rebased branch is a different commit and was not reviewed)", r.branch, r.base)
    })?;
    let commit = git::run(&r.repo, &["rev-parse", "--short", "HEAD"])?
        .trim()
        .to_string();

    // The work is merged; cleanup problems are reported, not fatal.
    let cleanup = match herdr.remove_worktree(&r.workspace, &r.worktree) {
        Err(e) => {
            let files = blocking_files(&r.worktree);
            if files.is_empty() {
                format!("worktree left open: {e}")
            } else {
                format!(
                    "worktree left open: these files block removal: {}. Delete them or add them to .gitignore, then run `herdr worktree remove`",
                    files.join(", ")
                )
            }
        }
        Ok(()) => match git::run(&r.repo, &["branch", "-d", &r.branch]) {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("branch left: {e}"),
        },
    };

    r.status = Status::Merged;
    r.next.clear();
    save_report(home, &r)?;
    log_outcome(
        &home.join("decisions.jsonl"),
        id,
        &json!({
            "merged": true,
            "commit": commit,
            "checks_exit": 0,
            "verdict": "approve",
            // Two different yeses: one before the work (`igris run --approved`), one for this
            // commit (`igris merge --approved`, required when the task waited for it).
            "start_approved": r.approved,
            "commit_approved": approved,
        }),
    )?;
    say!(
        "merged {} into {} ({commit}); cleanup: {cleanup}",
        r.branch,
        r.base
    );
    Ok(
        json!({"id": id, "status": "merged", "branch": r.branch, "base": r.base, "commit": commit, "cleanup": cleanup}),
    )
}

/// The files that keep Herdr from removing `worktree`. None when git no longer tracks the folder:
/// git would answer for whatever repository encloses it.
fn blocking_files(worktree: &Path) -> Vec<String> {
    if !worktree.join(".git").exists() {
        return Vec::new();
    }
    git::run(worktree, &["status", "--porcelain"])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.get(3..))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn a_worktree_folder_git_dropped_never_lists_the_repository_around_it() {
        // On Windows a folder a pane still uses stays after Herdr dropped the worktree; the home
        // folder around it can be a repository of its own.
        let outer = igris_core::testdir::make("merge-outer");
        git(&outer, &["init", "-q"]);
        std::fs::write(outer.join("home-file.txt"), "the user's own").unwrap();
        let repo = outer.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        let wt = outer.join("wt");
        git(
            &repo,
            &["worktree", "add", "-q", "-b", "task", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("scratch.tmp"), "left by the task").unwrap();
        assert_eq!(blocking_files(&wt), ["scratch.tmp"]);

        git(
            &repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        std::fs::create_dir(&wt).unwrap();
        assert!(
            blocking_files(&wt).is_empty(),
            "the files of the repository around it are not the worktree's"
        );
    }
}
