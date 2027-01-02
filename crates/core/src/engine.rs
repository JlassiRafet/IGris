//! Task engine: scheduling, running a task up to Ready, and the requests that act on tasks.
//! Every event goes to the database first, then to subscribers, under one lock, so a
//! subscriber sees events in `seq` order and exactly what was stored.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use igris_agents::fake::Fake;
use igris_contracts::{
    Adapter, AgentCommand, AgentEvent, AgentKind, AgentSpec, Answer, ApprovalKey, BaseChoice, Card,
    CardKind, ClientMsg, CoreMsg, DEFAULT_MAX_TURNS, Mode, Overall, PermissionRequest, Problem,
    Role, Secrets, TaskEvent, TaskId, TaskState, TaskSummary, TurnOutcome, Worktree,
};
use igris_store::{NewTask, Store, TaskRecord};
use serde_json::json;
use tokio::sync::{Notify, broadcast, mpsc, watch};

use crate::Config;
use crate::util::{now, task_id, task_title};

pub struct Shared {
    pub cfg: Config,
    store: Mutex<Store>,
    pub tx: broadcast::Sender<CoreMsg>,
    live: Mutex<HashMap<TaskId, Live>>,
    /// Replies to tasks that aren't running, each waiting for its task's next run. Never locked first and
    /// then held while taking another lock.
    replies: Mutex<HashMap<TaskId, Continue>>,
    pub shutdown: Notify,
    /// The core is about to end, and cuts its runs off.
    pub ending: AtomicBool,
    /// Held for the whole of one `Land`, so two lands never interleave their checks.
    pub landing: tokio::sync::Mutex<()>,
}

/// A task that holds one of its agent type's slots.
pub(crate) struct Live {
    kind: AgentKind,
    started: Instant,
    pub(crate) agent: Option<mpsc::Sender<AgentCommand>>,
    /// The child tasks the agent waits for, with its requests to answer once each is done.
    pub(crate) awaiting: HashMap<TaskId, Vec<String>>,
    /// Accepted next-turn prompts, paired with the event that recorded each submission.
    /// Closing admission and choosing the next turn both happen under the live-task lock.
    messages: Option<VecDeque<(u64, String)>>,
    /// Open permission cards by card id.
    cards: HashMap<String, Pending>,
    /// "Allow for this task" answers: key → the card that gave it.
    remembered: HashMap<ApprovalKey, String>,
    /// The user stopped or cancelled the task. It ends Stopped even if the agent finishes
    /// its turn before it reads the stop.
    cancelled: bool,
    /// Set once the agent's work is committed and the user's check runs: a stop then ends
    /// only the check.
    check: Option<watch::Sender<bool>>,
}

impl Live {
    fn new(rec: &TaskRecord, check: Option<watch::Sender<bool>>) -> Live {
        Live {
            kind: rec.agent.clone(),
            started: Instant::now(),
            agent: None,
            awaiting: HashMap::new(),
            messages: None,
            cards: HashMap::new(),
            remembered: HashMap::new(),
            cancelled: false,
            check,
        }
    }
}

#[derive(Clone)]
struct Pending {
    /// The agent's own id, used only to route the answer back (it may repeat).
    request: String,
    key: ApprovalKey,
}

/// The exact operation as the agent sent it. A JSON array, so no separator inside a field
/// can make two different requests share a key.
fn approval_key(r: &PermissionRequest) -> Result<ApprovalKey, String> {
    serde_json::to_string(&(
        &r.kind,
        &r.command,
        &r.paths,
        &r.cwd,
        &r.network_hosts,
        &r.raw,
    ))
    .map(ApprovalKey)
    .map_err(|e| e.to_string())
}

pub fn problem(what: impl Into<String>, why: impl Into<String>, fix: impl Into<String>) -> Problem {
    Problem {
        what: what.into(),
        why: why.into(),
        fix: fix.into(),
    }
}

/// A message that continues a task that isn't running, and the state the task had.
struct Continue {
    text: String,
    from: TaskState,
}

impl Continue {
    fn was_ready(&self) -> bool {
        self.from == TaskState::Ready
    }
}

/// What a request returns besides `ok`.
pub type Reply = Result<Vec<CoreMsg>, (String, Problem)>;

impl Shared {
    pub fn open(cfg: Config) -> Result<Arc<Shared>, igris_store::StoreError> {
        let store = Store::open(&cfg.paths.db())?;
        if let Err(e) = crate::claude::end_leftovers(&cfg) {
            eprintln!("IGris could not look for agents the last core left at work: {e}");
        }
        store.recover(&now())?;
        // A core that was killed mid-run left its task's copy of the Codex sign-in.
        for t in store.tasks()? {
            if t.agent == AgentKind::Codex {
                let home = crate::claude::task_dir(&cfg, &t.id).join("home");
                if let Err(e) = crate::codex::remove_copy(&home) {
                    eprintln!("IGris could not remove task {}'s sign-in copy: {e}", t.id);
                }
            }
        }
        Ok(Arc::new(Shared {
            cfg,
            store: Mutex::new(store),
            tx: broadcast::channel(4096).0,
            live: Mutex::new(HashMap::new()),
            replies: Mutex::new(HashMap::new()),
            shutdown: Notify::new(),
            ending: AtomicBool::new(false),
            landing: tokio::sync::Mutex::new(()),
        }))
    }

    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn live(&self) -> MutexGuard<'_, HashMap<TaskId, Live>> {
        self.live.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn replies(&self) -> MutexGuard<'_, HashMap<TaskId, Continue>> {
        self.replies.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn next_message(&self, task: &str, completed: bool) -> Result<Option<String>, String> {
        let mut live = self.live();
        let Some(l) = live.get_mut(task) else {
            return Ok(None);
        };
        let Some(queue) = l.messages.as_mut() else {
            return Ok(None);
        };
        if completed
            && !l.cancelled
            && let Some((seq, text)) = queue.pop_front()
        {
            self.emit(
                task,
                TaskEvent::Note(format!("Starting the follow-up from event {seq}.")),
            )?;
            return Ok(Some(text));
        }
        let remaining = queue.len();
        l.messages = None;
        if remaining != 0 {
            self.emit(
                task,
                TaskEvent::Note(format!("{remaining} queued follow-up(s) were left unsent.")),
            )?;
        }
        Ok(None)
    }

