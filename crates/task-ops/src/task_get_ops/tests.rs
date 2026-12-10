#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;

#[tokio::test(flavor = "current_thread")]
async fn task_get_is_native_store_only_detail() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Default::default(),
        100.,
    );
    let id = "t-20260101-000001-aaab";
    TaskStore::open(dir.path()).unwrap().insert(&json!({"id":id,"rev":1,"state":"done","createdAt":1,"brief":{"repo":"/repo"},"attempts":[{"startedAt":10,"endedAt":20}]}),1.).unwrap();
    let detail = task_get(&ctx, json!({"id": id})).await.unwrap();
    assert_eq!(detail["id"], id);
    assert_eq!(detail["derived"]["retryOptions"], "cached");
    assert!(detail.get("current_attempt").is_none());
    let missing = task_get(&ctx, json!({"id": "t-20260101-000001-ffff"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, Code::NotFound);
    assert_eq!(
        task_get(&ctx, json!({})).await.unwrap_err().code,
        Code::InvalidInput
    );
}

#[tokio::test(flavor = "current_thread")]
async fn cold_task_get_does_not_block_runtime_timers() {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Default::default(),
        100.,
    );
    let id = "t-20260101-000001-aaaa";
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"done","createdAt":1,"brief":{"repo":"/repo"},"attempts":[{"startedAt":10,"endedAt":20,"usageAtStart":{}}]}),1.).unwrap();
    let (send, receive) = mpsc::channel();
    // The blocking cost bootstrap must wait for this external writer. A Tokio
    // current-thread timer must still run while that task.get is pending.
    let holder = thread::spawn(move || {
        store
            .connection()
            .unwrap()
            .execute_batch("BEGIN IMMEDIATE")
            .unwrap();
        send.send(()).unwrap();
        thread::sleep(Duration::from_millis(250));
        store.connection().unwrap().execute_batch("COMMIT").unwrap();
    });
    receive.recv().unwrap();
    let request = tokio::spawn(async move {
        task_get_with_probe(
            &ctx,
            id,
            SessionProbeParts {
                active: Default::default(),
                alive_pids: Default::default(),
            },
        )
        .await
    });
    let start = Instant::now();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let elapsed = start.elapsed();
    request.await.unwrap().unwrap();
    holder.join().unwrap();
    assert!(
        elapsed < Duration::from_millis(150),
        "runtime timer stalled for {elapsed:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_pending_agent_check_withholds_the_acceptance_result() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Default::default(),
        100.,
    );
    let id = "t-20260101-000001-aaac";
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"done","createdAt":1,"brief":{"repo":"/repo","acceptance":"make test"},"attempts":[{"startedAt":10,"endedAt":20}],"result":{"acceptance":{"cmd":"make test","passed":true,"tail":"ok"}}}),1.).unwrap();
    let state = |detail: &Value| detail["acceptance"]["state"].as_str().unwrap().to_owned();
    // No checks table: the result shows.
    assert_eq!(
        state(&task_get(&ctx, json!({"id": id})).await.unwrap()),
        "passed"
    );
    let db = store.connection().unwrap();
    db.execute_batch("CREATE TABLE agent_session_checks(task TEXT PRIMARY KEY,generation INTEGER NOT NULL,verified INTEGER NOT NULL,checking INTEGER NOT NULL DEFAULT 0)").unwrap();
    db.execute(
        "INSERT INTO agent_session_checks(task,generation,verified) VALUES(?,1,1)",
        [id],
    )
    .unwrap();
    // A verified check: the result shows.
    assert_eq!(
        state(&task_get(&ctx, json!({"id": id})).await.unwrap()),
        "passed"
    );
    // A pending check: withheld, as TypeScript does.
    db.execute(
        "UPDATE agent_session_checks SET generation=2 WHERE task=?",
        [id],
    )
    .unwrap();
    let detail = task_get(&ctx, json!({"id": id})).await.unwrap();
    assert_eq!(state(&detail), "pending");
    assert_eq!(detail["acceptance"]["tail"], "");
    // An unreadable table fails closed.
    db.execute_batch(
        "DROP TABLE agent_session_checks; CREATE TABLE agent_session_checks(task TEXT)",
    )
    .unwrap();
    assert_eq!(
        state(&task_get(&ctx, json!({"id": id})).await.unwrap()),
        "pending"
    );
}
