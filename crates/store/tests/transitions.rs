#![allow(clippy::unwrap_used)]
//! One store-level test per row of the transition table (design §3.3), plus
//! the refused pairs. Disabled rows (resume_turn until S1.11/S1.14; S5, S6 and
//! Orca rows) refuse every write.
use pacer_store::{StoreError, TaskStore, Transition};
use serde_json::{Value, json};

const ID: &str = "t-20261208-120000-0a01";

fn seeded(state: &str) -> (tempfile::TempDir, TaskStore) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store
        .insert(
            &json!({"id": ID, "rev": 1, "state": state, "createdAt": 1000,
                "brief": {"repo": "/tmp/repo"}, "attempts": [], "executor": "codex"}),
            1000.0,
        )
        .unwrap();
    (dir, store)
}

fn apply(store: &mut TaskStore, t: Transition, to: &str) -> Result<Value, StoreError> {
    let to = to.to_owned();
    store.transition(ID, 1, 2000.0, t, move |task| task["state"] = json!(to))
}

/// The row moves `from` to `to`, bumps the revision and logs one change.
fn allowed(t: Transition, from: &str, to: &str) {
    let (_dir, mut store) = seeded(from);
    let written = apply(&mut store, t, to).unwrap_or_else(|e| panic!("{t:?} {from}->{to}: {e:?}"));
    assert_eq!(written["state"], to);
    let read = store.read(ID).unwrap().unwrap();
    assert_eq!(read["state"], to);
    assert_eq!(read["rev"], if from == to { 1 } else { 2 });
}

fn refused(t: Transition, from: &str, to: &str) {
    let (_dir, mut store) = seeded(from);
    let error = apply(&mut store, t, to).unwrap_err();
    assert!(
        matches!(error, StoreError::StateChanged { .. }),
        "{t:?} {from}->{to}: {error:?}"
    );
    assert_eq!(error.to_string(), "task state changed");
    assert_eq!(store.read(ID).unwrap().unwrap()["state"], from);
    assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 1);
}

#[test]
fn create_writes_queued_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    let task = |state: &str| {
        json!({"id": ID, "rev": 1, "state": state, "createdAt": 1000,
        "brief": {"repo": "/tmp/repo"}, "attempts": []})
    };
    assert!(matches!(
        store.create(&task("running"), 1000.0),
        Err(StoreError::StateChanged { .. })
    ));
    assert!(store.read(ID).unwrap().is_none());
    store.create(&task("queued"), 1000.0).unwrap();
    assert_eq!(store.read(ID).unwrap().unwrap()["state"], "queued");
}

#[test]
fn reserve_moves_queued_to_running() {
    allowed(Transition::Reserve, "queued", "running");
    refused(Transition::Reserve, "needs_input", "running");
}

#[test]
fn refallback_keeps_running_and_changes_the_executor() {
    let (_dir, mut store) = seeded("running");
    let written = store
        .transition(ID, 1, 2000.0, Transition::Refallback, |task| {
            task["executor"] = json!("claude-code");
        })
        .unwrap();
    assert_eq!(
        (written["state"].as_str(), written["rev"].as_i64()),
        (Some("running"), Some(2))
    );
    refused(Transition::Refallback, "queued", "queued");
}

#[test]
fn refuse_fails_a_queued_task() {
    allowed(Transition::Refuse, "queued", "failed");
    refused(Transition::Refuse, "running", "failed");
}

#[test]
fn refuse_limit_is_kept_for_queued_tasks() {
    allowed(Transition::RefuseLimit, "queued", "limit");
    refused(Transition::RefuseLimit, "running", "limit");
}

#[test]
fn requeue_returns_running_to_queued() {
    allowed(Transition::Requeue, "running", "queued");
    refused(Transition::Requeue, "needs_input", "queued");
}

#[test]
fn settle_ends_a_running_task_in_every_settled_state() {
    for to in [
        "needs_input",
        "done",
        "partial",
        "failed",
        "limit",
        "stopped",
    ] {
        allowed(Transition::Settle, "running", to);
    }
    refused(Transition::Settle, "queued", "done");
    let (_dir, mut store) = seeded("running");
    let settled = apply(&mut store, Transition::Settle, "done").unwrap();
    assert_eq!(settled["settledAt"], 2000.0);
}

#[test]
fn stop_stops_queued_running_and_needs_input() {
    for from in ["queued", "running", "needs_input"] {
        allowed(Transition::Stop, from, "stopped");
    }
    refused(Transition::Stop, "done", "stopped");
}

#[test]
fn stop_forced_stops_a_settled_task() {
    for from in ["done", "partial", "failed", "limit", "needs_input"] {
        allowed(Transition::StopForced, from, "stopped");
    }
    refused(Transition::StopForced, "running", "stopped");
}

#[test]
fn resume_turn_requeues_settled_and_stopped_work() {
    for from in ["done", "failed", "partial", "limit", "needs_input"] {
        allowed(Transition::ResumeTurn, from, "queued");
    }
    for from in ["queued", "running", "stopped"] {
        refused(Transition::ResumeTurn, from, "queued");
    }
}

#[test]
fn a_generic_write_cannot_requeue_settled_work() {
    for from in ["done", "failed", "partial", "limit", "needs_input"] {
        let (_dir, mut store) = seeded(from);
        let error = store
            .update(ID, 1, 2000.0, |task| task["state"] = json!("queued"))
            .unwrap_err();
        assert!(
            matches!(error, StoreError::StateChanged { .. }),
            "{from}: {error:?}"
        );
        assert_eq!(store.read(ID).unwrap().unwrap()["state"], from);
        // The named row still does it.
        let written = store
            .transition(ID, 1, 2000.0, Transition::ResumeTurn, |task| {
                task["state"] = json!("queued")
            })
            .unwrap();
        assert_eq!(written["state"], "queued");
    }
}

