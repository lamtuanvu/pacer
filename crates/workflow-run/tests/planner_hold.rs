#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_workflow_run::{budget, db, planner_hold, turns, wakeups};
use serde_json::json;
#[test]
fn limit_hold_defers_to_reset_without_a_turn_or_budget_then_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::with(
        tmp.path().into(),
        tmp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let mut conn = db::open(&ctx).unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner) VALUES ('root','test',1,'repo','','','running','{}',1,1,1,'stub')",[]).unwrap();
    std::fs::write(ctx.pacer_home.join("exhausted.json"), r#"{"stub":3700}"#).unwrap();
    wakeups::enqueue(&conn, "root", "message", "x", true, ctx.now).unwrap();
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(
        run.reason.as_deref(),
        Some("planner at limit until 1970-01-01T01:01:40.000Z")
    );
    assert_eq!(run.next_wake_at, Some(3700.0));
    assert_eq!(run.orchestrator_state.as_deref(), Some("retrying"));
    assert_eq!(
        budget::spent(&run)["orchestrator_turns"].as_f64(),
        Some(0.0)
    );
    ctx.now = 3699.0;
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
    ctx.now = 3700.0;
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    assert_eq!(turn.planner, "stub");
    assert_eq!(turn.failures, 0);
    planner_hold::settle(&ctx, &mut conn, &turn.id, "stub").unwrap();
    planner_hold::settle(&ctx, &mut conn, &turn.id, "stub").unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(run.next_wake_at, Some(7300.0));
    assert_eq!(
        budget::spent(&run)["orchestrator_turns"].as_f64(),
        Some(0.0)
    );
    assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 0);
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
}
#[test]
fn requested_runner_refusal_is_anchored_and_matches_only_ts_guard_reasons() {
    for (report, yes) in [
        (
            "pacer runner error: requested executor \"stub\" is unavailable (exhausted)",
            true,
        ),
        (
            "pacer runner error: requested executor \"stub\" is unavailable (Blocked by you)",
            true,
        ),
        (
            "quoted: pacer runner error: requested executor \"stub\" is unavailable (exhausted)",
            false,
        ),
        (
            "pacer runner error: requested executor \"stub\" is unavailable (offline)",
            false,
        ),
    ] {
        assert_eq!(
            planner_hold::budget_refusal(&json!({"state":"failed","result":{"report":report}})),
            yes
        );
    }
}
