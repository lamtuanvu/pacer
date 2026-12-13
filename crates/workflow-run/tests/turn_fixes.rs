#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow_run::{StepDelegation, StepTasks, db, planner, turns, wakeups};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner,session_id) VALUES ('root','test',1,'repo','brief','title','running','{}',1,1,1,'claude-code','old')",[]).unwrap();
    conn.execute("INSERT INTO workflow_turns(id,run_id,planner,session_id,status,started_at,deadline,ended_at) VALUES ('prior','root','claude-code','old','done',1,90,90)",[]).unwrap();
    wakeups::enqueue(&conn, "root", "message", "A", true, 100.0).unwrap();
    (temp, ctx, conn)
}
#[derive(Default)]
struct Admission {
    calls: Mutex<Vec<Value>>,
    fail: AtomicBool,
    stop_fail: AtomicBool,
    stop_pending: AtomicBool,
}
impl StepTasks for Admission {
    fn delegate(&self, ctx: &Ctx, r: StepDelegation) -> Result<Value, CoreError> {
        let mut task = json!({"id":format!("t-20261213-000001-{:04x}",self.calls.lock().unwrap().len()),"requestId":r.input["request_id"],"brief":{"repo":"repo","goal":r.input["goal"]},"rev":1,"state":"queued","createdAt":ctx.now,"attempts":[]});
        for (key, value) in r.extra {
            task[key] = value;
        }
        self.calls.lock().unwrap().push(task.clone());
        if self.fail.load(Ordering::SeqCst) {
            return Err(CoreError::new(
                pacer_foundation::api::Code::Internal,
                "admission unavailable",
            ));
        }
        pacer_store::TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .insert(&task, ctx.now)
            .unwrap();
        Ok(task)
    }
    fn stop(&self, ctx: &Ctx, id: &str) -> Result<(), CoreError> {
        if self.stop_fail.load(Ordering::SeqCst) {
            return Err(CoreError::new(
                pacer_foundation::api::Code::Internal,
                "stop unavailable",
            ));
        }
        if self.stop_pending.load(Ordering::SeqCst) {
            return Ok(());
        }
        let conn = db::open(ctx)?;
        conn.execute("UPDATE tasks SET state='stopped',record=json_set(record,'$.state','stopped') WHERE id=?",[id]).unwrap();
        Ok(())
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        unreachable!()
    }
}

#[test]
fn start_assigns_fresh_session_for_switch_and_missing_marker_with_stable_replay() {
    for switching in [true, false] {
        let (_temp, ctx, mut conn) = fixture();
        if switching {
            conn.execute(
                "UPDATE workflow_turns SET planner='stub' WHERE id='prior'",
                [],
            )
            .unwrap();
            conn.execute("UPDATE workflow_runs SET planner='stub',pending_planner='claude-code' WHERE id='root'",[]).unwrap();
            std::fs::create_dir_all(ctx.pacer_home.join("planner-sessions")).unwrap();
            std::fs::write(ctx.pacer_home.join("planner-sessions/old"), "resumable").unwrap();
        }
        let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        let admission = Admission::default();
        admission.fail.store(true, Ordering::SeqCst);
        assert!(planner::reconcile(&ctx, &admission).is_err());
        let fresh = admission.calls.lock().unwrap()[0]["orchestratorSession"]["id"].clone();
        assert_ne!(fresh, "old");
        assert_eq!(
            admission.calls.lock().unwrap()[0]["orchestratorSession"]["resume"],
            false
        );
        admission.fail.store(false, Ordering::SeqCst);
        planner::reconcile(&ctx, &admission).unwrap();
        assert_eq!(
            admission.calls.lock().unwrap()[1]["orchestratorSession"]["id"],
            fresh
        );
        assert_eq!(
            turns::get(&conn, &turn.id).unwrap().unwrap().status,
            "running"
        );
        let retired:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_decisions WHERE kind='session_fallback' AND choice='old')",[],|r|r.get(0)).unwrap();
        assert!(retired);
        assert!(!ctx.pacer_home.join("planner-sessions/old").exists());
    }
}

