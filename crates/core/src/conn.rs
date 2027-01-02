//! One client connection: `hello` first, then requests, each answered with its results and
//! `ok`, or an `error`. Subscriptions stream stored events, then live ones.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use igris_contracts::{Card, ClientMsg, CoreMsg, PROTO, Request, TaskId};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc};

use crate::engine::{self, Shared, problem};

/// A longer line is refused and the connection closed.
const MAX_LINE: u64 = 1 << 20;

pub async fn serve(sh: Arc<Shared>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let (out, mut out_rx) = mpsc::channel::<CoreMsg>(1024);
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let Ok(mut line) = serde_json::to_vec(&msg) else {
                continue;
            };
            line.push(b'\n');
            if write.write_all(&line).await.is_err() {
                break;
            }
        }
        let _ = write.shutdown().await;
    });

    if hello(&mut read, &out).await {
        while let Some(line) = next_line(&mut read).await {
            let req = match line
                .and_then(|l| serde_json::from_slice::<Request>(&l).map_err(|e| e.to_string()))
            {
                Ok(r) => r,
                Err(why) => {
                    let p = problem(
                        "IGris couldn't read that request.",
                        why,
                        "Send one JSON request per line.",
                    );
                    let _ = out
                        .send(CoreMsg::Error {
                            id: None,
                            code: "bad_request".into(),
                            problem: p,
                        })
                        .await;
                    break;
                }
            };
            let reply = match req.msg {
                ClientMsg::Subscribe { task, since_seq } => {
                    subscribe(&sh, task, since_seq, out.clone()).map(|()| vec![])
                }
                msg => engine::handle(&sh, msg).await,
            };
            let msgs = match reply {
                Ok(mut msgs) => {
                    msgs.push(CoreMsg::Ok { id: req.id });
                    msgs
                }
                Err((code, problem)) => vec![CoreMsg::Error {
                    id: Some(req.id),
                    code,
                    problem,
                }],
            };
            for m in msgs {
                let _ = out.send(m).await;
            }
        }
    }
    drop(out);
    let _ = writer.await;
}

/// The first request must be `hello` with our protocol version; otherwise `error`, close.
async fn hello<R: AsyncBufRead + Unpin>(read: &mut R, out: &mpsc::Sender<CoreMsg>) -> bool {
    let req = match next_line(read).await {
        Some(Ok(l)) => serde_json::from_slice::<Request>(&l).ok(),
        _ => None,
    };
    let (id, code, p) = match req {
        Some(Request {
            id,
            msg: ClientMsg::Hello { proto, .. },
        }) if proto == PROTO => {
            let _ = out
                .send(CoreMsg::Welcome {
                    proto: PROTO,
                    core_version: env!("CARGO_PKG_VERSION").into(),
                })
                .await;
            let _ = out.send(CoreMsg::Ok { id }).await;
            return true;
        }
        Some(Request {
            id,
            msg: ClientMsg::Hello { proto, .. },
        }) => (
            Some(id),
            "proto",
            problem(
                format!("This client speaks protocol {proto}; the core speaks {PROTO}."),
                "The client and the core come from different IGris versions.",
                "Stop the old core with `pkill -f \"igris core\"` (its running tasks stop too), then run `igris` again.",
            ),
        ),
        other => (
            other.map(|r| r.id),
            "hello_first",
            problem(
                "The first request wasn't hello.",
                "Every connection starts with hello and the protocol version.",
                "Send hello first.",
            ),
        ),
    };
    let _ = out
        .send(CoreMsg::Error {
            id,
            code: code.into(),
            problem: p,
        })
        .await;
    false
}

/// One line, without its newline. `None` at end of input; `Err` for an over-long line.
async fn next_line<R: AsyncBufRead + Unpin>(read: &mut R) -> Option<Result<Vec<u8>, String>> {
    let mut buf = Vec::new();
    match read.take(MAX_LINE + 1).read_until(b'\n', &mut buf).await {
        Ok(0) | Err(_) => None,
        Ok(_) if buf.len() as u64 > MAX_LINE => {
            Some(Err(format!("a request is longer than {MAX_LINE} bytes")))
        }
        Ok(_) => {
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            Some(Ok(buf))
        }
    }
}

