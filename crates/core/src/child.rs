//! Child tasks: a task's agent hands a part of its work to another agent. A child is a task like
//! any other, with its own worktree and sandbox, except that its change goes back to its
//! parent's agent as a patch and never lands by itself. Its parent answers for the whole, so a
//! child doesn't outlive its parent's run while at work, and ends when its parent does.

use std::sync::Arc;

use igris_contracts::{AgentCommand, AgentEvent, TaskEvent, TaskId, TaskState};
use igris_store::{NewTask, TaskRecord, is_end_state};
use igris_workspace as ws;

use crate::engine::{Shared, blocking};
use crate::text::{clean_clip, clean_lines};
use crate::util::now;

/// The most children one task starts, however many replies it gets: what bounds an agent that
/// delegates without end.
const MAX_CHILDREN: usize = 8;
/// The largest patch handed over: the mailbox is in the runtime folder, which is memory.
const PATCH_MAX: usize = 16 << 20;
/// The most files a report names.
const FILES_NAMED: usize = 50;

/// What a child's agent is told before the text its parent wrote.
pub(crate) const BRIEF: &str = "Another agent works on a larger task and has handed you the part \
    below. Do only this part. Your last message goes back to that agent as your report, with a \
    patch of your changes: say what you did, how you checked it, and what failed or is left.";

/// Starts a child of `parent` from `base`, the commit the parent's agent started from. An error
/// is for the agent to read.
pub(crate) fn delegate(
    sh: &Arc<Shared>,
    parent: &TaskRecord,
    base: &str,
    text: &str,
) -> Result<TaskId, String> {
    if parent.parent.is_some() {
        return Err(
            "A child task can't delegate. Do this part yourself, or report what is left.".into(),
        );
    }
    let text = clean_lines(text.trim());
    if text.is_empty() {
        return Err("The child task has no text: say what it should do.".into());
    }
    let children = sh.store().children(&parent.id).map_err(|e| e.to_string())?;
    if children.len() >= MAX_CHILDREN {
        return Err(format!(
            "A task can start at most {MAX_CHILDREN} child tasks, and this one has. Do the rest \
             yourself."
        ));
    }
    let child = crate::engine::enqueue(sh, |id| NewTask {
        id,
        repo: parent.repo.clone(),
        text: text.clone(),
        mode_guessed: None,
        mode_sent: parent.mode_sent,
        agent: parent.agent.clone(),
        model: parent.model.clone(),
        tier: None,
        created_at: now(),
        parent: Some((parent.id.clone(), base.to_owned())),
    })?;
    let first = clean_clip(text.lines().next().unwrap_or_default(), 100);
    let note = format!("Handed a part to child task {}: {first}", child.id);
    sh.emit(&parent.id, TaskEvent::Note(note))?;
    Ok(child.id)
}

/// The parent's agent waits for `child`: the answer now if it is done, else `None`, and
/// [`ended`] sends it. Meanwhile the parent gives up its agent's place, which the child may need.
pub(crate) async fn wait(
    sh: &Arc<Shared>,
    parent: &str,
    child: &str,
    request: &str,
) -> Option<(bool, String)> {
    let rec = {
        let mut live = sh.live();
        let known = sh.store().task(child);
        let rec = match known {
            Ok(r) if r.parent.as_deref() == Some(parent) => r,
            _ => {
                let why = format!("{} isn't a child of this task.", clean_clip(child, 80));
                return Some((false, why));
            }
        };
        // Under this lock a child at work is in `live` or Queued, and `ended` comes after both.
        if live.contains_key(child) || rec.state == TaskState::Queued {
            let l = live.get_mut(parent)?;
            let waiting = l.awaiting.entry(child.to_owned()).or_default();
            waiting.push(request.to_owned());
            None
        } else {
            Some(rec)
        }
    };
    if let Some(rec) = rec {
        return Some(result(sh, &rec).await);
    }
    let _ = sh.emit(
        parent,
        TaskEvent::Note(format!("Waiting for child task {child}.")),
    );
    crate::engine::schedule(sh);
    None
}

/// After any task's run, or once it was taken off the queue: a child's result goes to a parent
/// that waits for it, and a child whose parent has ended meanwhile ends too.
pub(crate) async fn ended(sh: &Arc<Shared>, task: &str) {
    let rec = sh.store().task(task);
    let Ok(rec) = rec else { return };
    let Some(parent) = &rec.parent else { return };
    let waiting = sh.live().get_mut(parent).and_then(|l| {
        let requests = l.awaiting.remove(task)?;
        Some((l.agent.clone()?, requests))
    });
    if let Some((agent, requests)) = waiting {
        let (ok, text) = result(sh, &rec).await;
        for request_id in requests {
            let text = text.clone();
            let reply = AgentCommand::Reply {
                request_id,
                ok,
                text,
            };
            let _ = agent.send(reply).await;
        }
    }
    let _guard = sh.landing.lock().await;
    settle(sh, parent).await;
}

