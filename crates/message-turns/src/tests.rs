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
