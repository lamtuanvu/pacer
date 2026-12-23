//! Reservation (R32, write-ahead step 1): under `slots` then `project-strategies`, the first
//! permitted candidate that is neither excluded nor slot-blocked takes the task from `queued` to
//! `running`, in one compare-and-swap on the revision the decision read. The attempt runner
//! (S1.9b) continues from `run.state: reserved`.
use super::{
    DrainHost,
    decide::{Pick, Routed, SlotInputs, apply_route_decision, no_project_executor, pick},
    epoch::{Check, Epoch},
    error::DrainError,
    hold::{self, Written},
    managed::{Dispatched, release, reserve_dispatch, strict_interactive_refusal},
    strict::Root,
};
use pacer_engine::pause::read_pause;
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::AdmissionState;
use pacer_routing::{
    capacity::{Block, SLOT_STATES, SlotUse, local_machine_guard, slot_block},
    project::{Selection, require_policy_identity},
    runner::undeclared_model,
};
use pacer_store::{StoreError, Transition};
use serde_json::{Value, json};

/// How a reservation attempt ended.
pub(super) enum Reserved {
    /// The task is `running` with `run.state: reserved`; `queue` is the wait it had.
    Task { task: Box<Value>, queue: Value },
    /// A decision input changed: read again.
    Retry,
    /// The task left the queue, was stopped, or the drain is paused: nothing to do.
    Gone,
    /// No slot: the wait was refreshed.
    Waiting,
    /// The task was refused (DROP4) or held (identity).
    Settled,
}

pub(super) struct Reservation<'a> {
    pub ctx: &'a Ctx,
    pub host: &'a dyn DrainHost,
    pub epoch: &'a Epoch,
    pub strategy: &'a Value,
    pub selection: Option<&'a Selection>,
    pub projects: &'a Value,
    pub repo: &'a Value,
    pub routed: &'a Routed,
    pub permitted: &'a [String],
    /// The task had no wait yet (see [`super::nobody`]).
    pub fresh: bool,
    /// A managed task's engine decision: its order replaces the ranking's.
    pub dispatched: Option<&'a Dispatched>,
}

/// The locks, then [`commit`]. A lock that cannot be taken leaves the task for the next tick.
pub(super) fn reserve(
    state: &mut AdmissionState,
    input: &Reservation<'_>,
) -> Result<Reserved, DrainError> {
    let ctx = input.ctx;
    let outer = with_lock(ctx, "slots", LockOptions::default(), || {
        with_lock(ctx, "project-strategies", LockOptions::default(), || {
            commit(state, input)
        })
    });
    match outer {
        Ok(Ok(inner)) => inner,
        Ok(Err(_)) | Err(_) => Ok(Reserved::Gone),
    }
}