#[test]
fn only_the_named_owner_restart_requeues_stopped_work() {
    allowed(Transition::OwnerRestart, "stopped", "queued");
    for from in ["queued", "running", "done", "failed", "needs_input"] {
        refused(Transition::OwnerRestart, from, "queued");
    }
    // A generic write (inferred transition) cannot move stopped to queued.
    let (_dir, mut store) = seeded("stopped");
    let error = store
        .update_admitted(ID, 1, 2000.0, |_, task| {
            task["state"] = json!("queued");
            Ok(())
        })
        .unwrap_err();
    assert!(
        matches!(error, StoreError::StateChanged { .. }),
        "{error:?}"
    );
    assert_eq!(store.read(ID).unwrap().unwrap()["state"], "stopped");
}

#[test]
fn reattach_adopts_a_handed_over_stopped_task() {
    allowed(Transition::Reattach, "stopped", "running");
    refused(Transition::Reattach, "failed", "running");
}

#[test]
fn session_fail_is_defined_but_disabled_until_s5() {
    refused(Transition::SessionFail, "queued", "failed");
}

#[test]
fn step_start_moves_a_queued_workflow_root_to_running() {
    let root = |state: &str| {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TaskStore::open(dir.path()).unwrap();
        store
            .insert(
                &json!({"id": ID, "rev": 1, "state": state, "createdAt": 1000, "kind": "workflow-root",
                    "brief": {"repo": "/tmp/repo"}, "attempts": []}),
                1000.0,
            )
            .unwrap();
        (dir, store)
    };
    let (_dir, mut store) = root("queued");
    let written = apply(&mut store, Transition::StepStart, "running").unwrap();
    assert_eq!(
        (written["state"].as_str(), written["rev"].as_i64()),
        (Some("running"), Some(2))
    );
    for from in ["running", "stopped"] {
        let (_dir, mut store) = root(from);
        let error = apply(&mut store, Transition::StepStart, "running").unwrap_err();
        assert!(
            matches!(error, StoreError::StateChanged { .. }),
            "{error:?}"
        );
    }
    // Any other task starts through the drain's reservation, never `step_start`.
    refused(Transition::StepStart, "queued", "running");
}

#[test]
fn step_stop_is_defined_but_disabled_until_s6() {
    refused(Transition::StepStop, "running", "stopped");
}

#[test]
fn step_hold_is_defined_but_disabled_until_s6() {
    refused(Transition::StepHold, "running", "queued");
}

#[test]
fn conflict_records_can_wait_without_an_executor() {
    allowed(Transition::StepAsk, "queued", "needs_input");
    allowed(Transition::StepAsk, "running", "needs_input");
    allowed(Transition::StepConflictAccept, "needs_input", "done");
}

#[test]
fn orca_settle_is_defined_but_disabled() {
    refused(Transition::OrcaSettle, "needs_input", "partial");
}

#[test]
fn annotate_changes_fields_but_never_the_state() {
    let (_dir, mut store) = seeded("done");
    let written = store
        .transition(ID, 1, 2000.0, Transition::Annotate, |task| {
            task["dismissed"] = json!(true);
        })
        .unwrap();
    assert_eq!(
        (written["state"].as_str(), written["rev"].as_i64()),
        (Some("done"), Some(2))
    );
    refused(Transition::Annotate, "done", "failed");
}

#[test]
fn refused_pairs_are_refused_by_the_generic_update_too() {
    for (from, to) in [
        ("queued", "done"),
        ("done", "running"),
        ("failed", "running"),
    ] {
        let (_dir, mut store) = seeded(from);
        let error = store
            .update(ID, 1, 2000.0, |task| task["state"] = json!(to))
            .unwrap_err();
        assert!(
            matches!(
                error,
                StoreError::StateChanged {
                    transition: None,
                    ..
                }
            ),
            "{from}->{to}: {error:?}"
        );
        assert_eq!(store.read(ID).unwrap().unwrap()["rev"], 1);
    }
}

#[test]
fn the_generic_update_infers_each_enabled_pair() {
    for (from, to) in [
        ("queued", "running"),
        ("queued", "failed"),
        ("queued", "limit"),
        ("running", "queued"),
        ("running", "done"),
        ("needs_input", "stopped"),
        ("done", "stopped"),
        ("stopped", "running"),
    ] {
        let (_dir, mut store) = seeded(from);
        let written = store
            .update(ID, 1, 2000.0, |task| task["state"] = json!(to))
            .unwrap_or_else(|e| panic!("{from}->{to}: {e:?}"));
        assert_eq!(written["state"], to);
    }
}

/// FIX18: `needs_input` waits for the user and is not settled.
#[test]
fn needs_input_carries_no_settled_at_and_settling_it_later_does() {
    let (_dir, mut store) = seeded("running");
    let asked = apply(&mut store, Transition::Settle, "needs_input").unwrap();
    assert!(asked.get("settledAt").is_none(), "{asked}");
    let stopped = store
        .transition(ID, 2, 3000.0, Transition::Stop, |task| {
            task["state"] = json!("stopped")
        })
        .unwrap();
    assert_eq!(stopped["settledAt"], 3000.0);
}
