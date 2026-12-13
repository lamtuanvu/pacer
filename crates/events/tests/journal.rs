#![allow(clippy::unwrap_used)]
mod support;
use pacer_events::{journal, ledger};
use pacer_store::{
    TaskStore,
    outbox::{append_outbox_for_publish, read_latest},
    publish, publish_with,
};
use serde_json::{Value, json};
use support::*;

fn task_event(id: &str, state: &str) -> Value {
    json!({"type":"task","data":{"id":id,"state":state,"updatedAt":5,"goal":"g","executor":null,"backend":null,"worktree":null}})
}
fn alert_event(key: &str) -> Value {
    json!({"type":"alert","data":{"key":key,"level":"warn","title":"t","body":"b","at":5}})
}
fn seqs(home: &std::path::Path) -> Vec<u64> {
    outbox(home)
        .iter()
        .map(|e| e["seq"].as_u64().unwrap())
        .collect()
}

/// Stages a receipt and publishes, the way the pump does, without committing a checkpoint.
fn publish_staged(home: &std::path::Path, events: &[Value]) {
    let c = ctx(home, 2000.0);
    let report = publish_with(
        &c,
        events,
        Some(&|entries: &[Value]| journal::prepare(&c, entries)),
    );
    assert_eq!(report.transports, ["outbox"], "{report:?}");
}

#[test]
fn a_published_batch_with_no_checkpoint_is_proven_by_its_pin_and_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    publish_staged(home, &[task_event(A, "failed"), alert_event("task-a")]);
    // The process died before the checkpoint: receipt and pin are still there.
    assert!(home.join("link/pump-publish.json").exists());
    let mut store = TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    ledger::ensure(db).unwrap();
    let replayed = journal::recover(&ctx(home, 2100.0), db).unwrap();
    assert!(replayed.is_empty());
    assert_eq!(seqs(home), [1, 2]);
    assert!(!home.join("link/pump-publish.json").exists());
    assert!(!home.join("link/pump-publish-0.jsonl").exists());
    // The checkpoint is rebuilt from the proven task row, and the event is handed on.
    let rows = ledger::read(db, &[A.to_owned()]).unwrap();
    assert_eq!(rows[A].state.as_deref(), Some("failed"));
    let pending = journal::pending_notifications(&ctx(home, 2100.0)).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(read_latest(&ctx(home, 2100.0))["seq"], 2);
}

#[test]
fn a_receipt_whose_append_never_happened_is_replayed_once_with_the_next_seq() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let c = ctx(home, 2000.0);
    publish(&c, &[alert_event("earlier")]);
    // Stage a receipt for two entries, then die before appending anything.
    let entries = vec![
        json!({"seq":2,"at":2000,"envelope":task_event(A, "failed")}),
        json!({"seq":3,"at":2000,"envelope":alert_event("task-a")}),
    ];
    journal::prepare(&c, &entries).unwrap();
    let mut store = TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    ledger::ensure(db).unwrap();
    let replayed = journal::recover(&ctx(home, 2100.0), db).unwrap();
    assert_eq!(replayed.len(), 2);
    assert_eq!(seqs(home), [1, 2, 3]);
    assert_eq!(read_latest(&c)["seq"], 3);
    // A second recovery has nothing left to do.
    assert!(journal::recover(&ctx(home, 2200.0), db).unwrap().is_empty());
    assert_eq!(seqs(home), [1, 2, 3]);
}

#[test]
fn a_half_written_batch_replays_only_the_missing_suffix_without_a_gap_or_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let c = ctx(home, 2000.0);
    let entries = vec![
        json!({"seq":1,"at":2000,"envelope":task_event(A, "failed")}),
        json!({"seq":2,"at":2000,"envelope":alert_event("task-a")}),
    ];
    journal::prepare(&c, &entries).unwrap();
    // Only the first line reached the outbox, and latest.json never advanced.
    append_outbox_for_publish(&c, &entries[..1]).unwrap();
    let mut store = TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    ledger::ensure(db).unwrap();
    let replayed = journal::recover(&ctx(home, 2100.0), db).unwrap();
    assert_eq!(replayed, [alert_event("task-a")]);
    assert_eq!(seqs(home), [1, 2]);
    let latest = read_latest(&c);
    assert_eq!(latest["seq"], 2);
    assert_eq!(latest["alerts"][0]["key"], "task-a");
}

#[test]
fn rotation_after_the_append_cannot_erase_the_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    publish_staged(home, &[task_event(A, "failed")]);
    let c = ctx(home, 2001.0);
    // Another publisher appends past the rotation threshold, replacing the public file.
    let many: Vec<Value> = (0..1300).map(|i| alert_event(&format!("k{i}"))).collect();
    publish(&c, &many);
    assert!(seqs(home).len() < 1300, "rotated");
    let mut store = TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    ledger::ensure(db).unwrap();
    let replayed = journal::recover(&ctx(home, 2100.0), db).unwrap();
    assert!(
        replayed.is_empty(),
        "the pinned bytes still prove the task event"
    );
    assert_eq!(
        ledger::read(db, &[A.to_owned()]).unwrap()[A]
            .state
            .as_deref(),
        Some("failed")
    );
}

#[test]
fn a_torn_tail_keeps_the_receipt_and_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let c = ctx(home, 2000.0);
    let entries = vec![json!({"seq":1,"at":2000,"envelope":alert_event("x")})];
    journal::prepare(&c, &entries).unwrap();
    std::fs::write(
        home.join("link/outbox.jsonl"),
        b"{\"seq\":1,\"at\":2000,\"env",
    )
    .unwrap();
    let mut store = TaskStore::open(home).unwrap();
    let db = store.connection().unwrap();
    ledger::ensure(db).unwrap();
    let error = journal::recover(&ctx(home, 2100.0), db).unwrap_err();
    assert!(error.to_string().contains("incomplete line"), "{error}");
    assert!(home.join("link/pump-publish.json").exists());
}

#[test]
fn a_pending_receipt_refuses_a_second_publication() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    publish_staged(home, &[alert_event("one")]);
    let c = ctx(home, 2001.0);
    let report = publish_with(
        &c,
        &[alert_event("two")],
        Some(&|e: &[Value]| journal::prepare(&c, e)),
    );
    assert!(report.transports.is_empty());
    assert!(
        report.errors[0].contains("recovery is pending"),
        "{report:?}"
    );
    assert_eq!(seqs(home), [1]);
}
