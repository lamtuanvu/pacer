//! `pacer-message-turns` (layer 8): what a message does to its recipient (S5.6, the delivery
//! half of `src/messaging/turns.ts`).
//!
//! A send writes the row first (`pacer-messaging-ops`), then calls [`deliver`] in process:
//! - a settled task with a harness session queues its next turn (`queue_message_turn`, one named
//!   store transition); the attempt claims the pending messages when it launches;
//! - a running delegated task gets them as one more turn on its live session (the runner's steer
//!   mailbox, the driver's `send_turn`); an answer to its open question goes through the answer
//!   mailbox instead;
//! - anything else leaves the messages pending (`queued`, `pull`, `closed`, `cap`, ...).
//!
//! When a run ends, [`on_run_ended`] reports to the task's reader and starts the next turn for
//! messages that arrived meanwhile. [`recover`] is the restart sweep (and S5.7's seam): it starts
//! the turns a crash between insert and turn start left behind. Every path is idempotent: the
//! turn ledger, the claim per turn and the `(sender, request_id)` index make a second delivery
//! of the same message a no-op.
#![allow(clippy::result_large_err)] // CoreError is part of the public handler API by value.
mod admit;
mod bridge;
mod live;
mod run_end;

pub use bridge::NativeBridge;
pub use live::{LiveDeps, live_tick, live_tick_task};
pub use run_end::{MessageTurns, on_run_ended};

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::{ResumeError, message_turn::queue_message_turn};
use pacer_messaging_ops::{
    msg_ops::{is_closed, truthy},
    msg_writes::turn_capable,
    policy,
};
use pacer_store::{StoreError, TaskStore, awaits_answer, messages};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

/// How long a send waits for a running attempt's tracker to take a steer or an answer.
const LIVE_WAIT: Duration = Duration::from_secs(20);
/// `work.options.maxAttempts` default.
const MAX_WORK_ATTEMPTS: u64 = 3;

/// Who asks for a turn: `automatic` is the run-end report or the restart sweep, rather than
/// someone who just sent the task a message.
#[derive(Debug, Clone, Copy, Default)]
pub struct Source {
    pub automatic: bool,
    pub replay: bool,
}

pub(crate) fn store_error(error: StoreError) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

pub(crate) fn open(ctx: &Ctx) -> Result<TaskStore, CoreError> {
    TaskStore::open(&ctx.pacer_home).map_err(store_error)
}

pub(crate) fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn delivery(kind: &str) -> Value {
    json!({ "delivery": kind })
}

