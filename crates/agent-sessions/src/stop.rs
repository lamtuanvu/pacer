//! Ending added agents: one of them, or every one of a task with the checks after them.
use crate::{
    checks, conflict, internal,
    liveness::{Liveness, observe},
    locked,
    registry::{native_id, note_attempt, open, owner, run_dir, save},
    store_error,
};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_session_host::run_dir::stop_run_recovered;
use pacer_sessions::{
    agents::{StoredAgentSession, pending_agent_checks, reserved_agent_sessions},
    run::read_run,
};
use pacer_store::TaskStore;
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::oneshot;

/// Stops the session's process and confirms that it is gone.
async fn stop_process(ctx: &Ctx, dir: &Path) -> Result<(), CoreError> {
    let run = read_run(dir);
    if run.exit.is_some() || !dir.exists() {
        return Ok(());
    }
    let mut state = observe(ctx, dir, run.pid)?;
    if state == Liveness::Unknown {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        state = observe(ctx, dir, run.pid)?;
    }
    match state {
        Liveness::Alive(pid) => stop_run_recovered(dir, pid, 2000)
            .await
            .map(|_| ())
            .map_err(internal),
        Liveness::Dead => Ok(()),
        Liveness::Unknown => Err(conflict(
            "Session stop identity is unknown; retry to finish stopping",
        )),
    }
}

pub async fn finish(
    ctx: &Ctx,
    store: &mut TaskStore,
    s: &mut StoredAgentSession,
) -> Result<(), CoreError> {
    let native = native_id(ctx, s);
    stop_process(ctx, &run_dir(ctx, s)).await?;
    s.state = "ended".into();
    s.native_id = native;
    s.rev += 1;
    s.error = None;
    note_attempt(s);
    save(store, s)
}

/// Whether stopping `task` has to end added sessions or their checks.
/// Reservations that cannot be read are an error: "none" would free a checkout somebody works in.
pub fn held(ctx: &Ctx, task: &str) -> Result<bool, CoreError> {
    // Both are read even when one answers: a stop that starts must be able to finish.
    let added = reserved_agent_sessions(ctx)?;
    let checks = pending_agent_checks(ctx)?;
    Ok(added.iter().any(|s| s.task_id == task) || checks.iter().any(|c| c.task == task))
}

/// Reads a task with `read` and says whether it is over: it has ended by `ended`, and so have its added
/// agents and the checks after them. `None`: there is no such task.
///
/// The task is read between two asks about the agents and checks. With one ask after the read, a check
/// that ends in between leaves the record without its outcome and nothing to wait for; with one before
/// it, an agent that starts in between has already taken the outcome off the record. What cannot be read
/// is not over.
pub fn read_over<E>(
    ctx: &Ctx,
    id: &str,
    ended: impl Fn(&Value) -> bool,
    mut read: impl FnMut() -> Result<Option<Value>, E>,
) -> Result<Option<(Value, bool)>, E> {
    // Most polls find a task that still runs: nothing else is asked then.
    let Some(task) = read()? else {
        return Ok(None);
    };
    let free = || !held(ctx, id).unwrap_or(true);
    if !ended(&task) || !free() {
        return Ok(Some((task, false)));
    }
    let Some(task) = read()? else {
        return Ok(None);
    };
    let over = ended(&task) && free();
    Ok(Some((task, over)))
}

async fn release(ctx: &Ctx, task: &str) -> Result<(), CoreError> {
    locked(ctx, "agent-sessions", || async {
        let mut store = open(ctx)?;
        for mut s in reserved_agent_sessions(ctx)? {
            if s.task_id == task {
                finish(ctx, &mut store, &mut s).await?;
            }
        }
        Ok(())
    })
    .await?;
    checks::stop(ctx, task).await
}

/// Ends every added agent of `task` and its checks on a thread of its own: a caller that goes away
/// (a closed connection) does not leave the work half done. The receiver tells when it is over.
fn start_release(ctx: &Ctx, task: &str) -> Result<oneshot::Receiver<()>, CoreError> {
    let (done, over) = oneshot::channel();
    let (ctx, task) = (ctx.clone(), task.to_owned());
    std::thread::Builder::new()
        .name("agent-stop".into())
        .spawn(move || {
            let ended = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(internal)
                .and_then(|runtime| runtime.block_on(release(&ctx, &task)));
            if let Err(error) = ended {
                eprintln!(
                    "pacer: could not stop the agent sessions of {task}: {}",
                    error.message
                );
            }
            let _ = done.send(());
        })
        .map_err(internal)?;
    Ok(over)
}

/// Ends the added agents of `task` and its checks, and returns once they are gone. A process that
/// exits after its answer (stdio, MCP, the CLI) must not leave them running.
pub async fn end_added(ctx: &Ctx, task: &str) -> Result<(), CoreError> {
    if held(ctx, task)? {
        let _ = start_release(ctx, task)?.await;
    }
    Ok(())
}

/// The part of `taskStop` about added agents, for a caller that has recorded the stop of `task`.
/// `had_added` is [`held`] from before the stop: reservations that could not be read then have refused
/// it. They are asked again here, because an agent can start before the stop is recorded and has to end
/// with the task. When they cannot be read now, the stop stands and the error says so; stopping again
/// finishes it. A task that had settled becomes stopped and is returned.
pub async fn after_stop(
    ctx: &Ctx,
    task: &str,
    had_added: bool,
) -> Result<Option<Value>, CoreError> {
    if !had_added && !held(ctx, task)? {
        return Ok(None);
    }
    let stopped = settle_as_stopped(ctx, task)?;
    let _ = start_release(ctx, task)?.await;
    Ok(stopped)
}

/// [`after_stop`] for a caller outside the async runtime.
pub fn after_stop_blocking(ctx: &Ctx, task: &str, had_added: bool) -> Result<(), CoreError> {
    if had_added || held(ctx, task)? {
        settle_as_stopped(ctx, task)?;
        let over = start_release(ctx, task)?;
        // `blocking_recv` refuses to run on a runtime's own thread; this waits anywhere.
        let _ = std::thread::spawn(move || over.blocking_recv()).join();
    }
    Ok(())
}

/// Marks a task that had settled as stopped. The state is judged inside the write: a task resumed
/// meanwhile is queued or runs, nobody has asked that run to end, and it keeps its state.
fn settle_as_stopped(ctx: &Ctx, task: &str) -> Result<Option<Value>, CoreError> {
    let mut store = open(ctx)?;
    owner(&mut store, task)?;
    let settled = std::cell::Cell::new(true);
    let written = store.update_current(task, ctx.now, |t| {
        let state = t["state"].as_str().unwrap_or_default();
        settled.set(!matches!(state, "queued" | "running" | "stopped"));
        if !settled.get() {
            // Nothing is written.
            return Err(pacer_store::StoreError::Conflict);
        }
        t["state"] = json!("stopped");
        if t["result"].is_object() {
            t["result"]["status"] = json!("stopped");
        }
        Ok(())
    });
    if !settled.get() {
        return Ok(None);
    }
    written.map(Some).map_err(store_error)
}

#[cfg(test)]
#[path = "stop/tests.rs"]
mod tests;