    /// Stores the event and sends it to subscribers. Returns its seq.
    pub(crate) fn emit(&self, task: &str, event: TaskEvent) -> Result<u64, String> {
        let at = now();
        let store = self.store();
        let seq = store
            .append_event(task, &at, &event)
            .map_err(|e| e.to_string())?;
        let _ = self.tx.send(CoreMsg::Event {
            task: task.to_owned(),
            seq,
            at,
            event,
        });
        Ok(seq)
    }

    /// Stores a new card and sends it to subscribers under the store lock, as `emit` does, so
    /// a subscriber's backlog of open cards and its live feed never miss or repeat one.
    pub(crate) fn open_card(&self, card: Card) -> Result<(), String> {
        let store = self.store();
        store.open_card(&card, &now()).map_err(|e| e.to_string())?;
        let _ = self.tx.send(CoreMsg::Card(card));
        Ok(())
    }

    fn close_permission_cards(&self, task: &str) -> Result<(), String> {
        let mut live = self.live();
        let store = self.store();
        let closed = store
            .close_permission_cards(task, &now())
            .map_err(|e| e.to_string())?;
        if let Some(l) = live.get_mut(task) {
            l.cards.clear();
        }
        for card in closed {
            let _ = self.tx.send(CoreMsg::CardClosed { card });
        }
        Ok(())
    }

    pub(crate) fn set_state(&self, task: &str, state: TaskState) -> Result<(), String> {
        let live = self.live();
        self.set_state_with_live(task, state, live.get(task))
    }

    // Callers hold the live lock so permission decisions and other state changes stay ordered.
    fn set_state_with_live(
        &self,
        task: &str,
        state: TaskState,
        live: Option<&Live>,
    ) -> Result<(), String> {
        self.store()
            .set_state(task, state, &now())
            .map_err(|e| e.to_string())?;
        self.emit(task, TaskEvent::State(state))?;
        let record = self.store().task(task);
        if let Ok(r) = record {
            let _ = self.tx.send(CoreMsg::Task(summary(&r, elapsed_ms(live))));
        }
        Ok(())
    }

    pub fn summary(&self, task: &str) -> Result<TaskSummary, String> {
        let r = self.store().task(task).map_err(|e| e.to_string())?;
        Ok(summary(&r, elapsed_ms(self.live().get(task))))
    }
}

