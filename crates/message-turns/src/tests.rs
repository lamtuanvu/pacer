#![allow(clippy::unwrap_used)]
use super::*;

const ID: &str = "t-20261211-000000-abcd";

fn home(task: Value) -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap();
    let mut store = TaskStore::open(dir.path()).unwrap();
    store.insert(&task, 1.0).unwrap();
    let mut ctx = Ctx::from_env();
    ctx.pacer_home = dir.path().to_path_buf();
    ctx.now = 10.0;
    (dir, ctx)
}

fn done(extra: Value) -> Value {
    let mut t = json!({"id": ID, "rev": 1, "state": "done", "createdAt": 1.0,
        "brief": {"goal": "g", "repo": "/r"}, "attempts": [{"startedAt": 2.0, "endedAt": 3.0,
        "exitCode": 0, "executor": "codex"}], "harnessSession": "sess-1", "source": "planner",
        "result": {"executor": "codex", "report": "all done"}, "settledAt": 3.0});
    t.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    t
}

fn send(ctx: &Ctx, from: &str, body: &str, request: Option<&str>) -> Value {
    let mut store = open(ctx).unwrap();
    let to = format!("task:{ID}");
    let m = messages::NewMessage {
        task_id: Some(ID),
        root_id: &to,
        from,
        to: &to,
        kind: "message",
        body,
        reply_to: None,
        request_id: request,
        held: false,
    };
    messages::insert(&mut store, &m, ctx.now).unwrap().0
}

fn read(ctx: &Ctx) -> Value {
    open(ctx).unwrap().read(ID).unwrap().unwrap()
}

#[test]
fn a_settled_task_queues_one_turn_and_a_second_delivery_starts_nothing() {
    let (_d, ctx) = home(done(json!({})));
    send(&ctx, "human", "one more thing", None);
    let first = deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap();
    assert_eq!(first["delivery"], "turn_started", "{first}");
    let t = read(&ctx);
    assert_eq!(t["state"], "queued");
    assert_eq!(t["harnessResume"], "sess-1");
    // At least once, never twice: the queued turn takes the same pending set.
    let again = deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap();
    assert_eq!(again["delivery"], "queued", "{again}");
    assert_eq!(
        messages::turns_for_task(&mut open(&ctx).unwrap(), ID).unwrap(),
        1
    );
    // The restart sweep is idempotent too.
    let swept = recover(&ctx);
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].1["delivery"], "queued");
}

#[test]
fn closed_and_non_task_recipients_start_nothing() {
    let (_d, ctx) = home(done(json!({"msgClosed": true})));
    send(&ctx, "human", "hello", None);
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "closed"
    );
    assert_eq!(
        deliver(&ctx, "human", None, Source::default()).unwrap()["delivery"],
        "pull"
    );
}

#[test]
fn a_task_without_a_turn_capable_runner_keeps_its_messages() {
    let (_d, ctx) = home(done(
        json!({"result": {"executor": "nobody", "report": "x"},
        "attempts": [{"startedAt": 2.0, "endedAt": 3.0, "exitCode": 0}]}),
    ));
    send(&ctx, "human", "hello", None);
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "no_session"
    );
    assert_eq!(read(&ctx)["state"], "done");
}

#[test]
fn a_run_end_reports_once_to_the_reader() {
    let (_d, ctx) = home(done(json!({})));
    on_run_ended(&ctx, ID).unwrap();
    on_run_ended(&ctx, ID).unwrap();
    let mut store = open(&ctx).unwrap();
    let inbox = messages::inbox(&mut store, "external:planner", false, None).unwrap();
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    assert_eq!(inbox[0]["kind"], "report");
    assert!(
        inbox[0]["body"]
            .as_str()
            .unwrap()
            .starts_with("[done] all done")
    );
}

