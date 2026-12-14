#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_workflow_run::{db, wakeups};
use rusqlite::Connection;
fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner) VALUES ('root','test',1,'repo','brief','title','running','{}',1,1,1,'stub')",[]).unwrap();
    (temp, ctx, conn)
}
#[test]
fn wake_store_deduplicates_orders_coalesces_and_reopens() {
    let (_temp, _ctx, conn) = fixture();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id) VALUES ('child','test',1,'repo','','','running','{}',1,1,1,'root')",[]).unwrap();
    for (cause, reference, now) in [
        ("question", "b", 12.0),
        ("step_failed", "a", 10.0),
        ("question", "a", 12.0),
        ("step_failed", "a", 20.0),
    ] {
        wakeups::enqueue(&conn, "child", cause, reference, false, now).unwrap();
    }
    let wakes = wakeups::open(&conn, "root").unwrap();
    assert_eq!(
        wakes
            .iter()
            .map(|w| w.reference.as_str())
            .collect::<Vec<_>>(),
        ["a", "a", "b"]
    );
    assert!(!wakeups::coalesced(39.0, &wakes));
    assert!(wakeups::coalesced(40.0, &wakes));
    wakeups::claim(&conn, "root", "turn").unwrap();
    assert!(wakeups::open(&conn, "root").unwrap().is_empty());
    wakeups::release(&conn, "turn").unwrap();
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 3);
    wakeups::claim(&conn, "root", "turn").unwrap();
    wakeups::complete(&conn, "turn", 50.0).unwrap();
    wakeups::enqueue(&conn, "child", "step_failed", "a", true, 60.0).unwrap();
    let wakes = wakeups::open(&conn, "root").unwrap();
    assert_eq!(wakes.len(), 1);
    assert!(wakeups::coalesced(60.0, &wakes));
    assert_eq!(wakes[0].created_at, 60.0);
}

#[test]
fn one_live_turn_claims_only_current_wakes() {
    let (_temp, ctx, mut conn) = fixture();
    wakeups::enqueue(&conn, "root", "step_failed", "root/a#1", false, 1.0).unwrap();
    let first = pacer_workflow_run::turns::start(&ctx, &mut conn, "root")
        .unwrap()
        .unwrap();
    wakeups::enqueue(&conn, "root", "step_failed", "root/b#1", false, 2.0).unwrap();
    assert!(
        pacer_workflow_run::turns::start(&ctx, &mut conn, "root")
            .unwrap()
            .is_none()
    );
    assert_eq!(wakeups::claimed(&conn, &first.id).unwrap().len(), 1);
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
    conn.execute(
        "UPDATE workflow_turns SET status='done',ended_at=100 WHERE id=?",
        [first.id],
    )
    .unwrap();
    let second = pacer_workflow_run::turns::start(&ctx, &mut conn, "root")
        .unwrap()
        .unwrap();
    assert_eq!(
        wakeups::claimed(&conn, &second.id).unwrap()[0].reference,
        "root/b#1"
    );
}

#[test]
fn two_threads_racing_wakes_create_one_turn() {
    let (_temp, ctx, _conn) = fixture();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = (0..2)
        .map(|i| {
            let ctx = ctx.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut conn = db::open(&ctx).unwrap();
                wakeups::enqueue(
                    &conn,
                    "root",
                    "step_failed",
                    &format!("root/s{i}#1"),
                    false,
                    1.0,
                )
                .unwrap();
                barrier.wait();
                pacer_workflow_run::turns::start(&ctx, &mut conn, "root").unwrap()
            })
        })
        .collect();
    assert_eq!(
        threads
            .into_iter()
            .filter_map(|t| t.join().unwrap())
            .count(),
        1
    );
}

