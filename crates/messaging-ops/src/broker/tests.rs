#![allow(clippy::unwrap_used)]
use super::*;
use tempfile::tempdir;
#[derive(Default)]
struct Fx {
    deliveries: Vec<String>,
    escalations: Vec<String>,
    blocked: bool,
    stops: usize,
}
impl Effects for Fx {
    fn can_spend(&mut self, _: Option<&Value>) -> bool {
        !self.blocked
    }
    fn deliver(&mut self, to: &str) -> Result<String> {
        self.deliveries.push(to.into());
        Ok("queued".into())
    }
    fn stop(&mut self, _: &Value, _: Option<i64>) -> Result<bool> {
        self.stops += 1;
        Ok(true)
    }
    fn publish(&mut self, node: &str, row: Option<Value>) {
        if row.is_some() {
            self.escalations.push(node.into());
        }
    }
}
fn setup() -> (tempfile::TempDir, Ctx, TaskStore) {
    let dir = tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        4000.0,
    );
    std::fs::create_dir_all(&ctx.pacer_home).unwrap();
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: codex\naccounts: {}\nrunners: {}\n",
    )
    .unwrap();
    let db = TaskStore::open(&ctx.pacer_home).unwrap();
    (dir, ctx, db)
}
fn child(db: &mut TaskStore) {
    db.insert(&json!({"id":"t-20261211-000000-abcd","rev":1,"brief":{"goal":"fixture","repo":"/fixture"},"state":"running","createdAt":1,"updatedAt":4000,"attemptStartedAt":1,
        "origin":"external:codex","attempts":[],"run":{"attempt":1,"startedAt":1,"executor":"codex"},"progress":{"gitObserved":true,"phase":"working","lastChangeAt":1}}),4000.0).unwrap();
}
#[test]
fn no_progress_nudges_once_and_backs_off() {
    let (_dir, mut ctx, mut db) = setup();
    child(&mut db);
    let mut fx = Fx::default();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(fx.deliveries.is_empty());
    ctx.now += 60.0;
    tick(&ctx, "normal", &mut fx).unwrap();
    assert_eq!(fx.deliveries.len(), 1);
    let row = store::get(&mut db, "task:t-20261211-000000-abcd")
        .unwrap()
        .unwrap();
    assert_eq!(row.nudges, 1);
    assert_eq!(row.next_at, 4180.0);
    ctx.now += 15.0;
    tick(&ctx, "normal", &mut fx).unwrap();
    assert_eq!(fx.deliveries.len(), 1);
}
#[test]
fn exhausted_escalates_without_spending() {
    let (_dir, ctx, mut db) = setup();
    child(&mut db);
    let mut fx = Fx {
        blocked: true,
        ..Default::default()
    };
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(fx.deliveries.is_empty());
    let row = store::get(&mut db, "task:t-20261211-000000-abcd")
        .unwrap()
        .unwrap();
    assert_eq!(row.escalated_at, Some(ctx.now));
    assert_eq!(row.nudges, 0);
}
#[test]
fn hook_releases_fourth_and_upsert_keeps_counters() {
    let (_dir, ctx, mut db) = setup();
    for _ in 0..3 {
        assert!(store::hook_block(&mut db, "external:codex", "set", ctx.now, 3).unwrap());
    }
    assert!(!store::hook_block(&mut db, "external:codex", "set", ctx.now, 3).unwrap());
    let row = store::get(&mut db, "external:codex").unwrap().unwrap();
    assert_eq!(row.escalated_at, Some(ctx.now));
    store::upsert(&mut db, &row).unwrap();
    assert_eq!(
        store::get(&mut db, "external:codex")
            .unwrap()
            .unwrap()
            .hook_blocks,
        4
    );
    assert!(store::hook_block(&mut db, "external:codex", "new", ctx.now, 3).unwrap());
    store::clear_hook_blocks(&mut db, "external:codex").unwrap();
    assert_eq!(
        store::get(&mut db, "external:codex")
            .unwrap()
            .unwrap()
            .hook_blocks,
        0
    );
}
#[test]
fn silent_prompt_ignores_redraw_and_retains_ladder_across_working_gap() {
    let (_dir, mut ctx, mut db) = setup();
    child(&mut db);
    let id = "t-20261211-000000-abcd";
    db.update_current(id, ctx.now, |t| {
        t["progress"]["phase"] = json!("needs-input");
        t["progress"]["lastOutputAt"] = json!(3999);
        Ok(())
    })
    .unwrap();
    let mut fx = Fx::default();
    tick(&ctx, "normal", &mut fx).unwrap();
    ctx.now += 60.0;
    tick(&ctx, "normal", &mut fx).unwrap();
    assert_eq!(fx.deliveries.len(), 1);
    db.update_current(id, ctx.now, |t| {
        t["progress"]["phase"] = json!("testing");
        Ok(())
    })
    .unwrap();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert_eq!(
        store::get(&mut db, &format!("task:{id}"))
            .unwrap()
            .unwrap()
            .nudges,
        1
    );
}
#[test]
fn hook_only_rows_survive_and_real_progress_clears_stall() {
    let (_dir, mut ctx, mut db) = setup();
    child(&mut db);
    let mut fx = Fx::default();
    store::hook_block(&mut db, "external:other", "set", ctx.now, 3).unwrap();
    tick(&ctx, "normal", &mut fx).unwrap();
    ctx.now += 60.0;
    db.update_current("t-20261211-000000-abcd", ctx.now, |t| {
        t["progress"]["lastChangeAt"] = json!(ctx.now);
        Ok(())
    })
    .unwrap();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(
        store::get(&mut db, "task:t-20261211-000000-abcd")
            .unwrap()
            .is_none()
    );
    assert!(store::get(&mut db, "external:other").unwrap().is_some());
}
#[test]
fn project_zero_cap_escalates_immediately_and_never_nudges() {
    let (_dir, ctx, mut db) = setup();
    child(&mut db);
    db.update_current("t-20261211-000000-abcd", ctx.now, |t| {
        t["repo"] = json!({"key":"github.com/fixture/repo"});
        Ok(())
    })
    .unwrap();
    std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
    // Use the established project document writer, preserving its revision envelope.
    pacer_config::project_messaging::write(
        &ctx,
        "github.com/fixture/repo",
        0,
        Some(serde_json::from_value(json!({"rules":[],"liveness":{"max_nudges":0}})).unwrap()),
    )
    .unwrap();
    let mut fx = Fx::default();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(fx.deliveries.is_empty());
    assert_eq!(
        store::get(&mut db, "task:t-20261211-000000-abcd")
            .unwrap()
            .unwrap()
            .escalated_at,
        Some(ctx.now)
    );
}
#[test]
fn caller_decision_escalates_in_strict_mode() {
    let (_dir, ctx, mut db) = setup();
    db.insert(&json!({"id":"t-20261211-000000-1234","rev":1,"brief":{"goal":"g","repo":"/fixture"},"state":"done","createdAt":1,"settledAt":2,"origin":"external:codex","attempts":[]}),ctx.now).unwrap();
    let mut fx = Fx::default();
    tick(&ctx, "strict", &mut fx).unwrap();
    let row = store::get(&mut db, "external:codex").unwrap().unwrap();
    assert_eq!(row.reason, "caller_decision");
    assert_eq!(row.escalated_at, Some(ctx.now));
    assert!(fx.deliveries.is_empty());
}
#[test]
fn settled_pending_turn_waits_for_run_end_before_delivery() {
    let (_dir, ctx, mut db) = setup();
    let id = "t-20261211-000000-1234";
    let node = format!("task:{id}");
    db.insert(&json!({"id":id,"rev":1,"brief":{"goal":"g","repo":"/fixture"},"state":"done","createdAt":1,"origin":"human","attempts":[],"pendingTurn":{"id":"stale"}}),ctx.now).unwrap();
    messages::insert(
        &mut db,
        &messages::NewMessage {
            task_id: Some(id),
            root_id: &node,
            from: "human",
            to: &node,
            kind: "message",
            body: "pending",
            reply_to: None,
            request_id: None,
            held: false,
        },
        ctx.now,
    )
    .unwrap();
    let mut fx = Fx::default();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(fx.deliveries.is_empty());
    db.update_current(id, ctx.now, |t| {
        t.as_object_mut().unwrap().remove("pendingTurn");
        Ok(())
    })
    .unwrap();
    tick(&ctx, "normal", &mut fx).unwrap();
    assert_eq!(fx.deliveries, vec![node]);
}

