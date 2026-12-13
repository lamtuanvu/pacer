#![allow(clippy::unwrap_used)]
use super::*;
use crate::AdmissionState;
use serde_json::json;
use tempfile::TempDir;

const ROOT: &str = "t-20261211-000000-aaaa";
const CHILD: &str = "t-20261211-000001-bbbb";

fn task(id: &str, state: &str) -> Value {
    json!({
        "id": id, "rev": 1, "brief": {"goal": "g", "repo": "/repo"}, "state": state,
        "createdAt": 1.0, "attempts": [], "timeoutS": 60, "requestedExecutor": null,
    })
}

fn seeded(options: Value) -> (TempDir, AdmissionState) {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AdmissionState::open(dir.path()).unwrap();
    state
        .create(&task(ROOT, "queued"), Some(&options), None, 1.0)
        .unwrap();
    state
        .tasks
        .update_current(ROOT, 2.0, |t| {
            t["state"] = json!("running");
            Ok(())
        })
        .unwrap();
    (dir, state)
}

#[test]
fn tokens_are_well_formed_and_hash_stably() {
    let t = token("pwg_");
    assert!(well_formed(&t, "pwg_"));
    assert!(!well_formed(&t, "pet_"));
    assert_eq!(token_hash(&t), token_hash(&t));
    assert_ne!(token("pwg_"), t);
    assert!(!well_formed("pwg_xyz", "pwg_"));
}

#[test]
fn a_work_grant_lives_while_its_attempt_runs() {
    let (_dir, mut state) =
        seeded(json!({"allowDelegation": true, "delegationEnforcement": "strict"}));
    let db = state.tasks.connection().unwrap();
    let grant = issue_work_grant(db, ROOT, 1, 10.0).unwrap();
    assert_eq!(
        authorize_work_grant(db, &grant, 11.0).unwrap()["taskId"],
        ROOT
    );
    // Expired, and a token that was never issued, are refused with the same text.
    let late = authorize_work_grant(db, &grant, 10.0 + 61.0).unwrap_err();
    assert_eq!(late.message, "Expired or revoked work grant");
    let stranger = format!("pwg_{}", "ab".repeat(32));
    assert_eq!(
        authorize_work_grant(db, &stranger, 11.0)
            .unwrap_err()
            .message,
        "Expired or revoked work grant"
    );
    assert_eq!(
        authorize_work_grant(db, "nope", 11.0).unwrap_err().message,
        "Invalid work grant"
    );
    revoke_work_grants(db, ROOT).unwrap();
    assert!(authorize_work_grant(db, &grant, 11.0).is_err());
}

#[test]
fn leaving_running_revokes_the_grant_and_the_identity() {
    let (_dir, mut state) =
        seeded(json!({"allowDelegation": true, "delegationEnforcement": "strict"}));
    let db = state.tasks.connection().unwrap();
    let grant = issue_work_grant(db, ROOT, 1, 10.0).unwrap();
    let identity = issue_enforcement_token(db, ROOT, 1, 10.0).unwrap();
    assert_eq!(
        authorize_enforcement_token(db, &identity, 11.0).unwrap(),
        (ROOT.to_owned(), 1)
    );
    state
        .tasks
        .update_current(ROOT, 12.0, |t| {
            t["state"] = json!("done");
            Ok(())
        })
        .unwrap();
    let db = state.tasks.connection().unwrap();
    assert!(authorize_work_grant(db, &grant, 13.0).is_err());
    assert!(authorize_enforcement_token(db, &identity, 13.0).is_err());
}

#[test]
fn a_task_that_cannot_delegate_or_is_not_strict_gets_no_credential() {
    let (_dir, mut state) = seeded(json!({"delegationEnforcement": "strict"}));
    let db = state.tasks.connection().unwrap();
    assert_eq!(
        issue_work_grant(db, ROOT, 1, 10.0).unwrap_err().message,
        "Task cannot receive a delegation grant"
    );
    // A strict identity names the attempt that is running now, not another.
    assert_eq!(
        issue_enforcement_token(db, ROOT, 2, 10.0)
            .unwrap_err()
            .message,
        "Task cannot receive a strict enforcement identity"
    );
    assert!(issue_enforcement_token(db, ROOT, 1, 10.0).is_ok());
}

#[test]
fn a_grant_reaches_its_subtree_and_no_further() {
    let (_dir, mut state) =
        seeded(json!({"allowDelegation": true, "maxDepth": 2, "delegationEnforcement": "strict"}));
    state
        .create(
            &task(CHILD, "queued"),
            Some(&json!({"delegationEnforcement": "strict"})),
            Some(ROOT),
            3.0,
        )
        .unwrap();
    let other = "t-20261211-000002-cccc";
    state
        .create(
            &task(other, "queued"),
            Some(&json!({"delegationEnforcement": "strict"})),
            None,
            3.0,
        )
        .unwrap();
    let db = state.tasks.connection().unwrap();
    let grant = issue_work_grant(db, ROOT, 1, 10.0).unwrap();
    assert!(require_work_scope(db, &grant, CHILD, false, 11.0).is_ok());
    assert_eq!(
        require_work_scope(db, &grant, other, false, 11.0)
            .unwrap_err()
            .message,
        "Operation is outside the delegated subtree"
    );
    // A reviewer is above what it reviews: its own task is outside a review scope.
    assert!(require_work_scope(db, &grant, ROOT, false, 11.0).is_ok());
    assert!(require_work_scope(db, &grant, ROOT, true, 11.0).is_err());
}

#[test]
fn child_waits_nest_and_close_once() {
    let (_dir, mut state) =
        seeded(json!({"allowDelegation": true, "delegationEnforcement": "strict"}));
    let db = state.tasks.connection().unwrap();
    begin_child_wait(db, ROOT, 10.0).unwrap();
    begin_child_wait(db, ROOT, 12.0).unwrap();
    end_child_wait(db, ROOT, 14.0).unwrap();
    let open: Option<f64> = db
        .query_row(
            "SELECT started_at FROM work_waits WHERE task_id=? AND kind='child'",
            [ROOT],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(open, Some(10.0));
    end_child_wait(db, ROOT, 20.0).unwrap();
    let (started, total): (Option<f64>, f64) = db
        .query_row(
            "SELECT started_at,total_seconds FROM work_waits WHERE task_id=? AND kind='child'",
            [ROOT],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((started, total), (None, 10.0));
}

#[test]
fn events_are_recorded_on_the_node_and_oversized_data_is_refused() {
    let (_dir, mut state) = seeded(json!({"delegationEnforcement": "strict"}));
    let db = state.tasks.connection().unwrap();
    append_work_event(db, ROOT, 5.0, "work.reviewed", &json!({"accepted": true})).unwrap();
    let n: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM work_events WHERE task_id=? AND kind='work.reviewed'",
            [ROOT],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
    let huge = json!({"x": "y".repeat(300 * 1024)});
    assert_eq!(
        append_work_event(db, ROOT, 5.0, "k", &huge)
            .unwrap_err()
            .message,
        "Work record exceeds 256 KiB"
    );
}