#[test]
fn three_failures_block_retry_resets_and_done_breaks_streak() {
    use pacer_workflow_run::turns;
    let (_temp, mut ctx, mut conn) = fixture();
    wakeups::enqueue(&conn, "root", "step_failed", "root/a#1", false, 1.0).unwrap();
    for i in 1..=3 {
        let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        turns::settle(
            &mut conn,
            &turn.id,
            "failed",
            Some("failure"),
            false,
            ctx.now,
        )
        .unwrap();
        turns::settle(&mut conn, &turn.id, "failed", None, false, ctx.now).unwrap();
        assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, i);
        assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
        ctx.now += if i == 1 { 60.0 } else { 300.0 };
    }
    let blocked = db::require_run(&conn, "root").unwrap();
    assert_eq!(blocked.orchestrator_state.as_deref(), Some("blocked"));
    assert!(turns::retry(&mut conn, "root", blocked.rev - 1, ctx.now).is_err());
    assert_eq!(
        turns::get(
            &conn,
            &conn
                .query_row(
                    "SELECT id FROM workflow_turns ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap()
        )
        .unwrap()
        .unwrap()
        .failures,
        3
    );
    turns::retry(&mut conn, "root", blocked.rev, ctx.now).unwrap();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    assert_eq!(turn.failures, 0);
    turns::settle(&mut conn, &turn.id, "done", None, false, ctx.now).unwrap();
    wakeups::enqueue(&conn, "root", "message", "new", true, ctx.now).unwrap();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    turns::settle(&mut conn, &turn.id, "failed", None, false, ctx.now).unwrap();
    assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 1);
}

#[test]
fn restart_refunds_starting_orphan_once_and_releases_wake() {
    use pacer_workflow_run::turns;
    let (_temp, ctx, mut conn) = fixture();
    wakeups::enqueue(&conn, "root", "step_failed", "root/a#1", false, 1.0).unwrap();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    let count = |db: &Connection| -> i64 {
        let raw = db::require_run(db, "root").unwrap().spent.unwrap();
        serde_json::from_str::<serde_json::Value>(&raw).unwrap()["orchestrator_turns"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(count(&conn), 1);
    let token = pacer_workflow_run::grant::issue(&conn, "root", &turn.id, 1300.0, 100.0).unwrap();
    assert_eq!(turns::recover(&mut conn, 101.0).unwrap(), 1);
    assert_eq!(count(&conn), 0);
    assert_eq!(
        turns::get(&conn, &turn.id).unwrap().unwrap().status,
        "failed"
    );
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
    assert!(
        pacer_workflow_run::grant::verify(&conn, &token, 102.0)
            .unwrap()
            .is_none()
    );
    drop(conn);
    let mut conn = db::open(&ctx).unwrap();
    assert_eq!(turns::recover(&mut conn, 102.0).unwrap(), 0);
    assert_eq!(count(&conn), 0);
}

#[test]
fn scan_recreates_one_lost_wake_under_root_and_ignores_later_attempts() {
    let (_temp, _ctx, mut conn) = fixture();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,advanced_at) VALUES ('root','a',1,'','failed',1,2)",[]).unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        1
    );
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        0
    );
    conn.execute("DELETE FROM workflow_wakeups", []).unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        1
    );
    assert_eq!(wakeups::open(&conn, "root").unwrap()[0].created_at, 1.0);
    conn.execute("DELETE FROM workflow_wakeups", []).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at) VALUES ('root','a',2,'','running',3)",[]).unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        0
    );
}

