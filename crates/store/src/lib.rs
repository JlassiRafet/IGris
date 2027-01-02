//! Task records in SQLite: one file, WAL, foreign keys on, schema version in `user_version`.
//! One `Store` per process, used from one blocking thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use igris_contracts::{
    AgentKind, Answer, ApprovalKey, Card, CardKind, Mode, Overall, TaskEvent, TaskId, TaskState,
    Tier, Worktree,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001.sql"),
    include_str!("../migrations/0002.sql"),
];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("could not create the database file: {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "the database has schema version {found}, this IGris knows up to {known}; it was written by a newer IGris"
    )]
    UnknownVersion { found: i64, known: i64 },
    #[error("no task {0}")]
    NoTask(TaskId),
    #[error("path is not valid UTF-8: {}", .0.display())]
    NonUtf8Path(PathBuf),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What a new task starts with; it is stored as `Queued`.
#[derive(Clone, Debug, PartialEq)]
pub struct NewTask {
    pub id: TaskId,
    pub repo: PathBuf,
    pub text: String,
    pub mode_guessed: Option<Mode>,
    pub mode_sent: Mode,
    pub agent: AgentKind,
    pub model: Option<String>,
    pub tier: Option<Tier>,
    pub created_at: String,
    /// The task whose agent starts this one, and the commit it starts from.
    pub parent: Option<(TaskId, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskRecord {
    pub id: TaskId,
    pub repo: PathBuf,
    pub text: String,
    pub mode_guessed: Option<Mode>,
    pub mode_sent: Mode,
    pub agent: AgentKind,
    pub model: Option<String>,
    pub tier: Option<Tier>,
    pub state: TaskState,
    pub overall: Option<Overall>,
    pub base_commit: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<PathBuf>,
    pub final_commit: Option<String>,
    pub agent_session: Option<String>,
    pub cost_usd: Option<f64>,
    pub cost_estimate: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    pub ended_at: Option<String>,
    pub parent: Option<TaskId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredEvent {
    pub seq: u64,
    pub at: String,
    pub event: TaskEvent,
}

const END_STATES: [TaskState; 5] = [
    TaskState::Landed,
    TaskState::Dropped,
    TaskState::Failed,
    TaskState::Stopped,
    TaskState::Interrupted,
];

pub fn is_end_state(s: TaskState) -> bool {
    END_STATES.contains(&s)
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens or creates the database and brings the schema up to date. A schema newer than
    /// this build knows is an error, never a downgrade.
    pub fn open(path: &Path) -> Result<Store> {
        create_private(path)?;
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
        debug_assert_eq!(mode, "wal");
        // WAL + NORMAL: never corrupt or half-written, and an IGris crash loses nothing; a power
        // loss or OS crash may roll back the last commits. FULL would fsync every agent event.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    pub fn insert_task(&self, t: &NewTask) -> Result<()> {
        let repo = utf8(&t.repo)?;
        let (parent, base) = t.parent.clone().unzip();
        self.conn.execute(
            "INSERT INTO repos (path) VALUES (?1) ON CONFLICT (path) DO NOTHING",
            [repo],
        )?;
        self.conn.execute(
            "INSERT INTO tasks (id, repo_id, text, mode_guessed, mode_sent, agent, model, tier,
                                state, created_at, updated_at, parent_id, base_commit)
             VALUES (?1, (SELECT id FROM repos WHERE path = ?2), ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10,
                     ?11, ?12)",
            params![
                t.id,
                repo,
                t.text,
                t.mode_guessed.as_ref().map(text).transpose()?,
                text(&t.mode_sent)?,
                text(&t.agent)?,
                t.model,
                t.tier.as_ref().map(text).transpose()?,
                text(&TaskState::Queued)?,
                t.created_at,
                parent,
                base,
            ],
        )?;
        Ok(())
    }

    pub fn task(&self, id: &str) -> Result<TaskRecord> {
        self.conn
            .query_row(&format!("{TASK_SELECT} WHERE t.id = ?1"), [id], task_row)
            .optional()?
            .ok_or_else(|| StoreError::NoTask(id.to_owned()))?
    }

    /// All tasks, oldest first.
    pub fn tasks(&self) -> Result<Vec<TaskRecord>> {
        let mut st = self
            .conn
            .prepare(&format!("{TASK_SELECT} ORDER BY t.created_at, t.id"))?;
        let rows = st.query_map([], task_row)?;
        rows.map(|r| r?).collect()
    }

    /// The tasks `id`'s agent started, oldest first.
    pub fn children(&self, id: &str) -> Result<Vec<TaskRecord>> {
        let mut st = self.conn.prepare(&format!(
            "{TASK_SELECT} WHERE t.parent_id = ?1 ORDER BY t.created_at, t.id"
        ))?;
        let rows = st.query_map([id], task_row)?;
        rows.map(|r| r?).collect()
    }

    /// Sets the state; an end state also sets `ended_at`, which a task that goes on after
    /// it ended loses again.
    pub fn set_state(&self, id: &str, state: TaskState, at: &str) -> Result<()> {
        let ended = is_end_state(state).then_some(at);
        self.update(
            id,
            "UPDATE tasks SET state = ?2, updated_at = ?3,
             ended_at = CASE WHEN ?4 IS NULL THEN NULL ELSE COALESCE(ended_at, ?4) END WHERE id = ?1",
            params![id, text(&state)?, at, ended],
        )
    }

    pub fn set_worktree(&self, id: &str, wt: &Worktree, at: &str) -> Result<()> {
        self.update(
            id,
            "UPDATE tasks SET worktree = ?2, branch = ?3, base_commit = ?4, updated_at = ?5 WHERE id = ?1",
            params![id, utf8(&wt.path)?, wt.branch, wt.base, at],
        )
    }

    /// `overall` belongs to the commit, so both change together: a new commit never keeps
    /// the last one's result.
    pub fn set_final_commit(
        &self,
        id: &str,
        commit: &str,
        overall: Option<Overall>,
        at: &str,
    ) -> Result<()> {
        self.update(
            id,
            "UPDATE tasks SET final_commit = ?2, overall = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, commit, overall.as_ref().map(text).transpose()?, at],
        )
    }

    pub fn set_overall(&self, id: &str, overall: Option<Overall>, at: &str) -> Result<()> {
        self.update(
            id,
            "UPDATE tasks SET overall = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, overall.as_ref().map(text).transpose()?, at],
        )
    }

    pub fn set_agent_session(&self, id: &str, session: &str, at: &str) -> Result<()> {
        self.update(
            id,
            "UPDATE tasks SET agent_session = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, session, at],
        )
    }

    pub fn set_cost(&self, id: &str, cost_usd: f64, estimate: bool, at: &str) -> Result<()> {
        self.update(
            id,
            "UPDATE tasks SET cost_usd = ?2, cost_estimate = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, cost_usd, estimate, at],
        )
    }

    fn update(&self, id: &str, sql: &str, p: impl rusqlite::Params) -> Result<()> {
        match self.conn.execute(sql, p)? {
            0 => Err(StoreError::NoTask(id.to_owned())),
            _ => Ok(()),
        }
    }

    /// Appends an event and returns its `seq`: 1, 2, 3… per task, in one statement.
    pub fn append_event(&self, task: &str, at: &str, event: &TaskEvent) -> Result<u64> {
        let body = serde_json::to_value(event)?;
        let kind = body["type"].as_str().unwrap_or_default().to_owned();
        Ok(self.conn.query_row(
            "INSERT INTO events (task_id, seq, at, kind, body)
             SELECT ?1, COALESCE(MAX(seq), 0) + 1, ?2, ?3, ?4 FROM events WHERE task_id = ?1
             RETURNING seq",
            params![task, at, kind, body.to_string()],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// Events with `seq > since_seq`, in `seq` order.
    pub fn events_since(&self, task: &str, since_seq: u64) -> Result<Vec<StoredEvent>> {
        let mut st = self.conn.prepare(
            "SELECT seq, at, body FROM events WHERE task_id = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        // seq starts at 1, so a since_seq beyond i64 simply matches nothing.
        let since = i64::try_from(since_seq).unwrap_or(i64::MAX);
        let rows = st.query_map(params![task, since], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|r| {
            let (seq, at, body) = r?;
            Ok(StoredEvent {
                seq,
                at,
                event: serde_json::from_str(&body)?,
            })
        })
        .collect()
    }

    pub fn open_card(&self, card: &Card, opened_at: &str) -> Result<()> {
        let body = serde_json::to_value(&card.kind)?;
        self.conn.execute(
            "INSERT INTO cards (id, task_id, kind, body, opened_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                card.id,
                card.task,
                body["type"].as_str(),
                body.to_string(),
                opened_at
            ],
        )?;
        Ok(())
    }

    /// Records the answer once. Returns false when the card is unknown or already answered,
    /// so a replayed answer changes nothing.
    pub fn answer_card(
        &self,
        id: &str,
        answer: Answer,
        by: &str,
        from: &str,
        at: &str,
    ) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE cards SET answer = ?2, answered_by = ?3, answered_from = ?4, answered_at = ?5
             WHERE id = ?1 AND answer IS NULL",
            params![id, text(&answer)?, by, from, at],
        )?;
        Ok(n == 1)
    }

    /// Records a denial by IGris for a task's permission cards once its agent is gone.
    /// Returns their ids.
    pub fn close_permission_cards(&self, task: &str, at: &str) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "UPDATE cards SET answer = ?1, answered_by = 'igris',
                    answered_from = 'agent ended', answered_at = ?2
             WHERE task_id = ?3 AND kind = 'permission' AND answer IS NULL
             RETURNING id",
        )?;
        Ok(st
            .query_map(params![text(&Answer::Deny)?, at, task], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Unanswered cards of one task, oldest first.
    pub fn open_cards(&self, task: &str) -> Result<Vec<Card>> {
        let mut st = self.conn.prepare(
            "SELECT id, body FROM cards WHERE task_id = ?1 AND answer IS NULL ORDER BY opened_at, rowid",
        )?;
        let rows = st.query_map([task], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, body) = r?;
            let kind: CardKind = serde_json::from_str(&body)?;
            Ok(Card {
                id,
                task: task.to_owned(),
                kind,
            })
        })
        .collect()
    }

    /// Every task's unanswered cards, oldest first. One read: asking task by task reads the
    /// whole table for each.
    pub fn all_open_cards(&self) -> Result<Vec<Card>> {
        let mut st = self.conn.prepare(
            "SELECT id, task_id, body FROM cards WHERE answer IS NULL ORDER BY opened_at, rowid",
        )?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?)))?;
        rows.map(|r| {
            let (id, task, body) = r?;
            let kind: CardKind = serde_json::from_str(&body)?;
            Ok(Card { id, task, kind })
        })
        .collect()
    }

    /// Answered cards of one task, oldest first, with the answer and who gave it.
    pub fn answered_cards(&self, task: &str) -> Result<Vec<(Card, Answer, String)>> {
        let mut st = self.conn.prepare(
            "SELECT id, body, answer, answered_by FROM cards
             WHERE task_id = ?1 AND answer IS NOT NULL ORDER BY opened_at, rowid",
        )?;
        let rows = st.query_map([task], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        rows.map(|r| {
            let (id, body, answer, by) = r?;
            let card = Card {
                id,
                task: task.to_owned(),
                kind: serde_json::from_str(&body)?,
            };
            Ok((card, parse(&answer)?, by.unwrap_or_default()))
        })
        .collect()
    }

    /// Remembers an "allow for this task" answer for this exact key.
    pub fn allow(&self, task: &str, key: &ApprovalKey) -> Result<()> {
        self.conn.execute(
            "INSERT INTO allowed (task_id, key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![task, key.0],
        )?;
        Ok(())
    }

    pub fn is_allowed(&self, task: &str, key: &ApprovalKey) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM allowed WHERE task_id = ?1 AND key = ?2)",
            params![task, key.0],
            |r| r.get(0),
        )?)
    }

    /// At core start: every task not in an end state becomes `Interrupted`, except Ready,
    /// which runs nothing and keeps its land card, and a task that was Ready before a reply or
    /// was being checked, which goes back to Ready. Returns the interrupted ids.
    pub fn recover(&self, at: &str) -> Result<Vec<TaskId>> {
        let tx = self.conn.unchecked_transaction()?;
        let interrupted = text(&TaskState::Interrupted)?;
        let ends = END_STATES.iter().map(text).collect::<Result<Vec<_>>>()?;
        // The agent's work is committed before the check, so only the check was lost.
        let checking = tx
            .prepare("UPDATE tasks SET state = ?1, updated_at = ?2 WHERE state = ?3 RETURNING id")?
            .query_map(
                params![text(&TaskState::Ready)?, at, text(&TaskState::Checking)?],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<TaskId>>>()?;
        for task in checking {
            let note = "IGris stopped before your check was done, so it hasn't passed.";
            self.append_event(&task, at, &TaskEvent::Note(note.into()))?;
            self.append_event(&task, at, &TaskEvent::State(TaskState::Ready))?;
        }
        // A task that was Ready before was working on a reply, and still has what it had.
        let ready = tx
            .prepare(
                "UPDATE tasks SET state = ?1, updated_at = ?2 
                 WHERE state NOT IN (?1, ?3, ?4, ?5, ?6, ?7) AND EXISTS (
                     SELECT 1 FROM events WHERE task_id = tasks.id AND kind = 'state'
                     AND json_extract(body, '$.data') = ?1) RETURNING id",
            )?
            .query_map(
                params![
                    text(&TaskState::Ready)?,
                    at,
                    ends[0],
                    ends[1],
                    ends[2],
                    ends[3],
                    ends[4]
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<TaskId>>>()?;
        for task in ready {
            let note = "IGris stopped before the reply was done. Send it again to continue.";
            self.append_event(&task, at, &TaskEvent::Note(note.into()))?;
            self.append_event(&task, at, &TaskEvent::State(TaskState::Ready))?;
        }
        let ids = tx
            .prepare(
                "UPDATE tasks SET state = ?1, updated_at = ?2, ended_at = ?2
             WHERE state NOT IN (?3, ?4, ?5, ?6, ?7, ?8) RETURNING id",
            )?
            .query_map(
                params![
                    interrupted,
                    at,
                    ends[0],
                    ends[1],
                    ends[2],
                    ends[3],
                    ends[4],
                    text(&TaskState::Ready)?
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<TaskId>>>()?;

        // Older cores recorded only the task row. Close any orphaned requests and use the
        // original interruption time when restoring the missing event.
        tx.execute(
            "UPDATE cards SET answer = ?1, answered_by = 'igris', answered_from = 'interrupted',
                    answered_at = tasks.ended_at FROM tasks
             WHERE cards.task_id = tasks.id AND tasks.state = ?2 AND cards.answer IS NULL",
            params![text(&Answer::Deny)?, interrupted],
        )?;
        // No agent survives a restart, so a permission card left on an ended task is closed too.
        tx.execute(
            "UPDATE cards SET answer = ?1, answered_by = 'igris', answered_from = 'agent ended',
                    answered_at = ?2 WHERE kind = 'permission' AND answer IS NULL",
            params![text(&Answer::Deny)?, at],
        )?;
        let event = TaskEvent::State(TaskState::Interrupted);
        let missing = tx
            .prepare(
                "SELECT id, ended_at FROM tasks WHERE state = ?1 AND
             (SELECT json_extract(body, '$.data') FROM events WHERE task_id = tasks.id
              AND kind = 'state' ORDER BY seq DESC LIMIT 1) IS NOT ?1",
            )?
            .query_map([&interrupted], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (task, ended_at) in missing {
            self.append_event(&task, &ended_at, &event)?;
        }
        tx.commit()?;
        Ok(ids)
    }
}

/// Creates the file owner-only before SQLite opens it; SQLite gives `-wal` and `-shm` the
/// same mode.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).map(drop)
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let known = MIGRATIONS.len() as i64;
    let found: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if !(0..=known).contains(&found) {
        return Err(StoreError::UnknownVersion { found, known });
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(found as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

const TASK_SELECT: &str = "SELECT t.id, r.path, t.text, t.mode_guessed, t.mode_sent, t.agent,
    t.model, t.tier, t.state, t.overall, t.base_commit, t.branch, t.worktree, t.final_commit,
    t.agent_session, t.cost_usd, t.cost_estimate, t.created_at, t.updated_at, t.ended_at,
    t.parent_id
    FROM tasks t JOIN repos r ON r.id = t.repo_id";

/// Outer error: SQLite; inner: a stored value that doesn't parse.
fn task_row(r: &Row) -> rusqlite::Result<Result<TaskRecord>> {
    let opt = |i: usize| r.get::<_, Option<String>>(i);
    let parsed = (|| {
        Ok(TaskRecord {
            id: r.get(0)?,
            repo: PathBuf::from(r.get::<_, String>(1)?),
            text: r.get(2)?,
            mode_guessed: opt(3)?.map(|s| parse(&s)).transpose()?,
            mode_sent: parse(&r.get::<_, String>(4)?)?,
            agent: parse(&r.get::<_, String>(5)?)?,
            model: opt(6)?,
            tier: opt(7)?.map(|s| parse(&s)).transpose()?,
            state: parse(&r.get::<_, String>(8)?)?,
            overall: opt(9)?.map(|s| parse(&s)).transpose()?,
            base_commit: opt(10)?,
            branch: opt(11)?,
            worktree: opt(12)?.map(PathBuf::from),
            final_commit: opt(13)?,
            agent_session: opt(14)?,
            cost_usd: r.get(15)?,
            cost_estimate: r.get(16)?,
            created_at: r.get(17)?,
            updated_at: r.get(18)?,
            ended_at: opt(19)?,
            parent: opt(20)?,
        })
    })();
    match parsed {
        Err(StoreError::Sqlite(e)) => Err(e),
        other => Ok(other),
    }
}

/// A value as a column: unit enums as their plain name (`build`), others as JSON.
fn text<T: Serialize>(v: &T) -> Result<String> {
    Ok(match serde_json::to_value(v)? {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    })
}

fn parse<T: DeserializeOwned>(s: &str) -> Result<T> {
    Ok(if s.starts_with('{') {
        serde_json::from_str(s)?
    } else {
        serde_json::from_value(serde_json::Value::String(s.to_owned()))?
    })
}

fn utf8(p: &Path) -> Result<&str> {
    p.to_str()
        .ok_or_else(|| StoreError::NonUtf8Path(p.to_owned()))
}
