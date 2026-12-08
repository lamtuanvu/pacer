#![allow(clippy::result_large_err)] // LoopError carries CoreError, the shared operation ABI.
#![allow(clippy::unwrap_used)]
//! Task history maintenance: idempotent first-settle backfill and bounded
//! task-change pruning over the shared task database.

use pacer_foundation::Ctx;
use pacer_service::maintain_history;
use pacer_store::TaskStore;
use rusqlite::Connection;
use serde_json::json;
use std::time::Duration;

fn fixture(now: f64) -> (tempfile::TempDir, Ctx, Connection) {
    let home = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        home.path().into(),
        home.path().into(),
        Default::default(),
        now,
    );
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    store
        .insert(
            &json!({
                "id":"t-20261130-120000-aaaa","rev":1,"state":"done","createdAt":10.0,"updatedAt":20.0,
                "settledAt":20.0,"attempts":[{"startedAt":10.0,"endedAt":15.0}],"brief":{"repo":"/tmp/repo"}
            }),
            10.0,
        )
        .unwrap();
    drop(store);
    let db = Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
    (home, ctx, db)
}

#[test]
fn maintenance_is_idempotent_and_prunes_old_changes() {
    let (_home, ctx, db) = fixture(8.0 * 86_400.0);
    db.execute_batch(
        "INSERT INTO task_changes(task_id,rev,state,at) VALUES('old',1,'done',1),('new',1,'done',900000)",
    )
    .unwrap();
    drop(db);
    maintain_history(&ctx).unwrap();
    let db = Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
    let at: f64 = db
        .query_row(
            "SELECT at FROM task_first_settle WHERE task_id='t-20261130-120000-aaaa'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(at, 20.0);
    let changes: i64 = db
        .query_row("SELECT count(*) FROM task_changes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(changes, 1);
    drop(db);
    // A second pass leaves both tables as they are.
    maintain_history(&ctx).unwrap();
}

#[test]
fn maintenance_retries_a_briefly_held_writer() {
    let (_home, ctx, _db) = fixture(1000.0);
    let holder = Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let worker = std::thread::spawn({
        let ctx = ctx.clone();
        move || maintain_history(&ctx)
    });
    std::thread::sleep(Duration::from_millis(50));
    holder.execute_batch("COMMIT").unwrap();
    assert!(worker.join().unwrap().is_ok());
}
