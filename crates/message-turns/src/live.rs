//! `liveTick` (`src/messaging/live.ts`): messages for a live interactive session (a conversation
//! or an interactive delegated task) are typed into its terminal between turns.
//!
//! One poll of a live run either finishes the in-flight live turn (the agent ended it: its last
//! reply is reported to the parent and the other senders, as a run-end report does) or, while the
//! agent is idle and nobody but pacer's own viewer holds the terminal, admits the next turn
//! (`admitTurn` with `live`, quiet: a hold is reported by the poll itself), claims the pending
//! messages and types them in. Messages are never dropped: a failed delivery that typed nothing
//! puts them back to pending; one that failed after typing started keeps them delivered and
//! records `liveError` instead of typing them twice.
use crate::{
    LiveAdmission, admit, begin_live, bridge, max_turns, open, run_end, store_error, text,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockError, LockOptions, with_lock},
};
use pacer_lifecycle::message_turn::render_live_prompt;
use pacer_messaging_ops::msg_ops::{is_closed, truthy};
use pacer_session_host::{
    hook::transcript_report,
    type_in::{PACER_CONTROLLER, TypeResult, TypeTiming, type_into_session},
};
use pacer_sessions::{
    agents::conversation_activity,
    dirs::session_socket,
    run::{RunState, read_run},
};
use pacer_store::{TaskFilter, TaskStore, messages};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::Write,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::Duration,
};

/// Larger bodies go to a run-dir file and only a short prompt is typed.
const INLINE_BYTES: usize = 32 * 1024;
const NO_REPLY: &str = "The agent ended its turn without a reply.";

/// What a poll reads and waits with; tests replace the run state and the delays.
pub struct LiveDeps {
    pub timing: TypeTiming,
    pub read_state: fn(&Path) -> RunState,
}

impl Default for LiveDeps {
    fn default() -> Self {
        Self {
            timing: TypeTiming::default(),
            read_state: read_run,
        }
    }
}

/// Tasks whose poll is running in this process (the file lock covers other processes).
static IN_FLIGHT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn run_dir(t: &Value) -> Option<PathBuf> {
    t.pointer("/run/dir")
        .and_then(Value::as_str)
        .map(Into::into)
}

/// A local run whose terminal pacer may type into: not a remote run, not taken over.
fn typable(t: &Value) -> bool {
    !truthy(t.pointer("/run/host"))
        && !truthy(t.pointer("/run/takeover"))
        && t.pointer("/takeover/state").and_then(Value::as_str) != Some("driving")
}

/// The service's poll (every two seconds, as the supervisor's): every running interactive task
/// with something to do gets its own short-lived poll thread, so a slow agent never holds up the
/// loop. A task whose poll is still running is skipped.
pub fn live_tick(ctx: &Ctx) {
    let Ok(mut store) = open(ctx) else {
        return;
    };
    let running = store
        .list(&TaskFilter {
            states: Some(&["running"]),
            ..Default::default()
        })
        .unwrap_or_default();
    for t in running {
        let (Some(id), Some(dir)) = (text(&t, "id"), run_dir(&t)) else {
            continue;
        };
        if !typable(&t) || !dir.join("interactive.json").exists() {
            continue;
        }
        let waiting = !truthy(t.get("liveTurn"))
            && !truthy(t.get("liveBlocked"))
            && messages::pending_count(&mut store, &format!("task:{id}")).unwrap_or(0) == 0;
        if waiting || !IN_FLIGHT.lock().is_ok_and(|mut s| s.insert(id.to_owned())) {
            continue;
        }
        let (ctx, id) = (ctx.at_now(), id.to_owned());
        // Dropped with the thread's closure, so a panic or a failed spawn frees the task too.
        let flight = InFlight(id.clone());
        let _ = std::thread::Builder::new()
            .name(format!("live-{id}"))
            .spawn(move || {
                let _flight = flight;
                if let Err(error) = live_tick_task(&ctx, &id, &LiveDeps::default()) {
                    eprintln!(
                        "pacer: live messages for {id} stay pending: {}",
                        error.message
                    );
                }
            });
    }
}

/// A task's entry in [`IN_FLIGHT`], removed on drop.
struct InFlight(String);

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Ok(mut set) = IN_FLIGHT.lock() {
            set.remove(&self.0);
        }
    }
}

