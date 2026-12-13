#![allow(clippy::unwrap_used, clippy::result_large_err)]
use super::*;
use crate::{StepDelegation, planner, turns, wakeups};
use serde_json::json;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
struct Admission {
    fail: AtomicBool,
    launched: Mutex<Vec<Value>>,
}
impl StepTasks for Admission {
    fn delegate(&self, ctx: &Ctx, r: StepDelegation) -> Result<Value, CoreError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(internal("admission unavailable"));
        }
        let task = json!({"id":"t-20261213-000002-abcd","requestId":r.input["request_id"],"orchestratorSession":r.extra["orchestratorSession"],"brief":{"repo":"repo","goal":r.input["goal"]},"state":"queued","rev":1,"createdAt":ctx.now,"attempts":[]});
        pacer_store::TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .insert(&task, ctx.now)
            .unwrap();
        self.launched.lock().unwrap().push(task.clone());
        Ok(task)
    }
    fn stop(&self, _: &Ctx, _: &str) -> Result<(), CoreError> {
        unreachable!()
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        unreachable!()
    }
}

#[test]
fn late_resume_refusal_and_failed_admission_preserve_owner_through_process_changes() {
    for (admission_error, state) in [
        (false, "failed"),
        (true, "failed"),
        (false, "partial"),
        (true, "partial"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            temp.path().into(),
            temp.path().join("pacer"),
            Default::default(),
            100.0,
        );
        let mut conn = db::open(&ctx).unwrap();
        let def = json!({"id":"test","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"report"}},"edges":[]});
        conn.execute(
            "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
            [def.to_string()],
        )
        .unwrap();
        conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner,session_id,orchestrator_task_id) VALUES ('root','test',1,'repo','brief','title','running','{}',1,1,1,'claude-code','old','t-20261213-000001-abcd')",[]).unwrap();
        conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,task_id) VALUES ('root','work',1,'','running',1,'t-20261213-000001-abcd')",[]).unwrap();
        let task = json!({"id":"t-20261213-000001-abcd","state":"running","rev":1,"createdAt":1,"brief":{"repo":"repo","goal":"resume"},"attempts":[],"orchestratorSession":{"id":"old","resume":true}});
        pacer_store::TaskStore::open(&ctx.pacer_home)
            .unwrap()
            .insert(&task, 1.0)
            .unwrap();
        wakeups::enqueue(&conn, "root", "message", "A", true, 100.0).unwrap();
        let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        conn.execute(
            "UPDATE workflow_turns SET status='running',task_id=?,session_id='old' WHERE id=?",
            params![task["id"].as_str(), turn.id],
        )
        .unwrap();
        let admission = Admission::default();
        // Exact race: the tick's first reconcile sees the resumed task still running.
        planner::reconcile(&ctx, &admission).unwrap();
        conn.execute("UPDATE tasks SET state=?1,rev=2,record=json_set(record,'$.state',?1,'$.rev',2,'$.result.resumeRejected',json('true')) WHERE id=?2",params![state,task["id"].as_str().unwrap()]).unwrap();
        // The transactional guard also protects a refusal arriving after settle_one's read.
        db::immediate(&mut conn, |tx| {
            assert!(!engine::settle_task_tx(
                tx,
                task["id"].as_str().unwrap(),
                ctx.now,
                &mut Effects::default()
            )?);
            Ok(())
        })
        .unwrap();
        wakeups::enqueue(&conn, "root", "message", "B", true, 101.0).unwrap();
        admission.fail.store(admission_error, Ordering::SeqCst);
        if admission_error {
            assert!(planner::reconcile(&ctx, &admission).is_err());
        }
        let mut report = TickReport::default();
        process_changes(&ctx, &mut conn, &admission, &mut report).unwrap();
        let owner = db::steps_of_run(&conn, "root").unwrap().remove(0);
        assert_eq!(owner.status, "running");
        assert_eq!(report.settled, 0);
        assert_eq!(wakeups::claimed(&conn, &turn.id).unwrap().len(), 1);
        if admission_error {
            assert!(admission.launched.lock().unwrap().is_empty());
            admission.fail.store(false, Ordering::SeqCst);
            planner::reconcile(&ctx, &admission).unwrap();
        }
        let launched = admission.launched.lock().unwrap();
        assert_eq!(launched.len(), 1);
        let prompt = launched[0]["brief"]["goal"].as_str().unwrap();
        assert!(prompt.contains("wake-up message A"));
        assert!(!prompt.contains("wake-up message B"));
        assert_ne!(launched[0]["orchestratorSession"]["id"], "old");
        assert_eq!(launched[0]["orchestratorSession"]["resume"], false);
        assert_eq!(
            db::steps_of_run(&conn, "root").unwrap()[0]
                .task_id
                .as_deref(),
            launched[0]["id"].as_str()
        );
        assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 0);
    }
}
