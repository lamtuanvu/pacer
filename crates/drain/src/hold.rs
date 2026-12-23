//! Writes to a waiting task that are not a reservation: refusals, holds and the refreshed
//! reason of a capacity wait. Every one is guarded: the task must still be `queued` with a
//! `queue` entry, so a stop, a retry or a settle that landed first is never overwritten.
use super::{epoch::stopped, error::DrainError};
use pacer_lifecycle::AdmissionState;
use pacer_routing::capacity::Block;
use pacer_store::{StoreError, Transition};
use serde_json::{Value, json};

/// How long a held task waits before the drain looks at it again.
pub(super) const HOLD_S: f64 = 30.0;
/// The neutral wait written in place of a stale machine reason.
pub(super) const NO_EXECUTOR: &str = "Waiting for an available executor";

/// The outcome of a guarded write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Written {
    Yes,
    /// The task changed first (or was stopped): nothing was written.
    Stale,
}

fn absorb(result: Result<Value, StoreError>) -> Result<Written, DrainError> {
    match result {
        Ok(_) => Ok(Written::Yes),
        Err(
            StoreError::Conflict
            | StoreError::Unchanged
            | StoreError::UnknownTask(_)
            | StoreError::StateChanged { .. },
        ) => Ok(Written::Stale),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn failed_result(executor: Option<&str>, report: &str, code: Option<&str>) -> Value {
    let mut result = json!({"status": "failed", "executor": executor, "model": null,
        "files": "", "report": report, "backend": "direct"});
    if let Some(code) = code {
        result["code"] = json!(code);
    }
    result
}

/// A task the drain may still write: queued, and not stopped. A task admission just created
/// has no `queue` entry until the drain gives it a reason to wait.
fn waiting(task: &Value) -> bool {
    task["state"] == "queued" && !stopped(task)
}

fn since_of(task: &Value, now: f64) -> Value {
    task["queue"]["since"]
        .as_f64()
        .map_or_else(|| json!(now), |s| json!(s))
}

/// `refuse`: queued to failed, the queue entry gone. `at_rev` compares and swaps (route
/// admission); without it the write is unconditional on the revision (deadline expiry, an
/// identity failure) but still guarded on the state.
pub(super) fn refuse(
    state: &mut AdmissionState,
    id: &str,
    at_rev: Option<i64>,
    now: f64,
    result: Value,
    extra: impl FnOnce(&mut Value),
) -> Result<Written, DrainError> {
    let mutate = move |t: &mut Value| -> Result<(), StoreError> {
        if !waiting(t) {
            return Err(StoreError::Unchanged);
        }
        t["state"] = json!("failed");
        if let Some(map) = t.as_object_mut() {
            map.remove("queue");
        }
        t["result"] = result;
        pacer_runner::attempt::end_conversation(t, "failure");
        extra(t);
        Ok(())
    };
    absorb(match at_rev {
        Some(rev) => state.tasks.update_admitted(id, rev, now, |_, t| mutate(t)),
        None => state.tasks.update_current(id, now, mutate),
    })
}

/// Deadline expiry is a compare-and-swap on the revision the decision read (FIX10).
pub(super) fn expire(
    state: &mut AdmissionState,
    id: &str,
    rev: i64,
    now: f64,
) -> Result<Written, DrainError> {
    refuse(
        state,
        id,
        Some(rev),
        now,
        failed_result(None, "Work dispatch deadline expired", None),
        |_| {},
    )
}

/// FIX8: a transient error holds the task as `waiting_retry` for `HOLD_S` seconds.
pub(super) fn hold(
    state: &mut AdmissionState,
    id: &str,
    now: f64,
    detail: &str,
) -> Result<Written, DrainError> {
    let detail: String = detail.chars().take(500).collect();
    absorb(state.tasks.update_current(id, now, |t| {
        if !waiting(t) {
            return Err(StoreError::Unchanged);
        }
        if t["queue"].is_null() {
            t["queue"] = json!({"since": since_of(t, now)});
        }
        t["queue"]["reason"] = json!("waiting_retry");
        t["queue"]["detail"] = json!(detail);
        t["queue"]["nextAt"] = json!(now + HOLD_S);
        Ok(())
    }))
}

/// Writes the resolved repository onto the task (`:133`).
pub(super) fn record_repo(
    state: &mut AdmissionState,
    id: &str,
    now: f64,
    repo: &Value,
) -> Result<Written, DrainError> {
    absorb(state.tasks.update_current(id, now, |t| {
        if !waiting(t) {
            return Err(StoreError::Unchanged);
        }
        t["repo"] = repo.clone();
        Ok(())
    }))
}

/// A capacity wait is refreshable; so is the neutral wait this module writes in its place.
fn refreshable(queue: &Value) -> bool {
    ["no_slot", "machine_memory_pressure", "machine_load"]
        .iter()
        .any(|r| queue["reason"] == *r)
        || (queue["reason"] == "waiting_retry"
            && queue["limit"] == "machine"
            && queue["detail"] == NO_EXECUTOR)
}

/// `refreshCapacityWait`: keeps the reason of a capacity wait current (machine pressure can
/// change without any task finishing). `since` and `position` are kept. With nothing
/// capacity-related holding the task, a stale machine reason becomes the neutral wait.
pub(super) fn refresh_capacity_wait(
    state: &mut AdmissionState,
    id: &str,
    now: f64,
    block: Option<&Block>,
) -> Result<Written, DrainError> {
    let Some(current) = state.read(id)? else {
        return Ok(Written::Stale);
    };
    let queue = &current["queue"];
    // A task admission just created has no wait yet: the first reason is written here.
    let fresh = queue.is_null();
    if !waiting(&current) || !(fresh || refreshable(queue)) {
        return Ok(Written::Stale);
    }
    let next = match block {
        Some(block) => {
            let facts = block.queue_json();
            let mut next = json!({"reason": facts["reason"], "since": since_of(&current, now)});
            if !fresh {
                next["position"] = queue["position"].clone();
            }
            next["limit"] = facts["limit"].clone();
            for key in ["capacity", "detail", "machine"] {
                if !facts[key].is_null() {
                    next[key] = facts[key].clone();
                }
            }
            next
        }
        None if queue["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("machine_")) =>
        {
            json!({"reason": "waiting_retry", "limit": "machine", "detail": NO_EXECUTOR,
                "since": queue["since"], "position": queue["position"]})
        }
        None => return Ok(Written::Stale),
    };
    if next == *queue {
        return Ok(Written::Stale);
    }
    absorb(state.tasks.update_current(id, now, |t| {
        if !waiting(t) || !(t["queue"].is_null() || refreshable(&t["queue"])) {
            return Err(StoreError::Unchanged);
        }
        t["queue"] = next;
        Ok(())
    }))
}

/// `requeue`: a reserved task whose launch failed goes back to the queue with the wait it had.
/// A stopped task stays stopped.
pub(super) fn requeue(
    state: &mut AdmissionState,
    id: &str,
    now: f64,
    queue: &Value,
) -> Result<Written, DrainError> {
    let current = state.read(id)?;
    let Some(current) = current else {
        return Ok(Written::Stale);
    };
    let rev = current["rev"].as_i64().unwrap_or(0);
    absorb(
        state
            .tasks
            .transition(id, rev, now, Transition::Requeue, |t| {
                if t["state"] != "running" {
                    return;
                }
                t["state"] = json!("queued");
                if let Some(map) = t.as_object_mut() {
                    if queue.is_null() {
                        map.remove("queue");
                    } else {
                        map.insert("queue".into(), queue.clone());
                    }
                    for key in ["executor", "runnerPid"] {
                        map.remove(key);
                    }
                    if map.get("run").is_some_and(|r| r["state"] == "reserved") {
                        map.remove("run");
                    }
                }
            }),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_stale_machine_wait_becomes_the_neutral_wait() {
        assert!(refreshable(&json!({"reason": "machine_load"})));
        assert!(refreshable(&json!({"reason": "no_slot"})));
        assert!(refreshable(
            &json!({"reason": "waiting_retry", "limit": "machine", "detail": NO_EXECUTOR})
        ));
        assert!(!refreshable(
            &json!({"reason": "waiting_retry", "detail": "Route policy: x"})
        ));
        assert!(!refreshable(&json!({"reason": "paused"})));
    }

    #[test]
    fn a_failed_result_names_the_executor_and_the_code() {
        let result = failed_result(Some("codex"), "gone", Some("no_project_executor"));
        assert_eq!(result["executor"], "codex");
        assert_eq!(result["code"], "no_project_executor");
        assert!(failed_result(None, "x", None).get("code").is_none());
    }
}