#[test]
fn claimed_batch_survives_admission_replay_and_excludes_next_turn_wake() {
    for handover in [false, true] {
        let (_temp, ctx, mut conn) = fixture();
        if !handover {
            conn.execute("DELETE FROM workflow_turns", []).unwrap();
            conn.execute(
                "UPDATE workflow_runs SET session_id=NULL WHERE id='root'",
                [],
            )
            .unwrap();
        }
        let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        wakeups::enqueue(&conn, "root", "message", "B", true, 101.0).unwrap();
        let admission = Admission::default();
        admission.fail.store(true, Ordering::SeqCst);
        assert!(planner::reconcile(&ctx, &admission).is_err());
        // Reopen to prove the batch is durable, including delayed admission.
        drop(conn);
        let mut conn = db::open(&ctx).unwrap();
        admission.fail.store(false, Ordering::SeqCst);
        planner::reconcile(&ctx, &admission).unwrap();
        for task in admission.calls.lock().unwrap().iter() {
            let prompt = task["brief"]["goal"].as_str().unwrap();
            assert!(prompt.contains("wake-up message A"));
            assert!(!prompt.contains("wake-up message B"));
        }
        turns::settle(&mut conn, &turn.id, "done", None, false, 102.0).unwrap();
        let next = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        planner::reconcile(&ctx, &admission).unwrap();
        let calls = admission.calls.lock().unwrap();
        let prompt = calls.last().unwrap()["brief"]["goal"].as_str().unwrap();
        assert!(prompt.contains("wake-up message B"));
        assert!(!prompt.contains("wake-up message A"));
        drop(calls);
        turns::settle(&mut conn, &next.id, "done", None, false, 103.0).unwrap();
        assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
        assert!(wakeups::open(&conn, "root").unwrap().is_empty());
    }
}

#[test]
fn queued_turn_deadline_survives_restart_and_releases_next_turn_after_backoff() {
    let (_temp, mut ctx, mut conn) = fixture();
    let admission = Admission::default();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    planner::reconcile(&ctx, &admission).unwrap();
    let task = turns::get(&conn, &turn.id)
        .unwrap()
        .unwrap()
        .task_id
        .unwrap();
    assert_eq!(
        db::read_task(&conn, &task).unwrap().unwrap()["state"],
        "queued"
    );
    drop(conn);
    let mut conn = db::open(&ctx).unwrap();
    ctx.now = 1300.0;
    // Startup preserves queued work; the tick must still enforce its deadline.
    turns::recover(&mut conn, ctx.now).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &admission).unwrap();
    let expired = turns::get(&conn, &turn.id).unwrap().unwrap();
    assert_eq!(expired.status, "failed");
    assert_eq!(expired.failures, 1);
    assert_eq!(
        db::read_task(&conn, &task).unwrap().unwrap()["state"],
        "stopped"
    );
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(run.next_wake_at, Some(1360.0));
    assert_eq!(run.orchestrator_state.as_deref(), Some("retrying"));
    wakeups::enqueue(&conn, "root", "message", "B", true, 1300.0).unwrap();
    pacer_workflow_run::tick::tick(&ctx, &admission).unwrap();
    assert!(turns::live(&conn, "root").unwrap().is_none());
    ctx.now = 1360.0;
    pacer_workflow_run::tick::tick(&ctx, &admission).unwrap();
    let next = turns::live(&conn, "root").unwrap().unwrap();
    assert_ne!(next.id, turn.id);
    assert_eq!(next.failures, 1);
    assert_eq!(wakeups::claimed(&conn, &next.id).unwrap().len(), 2);
    assert_eq!(admission.calls.lock().unwrap().len(), 2);
}

