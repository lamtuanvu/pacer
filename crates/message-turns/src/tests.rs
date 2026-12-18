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

// ---- turn admission (A6): the policy plugins `task.delegate` asks are asked for a turn too ----

mod admission {
    use super::*;
    use pacer_lifecycle::policy::{
        AdapterError, POLICY_UNAVAILABLE, PolicyHook, PolicyMode, PolicyPoint, PolicyProvider,
        PolicyReceipt, PolicyRole, set_provider,
    };
    use std::{
        sync::{Arc, Mutex},
        time::Instant,
    };

    const PLUGIN: &str = "stub-policy";

    /// What the stub plugin answers at each point, and what it was asked.
    #[derive(Default)]
    struct Stub {
        delegate: Mutex<Option<AdapterError>>,
        route: Mutex<Option<AdapterError>>,
        /// Candidates the route decision removes.
        exclude: Mutex<Vec<String>>,
        seen: Mutex<Vec<(PolicyPoint, Value)>>,
    }

    struct Hook(Arc<Stub>, PolicyMode);

    impl PolicyHook for Hook {
        fn id(&self) -> &str {
            PLUGIN
        }
        fn mode(&self) -> PolicyMode {
            self.1
        }
        fn decide(
            &self,
            point: PolicyPoint,
            input: &Value,
            _: Instant,
        ) -> Result<PolicyReceipt, AdapterError> {
            self.0.seen.lock().unwrap().push((point, input.clone()));
            let verdict = match point {
                PolicyPoint::Route => self.0.route.lock().unwrap().clone(),
                _ => self.0.delegate.lock().unwrap().clone(),
            };
            if let Some(error) = verdict {
                return Err(error);
            }
            let mut input = input.clone();
            if point == PolicyPoint::Route {
                let gone = self.0.exclude.lock().unwrap().clone();
                let kept: Vec<Value> = input["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| !gone.iter().any(|g| Some(g.as_str()) == c.as_str()))
                    .cloned()
                    .collect();
                input["candidates"] = json!(kept);
            }
            Ok(PolicyReceipt { input })
        }
    }

    struct Provider(Arc<Stub>, PolicyMode);

    impl PolicyProvider for Provider {
        fn resolve(&self, _: &Ctx, _: &str) -> PolicyRole {
            PolicyRole::Hook(Arc::new(Hook(self.0.clone(), self.1)))
        }
    }

    /// A settled task in a home whose strategy grants the stub plugin under `mode`; `plugin`
    /// says whether a service answers for it.
    fn policy_home(
        mode: &str,
        plugin: Option<Arc<Stub>>,
        task: Value,
    ) -> (
        tempfile::TempDir,
        Ctx,
        Option<pacer_lifecycle::policy::ProviderGuard>,
    ) {
        // A delegated task has its repository resolved already.
        let mut task = task;
        if task["repo"].is_null() {
            task["repo"] = json!({"key": "github.com/a/b"});
        }
        let (dir, ctx) = home(task);
        std::fs::write(
            dir.path().join("strategy.yaml"),
            format!("planner: claude-code\naccounts:\n  claude: {{kind: claude}}\n  codex: {{kind: codex}}\nrunners:\n  codex: {{}}\nrouting:\n  - default: [codex]\nplugins:\n  policy:\n    mode: {mode}\n  installed:\n    {PLUGIN}: {{version: 1.0.0, capabilities: [log], policy: true}}\n"),
        )
        .unwrap();
        let mode = if mode == "closed" {
            PolicyMode::Closed
        } else {
            PolicyMode::Open
        };
        let guard =
            plugin.map(|stub| set_provider(&ctx.pacer_home, Arc::new(Provider(stub, mode))));
        (dir, ctx, guard)
    }

    fn pending(ctx: &Ctx) -> usize {
        messages::pending_for(&mut open(ctx).unwrap(), &format!("task:{ID}"))
            .unwrap()
            .len()
    }