#[test]
fn a_turn_whose_run_ended_before_reading_reports_not_delivered() {
    let (_d, ctx) = home(done(json!({})));
    send(&ctx, "external:planner", "please check", None);
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "turn_started"
    );
    // The attempt failed before it claimed anything.
    let mut store = open(&ctx).unwrap();
    let rev = read(&ctx)["rev"].as_i64().unwrap();
    store
        .update(ID, rev, 11.0, |t| {
            t["state"] = json!("failed");
            t["result"] = json!({"executor": "codex", "report": "line one\nboom"});
            t["attempts"]
                .as_array_mut()
                .unwrap()
                .push(json!({"startedAt": 10.5,
                "endedAt": 11.0, "exitCode": 1}));
        })
        .unwrap();
    drop(store);
    on_run_ended(&ctx, ID).unwrap();
    let mut store = open(&ctx).unwrap();
    let inbox = messages::inbox(&mut store, "external:planner", false, None).unwrap();
    assert_eq!(inbox.len(), 1, "{inbox:?}");
    let body = inbox[0]["body"].as_str().unwrap();
    assert!(body.starts_with("[not delivered]"), "{body}");
    assert!(body.contains("boom"));
    // The messages stay pending, and nothing restarts on its own.
    assert_eq!(
        messages::pending_for(&mut store, &format!("task:{ID}"))
            .unwrap()
            .len(),
        1
    );
    let t = store.read(ID).unwrap().unwrap();
    assert_eq!(t["state"], "failed");
    assert!(t["pendingTurn"].is_null());
}

#[test]
fn a_bridge_delivers_in_process() {
    let (_d, ctx) = home(done(json!({})));
    let m = send(&ctx, "human", "go on", None);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut bridge = NativeBridge { ctx: ctx.clone() };
    let reply = rt
        .block_on(pacer_messaging_ops::msg_writes::Bridge::call(
            &mut bridge,
            json!({"kind": "deliver", "to": format!("task:{ID}"), "message": m["id"]}),
        ))
        .unwrap();
    assert_eq!(reply["delivery"], "turn_started");
    assert!(
        rt.block_on(pacer_messaging_ops::msg_writes::Bridge::call(
            &mut bridge,
            json!({"kind": "nope"})
        ))
        .is_err()
    );
}

#[test]
fn the_restart_sweep_keeps_an_open_question_and_starts_no_turn() {
    let (_d, ctx) = home(done(json!({"state": "needs_input",
        "question": {"id": "q1", "text": "which branch?"}})));
    // A child's run-end report, written by pacer, waits for the answer.
    let mut store = open(&ctx).unwrap();
    let to = format!("task:{ID}");
    let report = messages::NewMessage {
        task_id: Some(ID),
        root_id: &to,
        from: "task:t-20261211-000001-beef",
        to: &to,
        kind: "report",
        body: "[done] child finished",
        reply_to: None,
        request_id: Some("report:t-20261211-000001-beef#1"),
        held: false,
    };
    messages::insert(&mut store, &report, ctx.now).unwrap();
    drop(store);
    let swept = recover(&ctx);
    assert_eq!(swept.len(), 1, "{swept:?}");
    assert_eq!(swept[0].1["delivery"], "queued", "{swept:?}");
    let t = read(&ctx);
    assert_eq!(t["state"], "needs_input");
    assert_eq!(t["question"]["id"], "q1", "{t}");
    assert!(t["pendingTurn"].is_null());
    assert_eq!(
        messages::turns_for_task(&mut open(&ctx).unwrap(), ID).unwrap(),
        0
    );
}