/// The executor that ran the task's last session (`sessionAgent`).
pub(crate) fn session_agent(t: &Value) -> Option<String> {
    t.pointer("/run/executor")
        .filter(|v| truthy(Some(v)))
        .or_else(|| t.pointer("/result/executor").filter(|v| truthy(Some(v))))
        .or_else(|| {
            t["attempts"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|a| a.get("executor"))
                .filter(|v| truthy(Some(v)))
        })
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Pacer wrote it (a nudge, or a run-end, undelivered or held report), rather than an agent or
/// a person.
fn pacer_wrote(m: &Value) -> bool {
    text(m, "from") == Some("broker")
        || (text(m, "kind") == Some("report")
            && text(m, "requestId").is_some_and(|r| {
                r.starts_with("report:") || r.starts_with("undelivered:") || r.starts_with("held:")
            }))
}

/// `waitsForAnswer`: the message goes out with the answer to the task's open question.
fn waits_for_answer(t: &Value, m: &Value) -> bool {
    let ended = t["attempts"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|a| a["endedAt"].as_f64())
        .unwrap_or(0.0);
    let settled = t["settledAt"].as_f64().unwrap_or(0.0).max(ended);
    awaits_answer(t) && (pacer_wrote(m) || m["createdAt"].as_f64().unwrap_or(0.0) < settled)
}

/// The last task in this task's chain of retries.
fn last_retry(store: &mut TaskStore, id: &str) -> Result<Option<Value>, StoreError> {
    let mut seen = vec![id.to_owned()];
    let mut last = None;
    let mut next = store
        .read(id)?
        .and_then(|t| text(&t, "retriedBy").map(str::to_owned));
    while let Some(n) = next.filter(|n| !seen.contains(n)) {
        seen.push(n.clone());
        let t = store.read(&n)?;
        next = t
            .as_ref()
            .and_then(|t| text(t, "retriedBy").map(str::to_owned));
        last = t;
    }
    Ok(last)
}

/// `replacedByRetry`: a retry took the task's place, unless the task ran again since.
fn replaced_by_retry(store: &mut TaskStore, t: &Value) -> Result<bool, StoreError> {
    let Some(retry_id) = text(t, "retriedBy") else {
        return Ok(false);
    };
    let id = text(t, "id").unwrap_or_default();
    if last_retry(store, id)?
        .as_ref()
        .is_some_and(|r| matches!(text(r, "state"), Some("queued" | "running")))
    {
        return Ok(true);
    }
    let Some(retry) = store.read(retry_id)? else {
        return Ok(true);
    };
    let started = messages::last_turn_started_at(store, id)?.unwrap_or(0.0);
    Ok(started <= retry["createdAt"].as_f64().unwrap_or(0.0))
}

/// `liveRun`: a local interactive run whose terminal remains under pacer's control.
fn interactive_run(t: &Value) -> bool {
    !truthy(t.pointer("/run/host"))
        && !truthy(t.pointer("/run/takeover"))
        && t.pointer("/takeover/state").and_then(Value::as_str) != Some("driving")
        && t.pointer("/run/dir")
            .and_then(Value::as_str)
            .is_some_and(|dir| Path::new(dir).join("interactive.json").exists())
}

/// A running attempt whose tracker can take a turn: the wrapper was launched (not only
/// reserved) and nobody is driving the session by hand (takeover, S5.9).
fn live_attempt(t: &Value) -> Option<(std::path::PathBuf, i32)> {
    if text(t, "state") != Some("running") || truthy(t.pointer("/run/host")) {
        return None;
    }
    if t.pointer("/takeover/state").and_then(Value::as_str) == Some("driving")
        || truthy(t.pointer("/run/takeover"))
    {
        return None;
    }
    let dir = t.pointer("/run/dir").and_then(Value::as_str)?;
    let pid = t.pointer("/run/pid").and_then(Value::as_i64)?;
    Some((dir.into(), i32::try_from(pid).ok()?))
}

/// `turnBlocked`: why no turn can start for this task now, or `None` when one can.
fn turn_blocked(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: Option<&Value>,
    source: Source,
) -> Result<Option<&'static str>, StoreError> {
    let Some(t) = t else {
        return Ok(Some("closed"));
    };
    if is_closed(t) {
        return Ok(Some("closed"));
    }
    let id = text(t, "id").unwrap_or_default();
    let state = text(t, "state").unwrap_or_default();
    // A live interactive run, or a running conversation, takes its messages between turns
    // (`liveTick`); an ended conversation cannot.
    if state == "running" && interactive_run(t) {
        return Ok(Some("live"));
    }
    if text(t, "interactionMode") == Some("conversation") {
        let running = state == "running" && t.pointer("/run/dir").is_some_and(Value::is_string);
        return Ok(Some(if running { "live" } else { "live_unavailable" }));
    }
    // A managed work child pulls its messages (`msg.inbox`) while it is queued or running, as
    // in TypeScript; it is never steered.
    let work = messages::is_work(store, id)?;
    if work && matches!(state, "queued" | "running") {
        return Ok(Some("pull"));
    }
    if state == "running" && live_attempt(t).is_some() {
        return Ok(Some("live"));
    }
    if matches!(state, "queued" | "running") {
        return Ok(Some("queued"));
    }
    let pending = messages::pending_for(store, &format!("task:{id}"))?;
    if pending.is_empty() {
        return Ok(Some("queued"));
    }
    if source.automatic
        && (replaced_by_retry(store, t)? || pending.iter().all(|m| waits_for_answer(t, m)))
    {
        return Ok(Some("queued"));
    }
    if session_agent(t).is_none() || !turn_capable(ctx, t) {
        return Ok(Some("no_session"));
    }
    let attempts = t["attempts"].as_array().map_or(0, Vec::len) as u64;
    if work && attempts >= work_max_attempts(store, id)? {
        return Ok(Some("cap"));
    }
    let root = messages::root_of(store, &format!("task:{id}"))?;
    if messages::turns_for_root(store, &root)? >= max_turns(ctx, &root)? {
        return Ok(Some("cap"));
    }
    Ok(None)
}