    fn deliver_now(ctx: &Ctx) -> Value {
        deliver(ctx, &format!("task:{ID}"), None, Source::default()).unwrap()
    }

    /// A held turn left everything as it was: no queued attempt, no turn row, messages pending.
    fn nothing_started(ctx: &Ctx) {
        let t = read(ctx);
        assert_eq!(t["state"], "done", "{t}");
        assert!(t["pendingTurn"].is_null(), "{t}");
        assert_eq!(
            messages::turns_for_task(&mut open(ctx).unwrap(), ID).unwrap(),
            0
        );
        assert_eq!(pending(ctx), 1);
    }

    #[test]
    fn an_allowing_plugin_is_asked_the_delegate_decision_and_the_turn_starts() {
        let stub = Arc::new(Stub::default());
        let (_d, ctx, _g) = policy_home("closed", Some(stub.clone()), done(json!({})));
        send(&ctx, "human", "one more thing", None);
        assert_eq!(deliver_now(&ctx)["delivery"], "turn_started");
        let seen = stub.seen.lock().unwrap();
        let points: Vec<_> = seen.iter().map(|(p, _)| *p).collect();
        assert_eq!(points, [PolicyPoint::Delegate, PolicyPoint::Route]);
        assert_eq!(seen[0].0, PolicyPoint::Delegate);
        assert_eq!(seen[0].1["goal"], "g");
        assert_eq!(seen[0].1["repo"], "/r");
        assert_eq!(seen[0].1["requestedExecutor"], "codex");
        assert_eq!(seen[0].1["placement"], "auto");
    }

    #[test]
    fn a_veto_holds_the_turn_with_the_plugins_reason_and_starts_nothing() {
        let stub = Arc::new(Stub::default());
        *stub.delegate.lock().unwrap() = Some(AdapterError::Veto("not on fridays".into()));
        for mode in ["closed", "open"] {
            let (_d, ctx, _g) = policy_home(mode, Some(stub.clone()), done(json!({})));
            send(&ctx, "task:other", "one more thing", None);
            let reply = deliver_now(&ctx);
            assert_eq!(reply["delivery"], "held", "{mode}: {reply}");
            assert_eq!(reply["hold"]["reason"], "not on fridays");
            assert_eq!(reply["hold"]["plugin"], PLUGIN);
            nothing_started(&ctx);
            // The sender is told once, however often the turn is tried again.
            assert_eq!(deliver_now(&ctx)["delivery"], "held");
            let mut store = open(&ctx).unwrap();
            let told = messages::pending_for(&mut store, "task:other").unwrap();
            assert_eq!(told.len(), 1, "{told:?}");
            assert!(
                told[0]["body"].as_str().unwrap().contains("not on fridays"),
                "{told:?}"
            );
            assert_eq!(told[0]["from"], format!("task:{ID}"));
        }
    }

    #[test]
    fn a_failing_or_unreachable_plugin_holds_under_a_closed_policy_and_is_ignored_under_an_open_one()
     {
        for (error, closed_reason) in [
            (
                AdapterError::Failed("timed out".into()),
                "Policy decision failed",
            ),
            (
                AdapterError::Unavailable("crashed".into()),
                "policy plugin stub-policy is unavailable (crashed)",
            ),
        ] {
            let stub = Arc::new(Stub::default());
            *stub.delegate.lock().unwrap() = Some(error);
            let (_d, ctx, _g) = policy_home("closed", Some(stub.clone()), done(json!({})));
            send(&ctx, "human", "one more thing", None);
            let reply = deliver_now(&ctx);
            assert_eq!(reply["delivery"], "held", "{reply}");
            assert_eq!(reply["hold"]["reason"], closed_reason);
            nothing_started(&ctx);
            let (_d, ctx, _g) = policy_home("open", Some(stub), done(json!({})));
            send(&ctx, "human", "one more thing", None);
            assert_eq!(deliver_now(&ctx)["delivery"], "turn_started");
        }
    }

