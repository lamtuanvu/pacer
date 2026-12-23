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
    Ok(pending_agent_checks(ctx)?.iter().any(|c| c.task == task)
        || reserved_agent_sessions(ctx)?
            .iter()
            .any(|s| s.task_id == task))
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

/// The part of `taskStop` that ends a task's added sessions and their checks. Call it once the
/// stop of the task itself is recorded. A task that had settled becomes stopped and is returned;
/// the processes are ended beside the caller.
pub fn task_stopped(ctx: &Ctx, task: &str) -> Result<Option<Value>, CoreError> {
    if !held(ctx, task)? {
        return Ok(None);
    }
    let mut store = open(ctx)?;
    let settled = !matches!(
        owner(&mut store, task)?["state"]
            .as_str()
            .unwrap_or_default(),
        "queued" | "running" | "stopped"
    );
    let stopped = if settled {
        let written = store.update_current(task, ctx.now, |t| {
            t["state"] = json!("stopped");
            if t["result"].is_object() {
                t["result"]["status"] = json!("stopped");
            }
            Ok(())
        });
        Some(written.map_err(store_error)?)
    } else {
        None
    };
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
                    "pacer: could not stop task agent sessions: {}",
                    error.message
                );
            }
        })
        .map_err(internal)?;
    Ok(stopped)
}