/// `effectivePolicy({root}).config.tree.max_turns`.
pub(crate) fn max_turns(ctx: &Ctx, root: &str) -> Result<i64, StoreError> {
    Ok(
        policy::effective(&mut policy::Store::new(&ctx.pacer_home), Some(root))?
            .pointer("/config/tree/max_turns")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX),
    )
}

/// `beginTurn` for a live session: whether the next turn may be typed into it now.
pub(crate) enum LiveAdmission {
    Live,
    Held(admit::Hold),
    Not,
}

/// `beginTurn` with `quiet`: the live turn is admitted fresh (`admitTurn` with `live`); a hold is
/// returned for the caller to report.
pub(crate) fn begin_live(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
) -> Result<LiveAdmission, CoreError> {
    let t = store.read(id).map_err(store_error)?;
    match turn_blocked(ctx, store, t.as_ref(), Source::default()).map_err(store_error)? {
        Some("live") => {}
        Some(_) | None => return Ok(LiveAdmission::Not),
    }
    if t.as_ref().is_none_or(|t| session_agent(t).is_none()) {
        return Ok(LiveAdmission::Not);
    }
    Ok(match admit::admit(ctx, store, id, true)? {
        None => LiveAdmission::Not,
        Some(Ok(_)) => LiveAdmission::Live,
        Some(Err(hold)) => LiveAdmission::Held(hold),
    })
}

fn work_max_attempts(store: &mut TaskStore, id: &str) -> Result<u64, StoreError> {
    let db = store.connection()?;
    let options: Option<String> = db
        .query_row(
            "SELECT options FROM work_nodes WHERE task_id=?",
            [id],
            |r| r.get(0),
        )
        .ok();
    Ok(options
        .and_then(|o| serde_json::from_str::<Value>(&o).ok())
        .and_then(|o| o["maxAttempts"].as_u64())
        .unwrap_or(MAX_WORK_ATTEMPTS))
}

/// `moveMessagesToRetry`: the retry takes the task's undelivered messages.
fn move_to_retry(ctx: &Ctx, store: &mut TaskStore, id: &str) -> Result<Option<String>, CoreError> {
    let Some(next) = last_retry(store, id).map_err(store_error)? else {
        return Ok(None);
    };
    if is_closed(&next) {
        return Ok(None);
    }
    let next_id = text(&next, "id").unwrap_or_default().to_owned();
    let root = messages::root_of(store, &format!("task:{next_id}")).map_err(store_error)?;
    let moved =
        messages::move_undelivered(store, id, &next_id, &root, ctx.now).map_err(store_error)?;
    for m in &moved {
        bridge::publish_message(ctx, m);
    }
    Ok(Some(next_id))
}

/// `deliver`: what a message does to its recipient. `message` is the message just sent, when
/// there is one (an answer to a running task's open question goes to that question).
pub fn deliver(
    ctx: &Ctx,
    to: &str,
    message: Option<&Value>,
    source: Source,
) -> Result<Value, CoreError> {
    deliver_with(ctx, to, message, source, &mut |_| {})
}

/// How many times a turn is re-checked when the task changes between the check and the queue
/// (a settle's bookkeeping, a slot release); TypeScript holds the task lock across both.
const QUEUE_TRIES: usize = 3;