    #[test]
    fn a_closed_policy_with_no_plugin_able_to_answer_holds_as_task_delegate_refuses() {
        let (_d, ctx, _g) = policy_home("closed", None, done(json!({})));
        send(&ctx, "human", "one more thing", None);
        let reply = deliver_now(&ctx);
        assert_eq!(reply["delivery"], "held", "{reply}");
        assert_eq!(reply["hold"]["reason"], POLICY_UNAVAILABLE);
        nothing_started(&ctx);
        // An open policy goes on without it.
        let (_d, ctx, _g) = policy_home("open", None, done(json!({})));
        send(&ctx, "human", "one more thing", None);
        assert_eq!(deliver_now(&ctx)["delivery"], "turn_started");
    }

    #[test]
    fn a_strategy_that_cannot_be_read_holds_instead_of_reading_as_open() {
        let (d, ctx) = home(done(json!({})));
        std::fs::write(d.path().join("strategy.yaml"), "plugins: [unterminated").unwrap();
        send(&ctx, "human", "one more thing", None);
        assert_eq!(deliver_now(&ctx)["delivery"], "held");
        nothing_started(&ctx);
    }

    #[test]
    fn a_live_steer_asks_the_route_decision_over_the_prior_executor() {
        let stub = Arc::new(Stub::default());
        let (_d, ctx, _g) = policy_home(
            "closed",
            Some(stub.clone()),
            done(json!({"state": "running", "run": {"dir": "/x", "pid": 1, "attempt": 2}})),
        );
        let mut store = open(&ctx).unwrap();
        let mut verdict = |live| crate::admit::admit(&ctx, &mut store, ID, live).unwrap();
        assert_eq!(verdict(true), Some(Ok("codex".to_owned())));
        let seen = stub.seen.lock().unwrap().clone();
        let points: Vec<_> = seen.iter().map(|(p, _)| *p).collect();
        assert_eq!(
            points,
            [PolicyPoint::Delegate, PolicyPoint::Route],
            "{seen:?}"
        );
        assert_eq!(seen[1].1, json!({"taskId": ID, "candidates": ["codex"]}));
        // A route veto holds the steer with the plugin's reason ...
        *stub.route.lock().unwrap() = Some(AdapterError::Veto("busy".into()));
        let hold = verdict(true).unwrap().unwrap_err();
        assert_eq!(
            (hold.reason.as_str(), hold.plugin.as_deref()),
            ("busy", Some(PLUGIN))
        );
        // ... and so does a route that leaves no executor.
        *stub.route.lock().unwrap() = None;
        *stub.exclude.lock().unwrap() = vec!["codex".into()];
        let hold = verdict(true).unwrap().unwrap_err();
        assert_eq!(
            hold.reason,
            "No executor is admitted for this task's next turn"
        );
    }

    /// Two local headless runners under one routing rule, and a planner on neither.
    fn two_runners(dir: &std::path::Path, extra: &str) {
        std::fs::write(
            dir.join("strategy.yaml"),
            format!("planner: codex#plan\naccounts:\n  plan: {{kind: codex, home: {home}/plan}}\n  claude: {{kind: claude}}\n  codex: {{kind: codex}}\nrunners:\n  codex: {{}}\n  claude-code: {{}}\nrouting:\n  - default: [codex, claude-code]\nplugins:\n  policy:\n    mode: closed\n  installed:\n    {PLUGIN}: {{version: 1.0.0, capabilities: [log], policy: true}}\n{extra}", home = dir.display()),
        )
        .unwrap();
    }

    fn pending_turn(ctx: &Ctx) -> Value {
        read(ctx)["pendingTurn"].clone()
    }