/// The parent's run is over: whoever still works for it stops.
pub(crate) async fn stop_all(sh: &Arc<Shared>, parent: &str) {
    let children = sh.store().children(parent).unwrap_or_default();
    for c in children {
        if c.state != TaskState::Ready && !is_end_state(c.state) {
            let why = format!("Stopped: the run of its parent task {parent} is over.");
            let _ = sh.emit(&c.id, TaskEvent::Note(why));
            let _ = crate::engine::stop(sh, &c.id).await;
        }
    }
}

/// Once a task has ended, its finished children end too: Landed with a parent that landed, else
/// Dropped. The files of one that was stopped or failed go when you land or drop the parent;
/// while it is only stopped, they stay like its own. The caller holds `landing`.
pub(crate) async fn settle(sh: &Arc<Shared>, parent: &str) {
    let state = sh.store().task(parent).map(|t| t.state);
    let Ok(state) = state else { return };
    if !is_end_state(state) {
        return;
    }
    let (to, how) = match state {
        TaskState::Landed => (TaskState::Landed, "landed"),
        _ => (TaskState::Dropped, "ended without landing"),
    };
    let decided = matches!(state, TaskState::Landed | TaskState::Dropped);
    let children = sh.store().children(parent).unwrap_or_default();
    for c in &children {
        let ready = c.state == TaskState::Ready;
        let left = is_end_state(c.state) && c.worktree.as_ref().is_some_and(|w| w.exists());
        if !ready && !(decided && left) {
            continue;
        }
        let what = if ready { "Closed" } else { "Files removed" };
        let mut note = format!("{what}: its parent task {parent} {how}.");
        if let Err(why) = crate::engine::clean_up(sh, c).await {
            note.push_str(&format!(" Its files couldn't all be removed: {why}"));
        }
        let _ = sh.emit(&c.id, TaskEvent::Note(note));
        if ready {
            let _ = sh.set_state(&c.id, to);
        }
    }
}

/// What came of a child, for its parent's agent: what IGris knows, then the child's own words.
async fn result(sh: &Arc<Shared>, child: &TaskRecord) -> (bool, String) {
    let id = &child.id;
    let events = sh.store().events_since(id, 0).unwrap_or_default();
    let last = |pick: fn(&TaskEvent) -> Option<&String>| {
        let found = events.iter().rev().find_map(|e| pick(&e.event));
        clean_lines(found.map_or("", String::as_str).trim())
    };
    let report = match last(|e| match e {
        TaskEvent::Agent(AgentEvent::Text { delta }) => Some(delta),
        _ => None,
    }) {
        r if r.is_empty() => "It said nothing.".to_owned(),
        r => format!("The child's own report, which IGris hasn't checked:\n{r}"),
    };
    if !matches!(
        child.state,
        TaskState::Ready | TaskState::Landed | TaskState::Dropped
    ) {
        let why = last(|e| match e {
            TaskEvent::Note(n) => Some(n),
            _ => None,
        });
        let how = match child.state {
            TaskState::Stopped => "was stopped",
            TaskState::Failed => "failed",
            _ => "didn't finish",
        };
        return (
            false,
            format!("Child task {id} {how}, so there is no change to take over. {why}\n\n{report}"),
        );
    }
    let change = match change(sh, child).await {
        Ok(text) => text,
        Err(why) => format!("IGris couldn't hand over its change: {why}"),
    };
    (
        true,
        format!("Child task {id} finished.\n\n{change}\n\n{report}"),
    )
}

/// Puts the child's change where its parent's agent can read it, and says what it is.
async fn change(sh: &Arc<Shared>, child: &TaskRecord) -> Result<String, String> {
    let (Some(base), Some(commit)) = (child.base_commit.clone(), child.final_commit.clone()) else {
        return Ok("It changed no files.".into());
    };
    let parent = child.parent.clone().ok_or("it has no parent")?;
    let (repo, runtime) = (child.repo.clone(), sh.cfg.paths.runtime.clone());
    let name = format!("{}.patch", child.id);
    blocking(move || {
        let files = ws::changes(&repo, &base, &commit).map_err(|e| e.to_string())?;
        let mut named: Vec<_> = files.iter().map(|c| clean_clip(&c.path, 200)).collect();
        if named.len() > FILES_NAMED {
            named.truncate(FILES_NAMED);
            named.push(format!("… and {} more", files.len() - FILES_NAMED));
        }
        let patch = ws::patch(&repo, &base, &commit).map_err(|e| e.to_string())?;
        if patch.len() > PATCH_MAX {
            return Err(format!(
                "its patch is over {} MiB. It changed:\n{}",
                PATCH_MAX >> 20,
                named.join("\n")
            ));
        }
        let at = crate::mailbox::share(&runtime, &parent, &name, &patch)
            .map_err(|e| format!("the patch can't be written ({e})"))?;
        Ok(format!(
            "It changed:\n{}\n\nThe patch, against the commit your own task started from, is in \
             {}. Nothing is applied yet: read it, then run `git apply` on it, or make the change \
             by hand where yours is in the way.",
            named.join("\n"),
            at.display()
        ))
    })
    .await
}