/// [`deliver`], with `between` run after each check and before its queue (tests change the
/// task there).
fn deliver_with(
    ctx: &Ctx,
    to: &str,
    message: Option<&Value>,
    source: Source,
    between: &mut dyn FnMut(&mut TaskStore),
) -> Result<Value, CoreError> {
    let Some(id) = messages::task_of(to) else {
        return Ok(delivery("pull"));
    };
    let mut store = open(ctx)?;
    let t = store.read(id).map_err(store_error)?;
    if source.automatic
        && t.as_ref().is_some_and(|t| truthy(t.get("retriedBy")))
        && t.as_ref()
            .is_some_and(|t| !matches!(text(t, "state"), Some("queued" | "running")))
        && replaced_by_retry(&mut store, t.as_ref().unwrap_or(&Value::Null)).map_err(store_error)?
    {
        return match move_to_retry(ctx, &mut store, id)? {
            Some(next) => deliver(ctx, &format!("task:{next}"), None, source),
            None => Ok(delivery("closed")),
        };
    }
    let mut t = t;
    for _ in 0..QUEUE_TRIES {
        let blocked = turn_blocked(ctx, &mut store, t.as_ref(), source).map_err(store_error)?;
        let task = match (blocked, t) {
            (Some("live"), Some(t)) => return live(ctx, &mut store, &t, message),
            (Some(kind), _) => return Ok(delivery(kind)),
            (None, None) => return Ok(delivery("closed")),
            (None, Some(t)) => t,
        };
        let executor = match admit_or_hold(ctx, &mut store, id, false)? {
            Ok(executor) => executor,
            Err(held) => return Ok(held),
        };
        between(&mut store);
        if let Some(done) = start_turn(ctx, &mut store, &task, source, executor)? {
            return Ok(done);
        }
        // The task changed between the check and the queue: look again.
        t = store.read(id).map_err(store_error)?;
    }
    // Still changing: the messages stay pending for the turn that is coming or the next send.
    Ok(delivery("queued"))
}

/// `beginTurn`'s admission: policy is asked before anything starts. A hold leaves the messages
/// pending, tells their senders why, and is the delivery. Otherwise the executor the turn runs on.
fn admit_or_hold(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    live: bool,
) -> Result<Result<Option<String>, Value>, CoreError> {
    match admit::admit(ctx, store, id, live)? {
        None => Ok(Ok(None)),
        Some(Ok(executor)) => Ok(Ok(Some(executor))),
        Some(Err(hold)) => {
            admit::report_hold(ctx, id, &hold)?;
            Ok(Err(json!({"delivery": "held", "hold": hold.value()})))
        }
    }
}

/// `startTurnIfIdle` after its checks: the turn is queued on the task's own executor; the drain
/// admits it through routing and project policy like any queued task.
/// `None` when the task changed since it was read (the caller looks again).
fn start_turn(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: &Value,
    source: Source,
    admitted: Option<String>,
) -> Result<Option<Value>, CoreError> {
    let id = text(t, "id").unwrap_or_default();
    let Some(prior) = session_agent(t) else {
        return Ok(Some(delivery("no_session")));
    };
    // Admission picks the prior executor while policy allows it; another one replays the thread.
    let executor = admitted.unwrap_or_else(|| prior.clone());
    let replay = source.replay || executor != prior;
    let rev = t["rev"].as_i64().unwrap_or(0);
    match queue_message_turn(store, id, rev, &executor, replay, ctx.now) {
        Ok(_) => {
            if let Ok(Some(task)) = store.read(id) {
                bridge::publish_task(ctx, &task);
            }
            Ok(Some(delivery("turn_started")))
        }
        Err(ResumeError::Conflict { .. }) => Ok(None),
        Err(ResumeError::UnknownTask(_)) => Ok(Some(delivery("closed"))),
        Err(ResumeError::Store(e)) => Err(store_error(e)),
    }
}

/// A running attempt: an answer to its open question goes to the question; anything else is
/// steered in as one more turn on its session when its driver steers
/// ([`pacer_runner::steer::STEER_DRIVERS`]). Otherwise, or when the tracker refuses, the
/// messages stay pending and the run's end starts their turn.
fn live(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: &Value,
    message: Option<&Value>,
) -> Result<Value, CoreError> {
    let id = text(t, "id").unwrap_or_default().to_owned();
    // An interactive session takes its messages between turns (`liveTick`): policy admits the
    // live turn first, and the messages stay pending until the poll types them in.
    if text(t, "interactionMode") == Some("conversation") || interactive_run(t) {
        if session_agent(t).is_none() {
            return Ok(delivery("live_unavailable"));
        }
        return Ok(match admit_or_hold(ctx, store, &id, true)? {
            Ok(_) => delivery("live"),
            Err(held) => held,
        });
    }
    let Some((dir, pid)) = live_attempt(t) else {
        return Ok(delivery("queued"));
    };
    if let Some(m) = message.filter(|m| text(m, "kind") == Some("answer"))
        && let Some(done) = live_answer(ctx, store, &id, &dir, pid, m)?
    {
        return Ok(done);
    }
    // Without a driver that steers, the messages wait for the run's end, which starts their
    // turn (TypeScript without live typing).
    if !pacer_runner::steer::any_enabled() {
        return Ok(delivery("queued"));
    }
    // A steer types into the running session: policy admits it first, over the one executor
    // that can take it (`admitTurn` with `live`). A hold leaves the messages pending.
    if let Err(held) = admit_or_hold(ctx, store, &id, true)? {
        return Ok(held);
    }
    match pacer_runner::steer::steer_live(&dir, pid, ctx.now, LIVE_WAIT) {
        Ok(report) if report["sent"].as_u64().unwrap_or(0) > 0 => {
            if let Ok(Some(task)) = store.read(&id) {
                bridge::publish_task(ctx, &task);
            }
            Ok(json!({"delivery": "live", "turn": report["turn"]}))
        }
        Ok(_) => Ok(delivery("live")),
        Err(error) => {
            eprintln!("pacer: message turn for {id} stays pending: {error:?}");
            Ok(delivery("queued"))
        }
    }
}