/// Sends the open cards and the stored events after `since_seq` (of one task, or all), then
/// live messages. Subscribing to live messages first and skipping what the backlog already
/// sent means nothing is missed or sent twice.
fn subscribe(
    sh: &Arc<Shared>,
    task: Option<TaskId>,
    since_seq: u64,
    out: mpsc::Sender<CoreMsg>,
) -> Result<(), (String, igris_contracts::Problem)> {
    let mut live = sh.tx.subscribe();
    let mut backlog = Vec::new();
    let mut sent: HashMap<TaskId, u64> = HashMap::new();
    let mut cards_sent: HashSet<String> = HashSet::new();
    {
        let store = sh.store();
        let tasks = match &task {
            Some(t) => vec![
                store
                    .task(t)
                    .map_err(|_| {
                        (
                            "no_task".to_string(),
                            problem(
                                format!("There is no task {t}."),
                                "The id is unknown to this core.",
                                "The Home task list shows every task's id.",
                            ),
                        )
                    })?
                    .id,
            ],
            None => store
                .tasks()
                .map_err(|e| {
                    (
                        "store".to_string(),
                        problem(
                            "IGris couldn't read its task records.",
                            e.to_string(),
                            "Check the data folder.",
                        ),
                    )
                })?
                .into_iter()
                .map(|t| t.id)
                .collect(),
        };
        let open = match &task {
            Some(t) => store.open_cards(t),
            None => store.all_open_cards(),
        };
        let mut cards: HashMap<TaskId, Vec<Card>> = HashMap::new();
        for c in open.map_err(|e| {
            (
                "store".to_string(),
                problem(
                    "IGris couldn't read its task records.",
                    e.to_string(),
                    "Check the data folder.",
                ),
            )
        })? {
            cards.entry(c.task.clone()).or_default().push(c);
        }
        for t in tasks {
            let events = store.events_since(&t, since_seq).map_err(|e| {
                (
                    "store".to_string(),
                    problem(
                        "IGris couldn't read its task records.",
                        e.to_string(),
                        "Check the data folder.",
                    ),
                )
            })?;
            sent.insert(t.clone(), events.last().map_or(since_seq, |e| e.seq));
            // Open cards first: they are what is waiting now, and a client that meets Ready in
            // the history already holds the land card.
            for c in cards.remove(&t).unwrap_or_default() {
                cards_sent.insert(c.id.clone());
                backlog.push(CoreMsg::Card(c));
            }
            backlog.extend(events.into_iter().map(|e| CoreMsg::Event {
                task: t.clone(),
                seq: e.seq,
                at: e.at,
                event: e.event,
            }));
        }
    }
    tokio::spawn(async move {
        for m in backlog {
            if out.send(m).await.is_err() {
                return;
            }
        }
        loop {
            let msg = match live.recv().await {
                Ok(m) => m,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // shortcut: a client this far behind resubscribes; replay from the store if it happens.
                    let p = problem(
                        "This client fell behind the event stream.",
                        "It read events slower than tasks produced them.",
                        "Subscribe again from the last seq it saw.",
                    );
                    let _ = out
                        .send(CoreMsg::Error {
                            id: None,
                            code: "lagged".into(),
                            problem: p,
                        })
                        .await;
                    return;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            };
            let wanted = match &msg {
                CoreMsg::Event { task: t, seq, .. } => {
                    let first = task.as_ref().is_none_or(|x| x == t);
                    let last = sent.entry(t.clone()).or_insert(0);
                    let new = *seq > *last;
                    if first && new {
                        *last = *seq;
                    }
                    first && new
                }
                CoreMsg::Task(s) => task.as_ref().is_none_or(|x| *x == s.id),
                CoreMsg::Card(c) => {
                    task.as_ref().is_none_or(|x| *x == c.task) && cards_sent.insert(c.id.clone())
                }
                CoreMsg::CardClosed { card } => task
                    .as_ref()
                    .is_none_or(|x| card.starts_with(&format!("{x}:"))),
                // Not tied to one task in the message: for clients watching every task.
                CoreMsg::Error { id: None, code, .. } => {
                    task.is_none() && code == engine::LAUNCH_REFUSED
                }
                _ => false,
            };
            if wanted && out.send(msg).await.is_err() {
                return;
            }
        }
    });
    Ok(())
}
