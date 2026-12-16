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
    // No strategy loads: no options, as TypeScript's `optionsFor` answers `[]`.
    assert_eq!(detail["derived"]["retryOptions"], "cached");
    assert_eq!(detail["retryOptions"], json!([]));
    assert_eq!(detail["derived"]["tokens"], "ready");
    // No usage record: one unknown reading per attempt, and an unknown roll-up.
    assert_eq!(detail["attempts"][0]["tokens"]["coverage"], "unknown");
    assert_eq!(detail["tokens"]["unknownAttempts"], 1);
    assert_eq!(detail["tokens"]["lowerBound"], true);
    assert_eq!(detail["derived"]["files"], "unavailable");
    // A settled task has no in-flight attempt.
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
            None,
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

const STRATEGY: &str = "planner: claude-code\naccounts:\n  claude: {kind: claude}\n  codex: {kind: codex}\nrunners:\n  claude-code: {}\n  codex: {}\n";

fn strategy_ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(".pacer");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("strategy.yaml"), STRATEGY).unwrap();
    let ctx = Ctx::with(dir.path().to_path_buf(), home, Default::default(), 100.);
    (dir, ctx)
}

fn parts(value: Value) -> pacer_foundation::api::OpFuture<'static> {
    Box::pin(async move { Ok(value) })
}

/// A pending attempt shows as `current_attempt` (as in `task.list`) and a managed child shows
/// `work`, which replaces `managedSkip` (TypeScript `taskDetailEnrichment`).
#[tokio::test(flavor = "current_thread")]
async fn work_replaces_managed_skip_and_a_pending_attempt_is_current() {
    let (_dir, ctx) = strategy_ctx();
    let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
    let (root, child) = ("t-20260101-000001-aaa1", "t-20260101-000001-aaa2");
    for (id, origin) in [(root, "human"), (child, "planner")] {
        store.insert(&json!({"id":id,"rev":1,"state":"running","createdAt":1,"origin":origin,"executor":"codex","attemptStartedAt":5,"pendingAttempt":{"model":"m","usageAtStart":{"account":"codex"}},"brief":{"repo":"/repo"},"attempts":[],"managedSkip":{"reason":"why"}}),1.).unwrap();
    }
    store.connection().unwrap().execute_batch(&format!(
        "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL, depth INTEGER NOT NULL, options TEXT NOT NULL, dependencies TEXT NOT NULL DEFAULT '[]');
         INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options) VALUES('{root}',NULL,'{root}',0,'{{\"allowDelegation\":true}}');
         INSERT INTO work_nodes(task_id,parent_id,root_id,depth,options) VALUES('{child}','{root}','{root}',1,'{{}}');"
    )).unwrap();
    drop(store);
    let top = task_get(&ctx, json!({"id": root})).await.unwrap();
    assert_eq!(
        top["work"],
        json!({"rootId":root,"parentId":null,"depth":0,"allowDelegation":true,"userStarted":true})
    );
    assert!(top.get("managedSkip").is_none());
    assert_eq!(top["current_attempt"]["executor"], "codex");
    assert_eq!(top["current_attempt"]["account"], "codex");
    assert_eq!(top["current_attempt"]["started_at"], 5);
    let leaf = task_get(&ctx, json!({"id": child})).await.unwrap();
    assert_eq!(
        leaf["work"],
        json!({"rootId":root,"parentId":root,"depth":1})
    );
}

/// Without a work node `managedSkip` stays (`task.managedSkip && !work`).
#[tokio::test(flavor = "current_thread")]
async fn managed_skip_stays_without_a_work_node() {
    let (_dir, ctx) = strategy_ctx();
    let id = "t-20260101-000001-bbb1";
    TaskStore::open(&ctx.pacer_home).unwrap().insert(&json!({"id":id,"rev":1,"state":"done","createdAt":1,"brief":{"repo":"/repo"},"attempts":[],"managedSkip":{"reason":"why","extra":1}}),1.).unwrap();
    let detail = task_get(&ctx, json!({"id": id})).await.unwrap();
    assert_eq!(detail["managedSkip"], json!({"reason":"why"}));
    assert!(detail.get("work").is_none());
    // A door without the usage broker does not claim to have composed the options.
    assert_eq!(detail["derived"]["retryOptions"], "unavailable");
}

/// The options come from the cache-only broker parts, as `task.retry_options` does: the
/// executor that ran the task is not offered, the other is, with its row state.
#[tokio::test(flavor = "current_thread")]
async fn retry_options_come_from_the_cached_broker_parts() {
    let (_dir, ctx) = strategy_ctx();
    let id = "t-20260101-000001-ccc1";
    TaskStore::open(&ctx.pacer_home).unwrap().insert(&json!({"id":id,"rev":1,"state":"failed","kind":"feature","executor":"claude-code","createdAt":1,"brief":{"repo":"/repo"},"attempts":[{"startedAt":10,"endedAt":20,"executor":"claude-code"}]}),1.).unwrap();
    let provider = |id: &str, account: &str| json!({"id": id, "account": account, "usage": "quota", "windows": [], "binding": null, "signedIn": true});
    let reading =
        json!({"providers": [provider("claude-code","claude"), provider("codex","codex")]});
    let detail = task_get_with_parts(&ctx, json!({"id": id}), Some(parts(reading)))
        .await
        .unwrap();
    assert_eq!(detail["derived"]["retryOptions"], "cached");
    assert!(detail.get("policyError").is_none());
    let options = detail["retryOptions"].as_array().unwrap();
    assert_eq!(options.len(), 1, "{options:?}");
    assert_eq!(options[0]["id"], "codex");
    // The same rows `task.retry_options` answers.
    let direct = crate::status_ops::task_retry_options(
        &ctx,
        json!({"id": id}),
        parts(json!({"providers": [provider("claude-code","claude"), provider("codex","codex")]})),
    )
    .await
    .unwrap();
    assert_eq!(detail["retryOptions"], direct);
    // A failed reading is a policyError with no options, as TypeScript's catch.
    let failed = task_get_with_parts(
        &ctx,
        json!({"id": id}),
        Some(Box::pin(async {
            Err(CoreError::new(Code::Internal, "no reading"))
        })),
    )
    .await
    .unwrap();
    assert_eq!(failed["policyError"], "no reading");
    assert_eq!(failed["retryOptions"], json!([]));
}