#[test]
fn deadline_stop_retries_persist_and_require_grace_and_three_failures() {
    let (_temp, mut ctx, mut conn) = fixture();
    let admission = Admission::default();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    planner::reconcile(&ctx, &admission).unwrap();
    admission.stop_fail.store(true, Ordering::SeqCst);
    for now in [1300.0, 1301.0, 1302.0, 1900.0] {
        ctx.now = now;
        turns::reap(&ctx, &mut conn, &admission).unwrap();
        assert!(turns::live(&conn, "root").unwrap().is_some());
        assert_eq!(wakeups::claimed(&conn, &turn.id).unwrap().len(), 1);
    }
    drop(conn);
    let mut conn = db::open(&ctx).unwrap();
    ctx.now = 1901.0;
    turns::reap(&ctx, &mut conn, &admission).unwrap();
    assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 1);
    assert!(turns::live(&conn, "root").unwrap().is_none());
    turns::reap(&ctx, &mut conn, &admission).unwrap();
    assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 1);
    // Being far past the grace period alone is insufficient: need three errors.
    ctx.now = 1961.0;
    let next = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    planner::reconcile(&ctx, &admission).unwrap();
    ctx.now += 1801.0;
    for _ in 0..2 {
        turns::reap(&ctx, &mut conn, &admission).unwrap();
        assert!(turns::live(&conn, "root").unwrap().is_some());
    }
    turns::reap(&ctx, &mut conn, &admission).unwrap();
    assert_eq!(turns::get(&conn, &next.id).unwrap().unwrap().failures, 2);
    assert_eq!(
        db::require_run(&conn, "root").unwrap().next_wake_at,
        Some(ctx.now + 300.0)
    );
}

#[test]
fn successful_stop_request_waits_for_terminal_task_before_deadline_settlement() {
    let (_temp, mut ctx, mut conn) = fixture();
    let admission = Admission::default();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    planner::reconcile(&ctx, &admission).unwrap();
    admission.stop_pending.store(true, Ordering::SeqCst);
    ctx.now = 1300.0;
    turns::reap(&ctx, &mut conn, &admission).unwrap();
    assert!(turns::live(&conn, "root").unwrap().is_some());
    assert_eq!(wakeups::claimed(&conn, &turn.id).unwrap().len(), 1);
    admission.stop_pending.store(false, Ordering::SeqCst);
    turns::reap(&ctx, &mut conn, &admission).unwrap();
    assert_eq!(
        turns::get(&conn, &turn.id).unwrap().unwrap().status,
        "failed"
    );
    assert_eq!(wakeups::open(&conn, "root").unwrap().len(), 1);
}

#[test]
fn resume_admission_retry_keeps_fresh_candidate_when_marker_disappears() {
    let (_temp, ctx, mut conn) = fixture();
    std::fs::create_dir_all(ctx.pacer_home.join("planner-sessions")).unwrap();
    std::fs::write(ctx.pacer_home.join("planner-sessions/old"), "resumable").unwrap();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    let candidate: String = conn
        .query_row(
            "SELECT session_id FROM workflow_turns WHERE id=?",
            [&turn.id],
            |r| r.get(0),
        )
        .unwrap();
    let admission = Admission::default();
    admission.fail.store(true, Ordering::SeqCst);
    assert!(planner::reconcile(&ctx, &admission).is_err());
    assert_eq!(
        admission.calls.lock().unwrap()[0]["orchestratorSession"]["resume"],
        true
    );
    let retained: String = conn
        .query_row(
            "SELECT session_id FROM workflow_turns WHERE id=?",
            [&turn.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(retained, candidate);
    std::fs::remove_file(ctx.pacer_home.join("planner-sessions/old")).unwrap();
    admission.fail.store(false, Ordering::SeqCst);
    planner::reconcile(&ctx, &admission).unwrap();
    let calls = admission.calls.lock().unwrap();
    assert_eq!(calls[1]["orchestratorSession"]["id"], candidate);
    assert_ne!(calls[1]["orchestratorSession"]["id"], "old");
    assert_eq!(calls[1]["orchestratorSession"]["resume"], false);
}