struct PlannerStub;
impl pacer_workflow_run::StepTasks for PlannerStub {
    fn delegate(
        &self,
        ctx: &Ctx,
        r: pacer_workflow_run::StepDelegation,
    ) -> Result<serde_json::Value, pacer_foundation::api::CoreError> {
        assert_eq!(r.extra["kind"], "orchestrate");
        assert_eq!(r.extra["requestedExecutor"], "stub");
        assert_eq!(r.input["interactive"], false);
        assert_eq!(r.input["dispatch"]["allowDelegation"], false);
        let mut t = serde_json::json!({"brief":{"repo":"repo","goal":"turn"},"attempts":[]});
        t["request_id"] = r.input["request_id"].clone();
        t["id"] = serde_json::json!("t-20261213-000001-aabb");
        t["requestId"] = t["request_id"].clone();
        t["state"] = serde_json::json!("queued");
        t["rev"] = serde_json::json!(1);
        t["createdAt"] = serde_json::json!(ctx.now);
        pacer_store::TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .insert(&t, ctx.now)
            .unwrap();
        Ok(t)
    }
    fn stop(&self, _: &Ctx, _: &str) -> Result<(), pacer_foundation::api::CoreError> {
        Ok(())
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        "unused".into()
    }
}
#[test]
fn scheduler_launches_through_w6_and_settles_terminal_task() {
    let (_temp, ctx, conn) = fixture();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,advanced_at) VALUES ('root','a',1,'','failed',1,2)",[]).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &PlannerStub).unwrap();
    let turn = pacer_workflow_run::turns::live(&conn, "root")
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, "running");
    assert_eq!(turn.task_id.as_deref(), Some("t-20261213-000001-aabb"));
    assert_eq!(wakeups::claimed(&conn, &turn.id).unwrap().len(), 1);
    conn.execute("UPDATE tasks SET state='failed',record=json_set(record,'$.state','failed') WHERE id='t-20261213-000001-aabb'",[]).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &PlannerStub).unwrap();
    let turn = pacer_workflow_run::turns::get(&conn, &turn.id)
        .unwrap()
        .unwrap();
    assert_eq!(turn.status, "failed");
    assert_eq!(turn.failures, 1);
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
}

#[test]
fn scan_does_not_revive_closed_branch_or_person_question() {
    let (_temp, _ctx, mut conn) = fixture();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,advanced_at) VALUES ('root','a',1,'closed','failed',1,2)",[]).unwrap();
    conn.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,text,answer_type,blocks,answerer,status,rev,created_at,chain) VALUES ('q_person','root','q',1,'executor','Question?','text','step','person','open',1,1,'[]')",[]).unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        0
    );
}

#[test]
fn scan_recovers_review_due_and_respects_person_conflict_hold() {
    let (_temp, ctx, mut conn) = fixture();
    let def = serde_json::json!({"id":"test","version":1,"entry":"code","steps":{"code":{"type":"agent","kind":"debug","code":true,"prompt":"work"}},"edges":[]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    let task = "t-20261213-000002-aabb";
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&serde_json::json!({"id":task,"state":"done","rev":1,"createdAt":1,"brief":{"repo":"repo","goal":"work"},"attempts":[]}),1.0).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result,task_id) VALUES ('root','code',1,'','waiting',1,'{}',?)",[task]).unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        1
    );
    assert_eq!(wakeups::open(&conn, "root").unwrap()[0].cause, "review_due");
    conn.execute("DELETE FROM workflow_wakeups", []).unwrap();
    conn.execute(
        "UPDATE workflow_runs SET branch='pacer/root',conflict=? WHERE id='root'",
        [serde_json::json!([{"taskId":task,"resolutionTaskId":"resolution"}]).to_string()],
    )
    .unwrap();
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        0
    );
}

#[test]
fn planner_result_advances_owning_orchestrator_step_before_scan() {
    let (_temp, ctx, mut conn) = fixture();
    let def = serde_json::json!({"id":"test","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"report"},"pause":{"type":"human","decision":"must","question":{"text":"Wait?","kind":"yes_no"}}},"edges":[{"from":"work","to":"pause"}]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    let task = "t-20261213-000003-aabb";
    pacer_store::TaskStore::open(&ctx.pacer_home).unwrap().insert(&serde_json::json!({"id":task,"state":"done","rev":1,"createdAt":1,"brief":{"repo":"repo","goal":"turn"},"attempts":[]}),1.0).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result,task_id) VALUES ('root','work',1,'','running',1,'{\"ok\":true}',?)",[task]).unwrap();
    db::immediate(&mut conn, |tx| {
        let mut fx = pacer_workflow_run::engine::Effects::default();
        assert!(pacer_workflow_run::engine::settle_task_tx(
            tx, task, ctx.now, &mut fx
        )?);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        db::steps_of_run(&conn, "root")
            .unwrap()
            .iter()
            .find(|s| s.key.step_id == "work")
            .unwrap()
            .status,
        "done"
    );
    assert_eq!(
        pacer_workflow_run::needs_orchestrator::scan(&mut conn).unwrap(),
        0
    );
}