fn commit(state: &mut AdmissionState, input: &Reservation<'_>) -> Result<Reserved, DrainError> {
    let Reservation {
        ctx,
        host,
        epoch,
        strategy,
        selection,
        projects,
        repo,
        routed,
        permitted: allowed,
        fresh,
        dispatched,
    } = *input;
    let task = match epoch.check(state, host)? {
        Check::Current(task) => *task,
        Check::Changed => return Ok(Reserved::Retry),
        Check::Gone => return Ok(Reserved::Gone),
    };
    let id = epoch.id.as_str();
    let requested = task["requestedExecutor"].as_str().filter(|r| !r.is_empty());
    // The model a plain task is pinned to; a managed one runs the model its decision chose.
    let undeclared = |runner: &str| {
        dispatched
            .is_none()
            .then(|| undeclared_model(strategy, runner, &task["model"]))
            .flatten()
    };
    // A preferred runner that may take the task is the only choice: it is waited for when full.
    let preferred: Vec<String>;
    let permitted = match requested {
        Some(r) if routed.prefers && allowed.iter().any(|p| p == r) && undeclared(r).is_none() => {
            preferred = vec![r.to_owned()];
            preferred.as_slice()
        }
        _ => allowed,
    };
    if let Err(error) = require_policy_identity(repo["identityUnverified"] == true, projects) {
        hold::hold(
            state,
            id,
            ctx.now,
            &format!("Route policy: {}", error.message),
        )?;
        return Ok(Reserved::Settled);
    }
    if read_pause(ctx).is_some() {
        return Ok(Reserved::Gone);
    }
    // DROP4: a project names executors and none is permitted.
    if selection.is_some() && permitted.is_empty() && task["interactionMode"] != "conversation" {
        let result = no_project_executor(&routed.ranking);
        let written = hold::refuse(state, id, Some(epoch.rev), ctx.now, result, |t| {
            if let Some(tool) = &routed.tool {
                apply_route_decision(t, tool, None);
            }
        })?;
        return Ok(if written == Written::Yes {
            Reserved::Settled
        } else {
            Reserved::Retry
        });
    }
    let running = state.tasks.list(&pacer_store::TaskFilter {
        states: Some(SLOT_STATES),
        ..Default::default()
    })?;
    let use_ = SlotUse::from_tasks(&running);
    let signals = host.machine_signals();
    let has_work = state.work(id)?.is_some();
    // A fallback requeue (S1.9b) runs each executor once: those already tried are out.
    // A managed task runs each dispatch candidate once instead (`triedCandidates`).
    let tried: Vec<String> = if task["fallbackPending"] == true && dispatched.is_none() {
        task["attempts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x["executor"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let exclusion = |runner: &str| {
        if tried.iter().any(|t| t == runner) {
            return Some("already tried".to_owned());
        }
        undeclared(runner).or_else(|| host.executor_exclusion(ctx, strategy, runner))
    };
    // An explicit interactive runner can never be certified for strict work: refuse at once.
    if let Some(d) = dispatched
        && let Some(refused) =
            strict_interactive_refusal(&d.preview, task["requestedExecutor"].as_str())
    {
        let result = hold::failed_result(
            None,
            &format!("{refused}: {}", super::managed::STRICT_INTERACTIVE_REASON),
            None,
        );
        let written = hold::refuse(state, id, Some(epoch.rev), ctx.now, result, |t| {
            if let Some(tool) = &routed.tool {
                apply_route_decision(t, tool, None);
            }
        })?;
        return Ok(if written == Written::Yes {
            Reserved::Settled
        } else {
            Reserved::Retry
        });
    }
    let nobody = super::nobody::Nobody {
        ctx,
        epoch,
        task: &task,
        routed,
        permitted: allowed,
        guard: &exclusion,
        plugins: &host.policy().snapshot.installed,
        fresh,
    };
    let outcome = |written| {
        Ok(match written {
            Written::Yes => Reserved::Settled,
            Written::Stale => Reserved::Retry,
        })
    };
    // A requested runner the person blocked or that ran out of budget is never swapped.
    if dispatched.is_none()
        && routed.prefers
        && nobody.refuses_request()
        && let Some(written) = super::nobody::settle(state, &nobody)?
    {
        return outcome(written);
    }
    let choice = pick(&SlotInputs {
        strategy,
        routed,
        permitted: dispatched.map_or(permitted, |d| d.permitted.as_slice()),
        use_: &use_,
        signals: &signals,
        requested: task["requestedExecutor"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        has_work,
        excluded: &exclusion,
    });
    let executor = match choice {
        Pick::Executor(executor) => executor,
        Pick::Wait(block) => {
            // `machineHeld` (`runner.ts` `:590`): any full candidate with a local machine guard keeps
            // the task waiting. TypeScript skips this on the pass right after a failed attempt.
            let candidates = dispatched.map_or(permitted, |d| d.permitted.as_slice());
            let machine_held = candidates.iter().find_map(|p| {
                // Any candidate that is full (a slot or the guard) and has a local machine
                // guard, as `localMachineGuard` on `full` does.
                exclusion(p)
                    .is_none()
                    .then(|| slot_block(strategy, p, &use_, Some(&signals)))
                    .flatten()
                    .and_then(|_| local_machine_guard(strategy, p, &signals))
            });
            if let Some(d) = dispatched
                && machine_held.is_none()
            {
                return no_candidate(state, input, d, task["requestedExecutor"].as_str());
            }
            if !tried.is_empty() && permitted.iter().all(|p| exclusion(p).is_some()) {
                let last = task["attempts"]
                    .as_array()
                    .and_then(|a| a.last())
                    .cloned()
                    .unwrap_or_default();
                let limit = last["limitHit"] == true;
                let report = if limit {
                    let base = format!("every executor tried hit a limit ({})", tried.join(", "));
                    match last["limitReport"].as_str().filter(|r| !r.is_empty()) {
                        Some(report) => format!("{base}\n\n{report}"),
                        None => base,
                    }
                } else {
                    format!(
                        "executor not working: {}",
                        last["brokenReason"].as_str().unwrap_or("unknown")
                    )
                };
                let result = serde_json::json!({"status": if limit { "limit" } else { "failed" },
                    "executor": last["executor"], "files": "(no changes)", "report": report,
                    "backend": "direct"});
                let written = hold::refuse(state, id, Some(epoch.rev), ctx.now, result, |t| {
                    if limit {
                        t["state"] = json!("limit");
                    }
                    if let Some(m) = t.as_object_mut() {
                        m.remove("fallbackPending");
                    }
                })?;
                return Ok(if written == Written::Yes {
                    Reserved::Settled
                } else {
                    Reserved::Retry
                });
            }
            if dispatched.is_none()
                && block.is_none()
                && let Some(written) = super::nobody::settle(state, &nobody)?
            {
                return outcome(written);
            }
            if let Some(tool) = &routed.tool {
                // Name who qualifies on the waiting task; a stop or an edit that landed first wins.
                let rev = epoch.rev;
                let _ = state.tasks.update_admitted(id, rev, ctx.now, |_, t| {
                    apply_route_decision(t, tool, None);
                    Ok(())
                });
            }
            hold::refresh_capacity_wait(state, id, ctx.now, block.as_ref())?;
            // A managed task whose earlier wait is over (a fallback, a retry) keeps that wait's
            // reason through the refresh: it says here that the machine holds it now.
            if dispatched.is_some()
                && let Some(guard) = machine_held
                && state
                    .read(id)?
                    .is_some_and(|t| t["queue"]["reason"] == "waiting_retry")
            {
                hold::hold(state, id, ctx.now, &Block::Machine(guard).text())?;
            }
            return Ok(Reserved::Waiting);
        }
    };
    // A dependency or deadline that changed since the loop looked, before anything is written.
    if !state.pending_dependencies(id)?.is_empty()
        || state.work(id)?.is_some_and(|w| {
            w["options"]["expiresAt"]
                .as_f64()
                .is_some_and(|at| at <= ctx.now)
        })
    {
        return Ok(Reserved::Gone);
    }
    let reserved_dispatch = match dispatched {
        Some(d) => {
            let candidate = d
                .candidates
                .iter()
                .find(|c| c["runner"] == executor.as_str());
            match candidate {
                Some(candidate) if reserve_dispatch(state, ctx, id, candidate, &d.preview)? => true,
                _ => return no_candidate(state, input, d, task["requestedExecutor"].as_str()),
            }
        }
        None => false,
    };
    let queue = task["queue"].clone();
    let attempt = task["attempts"].as_array().map_or(0, Vec::len) + 1;
    let dir = ctx
        .pacer_home
        .join("runs")
        .join(id)
        .join(attempt.to_string());
    let written = state
        .tasks
        .transition(id, epoch.rev, ctx.now, Transition::Reserve, |t| {
            t["state"] = json!("running");
            t["executor"] = json!(executor);
            if let Some(map) = t.as_object_mut() {
                map.remove("queue");
                map.remove("runnerPid");
            }
            t["run"] = json!({"attempt": attempt, "dir": dir.to_string_lossy(),
                "state": "reserved", "executor": executor});
            if dispatched.is_none()
                && routed.prefers
                && let Some(r) = requested.filter(|r| *r != executor)
            {
                t["executorFallback"] = json!({"requested": r, "reason": nobody.why(r),
                    "executor": executor});
            }
            if let Some(tool) = &routed.tool {
                apply_route_decision(t, tool, Some(&executor));
            }
        });
    match written {
        Ok(task) => Ok(Reserved::Task {
            task: Box::new(task),
            queue,
        }),
        Err(
            StoreError::Conflict
            | StoreError::Unchanged
            | StoreError::UnknownTask(_)
            | StoreError::StateChanged { .. },
        ) => {
            if reserved_dispatch {
                release(state, id)?;
            }
            Ok(Reserved::Retry)
        }
        Err(error) => Err(error.into()),
    }
}

/// A managed task nothing can run now (`runner.ts` `:605`): the engine named no candidate, every
/// one is blocked, or the chosen one could not be reserved. It fails when the decision says to
/// (`onNoMatch: fail`), otherwise it waits and is asked again in 30 s with the reason the
/// engine gave for the runner that was asked for, or for the first one it excluded.
fn no_candidate(
    state: &mut AdmissionState,
    input: &Reservation<'_>,
    d: &Dispatched,
    requested: Option<&str>,
) -> Result<Reserved, DrainError> {
    let (ctx, id) = (input.ctx, input.epoch.id.as_str());
    let excluded = d.preview["excluded"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let reason = |e: &Value| e["reason"].as_str().unwrap_or_default().to_owned();
    let control = |e: &&Value| reason(e).contains("Native subagent control");
    let exclusion = excluded
        .iter()
        .find(|e| requested.is_some_and(|r| e["id"] == r))
        .or_else(|| {
            excluded
                .iter()
                .find(|e| control(e) && reason(e) != super::managed::STRICT_INTERACTIVE_REASON)
        })
        .or_else(|| excluded.iter().find(control))
        .or_else(|| excluded.first());
    // A human root nothing can run strictly runs unmanaged instead of waiting (`runner.ts` `:607`).
    let expired = state.work(id)?.is_some_and(|w| {
        w["options"]["expiresAt"]
            .as_f64()
            .is_some_and(|at| at <= ctx.now)
    });
    let mut held = None;
    if !expired && let Some(task) = state.read(id)? {
        match super::strict::unmanage_unreachable_root(
            input.host,
            ctx,
            state,
            &task,
            input.strategy,
            &input.routed.routable,
        )? {
            Root::Unmanaged => return Ok(Reserved::Retry),
            // The engine left the runner out because its check failed while the machine is held:
            // the root waits, even where the decision says to fail.
            Root::Held(why) => held = Some(why),
            Root::Kept => {}
        }
    }
    let written = if let Some(why) = held {
        hold::hold(state, id, ctx.now, &why)?
    } else if d.preview["recommendedAction"] == "fail" {
        let result = hold::failed_result(None, "No dispatch candidate satisfies policy", None);
        hold::refuse(state, id, Some(input.epoch.rev), ctx.now, result, |_| {})?
    } else {
        let detail = exclusion.map_or_else(
            || "Waiting for dispatch capacity or dependencies".to_owned(),
            |e| format!("{}: {}", e["id"].as_str().unwrap_or_default(), reason(e)),
        );
        hold::hold(state, id, ctx.now, &detail)?
    };
    if let Some(tool) = &input.routed.tool {
        let _ = state.tasks.update_current(id, ctx.now, |t| {
            apply_route_decision(t, tool, None);
            Ok(())
        });
    }
    Ok(if written == Written::Yes {
        Reserved::Settled
    } else {
        Reserved::Retry
    })
}