#[test]
fn running_open_question_does_not_stall_or_deliver() {
    let (_dir, mut ctx, mut db) = setup();
    child(&mut db);
    let id = "t-20261211-000000-abcd";
    db.update_current(id, ctx.now, |t| {
        t["progress"]["phase"] = json!("needs-input");
        t["question"] = json!({"text":"Waiting"});
        Ok(())
    })
    .unwrap();
    let mut fx = Fx::default();
    tick(&ctx, "normal", &mut fx).unwrap();
    ctx.now += 60.0;
    tick(&ctx, "normal", &mut fx).unwrap();
    assert!(fx.deliveries.is_empty());
    assert!(
        store::get(&mut db, &format!("task:{id}"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn execution_windows_default_and_invalid_fallback() {
    let (_dir, ctx, mut db) = setup();
    std::fs::write(ctx.pacer_home.join("strategy.yaml"), "planner: codex\naccounts: {codex: {kind: codex}}\nexecution:\n  idle_after_min: 40\n  idle_fail_min: 50\n").unwrap();
    let s = snapshot::build(&ctx, &mut db).unwrap();
    assert_eq!((s.idle_after_s, s.no_progress_s), (2400.0, 2460.0));
    std::fs::write(
        ctx.pacer_home.join("strategy.yaml"),
        "planner: codex\naccounts: {codex: {kind: codex}}\nexecution:\n  idle_after_min: 40\n",
    )
    .unwrap();
    let s = snapshot::build(&ctx, &mut db).unwrap();
    assert_eq!((s.idle_after_s, s.no_progress_s), (600.0, 1800.0));
}