fn elapsed_ms(live: Option<&Live>) -> u64 {
    live.map_or(0, |l| {
        u64::try_from(l.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    })
}

fn summary(r: &TaskRecord, elapsed_ms: u64) -> TaskSummary {
    TaskSummary {
        id: r.id.clone(),
        title: task_title(&r.text, &r.id),
        repo: r.repo.clone(),
        mode: r.mode_sent,
        agent: r.agent.clone(),
        state: r.state,
        overall: r.overall,
        cost_usd: r.cost_usd,
        cost_estimate: r.cost_estimate.unwrap_or(false),
        // shortcut: elapsed is only known while a task runs; store end times when M3 shows it.
        elapsed_ms,
        needs_you: r.state == TaskState::NeedsYou,
        final_commit: r.final_commit.clone(),
        parent: r.parent.clone(),
    }
}

/// Starts queued tasks while their agent type has a free slot: child tasks first, since a task
/// at work needs them, then oldest first.
pub fn schedule(sh: &Arc<Shared>) {
    // Held from reading the queue to claiming from it, so a task `take_back` took off the
    // queue is never started.
    let mut live = sh.live();
    // shortcut: scans every task; a state index in the store when task counts grow.
    let all = sh.store().tasks();
    let mut queued: Vec<TaskRecord> = match all {
        Ok(all) => all
            .into_iter()
            .filter(|t| t.state == TaskState::Queued)
            .collect(),
        Err(_) => return,
    };
    queued.sort_by_key(|t| t.parent.is_none());
    for rec in queued {
        // A check run again for a Ready task has no agent, and takes no agent's place. Nor does
        // an agent that waits for a child: children could otherwise wait for it forever. Once
        // it goes on, one agent more than the limit can be at work for a while.
        let has_place = |l: &&Live| {
            l.kind == rec.agent && (l.agent.is_some() || l.check.is_none()) && l.awaiting.is_empty()
        };
        let busy = live.values().filter(has_place).count();
        if busy >= sh.cfg.per_agent_limit || live.contains_key(&rec.id) {
            continue;
        }
        live.insert(rec.id.clone(), Live::new(&rec, None));
        let reply = sh.replies().remove(&rec.id);
        tokio::spawn(drive(sh.clone(), rec, reply));
    }
}

async fn drive(sh: Arc<Shared>, rec: TaskRecord, reply: Option<Continue>) {
    if let Err(why) = run_task(&sh, &rec, reply.as_ref()).await {
        // An agent cut off by the core's end didn't fail: the next core says what became of it.
        if sh.ending.load(Ordering::SeqCst) {
            return;
        }
        let why = match sh.close_permission_cards(&rec.id) {
            Err(error) => format!("{why}; could not close pending permissions: {error}"),
            Ok(()) => why,
        };
        let why = match sh.next_message(&rec.id, false) {
            Err(error) => format!("{why}; could not record pending follow-ups: {error}"),
            Ok(_) => why,
        };
        let (note, state) = match reply {
            Some(r) if r.was_ready() => {
                (format!("The reply failed: {why}. {KEPT}"), TaskState::Ready)
            }
            _ => (format!("Failed: {why}"), TaskState::Failed),
        };
        let _ = sh.emit(&rec.id, TaskEvent::Note(note));
        let _ = sh.set_state(&rec.id, state);
    }
    crate::child::stop_all(&sh, &rec.id).await;
    sh.live().remove(&rec.id);
    schedule(&sh);
    crate::child::ended(&sh, &rec.id).await;
    let _guard = sh.landing.lock().await;
    crate::child::settle(&sh, &rec.id).await;
}

/// A launch IGris refused: the `Problem` goes to every client watching all tasks, and its
/// text becomes the reason the task failed (kept in the task's log).
fn refused(sh: &Shared, p: Problem) -> String {
    let text = format!("{} {} {}", p.what, p.why, p.fix);
    let _ = sh.tx.send(CoreMsg::Error {
        id: None,
        code: LAUNCH_REFUSED.into(),
        problem: p,
    });
    text
}

fn not_started(name: &str, why: String) -> Problem {
    problem(
        format!("{name} wasn't started."),
        why,
        "Fix that, then try again.",
    )
}

/// D82: the sandbox is checked under this task's policy, or nothing launches.
async fn checked(sh: &Shared, id: &str, launch: &crate::claude::Launch) -> Result<(), String> {
    sh.emit(id, TaskEvent::Note(launch.record.clone()))?;
    if let Some(warning) = &launch.warning {
        sh.emit(id, TaskEvent::Note(warning.clone()))?;
    }
    let passed = crate::claude::check(launch, &sh.cfg, id)
        .await
        .map_err(|p| refused(sh, p))?;
    sh.emit(id, TaskEvent::Note(passed))?;
    Ok(())
}

/// The `error` code of a refused launch, sent without a request id.
pub(crate) const LAUNCH_REFUSED: &str = "launch_refused";

/// Said when a reply ends early: the task is Ready again with what it had.
const KEPT: &str = "The task is Ready as it was before the reply. Changes the agent hadn't \
    finished stay in its worktree for your next reply, and don't land.";

/// Whether the agent did anything in the conversation it named last. Claude Code names one, and
/// makes its file, before it holds a message, and can't resume it then.
fn conversed(sh: &Shared, rec: &TaskRecord) -> Result<bool, String> {
    let events = sh.store().events_since(&rec.id, 0);
    let mut since = events
        .map_err(|e| e.to_string())?
        .into_iter()
        .skip_while(|e| match &e.event {
            TaskEvent::Agent(AgentEvent::Started { session_id, .. }) => {
                session_id != &rec.agent_session
            }
            _ => true,
        });
    Ok(since.any(|e| {
        matches!(
            e.event,
            TaskEvent::Agent(
                AgentEvent::Text { .. }
                    | AgentEvent::Thought { .. }
                    | AgentEvent::ToolUse { .. }
                    | AgentEvent::FileChange { .. }
            )
        )
    }))
}

/// Worktree, agent turn, stop the agent, commit, Ready. A `reply` continues a task in the same
/// worktree and conversation: a Ready one is Ready again however the run ends, and one that
/// ended before it was Ready gets there, or ends again.
async fn run_task(
    sh: &Arc<Shared>,
    rec: &TaskRecord,
    reply: Option<&Continue>,
) -> Result<(), String> {
    let id = rec.id.as_str();
    sh.set_state(id, TaskState::Preparing)?;
    let was_ready = reply.is_some_and(Continue::was_ready);
    let resume = match reply {
        None => None,
        Some(_) if was_ready || conversed(sh, rec)? => rec.agent_session.clone(),
        Some(_) => None,
    };
    let prompt = match reply {
        Some(r) if was_ready || resume.is_some() => r.text.clone(),
        // The agent never got to the task.
        Some(r) => format!("{}\n\n{}", rec.text, r.text),
        None => rec.text.clone(),
    };
    // Read again when the work is done; a setting that can't be read shouldn't cost a run first.
    let repo = rec.repo.clone();
    blocking(move || igris_workspace::user_check(&repo)).await?;
    let continues = was_ready || (reply.is_some() && rec.worktree.is_some());
    let wt = if continues {
        let (Some(path), Some(branch), Some(base)) = (
            rec.worktree.clone(),
            rec.branch.clone(),
            rec.base_commit.clone(),
        ) else {
            return Err("the task has no worktree to continue in".into());
        };
        Worktree { path, branch, base }
    } else {
        let repo = rec.repo.clone();
        let task = rec.id.clone();
        // A child starts where its parent did, wherever the user's checkout is by now.
        let base = rec.base_commit.clone();
        let again = reply.is_some();
        let wt = blocking(move || {
            if again {
                crate::claude::wait_for_old_git(&task)?;
                igris_workspace::discard(&repo, &task).map_err(|e| e.to_string())?;
            }
            match base {
                Some(base) => igris_workspace::create_at(&repo, &task, &base),
                None => igris_workspace::create(&repo, &task, BaseChoice::LastCommit),
            }
            .map_err(|e| e.to_string())
        })
        .await?;
        sh.store()
            .set_worktree(id, &wt, &now())
            .map_err(|e| e.to_string())?;
        wt
    };
    let (mut merge, mut unmerged) = (None, None);
    if continues {
        let path = wt.path.clone();
        blocking(move || igris_workspace::remove_stand_ins(&path)).await?;
        let (repo, w) = (rec.repo.clone(), wt.clone());
        let note = match blocking(move || crate::land::merge_target(&repo, &w)).await {
            Ok(m) => {
                merge = m;
                merge.as_ref().map(|m| m.note.clone())
            }
            // What an earlier reply left unfinished can be in the way: this one finishes that, and
            // the conflict's card is there again after it.
            Err(why) => {
                unmerged = Some(format!(
                    "The task conflicts with the branch it lands on, which couldn't be merged \
                     into its worktree for this reply: {}",
                    crate::text::clean(&why)
                ));
                unmerged.clone()
            }
        };
        if let Some(note) = note {
            sh.emit(id, TaskEvent::Note(note))?;
        }
    }
    sh.set_state(id, TaskState::Running)?;
    // The agent's own git starts from what IGris committed, so a reply's agent doesn't see its
    // earlier work as unsaved, or undo it with a restore. Its children start there too.
    let merged = merge.as_ref().map(|m| m.start.clone());
    let start = merged
        .or_else(|| rec.final_commit.clone())
        .unwrap_or_else(|| wt.base.clone());

    let (etx, mut erx) = mpsc::channel(256);
    let agent = match rec.agent {
        AgentKind::Fake => {
            let spec = AgentSpec {
                kind: rec.agent.clone(),
                program: sh
                    .cfg
                    .fake_recording
                    .clone()
                    .ok_or("no fake recording is set")?,
                args: vec![],
                cwd: wt.path.clone(),
                mode: rec.mode_sent,
                role: Role::Builder,
                model: rec.model.clone(),
                effort: None,
                resume: None,
                max_turns: DEFAULT_MAX_TURNS,
                env: Secrets::default(),
            };
            Fake::default()
                .spawn(spec, etx)
                .map_err(|e| e.to_string())?
        }
        AgentKind::Claude => {
            let w = Worktree {
                base: start.clone(),
                ..wt.clone()
            };
            let (cfg, task, model) = (sh.cfg.clone(), rec.id.clone(), rec.model.clone());
            // One level: a child does its part itself.
            let delegate = rec.parent.is_none();
            if was_ready && resume.is_none() {
                return Err("Claude Code never named its conversation".into());
            }
            let launch = blocking(move || {
                let host = crate::claude::Host::from_env()?;
                let (model, resume) = (model.as_deref(), resume.as_deref());
                crate::claude::prepare(&cfg, &host, &task, &w, model, resume, delegate)
            })
            .await
            .map_err(|why| refused(sh, not_started("Claude Code", why)))?;
            checked(sh, id, &launch).await?;
            let shared = sh.clone();
            let task = rec.id.clone();
            crate::claude::spawn(launch, etx, move |completed| {
                shared.next_message(&task, completed)
            })
        }
        AgentKind::Codex => {
            let w = Worktree {
                base: start.clone(),
                ..wt.clone()
            };
            if was_ready && resume.is_none() {
                return Err("Codex never named its conversation".into());
            }
            let (cfg, task, resumes) = (sh.cfg.clone(), rec.id.clone(), resume.is_some());
            let launch = blocking(move || {
                let host = crate::claude::Host::from_env()?;
                crate::codex::prepare(&cfg, &host, &task, &w, resumes)
            })
            .await
            .map_err(|why| refused(sh, not_started("Codex", why)))?;
            checked(sh, id, &launch).await?;
            let (shared, task) = (sh.clone(), rec.id.clone());
            crate::codex::spawn(launch, rec.model.clone(), resume, etx, move |completed| {
                shared.next_message(&task, completed)
            })
        }
        ref other => return Err(format!("the {other:?} agent arrives in a later version")),
    };
    let cancelled = sh.live().get_mut(id).is_some_and(|l| {
        l.agent = Some(agent.commands.clone());
        l.messages = Some(VecDeque::new());
        l.cancelled
    });
    let mut sent = match rec.parent {
        Some(_) => format!("{}\n\n{prompt}", crate::child::BRIEF),
        None => prompt,
    };
    if let Some(m) = &merge {
        sent.push_str(&format!("\n\n{}", m.told));
    }
    if let Some(why) = unmerged {
        sent.push_str(&format!(
            "\n\n{why}\nIGris tries again on the next reply. Finish what you left undone in those \
             files; move or remove an ignored file that is in the way if it isn't needed."
        ));
    }
    if reply.is_some() {
        let note = match crate::checks::unpassed(sh, rec).await {
            Ok(None) => None,
            Ok(Some((told, note))) => {
                sent.push_str(&format!("\n\n{told}"));
                Some(note)
            }
            Err(why) => Some(format!("The agent wasn't told how your check went: {why}")),
        };
        if let Some(note) = note {
            sh.emit(id, TaskEvent::Note(note))?;
        }
    }
    let begin = if cancelled {
        // Stopped while it was being prepared: the agent ends without a prompt.
        AgentCommand::Stop
    } else {
        AgentCommand::Prompt(sent)
    };
    agent
        .commands
        .send(begin)
        .await
        .map_err(|e| e.to_string())?;

    let mut outcome = None;
    let exit_code = loop {
        let ev = erx.recv().await.ok_or_else(|| match &outcome {
            Some(TurnOutcome::Failed { message }) => message.clone(),
            _ => "the agent event stream closed before shutdown was confirmed".into(),
        })?;
        let seq = sh.emit(id, TaskEvent::Agent(ev.clone()))?;
        match ev {
            AgentEvent::Started {
                session_id: Some(s),
                ..
            } => {
                sh.store()
                    .set_agent_session(id, &s, &now())
                    .map_err(|e| e.to_string())?;
            }
            AgentEvent::Usage {
                cost_usd: Some(c),
                estimate,
                ..
            } => {
                sh.store()
                    .set_cost(id, c, estimate, &now())
                    .map_err(|e| e.to_string())?;
            }
            AgentEvent::Permission(mut req) => {
                // The folder as a real path: the agent's own is relative to its worktree.
                req.cwd = wt.path.join(&req.cwd).components().collect();
                let key = approval_key(&req)?;
                // IGris's own id: the agent's request id need not be unique.
                let card = Card {
                    id: format!("{id}:{seq}"),
                    task: id.to_owned(),
                    kind: CardKind::Permission(req.clone()),
                };
                let allowed = sh.store().is_allowed(id, &key).map_err(|e| e.to_string())?;
                if allowed {
                    let from = sh
                        .live()
                        .get(id)
                        .and_then(|l| l.remembered.get(&key).cloned())
                        .unwrap_or_else(|| "allowed".into());
                    // Opened and answered under one lock: no subscriber ever sees it open.
                    {
                        let store = sh.store();
                        store.open_card(&card, &now()).map_err(|e| e.to_string())?;
                        store
                            .answer_card(&card.id, Answer::AllowOnce, "remembered", &from, &now())
                            .map_err(|e| e.to_string())?;
                    }
                    sh.emit(
                        id,
                        TaskEvent::Note(format!("{} on card {from}.", crate::REMEMBERED)),
                    )?;
                    agent
                        .commands
                        .send(AgentCommand::Answer {
                            request_id: req.id,
                            answer: Answer::AllowOnce,
                        })
                        .await
                        .map_err(|e| e.to_string())?;
                    continue;
                }
                let mut live = sh.live();
                let l = live.get_mut(id).ok_or("the task is no longer running")?;
                let card_id = card.id.clone();
                sh.open_card(card)?;
                l.cards.insert(
                    card_id,
                    Pending {
                        request: req.id,
                        key,
                    },
                );
                sh.set_state_with_live(id, TaskState::NeedsYou, Some(l))?;
            }
            AgentEvent::Delegate { request_id, text } => {
                let (ok, text) = match crate::child::delegate(sh, rec, &start, &text) {
                    Ok(child) => (true, child),
                    Err(why) => (false, why),
                };
                let reply = AgentCommand::Reply {
                    request_id,
                    ok,
                    text,
                };
                let _ = agent.commands.send(reply).await;
            }
            AgentEvent::AwaitChild { request_id, child } => {
                if let Some((ok, text)) = crate::child::wait(sh, id, &child, &request_id).await {
                    let reply = AgentCommand::Reply {
                        request_id,
                        ok,
                        text,
                    };
                    let _ = agent.commands.send(reply).await;
                }
            }
            AgentEvent::TurnEnded { outcome: o } => {
                if rec.agent == AgentKind::Fake
                    && let Some(text) = sh.next_message(id, o == TurnOutcome::Completed)?
                {
                    agent
                        .commands
                        .send(AgentCommand::Prompt(text))
                        .await
                        .map_err(|e| e.to_string())?;
                    continue;
                }
                outcome = Some(o);
                // IGris stops the builder before it commits.
                let _ = agent.commands.send(AgentCommand::Stop).await;
            }
            AgentEvent::Exited { code } => break code,
            _ => {}
        }
    };
    crate::child::stop_all(sh, id).await;
    // The mailbox is in memory, and can hold its children's patches.
    if let Err(e) = crate::mailbox::remove(&sh.cfg.paths.runtime, id) {
        sh.emit(
            id,
            TaskEvent::Note(format!("The task's mailbox couldn't be removed: {e}")),
        )?;
    }
    // After every run, failed ones too: nothing the agent left may lead a person's git into
    // its repos. If that can't be done, nothing is committed.
    let (mut path, repo) = (wt.clone(), rec.repo.clone());
    let removed = blocking(move || {
        // The links kept are the user's: those of their commit the task was last built on.
        path.base = match merge {
            Some(m) => m.theirs,
            None => {
                let tip = igris_workspace::tip(&repo, &path.branch)?;
                igris_workspace::last_merged(&repo, &path.base, &tip)?
            }
        };
        igris_workspace::clean_after_run(&path)
    })
    .await
    .map_err(|e| format!("the cleanup after the run failed: {e}"))?;
    for p in removed {
        sh.emit(
            id,
            TaskEvent::Note(format!(
                "Removed {} after the run (a repo or a link out of the worktree).",
                p.display()
            )),
        )?;
    }
    sh.close_permission_cards(id)?;
    sh.next_message(id, false)?;
    if rec.agent == AgentKind::Claude {
        let (cfg, task) = (sh.cfg.clone(), rec.id.clone());
        blocking(move || {
            let host = crate::claude::Host::from_env()?;
            crate::claude::config_intact(&cfg, &host, &task)
        })
        .await?;
    }
    let cancelled = sh.live().get(id).is_some_and(|l| l.cancelled);
    let stopped = || {
        if !was_ready {
            return sh.set_state(id, TaskState::Stopped);
        }
        sh.emit(
            id,
            TaskEvent::Note(format!("The reply was stopped. {KEPT}")),
        )?;
        sh.set_state(id, TaskState::Ready)
    };
    match outcome {
        Some(TurnOutcome::Completed | TurnOutcome::Interrupted) | None if cancelled => stopped(),
        Some(TurnOutcome::Completed) if exit_code != Some(0) => Err(match exit_code {
            Some(code) => format!("the agent reported completion but exited with code {code}"),
            None => "the agent reported completion but exited without a success status".into(),
        }),
        Some(TurnOutcome::Completed) => {
            let path = wt.path.clone();
            // Until it's Ready, every message is part of the task's first change.
            let msg = commit_message(match reply {
                Some(r) if was_ready => &r.text,
                _ => &rec.text,
            });
            let repo = rec.repo.clone();
            let mut check = blocking(move || igris_workspace::user_check(&repo)).await?;
            if rec.parent.is_some() {
                // The check is for what lands, and that is its parent's change.
                check = None;
            }
            if let Some(c) = blocking(move || igris_workspace::commit(&path, &msg)).await? {
                // Not passed until the check says so, whatever happens in between.
                let overall = check.as_ref().map(|_| Overall::Failed);
                sh.store()
                    .set_final_commit(id, &c, overall, &now())
                    .map_err(|e| e.to_string())?;
                // Sent before Ready, so a client that sees Ready knows there is something to land.
                if let Ok(s) = sh.summary(id) {
                    let _ = sh.tx.send(CoreMsg::Task(s));
                }
                sh.emit(
                    id,
                    TaskEvent::Note(format!("Committed {c} on {}.", wt.branch)),
                )?;
                // After a reply, the old card is for the commit before it.
                crate::land::close_card(sh, id, "igris", "replaced: the reply changed the task")
                    .map_err(|(_, p)| format!("{} {}", p.what, p.why))?;
                let mut on = None;
                if let Some(check) = check {
                    let (tx, rx) = watch::channel(false);
                    if let Some(l) = sh.live().get_mut(id) {
                        // A stop that came while IGris committed.
                        tx.send_replace(l.cancelled);
                        l.check = Some(tx);
                    }
                    sh.set_state(id, TaskState::Checking)?;
                    on = crate::land::check(sh, id, check, rx).await?;
                }
                if rec.parent.is_none() {
                    show_land_card(sh, id, on).await?;
                }
            } else {
                sh.emit(
                    id,
                    TaskEvent::Note("The agent changed nothing, so there is no commit.".into()),
                )?;
                // What a run before this one committed, before it ended early, still lands.
                if reply.is_some()
                    && !was_ready
                    && rec.parent.is_none()
                    && crate::land::lacks_card(sh, id).await
                {
                    show_land_card(sh, id, None).await?;
                }
            }
            sh.set_state(id, TaskState::Ready)
        }
        Some(TurnOutcome::Interrupted) => stopped(),
        Some(TurnOutcome::Failed { message }) => Err(message),
        None => Err("the agent exited before finishing its turn".into()),
    }
}

/// Opened before Ready, so a client that sees Ready finds the card.
async fn show_land_card(
    sh: &Arc<Shared>,
    task: &str,
    passed: Option<String>,
) -> Result<(), String> {
    if let Err((code, p)) = crate::land::open_card(sh, task, passed).await
        // A conflict has its own card and note.
        && code != crate::land::CONFLICT
    {
        sh.emit(
            task,
            TaskEvent::Note(format!("No land card yet: {} {}", p.what, p.why)),
        )?;
    }
    Ok(())
}

/// Runs the check again for a Ready task whose merge has changed; the task is Ready again
/// after it, with a new land card. The caller holds `landing`, so nothing else has the task.
pub(crate) fn recheck(
    sh: &Arc<Shared>,
    rec: &TaskRecord,
    check: igris_workspace::UserCheck,
) -> Result<(), String> {
    let (tx, rx) = watch::channel(false);
    let id = rec.id.clone();
    sh.live().insert(id.clone(), Live::new(rec, Some(tx)));
    // Not passed until it is, whatever happens in between.
    let begun = sh
        .store()
        .set_overall(&id, Some(Overall::Failed), &now())
        .map_err(|e| e.to_string());
    if let Err(e) = begun.and_then(|()| sh.set_state(&id, TaskState::Checking)) {
        sh.live().remove(&id);
        return Err(e);
    }
    let sh = sh.clone();
    tokio::spawn(async move {
        let done = async {
            let on = crate::land::check(&sh, &id, check, rx).await?;
            show_land_card(&sh, &id, on).await
        };
        if let Err(why) = done.await {
            let _ = sh.emit(&id, TaskEvent::Note(format!("No land card yet: {why}")));
        }
        let _ = sh.set_state(&id, TaskState::Ready);
        sh.live().remove(&id);
        schedule(&sh);
    });
    Ok(())
}

fn commit_message(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    let mut subject: String = first.chars().take(72).collect();
    if subject.is_empty() {
        subject = "task".into();
    }
    format!("igris: {subject}\n\n{text}")
}

pub(crate) async fn blocking<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
    f: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

pub(crate) fn not_found(task: &str) -> (String, Problem) {
    (
        "no_task".into(),
        problem(
            format!("There is no task {task}."),
            "The id is unknown to this core.",
            "The Home task list shows every task's id.",
        ),
    )
}

fn not_yet(what: &str) -> (String, Problem) {
    (
        "not_yet".into(),
        problem(
            format!("{what} isn't available yet."),
            "This version of IGris doesn't have it.",
            "Update IGris when a newer version is out.",
        ),
    )
}

/// Handles one request after `hello`. Subscribe is handled by the connection.
pub async fn handle(sh: &Arc<Shared>, msg: ClientMsg) -> Reply {
    match msg {
        ClientMsg::Hello { .. } => Err((
            "hello_twice".into(),
            problem(
                "Hello was already sent.",
                "A connection says hello once.",
                "Send other requests.",
            ),
        )),
        ClientMsg::StartTask {
            repo,
            text,
            mode,
            agent,
            model,
        } => start_task(sh, repo, text, mode, agent, model),
        ClientMsg::ListTasks => {
            let all = sh.store().tasks().map_err(store_err)?;
            Ok(all
                .into_iter()
                .map(|t| {
                    let ms = sh
                        .live()
                        .get(&t.id)
                        .map(|l| l.started.elapsed().as_millis());
                    let ms = ms.map_or(0, |ms| u64::try_from(ms).unwrap_or(u64::MAX));
                    CoreMsg::Task(summary(&t, ms))
                })
                .collect())
        }
        ClientMsg::Export { task } => export(sh, &task),
        ClientMsg::Message { task, text } => message(sh, &task, text).await,
        ClientMsg::Answer { card, answer, from } => answer_card(sh, &card, answer, &from).await,
        ClientMsg::Stop { task } => stop(sh, &task).await,
        ClientMsg::Drop { task } => drop_task(sh, &task).await,
        ClientMsg::Shutdown { keep_tasks } => {
            if keep_tasks && !sh.live().is_empty() {
                return Err((
                    "tasks_running".into(),
                    problem(
                        "The core can't keep tasks running after it stops.",
                        "Tasks run inside the core.",
                        "Stop the tasks first, or shut down without keeping them.",
                    ),
                ));
            }
            sh.ending.store(true, Ordering::SeqCst);
            let agents: Vec<_> = sh.live().values().filter_map(|l| l.agent.clone()).collect();
            for a in agents {
                let _ = a.send(AgentCommand::Stop).await;
            }
            sh.shutdown.notify_one();
            Ok(vec![])
        }
        ClientMsg::Land {
            task,
            commit,
            anyway,
        } => crate::land::land(sh, &task, &commit, anyway).await,
        ClientMsg::CleanupScan | ClientMsg::CleanupRun { .. } => Err(not_yet("Cleanup")),
        ClientMsg::Subscribe { .. } => unreachable!("handled by the connection"),
    }
}

pub(crate) fn store_err(e: impl std::fmt::Display) -> (String, Problem) {
    (
        "store".into(),
        problem(
            "IGris couldn't read or write its task records.",
            e.to_string(),
            "Check that the data folder is on a local disk with free space.",
        ),
    )
}

fn not_running(task: &str) -> (String, Problem) {
    (
        "not_running".into(),
        problem(
            format!("Task {task} isn't running."),
            "Only a running task takes answers. A message also continues one that is Ready, \
             stopped, failed or interrupted.",
            "The Home task list shows its state.",
        ),
    )
}

fn start_task(
    sh: &Arc<Shared>,
    repo: std::path::PathBuf,
    text: String,
    mode: Mode,
    agent: AgentKind,
    model: Option<String>,
) -> Reply {
    if mode != Mode::Build && !crate::read_only_modes(&agent).contains(&mode) {
        return Err((
            "mode_unavailable".into(),
            problem(
                format!("{mode:?} is unavailable for this agent."),
                "IGris can't enforce this mode for the selected agent.",
                "Choose Build or an agent that supports this mode.",
            ),
        ));
    }
    if !Path::new(&repo).is_dir() {
        return Err((
            "no_repo".into(),
            problem(
                format!("{} isn't a folder.", repo.display()),
                "A task runs in a git repository.",
                "Pass the path of a git repository.",
            ),
        ));
    }
    let repo = igris_workspace::toplevel(&repo).map_err(|e| {
        (
            "not_git".into(),
            problem(
                format!("{} isn't a git repository.", repo.display()),
                e.to_string(),
                "Run `git init` and make a first commit, or pick another folder.",
            ),
        )
    })?;
    let started = enqueue(sh, |id| NewTask {
        id,
        repo: repo.clone(),
        text: text.clone(),
        mode_guessed: None,
        mode_sent: mode,
        agent: agent.clone(),
        model: model.clone(),
        tier: None,
        created_at: now(),
        parent: None,
    });
    Ok(vec![CoreMsg::Task(started.map_err(store_err)?)])
}

/// Records a new task under an id made from its text, and starts it when there is a place.
pub(crate) fn enqueue(
    sh: &Arc<Shared>,
    new: impl Fn(TaskId) -> NewTask,
) -> Result<TaskSummary, String> {
    let text = new(TaskId::new()).text;
    let mut last = None;
    for _ in 0..5 {
        let id = task_id(&text).map_err(|e| e.to_string())?;
        let inserted = sh.store().insert_task(&new(id.clone()));
        match inserted {
            Ok(()) => {
                sh.emit(&id, TaskEvent::State(TaskState::Queued))?;
                let s = sh.summary(&id)?;
                let _ = sh.tx.send(CoreMsg::Task(s.clone()));
                schedule(sh);
                return Ok(s);
            }
            Err(e) => last = Some(e), // an id collision: try another
        }
    }
    Err(last.map(|e| e.to_string()).unwrap_or_default())
}

fn export(sh: &Arc<Shared>, task: &str) -> Reply {
    let store = sh.store();
    let t = store.task(task).map_err(|_| not_found(task))?;
    let events = store.events_since(task, 0).map_err(store_err)?;
    let record = json!({
        "id": t.id, "repo": t.repo, "text": t.text, "mode_guessed": t.mode_guessed,
        "mode_sent": t.mode_sent, "agent": t.agent, "model": t.model, "tier": t.tier,
        "state": t.state, "overall": t.overall, "base_commit": t.base_commit, "branch": t.branch,
        "worktree": t.worktree, "final_commit": t.final_commit, "agent_session": t.agent_session,
        "cost_usd": t.cost_usd, "cost_estimate": t.cost_estimate, "created_at": t.created_at,
        "updated_at": t.updated_at, "ended_at": t.ended_at,
        "events": events.iter().map(|e| json!({"seq": e.seq, "at": e.at, "event": e.event})).collect::<Vec<_>>(),
    });
    Ok(vec![CoreMsg::Export {
        task: task.to_owned(),
        record,
    }])
}

async fn answer_card(sh: &Arc<Shared>, card: &str, answer: Answer, from: &str) -> Reply {
    // An automation card belongs to a Ready task, not to a running agent.
    let auto = card
        .split_once(':')
        .map(|(task, _)| sh.store().open_cards(task))
        .transpose()
        .map_err(store_err)?
        .and_then(|open| {
            open.into_iter()
                .find(|c| c.id == card && matches!(c.kind, CardKind::Automation { .. }))
        });
    if let Some(c) = auto {
        return crate::land::approve(sh, &c, answer, from);
    }
    let (task, agent) = {
        let live = sh.live();
        live.iter()
            .find(|(_, l)| l.cards.contains_key(card))
            .map(|(t, l)| (t.clone(), l.agent.clone()))
            .ok_or_else(|| {
                (
                    "no_card".into(),
                    problem(
                        format!("There is no open card {card}."),
                        "It was answered already, or its task ended.",
                        "The Home task list shows what needs you.",
                    ),
                )
            })?
    };
    let agent = agent.ok_or_else(|| not_running(&task))?;
    // Reserve capacity before taking the lock. Record the decision before the agent can act on it.
    let permit = agent.reserve().await.map_err(|_| not_running(&task))?;
    let answered = || {
        (
            "answered".into(),
            problem(
                "That card was already answered.",
                "Each card takes one answer.",
                "Nothing to do.",
            ),
        )
    };
    let recorded = {
        let mut live = sh.live();
        let l = live.get_mut(&task).ok_or_else(|| not_running(&task))?;
        let pending = l.cards.get(card).cloned().ok_or_else(answered)?;
        let state = sh.store().task(&task).map_err(store_err)?.state;
        if l.cancelled || state != TaskState::NeedsYou {
            return Err(not_running(&task));
        }
        // shortcut: "who" is the local user until remote clients exist.
        if !sh
            .store()
            .answer_card(card, answer, "user", from, &now())
            .map_err(store_err)?
        {
            return Err(answered());
        }
        // The card can't be answered again, so from here the agent gets the answer whatever
        // else fails, and the failure is reported after.
        let mut recorded = Ok(());
        if answer == Answer::AllowForTask {
            recorded = sh.store().allow(&task, &pending.key).map_err(store_err);
            if recorded.is_ok() {
                l.remembered.insert(pending.key, card.to_owned());
            }
        }
        l.cards.remove(card);
        l.cancelled = answer == Answer::DenyAndCancel;
        let _ = sh.tx.send(CoreMsg::CardClosed {
            card: card.to_owned(),
        });
        if !l.cancelled && l.cards.is_empty() {
            let running = sh.set_state_with_live(&task, TaskState::Running, Some(l));
            recorded = recorded.and(running.map_err(store_err));
        }
        permit.send(AgentCommand::Answer {
            request_id: pending.request,
            answer,
        });
        recorded
    };
    if answer == Answer::DenyAndCancel {
        let _ = agent.send(AgentCommand::Stop).await;
    }
    recorded.map(|()| vec![])
}

/// The state of a task that isn't running and that a message continues: all but Landed and
/// Dropped, whose worktree is gone.
fn continuable(state: TaskState) -> bool {
    use TaskState::{Failed, Interrupted, Ready, Stopped};
    matches!(state, Ready | Stopped | Failed | Interrupted)
}

/// To a running task, a follow-up for its next turn; to one that isn't, a reply that continues it.
async fn message(sh: &Arc<Shared>, task: &str, text: String) -> Reply {
    let state = |sh: &Shared| sh.store().task(task).map(|t| t.state);
    if state(sh).is_ok_and(continuable) {
        not_a_child(sh, task)?;
        // Never in the middle of a land or drop of the same task.
        let _guard = sh.landing.lock().await;
        let from = state(sh).map_err(store_err)?;
        if continuable(from) {
            sh.replies()
                .insert(task.to_owned(), Continue { text, from });
            if let Err(e) = sh.set_state(task, TaskState::Queued) {
                sh.replies().remove(task);
                return Err(store_err(e));
            }
            schedule(sh);
            return Ok(vec![]);
        }
    }
    let mut live = sh.live();
    let queue = live
        .get_mut(task)
        .filter(|l| !l.cancelled)
        .and_then(|l| l.messages.as_mut())
        .ok_or_else(|| not_running(task))?;
    if queue.len() >= 16 {
        return Err((
            "queue_full".into(),
            problem(
                "This task's follow-up queue is full.",
                "It already has 16 messages waiting for a turn.",
                "Wait for a queued turn to start, then send the message again.",
            ),
        ));
    }
    let seq = sh
        .emit(
            task,
            TaskEvent::Note("Queued a follow-up for the next turn.".into()),
        )
        .map_err(store_err)?;
    queue.push_back((seq, text));
    Ok(vec![])
}

/// Refuses what only a task the user started takes: a child's work is its parent's.
pub(crate) fn not_a_child(sh: &Shared, task: &str) -> Result<(), (String, Problem)> {
    let parent = sh.store().task(task).map_err(|_| not_found(task))?.parent;
    parent.map_or(Ok(()), |parent| {
        Err((
            "child_task".into(),
            problem(
                format!("Task {task} is a child task: it takes no replies and never lands itself."),
                format!("Its work goes to its parent task {parent}, which answers for it."),
                format!("Reply to {parent}, or land that one."),
            ),
        ))
    })
}

/// Takes a waiting task off the queue: as it was if it waited with a reply, else `ended`.
/// Returns its new state, or `None` if it isn't waiting.
fn take_back(sh: &Shared, task: &str, ended: TaskState) -> Result<Option<TaskState>, String> {
    let live = sh.live();
    let state = sh.store().task(task).map_err(|e| e.to_string())?.state;
    if live.contains_key(task) || state != TaskState::Queued {
        return Ok(None);
    }
    // Taken before the state is recorded, since a new reply may come right after; put back if
    // that fails, since the task is then still queued.
    let reply = sh.replies().remove(task);
    let to = reply.as_ref().map_or(ended, |r| r.from);
    if let Err(e) = sh.set_state_with_live(task, to, None) {
        if let Some(reply) = reply {
            sh.replies().entry(task.to_owned()).or_insert(reply);
        }
        return Err(e);
    }
    Ok(Some(to))
}

pub(crate) async fn stop(sh: &Arc<Shared>, task: &str) -> Reply {
    sh.store().task(task).map_err(|_| not_found(task))?;
    if take_back(sh, task, TaskState::Stopped)
        .map_err(store_err)?
        .is_some()
    {
        crate::child::ended(sh, task).await;
        return Ok(vec![]);
    }
    // Marked and read under one lock, so both are the same run's.
    let agent = sh.live().get_mut(task).map(|l| {
        if let Some(check) = &l.check {
            check.send_replace(true);
        }
        // One still being prepared stops when its agent starts.
        l.cancelled |= l.agent.is_some() || l.check.is_none();
        l.agent.clone()
    });
    match agent {
        Some(Some(a)) => {
            let _ = a.send(AgentCommand::Stop).await;
            Ok(vec![])
        }
        // Its check is told, or it stops when its agent starts.
        Some(None) => Ok(vec![]),
        // Already ended: there is nothing to stop, and stopping never fails for it.
        None => Ok(vec![]),
    }
}

async fn drop_task(sh: &Arc<Shared>, task: &str) -> Reply {
    // Never in the middle of a land of the same task.
    let _guard = sh.landing.lock().await;
    sh.store().task(task).map_err(|_| not_found(task))?;
    // One that never ran has nothing to clean up. A reply can't come back: it needs the guard.
    let waited = take_back(sh, task, TaskState::Dropped).map_err(store_err)?;
    if waited == Some(TaskState::Dropped) {
        // It waits for the guard held here.
        let (sh, task) = (sh.clone(), task.to_owned());
        tokio::spawn(async move { crate::child::ended(&sh, &task).await });
        return Ok(vec![]);
    }
    let rec = sh.store().task(task).map_err(|_| not_found(task))?;
    if sh.live().contains_key(task) {
        return Err((
            "running".into(),
            problem(
                format!("Task {task} is running."),
                "A running task can't be dropped.",
                "Stop it first.",
            ),
        ));
    }
    // One that waited to go on is dropped for good.
    if igris_store::is_end_state(rec.state) && waited.is_none() {
        return Err((
            "ended".into(),
            problem(
                format!("Task {task} already ended ({:?}).", rec.state),
                "An ended task's record stays as it is.",
                "Nothing to do.",
            ),
        ));
    }
    crate::land::close_card(sh, task, "user", "dropped")?;
    clean_up(sh, &rec).await.map_err(store_err)?;
    sh.set_state(task, TaskState::Dropped).map_err(store_err)?;
    crate::child::settle(sh, task).await;
    Ok(vec![])
}

/// Removes what a task that ends has on disk; its branch stays.
pub(crate) async fn clean_up(sh: &Shared, rec: &TaskRecord) -> Result<(), String> {
    if rec.worktree.is_some() {
        let (repo, id) = (rec.repo.clone(), rec.id.clone());
        blocking(move || igris_workspace::remove(&repo, &id)).await?;
    }
    let (cfg, id) = (sh.cfg.clone(), rec.id.clone());
    blocking(move || {
        crate::checks::remove_logs(&cfg, &id)?;
        crate::claude::remove_task_dir(&cfg, &id)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use igris_contracts::ToolKind;

    fn req(command: Option<&str>, paths: &[&str], raw: serde_json::Value) -> PermissionRequest {
        PermissionRequest {
            id: "p1".into(),
            kind: ToolKind::Execute,
            command: command.map(Into::into),
            paths: paths.iter().map(Into::into).collect(),
            cwd: ".".into(),
            network_hosts: vec![],
            raw,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_cut_off_by_the_cores_end_isnt_recorded_as_failed() {
        for ending in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let paths = crate::Paths {
                data: dir.path().join("data"),
                runtime: dir.path().join("run"),
            };
            paths.ensure().unwrap();
            let cfg = Config {
                paths,
                fake_recording: None,
                per_agent_limit: 1,
            };
            let sh = Shared::open(cfg).unwrap();
            let new = NewTask {
                id: "cut-0001".into(),
                repo: dir.path().into(),
                text: "x".into(),
                mode_guessed: None,
                mode_sent: igris_contracts::Mode::Build,
                agent: AgentKind::Fake,
                model: None,
                tier: None,
                created_at: now(),
                parent: None,
            };
            sh.store().insert_task(&new).unwrap();
            sh.ending.store(ending, Ordering::SeqCst);
            let rec = sh.store().task(&new.id).unwrap();
            // It fails: there's no repo here.
            drive(sh.clone(), rec, None).await;
            let state = sh.store().task(&new.id).unwrap().state;
            assert_eq!(state == TaskState::Failed, !ending, "{state:?}");
        }
    }

    #[test]
    fn a_separator_inside_a_field_never_joins_two_requests() {
        let key = |r| approval_key(&r).unwrap();
        assert_ne!(
            key(req(Some("a|b"), &[], json!({}))),
            key(req(Some("a"), &["b"], json!({})))
        );
        assert_ne!(
            key(req(None, &[], json!({"argv": ["a b"]}))),
            key(req(None, &[], json!({"argv": ["a", "b"]})))
        );
        // The agent's request id is routing, not part of the operation.
        let mut other_id = req(Some("ls"), &[], json!({}));
        other_id.id = "p2".into();
        assert_eq!(key(req(Some("ls"), &[], json!({}))), key(other_id));
    }
}