    #[test]
    fn a_queued_turn_asks_route_over_its_candidates_and_a_veto_holds_the_messages() {
        let stub = Arc::new(Stub::default());
        let (d, ctx, _g) = policy_home("closed", Some(stub.clone()), done(json!({})));
        two_runners(d.path(), "");
        *stub.route.lock().unwrap() = Some(AdapterError::Veto("busy".into()));
        send(&ctx, "task:other", "one more thing", None);
        let reply = deliver_now(&ctx);
        assert_eq!(reply["delivery"], "held", "{reply}");
        assert_eq!(reply["hold"]["reason"], "busy");
        assert_eq!(reply["hold"]["plugin"], PLUGIN);
        // The task stays as it was; the sender is told.
        nothing_started(&ctx);
        let route = stub
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| *p == PolicyPoint::Route)
            .cloned();
        assert_eq!(
            route.unwrap().1,
            json!({"taskId": ID, "candidates": ["codex", "claude-code"]})
        );
        let told = messages::pending_for(&mut open(&ctx).unwrap(), "task:other").unwrap();
        assert!(
            told.iter()
                .any(|m| m["body"].as_str().unwrap().contains("busy"))
        );
    }

    #[test]
    fn an_excluded_prior_executor_replays_the_thread_on_the_first_admitted_one() {
        let stub = Arc::new(Stub::default());
        let (d, ctx, _g) = policy_home("closed", Some(stub.clone()), done(json!({})));
        two_runners(d.path(), "");
        *stub.exclude.lock().unwrap() = vec!["codex".into()];
        send(&ctx, "human", "one more thing", None);
        assert_eq!(deliver_now(&ctx)["delivery"], "turn_started");
        let turn = pending_turn(&ctx);
        assert_eq!(turn["executor"], "claude-code", "{turn}");
        assert_eq!(turn["replay"], true, "{turn}");
        assert!(turn.get("session").is_none(), "{turn}");
        // Every candidate excluded: held, nothing queued.
        let (d, ctx, _g) = policy_home("closed", Some(stub.clone()), done(json!({})));
        two_runners(d.path(), "");
        *stub.exclude.lock().unwrap() = vec!["codex".into(), "claude-code".into()];
        send(&ctx, "human", "one more thing", None);
        let reply = deliver_now(&ctx);
        assert_eq!(reply["delivery"], "held", "{reply}");
        assert_eq!(
            reply["hold"]["reason"],
            "No executor is admitted for this task's next turn"
        );
        nothing_started(&ctx);
    }

    #[test]
    fn project_policy_that_forbids_the_prior_executor_picks_another_or_holds() {
        let stub = Arc::new(Stub::default());
        let task = done(json!({"repo": {"key": "github.com/a/b"}}));
        let (d, ctx, _g) = policy_home("closed", Some(stub.clone()), task.clone());
        two_runners(d.path(), "");
        let projects = |executors: Value| {
            json!({"version": 1, "projects": {"github.com/a/b": {"rev": 1, "executors": executors}}})
                .to_string()
        };
        std::fs::write(
            d.path().join("project-strategies.json"),
            projects(json!(["claude-code#claude@local"])),
        )
        .unwrap();
        send(&ctx, "human", "one more thing", None);
        assert_eq!(deliver_now(&ctx)["delivery"], "turn_started");
        assert_eq!(pending_turn(&ctx)["executor"], "claude-code");
        // Nothing the project allows can run the turn: the messages are held, the task is not failed.
        let (d, ctx, _g) = policy_home("closed", Some(stub), task);
        two_runners(d.path(), "");
        std::fs::write(
            d.path().join("project-strategies.json"),
            projects(json!(["cursor#none@local"])),
        )
        .unwrap();
        send(&ctx, "human", "one more thing", None);
        let reply = deliver_now(&ctx);
        assert_eq!(reply["delivery"], "held", "{reply}");
        assert_eq!(
            reply["hold"]["reason"],
            "No executor that project policy allows for github.com/a/b can run this task's next turn"
        );
        nothing_started(&ctx);
    }
}