/// `liveTick`: one claim at a time per task (a lock that is held means another poll is on it).
pub fn live_tick_task(ctx: &Ctx, id: &str, deps: &LiveDeps) -> Result<(), CoreError> {
    let options = LockOptions {
        timeout: Duration::ZERO,
        stale: Duration::from_secs(10 * 60),
    };
    match with_lock(ctx, &format!("msg-live-{id}"), options, || {
        locked(ctx, id, deps)
    }) {
        Ok(done) => done,
        // Another poll holds the task: it is on it.
        Err(LockError::Timeout(_)) => Ok(()),
        Err(other) => Err(CoreError::new(Code::Internal, other.to_string())),
    }
}

fn status_mtime(dir: &Path) -> f64 {
    std::fs::metadata(dir.join("session-status.json"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn report_status(s: &RunState) -> Option<&str> {
    s.report.as_ref().and_then(|r| r["status"].as_str())
}

/// Between turns: a delegated agent ended its turn; a conversation is also ready while it waits
/// for input.
fn between_turns(t: &Value, s: &RunState) -> bool {
    if text(t, "interactionMode") == Some("conversation") {
        return matches!(conversation_activity(s), "idle" | "waiting");
    }
    report_status(s) == Some("turn-ended")
}

/// Fresh run activity and control: the agent is still between turns and nobody but pacer's own
/// viewer holds the terminal.
fn still_between_turns(ctx: &Ctx, id: &str, dir: &Path, deps: &LiveDeps) -> bool {
    let Some(t) = open(ctx).ok().and_then(|mut s| s.read(id).ok().flatten()) else {
        return false;
    };
    let s = (deps.read_state)(dir);
    run_dir(&t).as_deref() == Some(dir)
        && !truthy(t.get("liveTurn"))
        && typable(&t)
        && s.alive
        && s.interactive == Some(true)
        && s.controller
            .as_deref()
            .is_none_or(|c| c == PACER_CONTROLLER)
        && between_turns(&t, &s)
}

/// A run's planner task takes input only as engine-created answers, and native planner turns are
/// never interactive: nothing is typed into one.
fn planner_task(store: &mut TaskStore, t: &Value) -> bool {
    text(t, "kind") == Some("orchestrate")
        && store.connection().is_ok_and(|db| {
            db.query_row(
                "SELECT 1 FROM workflow_runs WHERE orchestrator_task_id=?",
                [text(t, "id").unwrap_or_default()],
                |_| Ok(()),
            )
            .is_ok()
        })
}

fn set_blocked(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: &Value,
    blocked: bool,
) -> Result<(), CoreError> {
    if blocked == (t["liveBlocked"] == "viewer") {
        return Ok(());
    }
    store
        .update_current(text(t, "id").unwrap_or_default(), ctx.now, |x| {
            if blocked {
                x["liveBlocked"] = json!("viewer");
            } else if let Some(m) = x.as_object_mut() {
                m.remove("liveBlocked");
            }
            Ok(())
        })
        .map(drop)
        .map_err(store_error)
}

/// `updateTask` on the live fields: `set` writes, the listed keys are dropped.
fn mark(
    ctx: &Ctx,
    store: &mut TaskStore,
    id: &str,
    set: Vec<(&str, Value)>,
    drop_keys: &[&str],
) -> Result<(), CoreError> {
    store
        .update_current(id, ctx.now, |x| {
            if let Some(m) = x.as_object_mut() {
                for (k, v) in set {
                    m.insert(k.into(), v);
                }
                for k in drop_keys {
                    m.remove(*k);
                }
            }
            Ok(())
        })
        .map(drop)
        .map_err(store_error)
}

/// How a typed delivery failed: before anything was sent, or with input that may have arrived.
enum Failure {
    Plain(String),
    Input(String),
}

fn locked(ctx: &Ctx, id: &str, deps: &LiveDeps) -> Result<(), CoreError> {
    let mut store = open(ctx)?;
    let Some(t) = store.read(id).map_err(store_error)? else {
        return Ok(());
    };
    let Some(dir) = run_dir(&t) else {
        return Ok(());
    };
    let s = (deps.read_state)(&dir);
    if !typable(&t) || s.interactive != Some(true) || !s.alive {
        return Ok(());
    }
    let now = ctx.at_now();
    if truthy(t.get("liveTurn")) {
        if report_status(&s) == Some("turn-ended")
            && status_mtime(&dir) > t["liveTurn"]["statusAt"].as_f64().unwrap_or(0.0)
        {
            finish_live_turn(&now, &mut store, &t)?;
        }
        return Ok(());
    }
    if planner_task(&mut store, &t) {
        return Ok(());
    }
    let to = format!("task:{id}");
    let waiting = messages::pending_for(&mut store, &to).map_err(store_error)?;
    if is_closed(&t) || waiting.is_empty() {
        return set_blocked(&now, &mut store, &t, false);
    }
    if !between_turns(&t, &s) {
        return Ok(());
    }
    if s.controller.is_some() {
        return set_blocked(&now, &mut store, &t, true);
    }
    // Admission is fresh at the point the live driver claims the next turn, including broker
    // nudges. A refusal after the message was admitted at send time is reported once per
    // pending set; the messages stay pending.
    match begin_live(&now, &mut store, id)? {
        LiveAdmission::Live => {}
        LiveAdmission::Held(hold) => return admit::report_hold(&now, id, &hold),
        LiveAdmission::Not => return Ok(()),
    }
    // Admission may have awaited a plugin while the agent started another turn or a viewer
    // took over.
    if !still_between_turns(&now, id, &dir, deps) {
        return Ok(());
    }
    let root = messages::root_of(&mut store, &to).map_err(store_error)?;
    if messages::turns_for_root(&mut store, &root).map_err(store_error)?
        >= max_turns(&now, &root).map_err(store_error)?
    {
        return Ok(());
    }
    let turn = format!(
        "{id}#live.{}",
        messages::turns_for_task(&mut store, id).map_err(store_error)? + 1
    );
    let claimed = messages::claim_pending(&mut store, &to, &turn, now.now).map_err(store_error)?;
    if claimed.is_empty() {
        return Ok(());
    }
    for m in &claimed {
        bridge::publish_message(ctx, m);
    }
    let status_at = status_mtime(&dir);
    let typed = deliver(&now, &mut store, &t, &claimed, &turn, &dir, deps);
    match typed {
        Ok(TypeResult::Typed) => {}
        Ok(TypeResult::Busy) => return release(ctx, &mut store, &turn, &claimed),
        Ok(TypeResult::Refused(_)) => {
            release(ctx, &mut store, &turn, &claimed)?;
            return set_blocked(&now, &mut store, &t, true);
        }
        Ok(TypeResult::Pending(reason)) => {
            // Unsent human input in the agent: the messages stay pending and the next poll retries.
            release(ctx, &mut store, &turn, &claimed)?;
            let error = json!({"at": now.now, "message": format!("Not delivered: {reason}")});
            return mark(
                &now,
                &mut store,
                id,
                vec![("liveError", error)],
                &["liveBlocked"],
            );
        }
        Err(Failure::Input(message)) => {
            // The input may already be in the agent: never silently resend it. The turn ends so
            // its id is not claimed again.
            let row = messages::TurnRow {
                id: &turn,
                task_id: id,
                root_id: &root,
                at: now.now,
            };
            messages::record_turn(&mut store, &row).map_err(store_error)?;
            messages::end_turn(&mut store, &turn, "input-failed", now.now).map_err(store_error)?;
            let error = json!({"at": now.now, "message":
                format!("Delivery may have reached the agent and was not resent: {message}")});
            return mark(
                &now,
                &mut store,
                id,
                vec![("liveError", error)],
                &["liveBlocked"],
            );
        }
        Err(Failure::Plain(message)) => {
            release(ctx, &mut store, &turn, &claimed)?;
            let error = json!({"at": now.now, "message": message});
            return mark(
                &now,
                &mut store,
                id,
                vec![("liveError", error)],
                &["liveBlocked"],
            );
        }
    }
    let row = messages::TurnRow {
        id: &turn,
        task_id: id,
        root_id: &root,
        at: now.now,
    };
    messages::record_turn(&mut store, &row).map_err(store_error)?;
    let live = json!({"id": turn, "at": now.now, "statusAt": status_at});
    mark(
        &now,
        &mut store,
        id,
        vec![("liveTurn", live)],
        &["liveBlocked", "liveError"],
    )
}

/// The prompt, written to a run-dir file when it is large, then typed in.
fn deliver(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: &Value,
    claimed: &[Value],
    turn: &str,
    dir: &Path,
    deps: &LiveDeps,
) -> Result<TypeResult, Failure> {
    let id = text(t, "id").unwrap_or_default();
    let mut body =
        render_live_prompt(store, t, claimed).map_err(|e| Failure::Plain(e.to_string()))?;
    if body.len() > INLINE_BYTES {
        let path = spill(dir, turn, &body).map_err(|e| Failure::Plain(e.to_string()))?;
        body = format!(
            "Read the new messages in {} and respond to them.",
            serde_json::to_string(&path.display().to_string()).unwrap_or_default()
        );
    }
    let mut idle = || still_between_turns(ctx, id, dir, deps);
    type_into_session(&session_socket(dir), &body, &deps.timing, &mut idle).map_err(|e| {
        if e.input_attempted {
            Failure::Input(e.message)
        } else {
            Failure::Plain(e.message)
        }
    })
}

/// The long body in `messages-<turn>.md` under the run directory, written whole or not at all.
fn spill(dir: &Path, turn: &str, body: &str) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let name: String = turn
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("messages-{name}.md"));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temporary = dir.join(format!(
        "messages-{name}.md.{:x}.{nonce:x}.tmp",
        std::process::id()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(e);
    }
    Ok(path)
}

/// A turn that typed nothing puts its messages back to pending and tells clients.
fn release(
    ctx: &Ctx,
    store: &mut TaskStore,
    turn: &str,
    claimed: &[Value],
) -> Result<(), CoreError> {
    messages::release_turn(store, turn).map_err(store_error)?;
    for m in claimed {
        if let Ok(Some(back)) = messages::get(store, text(m, "id").unwrap_or_default()) {
            bridge::publish_message(ctx, &back);
        }
    }
    Ok(())
}

/// `reportReader` (`src/messaging/turns.ts`): the task's `origin`, and none for a managed work
/// child or a task without one. Unlike a run-end report, there is no fallback to the person or
/// the planner.
fn live_reader(store: &mut TaskStore, t: &Value) -> Result<Option<String>, CoreError> {
    if run_end::work_parent(store, text(t, "id").unwrap_or_default())?.is_some() {
        return Ok(None);
    }
    Ok(text(t, "origin").map(str::to_owned))
}

/// `finishLiveTurn`: the live turn ended: report the agent's last reply to the parent and to the
/// other senders, as a run-end report does, then end the turn. A report the agent already sent
/// to the parent replaces the parent's copy.
pub(crate) fn finish_live_turn(
    ctx: &Ctx,
    store: &mut TaskStore,
    t: &Value,
) -> Result<(), CoreError> {
    let (Some(live), Some(dir), Some(id)) = (
        t.get("liveTurn").filter(|l| l.is_object()),
        run_dir(t),
        text(t, "id"),
    ) else {
        return Ok(());
    };
    let turn = text(live, "id").unwrap_or_default().to_owned();
    let parent = live_reader(store, t)?;
    let reply = transcript_report(&dir);
    let body = if reply.is_empty() {
        NO_REPLY
    } else {
        reply.as_str()
    };
    let me = format!("task:{id}");
    let since = live["at"].as_f64().unwrap_or(0.0);
    let reported = messages::sent_since(store, &me, since)
        .map_err(store_error)?
        .iter()
        .any(|m| parent.as_deref() == text(m, "to") && run_end::agent_report(m));
    if let Some(parent) = &parent
        && !reported
    {
        run_end::report(ctx, store, id, parent, "", body, &format!("report:{turn}"))?;
    }
    let mut others: Vec<String> = Vec::new();
    for m in messages::claimed(store, &turn).map_err(store_error)? {
        let from = text(&m, "from").unwrap_or_default();
        if Some(from) != parent.as_deref()
            && from != me
            && from != "broker"
            && text(&m, "kind") != Some("report")
            && !others.iter().any(|o| o == from)
        {
            others.push(from.to_owned());
        }
    }
    for to in others {
        run_end::report(
            ctx,
            store,
            id,
            &to,
            "",
            body,
            &format!("report:{turn}:{to}"),
        )?;
    }
    messages::end_turn(store, &turn, "turn-ended", ctx.now).map_err(store_error)?;
    store
        .update_current(id, ctx.now, |x| {
            if x["liveTurn"]["id"] == json!(turn)
                && let Some(m) = x.as_object_mut()
            {
                m.remove("liveTurn");
            }
            Ok(())
        })
        .map(drop)
        .map_err(store_error)
}