#[test]
fn the_restart_sweep_hands_a_replaced_tasks_messages_to_its_running_retry() {
    let retry = "t-20261211-000002-cafe";
    let (_d, ctx) = home(done(json!({"state": "failed", "retriedBy": retry})));
    let mut store = open(&ctx).unwrap();
    store
        .insert(
            &json!({"id": retry, "rev": 1, "state": "running", "createdAt": 5.0,
                "brief": {"goal": "g", "repo": "/r"}, "attempts": [], "retryOf": ID}),
            5.0,
        )
        .unwrap();
    drop(store);
    send(&ctx, "human", "use the other API", None);
    let swept = recover(&ctx);
    assert_eq!(swept.len(), 1, "{swept:?}");
    assert_eq!(swept[0].1["delivery"], "queued", "{swept:?}");
    // The replaced task is not resumed beside its retry.
    let t = read(&ctx);
    assert_eq!(t["state"], "failed");
    assert!(t["pendingTurn"].is_null());
    let mut store = open(&ctx).unwrap();
    assert_eq!(messages::turns_for_task(&mut store, ID).unwrap(), 0);
    assert!(
        messages::pending_for(&mut store, &format!("task:{ID}"))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        messages::pending_for(&mut store, &format!("task:{retry}"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_restart_sweep_removes_a_turn_row_a_crashed_queue_left() {
    let (_d, mut ctx) = home(done(json!({})));
    let mut store = open(&ctx).unwrap();
    let to = format!("task:{ID}");
    let row = messages::TurnRow {
        id: &format!("{ID}#2.1"),
        task_id: ID,
        root_id: &to,
        at: 1.0,
    };
    messages::record_turn(&mut store, &row).unwrap();
    drop(store);
    ctx.now = 100.0;
    send(&ctx, "human", "one more thing", None);
    let swept = recover(&ctx);
    assert_eq!(swept[0].1["delivery"], "turn_started", "{swept:?}");
    // The turn that starts now is the only one on the ledger.
    let mut store = open(&ctx).unwrap();
    assert_eq!(messages::turns_for_task(&mut store, ID).unwrap(), 1);
    assert_eq!(read(&ctx)["pendingTurn"]["id"], json!(format!("{ID}#2.1")));
}

#[test]
fn a_running_task_keeps_its_messages_for_the_runs_end_while_no_driver_steers() {
    let (_d, ctx) = home(done(json!({"state": "running",
        "run": {"dir": "/nonexistent", "pid": 1, "attempt": 2, "executor": "codex"}})));
    send(&ctx, "human", "also this", None);
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "queued"
    );
    assert_eq!(
        messages::pending_for(&mut open(&ctx).unwrap(), &format!("task:{ID}"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_running_managed_work_child_pulls_and_is_never_steered() {
    let (_d, ctx) = home(done(json!({"state": "running",
        "run": {"dir": "/nonexistent", "pid": 1, "attempt": 2, "executor": "codex"}})));
    open(&ctx)
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE work_nodes(task_id TEXT PRIMARY KEY, parent_id TEXT, root_id TEXT NOT NULL, \
             depth INTEGER NOT NULL, options TEXT NOT NULL, dependencies TEXT NOT NULL DEFAULT '[]');
             INSERT INTO work_nodes VALUES('{ID}', NULL, '{ID}', 0, '{{}}', '[]');"
        ))
        .unwrap();
    send(&ctx, "human", "status?", None);
    assert_eq!(
        deliver(&ctx, &format!("task:{ID}"), None, Source::default()).unwrap()["delivery"],
        "pull"
    );
}

/// A write that changes the task's revision (an unchanged record keeps its revision).
fn bump(store: &mut TaskStore) -> i64 {
    let before = store.read(ID).unwrap().unwrap()["rev"].as_i64().unwrap();
    let after = store
        .update_current(ID, 10.5, |t| {
            t["bookkeeping"] = json!(before);
            Ok(())
        })
        .unwrap()["rev"]
        .as_i64()
        .unwrap();
    assert!(after > before);
    after
}

#[test]
fn a_task_that_changes_between_the_check_and_the_queue_is_checked_again() {
    let (_d, ctx) = home(done(json!({})));
    send(&ctx, "human", "one more thing", None);
    let mut first = true;
    let reply = deliver_with(
        &ctx,
        &format!("task:{ID}"),
        None,
        Source::default(),
        &mut |store| {
            if std::mem::take(&mut first) {
                bump(store);
            }
        },
    )
    .unwrap();
    assert_eq!(reply["delivery"], "turn_started", "{reply}");
    assert_eq!(read(&ctx)["state"], "queued");
    assert_eq!(
        messages::turns_for_task(&mut open(&ctx).unwrap(), ID).unwrap(),
        1
    );
}

#[test]
fn a_task_that_keeps_changing_leaves_its_messages_pending_without_a_stray_turn() {
    let (_d, ctx) = home(done(json!({})));
    send(&ctx, "human", "one more thing", None);
    let mut tries = 0;
    let reply = deliver_with(
        &ctx,
        &format!("task:{ID}"),
        None,
        Source::default(),
        &mut |store| {
            tries += 1;
            bump(store);
        },
    )
    .unwrap();
    assert_eq!(reply["delivery"], "queued", "{reply}");
    assert_eq!(tries, QUEUE_TRIES);
    let mut store = open(&ctx).unwrap();
    assert_eq!(messages::turns_for_task(&mut store, ID).unwrap(), 0);
    assert_eq!(
        messages::pending_for(&mut store, &format!("task:{ID}"))
            .unwrap()
            .len(),
        1
    );
}
