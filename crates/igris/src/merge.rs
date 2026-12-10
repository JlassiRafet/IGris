//! `igris merge <id>`: the human's yes. Only an approved, green task merges, and only as a
//! fast-forward of the very commit that was reviewed and checked, so the reviewed commits are
//! exactly what lands.

use crate::herdr_of;
use igris_core::approval::{
    self, Approval, Binding, Facts, Intent, Kind, Method, Phase, Record, Transition,
};
use igris_core::config::Config;
use igris_core::decide::log_outcome;
use igris_core::git;
use igris_core::herdr::Herdr;
use igris_core::orchestrate::{OrchError, Report, Status, load_report, update_report};
use serde_json::{Value, json};
use std::error::Error;
use std::path::Path;

/// What `--approved` and `--approval-method` said, as IGris saw it: the method is what was
/// observed, not who the person is.
pub struct Yes {
    pub approved: bool,
    /// `flag` (the default) or `home_confirmation` (Home's box was answered).
    pub home_confirmation: bool,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn land_approvals(r: &Report) -> impl Iterator<Item = &Approval> {
    r.approvals.iter().filter_map(|x| match x {
        Record::Approval(a) if a.kind == Kind::Land => Some(a),
        _ => None,
    })
}

/// The outcome recorded for a task that was merged by a claim that finished: the commit it left.
fn recorded_merge(r: &Report) -> Option<String> {
    land_approvals(r)
        .filter(|a| approval::phase(&r.approvals, &a.id) == Some(Phase::Succeeded))
        .find_map(|a| {
            r.approvals.iter().find_map(|x| match x {
                Record::Transition(t) if t.approval == a.id && t.phase == Phase::Succeeded => {
                    t.note.clone()
                }
                _ => None,
            })
        })
}

fn invalid(msg: impl Into<String>) -> OrchError {
    OrchError::Invalid(msg.into())
}

/// A claim younger than this may belong to a merge that is still running (a fast-forward takes
/// seconds; ten minutes also covers a paused process and a clock that jumped a little).
const CLAIM_SETTLE_AFTER: u64 = 600;

enum Settled {
    /// The ref moved from the recorded old tip to the intended tip. Carries the short sha.
    Merged(String),
    /// The ref is where it was and never reached the intended tip.
    NotMerged,
    /// Nothing can be said for sure: a person looks.
    Stuck(String),
}

/// The values the ref has had, newest first, from its reflog; empty when there is none (a bare
/// repository, `core.logAllRefUpdates=false`, or a reflog that expired).
fn ref_history(repo: &Path, target_ref: &str) -> Vec<String> {
    git::run(repo, &["reflog", "show", "--format=%H", target_ref])
        .map(|t| {
            t.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Settle a claim whose process died, from where the ref is and what its reflog says, under the
/// report's lock (so two runs cannot both settle it). Only the reflog can tell this merge from
/// another change: a snapshot of the ref cannot. So:
/// - the reflog shows the ref going from the recorded old tip to the intended one and it is there
///   now: merged;
/// - the ref is at the old tip and no reflog entry ever reached the intended one: never merged;
/// - anything else (a ref somewhere else, a merge that was later rewound, no reflog to read) is
///   `unknown`: nothing is retried and a person inspects.
fn reconcile(home: &Path, seen: &Report, a: &Approval) -> Result<Settled, Box<dyn Error>> {
    let id = a.id.clone();
    let out = update_report(home, &seen.id, |r| {
        let Some(a) = land_approvals(r).find(|x| x.id == id) else {
            return Ok(Settled::Stuck(format!(
                "approval {id} is gone from task {}",
                r.id
            )));
        };
        let msg = unfinished_message(r, a);
        // Someone settled it between the read and the lock: that is the answer.
        match approval::phase(&r.approvals, &id) {
            Some(Phase::Succeeded) => {
                return Ok(Settled::Merged(recorded_merge(r).unwrap_or_default()));
            }
            Some(Phase::Failed) => return Ok(Settled::NotMerged),
            Some(Phase::Claimed | Phase::Unknown) => {}
            _ => return Ok(Settled::Stuck(msg)),
        }
        let claim = r.approvals.iter().rev().find_map(|x| match x {
            Record::Transition(t) if t.approval == id && t.phase == Phase::Claimed => {
                Some(t.clone())
            }
            _ => None,
        });
        let Some(claim) = claim.filter(|c| c.intent.is_some()) else {
            return Ok(Settled::Stuck(msg));
        };
        let intent = claim.intent.clone().expect("filtered");
        if approval::effective_now(&r.approvals, now()) < claim.at + CLAIM_SETTLE_AFTER {
            return Ok(Settled::Stuck(format!(
                "a merge of task {} was claimed less than ten minutes ago and has no outcome yet: it may still be running. Wait, then run `igris merge {}` again",
                r.id, r.id
            )));
        }
        let Some(tip) = git::run(&r.repo, &["rev-parse", &intent.target_ref])
            .map(|t| t.trim().to_string())
            .ok()
        else {
            return Ok(Settled::Stuck(msg));
        };
        let history = ref_history(&r.repo, &intent.target_ref);
        // History is newest first: an entry's old value is the one after it.
        let moved = history
            .windows(2)
            .any(|w| w[0] == intent.intended_new_tip && w[1] == intent.expected_old_tip);
        let ever_reached = history.contains(&intent.intended_new_tip);
        let short = |s: &str| s[..s.len().min(8)].to_string();
        let (phase, note, outcome) = if tip == intent.intended_new_tip && moved {
            (
                Phase::Succeeded,
                short(&tip),
                Settled::Merged(tip[..tip.len().min(7)].to_string()),
            )
        } else if tip == intent.expected_old_tip && !history.is_empty() && !ever_reached {
            (
                Phase::Failed,
                "reconciled: the base never moved (its reflog never reached the intended commit), so the merge did not happen".to_string(),
                Settled::NotMerged,
            )
        } else {
            let why = format!(
                "reconciled: {} is at {}; the recorded old tip was {} and the intended commit {}; its reflog {}: this cannot be told from another change",
                intent.target_ref,
                short(&tip),
                short(&intent.expected_old_tip),
                short(&intent.intended_new_tip),
                if history.is_empty() {
                    "is not readable"
                } else if moved {
                    "shows the merge, but the ref is not there now"
                } else {
                    "does not show it"
                },
            );
            if approval::phase(&r.approvals, &id) == Some(Phase::Claimed) {
                approval::append(
                    &mut r.approvals,
                    Record::Transition(Transition {
                        approval: id.clone(),
                        phase: Phase::Unknown,
                        at: now(),
                        intent: None,
                        note: Some(why),
                    }),
                )
                .map_err(|e| invalid(e.to_string()))?;
            }
            return Ok(Settled::Stuck(msg));
        };
        approval::append(
            &mut r.approvals,
            Record::Transition(Transition {
                approval: id.clone(),
                phase,
                at: now(),
                intent: None,
                note: Some(note),
            }),
        )
        .map_err(|e| invalid(e.to_string()))?;
        if phase == Phase::Succeeded {
            r.status = Status::Merged;
            r.next.clear();
        }
        Ok(outcome)
    })?;
    Ok(out)
}

/// The Land approval of this task that was claimed and has no outcome, if any.
fn unfinished(r: &Report) -> Option<&Approval> {
    land_approvals(r).find(|a| {
        matches!(
            approval::phase(&r.approvals, &a.id),
            Some(Phase::Claimed | Phase::Unknown)
        )
    })
}

fn unfinished_message(r: &Report, a: &Approval) -> String {
    format!(
        "an earlier merge of task {} did not finish (approval {} was claimed and has no outcome): run `git log {}` in the repository to see whether it landed, then ask for help before trying again",
        r.id, a.id, r.base
    )
}

pub fn run(
    home: &Path,
    id: &str,
    yes: Yes,
    config: Option<&Path>,
    expect_commit: Option<&str>,
) -> Result<Value, Box<dyn Error>> {
    let approved = yes.approved;
    let mut r = load_report(home, id)?;
    if approved {
        say!("--approved does not identify the approver. Review the task and diff before merging.");
    }
    // A second submission of a task that is already merged returns what was recorded, for the
    // commit that was merged and no other.
    if r.status == Status::Merged
        && let Some(commit) = recorded_merge(&r)
    {
        let landed = land_approvals(&r)
            .find(|a| approval::phase(&r.approvals, &a.id) == Some(Phase::Succeeded))
            .and_then(|a| a.commit.clone());
        if let (Some(expected), Some(landed)) = (expect_commit, landed.as_deref())
            && expected != landed
        {
            return Err(format!(
                "task {id} was merged at {}, not at the expected commit {}",
                &landed[..landed.len().min(8)],
                expected.chars().take(8).collect::<String>()
            )
            .into());
        }
        say!("task {id} was already merged ({commit}); nothing was done");
        return Ok(
            json!({"id": id, "status": "merged", "already_merged": true, "branch": r.branch, "base": r.base, "commit": commit}),
        );
    }
    // A claim with no outcome comes first: whatever else changed since (the branch may already be
    // gone), a person looks at the repository before anything is tried again.
    if let Some(a) = unfinished(&r) {
        match reconcile(home, &r, a)? {
            Settled::Merged(commit) => {
                if let (Some(expected), Some(landed)) = (expect_commit, a.commit.as_deref())
                    && expected != landed
                {
                    return Err(format!(
                        "task {id} was merged at {}, not at the expected commit {}",
                        &landed[..landed.len().min(8)],
                        expected.chars().take(8).collect::<String>()
                    )
                    .into());
                }
                say!(
                    "task {id} was merged by an earlier run that died before it wrote the outcome ({commit}); the outcome is recorded now"
                );
                return Ok(json!({
                    "id": id, "status": "merged", "already_merged": true, "reconciled": true,
                    "branch": r.branch, "base": r.base, "commit": commit,
                    "cleanup": "not done: remove the task's worktree and branch yourself"
                }));
            }
            // The base never moved: that claim is closed, and this run goes on with its own yes.
            Settled::NotMerged => r = load_report(home, id)?,
            Settled::Stuck(msg) => return Err(msg.into()),
        }
    }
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
    // The approval and its claim are written (under the report's lock, flushed) before the ref
    // moves: a process that dies after Git moved it leaves a claim with no outcome, which is
    // inspected by a person and never repeated (design: docs/specs/2026-12-09-approvals-m2.md).
    let target_ref = format!("refs/heads/{}", r.base);
    // The task was built and reviewed on top of this tip of the base. A base that no longer has it
    // in its history was rewound, and a fast-forward would bring back what was taken off it.
    if let Some(started) = r.base_sha.as_deref()
        && git::run(
            &r.repo,
            &["merge-base", "--is-ancestor", started, &target_ref],
        )
        .is_err()
    {
        return Err(format!(
            "{} moved backwards since task {id} started: it no longer contains {}, the commit the task was built on. Review what the task would bring back, then run the task again on the base as it is",
            r.base,
            &started[..started.len().min(8)]
        )
        .into());
    }
    if git::run(&r.repo, &["merge-base", "--is-ancestor", &tip, &target_ref]).is_ok() {
        return Err(format!(
            "task {id}: its commit {} is already on {}: there is nothing to merge",
            &tip[..tip.len().min(8)],
            r.base
        )
        .into());
    }
    let (approval_id, old_tip) = claim_land(home, &r, waits, yes.home_confirmation, &tip)?;
    let read_tip = || {
        git::run(&r.repo, &["rev-parse", &target_ref])
            .map(|t| t.trim().to_string())
            .ok()
    };
    // Nothing has moved yet: a base that moved since the claim is a plain refusal.
    if read_tip().as_deref() != Some(old_tip.as_str()) {
        let msg = format!(
            "{} moved while the merge was being claimed: run `igris merge` again",
            r.base
        );
        let _ = settle(home, id, &approval_id, Phase::Failed, &msg, false);
        return Err(msg.into());
    }
    let merged = git::run(&r.repo, &["merge", "--ff-only", &tip]);
    if let Err(e) = merged {
        let msg = format!(
            "cannot fast-forward {} onto {}: {e}. The base moved: run the task again on the new base (a rebased branch is a different commit and was not reviewed)",
            r.branch, r.base
        );
        // Git can fail after it moved the ref. Only a ref that is still at the recorded tip proves
        // it did not: anything else stays unknown and is not retried.
        let phase = if read_tip().as_deref() == Some(old_tip.as_str()) {
            Phase::Failed
        } else {
            Phase::Unknown
        };
        let _ = settle(home, id, &approval_id, phase, &msg, false);
        return Err(msg.into());
    }
    // Fast-forwarding onto the claimed tip is the only thing this merge may have done.
    let full = git::run(&r.repo, &["rev-parse", "HEAD"])?
        .trim()
        .to_string();
    let commit = git::run(&r.repo, &["rev-parse", "--short", "HEAD"])?
        .trim()
        .to_string();
    if full != tip {
        let msg = format!(
            "{} is at {} after the merge, not at the task's commit {}: it moved while merging; inspect `git log {}`",
            r.base,
            &full[..full.len().min(8)],
            &tip[..tip.len().min(8)],
            r.base
        );
        let _ = settle(home, id, &approval_id, Phase::Unknown, &msg, false);
        return Err(msg.into());
    }
    // The outcome is written as soon as the ref has moved, before the cleanup that can take time.
    settle(home, id, &approval_id, Phase::Succeeded, &commit, true)?;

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
            "approval_method": if !waits {
                "none_required"
            } else if yes.home_confirmation {
                "home_confirmation"
            } else {
                "flag"
            },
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

/// Issue the Land approval for this commit and claim it, as one locked step on the report. Returns
/// its id. Refuses when an earlier claim of this task has no outcome (a person inspects), and when
/// the records are not ones IGris could have written.
fn claim_land(
    home: &Path,
    seen: &Report,
    waits: bool,
    from_home: bool,
    tip: &str,
) -> Result<(String, String), OrchError> {
    let method = match (waits, from_home) {
        (false, _) => Method::NoneRequired,
        (true, true) => Method::HomeConfirmation,
        (true, false) => Method::Flag,
    };
    update_report(home, &seen.id, |r| {
        // What was read before the lock is still what is here.
        if r.status != seen.status || r.head_sha != seen.head_sha {
            return Err(invalid(format!(
                "task {} changed while it was being merged: run `igris merge` again",
                r.id
            )));
        }
        if !approval::well_formed(&r.approvals) {
            return Err(invalid(format!(
                "the approval records of task {} are not in a valid order: inspect {}.json before merging",
                r.id, r.id
            )));
        }
        if let Some(a) = unfinished(r) {
            return Err(invalid(unfinished_message(r, a)));
        }
        let target_ref = format!("refs/heads/{}", r.base);
        let old_tip = git::run(&r.repo, &["rev-parse", &target_ref])
            .map(|t| t.trim().to_string())
            .map_err(|e| invalid(format!("cannot read {target_ref}: {e}")))?;
        let review = format!(
            "{}@{}",
            r.verdict.as_deref().unwrap_or(""),
            r.reviewed_sha.as_deref().unwrap_or("")
        );
        let checks = format!("exit {:?} for {tip}", r.checks.exit);
        let facts = Facts {
            task: r.id.clone(),
            repo: git::repo_id(&r.repo, &target_ref),
            target_ref: target_ref.clone(),
            base: old_tip.clone(),
            commit: tip.to_string(),
            subject: approval::land_subject(&r.risky_paths, &review, &checks),
            review_approved: r.verdict.as_deref() == Some("approve"),
            checks_pass_for_commit: r.checks.exit == Some(0) && r.head_sha.as_deref() == Some(tip),
            task_live: matches!(r.status, Status::Done | Status::NeedsApproval),
        };
        let at = now();
        let aid = format!("land-{}", land_approvals(r).count() + 1);
        let issued = Approval {
            id: aid.clone(),
            kind: Kind::Land,
            task: facts.task.clone(),
            repo: facts.repo.clone(),
            target_ref: Some(target_ref.clone()),
            base: Some(old_tip.clone()),
            commit: Some(tip.to_string()),
            subject: facts.subject.clone(),
            method,
            binding: Binding::Checked,
            issued_at: at,
            expires_at: at + approval::ttl(Kind::Land, method),
        };
        approval::append(&mut r.approvals, Record::Approval(issued))
            .map_err(|e| invalid(e.to_string()))?;
        let intent = Intent {
            target_ref,
            expected_old_tip: old_tip,
            intended_new_tip: tip.to_string(),
        };
        approval::claim(&mut r.approvals, &aid, Kind::Land, &facts, at, Some(intent)).map_err(
            |e| match e {
                approval::ClaimError::Refused(why) => invalid(format!("approval {aid}: {why}")),
                approval::ClaimError::Invalid(why) => invalid(why.to_string()),
            },
        )?;
        Ok((aid, facts.base))
    })
}

/// Record how the claim ended. With `merged` the task becomes `merged` in the same locked write.
fn settle(
    home: &Path,
    id: &str,
    approval_id: &str,
    phase: Phase,
    note: &str,
    merged: bool,
) -> Result<(), OrchError> {
    update_report(home, id, |r| {
        let at = now();
        approval::append(
            &mut r.approvals,
            Record::Transition(Transition {
                approval: approval_id.to_string(),
                phase,
                at,
                intent: None,
                note: Some(note.to_string()),
            }),
        )
        .map_err(|e| invalid(e.to_string()))?;
        if merged {
            r.status = Status::Merged;
            r.next.clear();
        }
        Ok(())
    })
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