/// The answer reaches the agent's open request that asks what the message replies to (the runner's
/// answer mailbox). `None` when no open request does, so the answer goes out as a turn instead.
fn live_answer(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    dir: &Path,
    pid: i32,
    m: &Value,
) -> Result<Option<Value>, CoreError> {
    let body = text(m, "body").unwrap_or_default();
    let question = match text(m, "replyTo") {
        Some(id) => messages::get(store, id).map_err(store_error)?,
        None => None,
    };
    let Some(asked) = question.as_ref().and_then(|q| text(q, "body")) else {
        return Ok(None);
    };
    let asked = pacer_runner::answer::Asked {
        text: asked,
        at: None,
    };
    match pacer_runner::answer::answer_live(dir, pid, asked, body, ctx.now, LIVE_WAIT) {
        Ok(_) => {
            let attempt = store
                .read(id)
                .ok()
                .flatten()
                .and_then(|t| t.pointer("/run/attempt").and_then(Value::as_u64))
                .unwrap_or(1);
            let turn = format!("{id}#{attempt}.answer");
            let ids = [text(m, "id").unwrap_or_default().to_owned()];
            messages::claim_by_ids(store, &format!("task:{id}"), &ids, &turn, ctx.now)
                .map_err(store_error)?;
            Ok(Some(delivery("live")))
        }
        Err(
            pacer_runner::answer::AnswerError::NoQuestion
            | pacer_runner::answer::AnswerError::Io(_),
        ) => Ok(None),
        Err(error) => {
            eprintln!("pacer: answer for {id} stays pending: {error:?}");
            Ok(Some(delivery("queued")))
        }
    }
}

/// The restart sweep: every task with pending messages gets the turn a crash between insert and
/// turn start (or a lost send) left behind. A task whose turn is queued or running reads as
/// `queued` and nothing starts twice. S5.7's broker runs this on its tick.
pub fn recover(ctx: &Ctx) -> Vec<(String, Value)> {
    let Ok(mut store) = open(ctx) else {
        return vec![];
    };
    // A queue that crashed after recording its turn left a row that would never end: a turn
    // the task does not wait for, and that claimed nothing, is removed. Recent rows may belong to
    // a queue still in progress in another process.
    for (turn, task) in messages::open_turns(&mut store, ctx.now - 60.0).unwrap_or_default() {
        let waited_for = store.read(&task).ok().flatten().is_some_and(|t| {
            t.pointer("/pendingTurn/id").and_then(Value::as_str) == Some(turn.as_str())
        });
        if !waited_for {
            let _ = messages::discard_turn(&mut store, &turn);
        }
    }
    let recipients = messages::pending_recipients(&mut store).unwrap_or_default();
    drop(store);
    recipients
        .into_iter()
        .filter_map(|to| {
            // As the broker delivers: a task waiting for an answer keeps its question, and a
            // task replaced by a retry hands its messages to the retry.
            deliver(
                ctx,
                &to,
                None,
                Source {
                    automatic: true,
                    replay: false,
                },
            )
            .ok()
            .map(|d| (to, d))
        })
        .collect()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod live_tests;
