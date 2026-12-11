#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::Code};
use pacer_workflow_run::{db, grant, participant, planner, service};
use rusqlite::params;
use serde_json::json;

fn fixture() -> (tempfile::TempDir, Ctx, rusqlite::Connection) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    for run in ["run_a", "run_b"] {
        conn.execute("INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, loops, rev, created_at, updated_at, project_key) VALUES (?, 'test', 1, 'acme/test', 'brief', 'test', 'running', '{}', 1, 1, 1, 'unresolved')", [run]).unwrap();
    }
    conn.execute("INSERT INTO workflow_turns(id, run_id, planner, task_id, session_id, status, started_at, deadline) VALUES ('turn', 'run_a', 'claude-code', 't-20261211-000000-aabb', 'old', 'running', 100, 200)", []).unwrap();
    for (run, task) in [("run_a", "task_a"), ("run_b", "task_b")] {
        conn.execute("INSERT INTO workflow_steps(run_id, step_id, attempt, branch, status, task_id, started_at) VALUES (?, 'work', 1, '', 'running', ?, 100)", params![run, task]).unwrap();
    }
    (temp, ctx, conn)
}

#[test]
fn grants_are_hashed_scoped_and_expire_without_changing_principal() {
    let (_temp, mut ctx, conn) = fixture();
    let token = grant::issue(&conn, "run_a", "turn", 200.0, ctx.now).unwrap();
    let stored: String = conn
        .query_row("SELECT hash FROM work_grants", [], |r| r.get(0))
        .unwrap();
    assert!(!stored.contains(&token));
    assert_eq!(stored.len(), 64);
    let grant = grant::verify(&conn, &token, 100.0).unwrap().unwrap();
    grant::assert_target(
        &conn,
        &grant,
        "task.review",
        &json!({"id":"task_a", "verdict":"accept"}),
    )
    .unwrap();
    assert_eq!(
        grant::assert_target(
            &conn,
            &grant,
            "task.review",
            &json!({"id":"task_b", "verdict":"accept"})
        )
        .unwrap_err()
        .code,
        Code::NotAllowed
    );
    assert!(
        grant::assert_target(
            &conn,
            &grant,
            "task.review",
            &json!({"id":"task_a", "verdict":"retry"})
        )
        .unwrap_err()
        .message
        .contains("never delegate")
    );
    for op in ["run.decide", "run.choose", "run.submit_graph"] {
        grant::assert_target(&conn, &grant, op, &json!({"id":"run_a"})).unwrap();
        assert!(grant::assert_target(&conn, &grant, op, &json!({"id":"run_b"})).is_err());
    }
    assert!(grant::verify(&conn, &token, 200.0).unwrap().is_none());
    ctx.env.insert("PACER_RUN_GRANT".into(), token.clone());
    ctx.env.insert("PACER_TASK_ID".into(), "forged".into());
    assert!(grant::authorize(&ctx, "run.get", &json!({"id":"run_a"})).is_err());
    grant::revoke_turn(&conn, "turn").unwrap();
    assert!(grant::verify(&conn, &token, 100.0).unwrap().is_none());
    assert!(participant::caller(&ctx, &conn).unwrap().is_none());
    assert!(!participant::include_decisions(&ctx, &conn).unwrap());
}

#[test]
fn own_tree_survives_unresolved_project_and_foreign_reads_fail_closed() {
    let (_temp, mut ctx, conn) = fixture();
    ctx.env.insert("PACER_TASK_ID".into(), "task_a".into());
    ctx.env.insert("PACER_ROLE".into(), "executor".into());
    participant::assert_read(&ctx, &conn, "run_a").unwrap();
    let error = participant::assert_read(&ctx, &conn, "run_b").unwrap_err();
    assert_eq!(error.message, "unknown run run_b");
    assert_eq!(
        error.hint.as_deref(),
        Some(participant::UNRESOLVED_PROJECT_REASON)
    );
    assert!(!participant::include_decisions(&ctx, &conn).unwrap());
    conn.execute(
        "UPDATE workflow_runs SET project_key = 'github.com/acme/test'",
        [],
    )
    .unwrap();
    participant::assert_read(&ctx, &conn, "run_b").unwrap();
}

#[test]
fn orphan_terminal_run_and_settled_turn_revoke_grants() {
    let (_temp, ctx, mut conn) = fixture();
    let token = grant::issue(&conn, "run_a", "turn", 200.0, ctx.now).unwrap();
    planner::settle(&mut conn, "turn", "done", 110.0).unwrap();
    assert!(grant::verify(&conn, &token, 110.0).unwrap().is_none());
    let orphan = grant::issue(&conn, "run_a", "missing", 200.0, ctx.now).unwrap();
    grant::revoke_orphans(&conn).unwrap();
    assert!(grant::verify(&conn, &orphan, 100.0).unwrap().is_none());
    let token = grant::issue(&conn, "run_a", "turn", 200.0, ctx.now).unwrap();
    conn.execute(
        "UPDATE workflow_runs SET status = 'done' WHERE id = 'run_a'",
        [],
    )
    .unwrap();
    assert!(grant::verify(&conn, &token, 100.0).unwrap().is_none());
}

#[test]
fn switching_never_resumes_and_refusal_is_claimed_exactly_once() {
    let (_temp, _ctx, mut conn) = fixture();
    let switched = planner::choose_session(true, Some("old"), true, true, true, "fresh".into());
    assert_eq!(switched.id, "fresh");
    assert!(switched.handover);
    assert!(!switched.resume);
    let resumed = planner::choose_session(false, Some("old"), true, true, true, "fresh".into());
    assert!(resumed.resume);
    let wrong = planner::PlannerEvent::ResumeRefused {
        session_id: "another".into(),
    };
    assert!(!planner::claim_handover(&mut conn, "turn", &wrong).unwrap());
    let event = planner::PlannerEvent::ResumeRefused {
        session_id: "old".into(),
    };
    assert!(planner::claim_handover(&mut conn, "turn", &event).unwrap());
    assert!(!planner::claim_handover(&mut conn, "turn", &event).unwrap());
}

#[test]
fn decisions_are_returned_only_to_the_person_even_if_requested() {
    let (_temp, mut ctx, conn) = fixture();
    conn.execute("INSERT INTO workflow_decisions(id, run_id, step_id, attempt, actor, kind, choice, reason, at) VALUES ('d', 'run_a', 'work', 1, 'person', 'test', 'a', 'private', 100)", []).unwrap();
    assert!(
        service::get(&ctx, "run_a", true)
            .unwrap()
            .get("decisions")
            .is_some()
    );
    ctx.env.insert("PACER_TASK_ID".into(), "task_a".into());
    assert!(
        service::get(&ctx, "run_a", true)
            .unwrap()
            .get("decisions")
            .is_none()
    );
}

#[test]
fn refusal_recovery_replays_one_handover_after_admission_crashes() {
    use pacer_foundation::api::CoreError;
    use pacer_workflow_run::{StepDelegation, StepTasks};
    use serde_json::Value;
    use std::sync::Mutex;
    struct Tasks(Mutex<(Option<Value>, bool, usize)>);
    impl StepTasks for Tasks {
        fn delegate(&self, _: &Ctx, r: StepDelegation) -> Result<Value, CoreError> {
            let mut state = self.0.lock().unwrap();
            let admitted = if let Some(task) = &state.0 {
                assert_eq!(task["requestId"], r.input["request_id"]);
                task.clone()
            } else {
                state.2 += 1;
                let task = json!({"id":"fallback-task","requestId":r.input["request_id"],"input":r.input,"extra":r.extra});
                state.0 = Some(task.clone());
                task
            };
            if state.1 {
                state.1 = false;
                return Err(CoreError::new(Code::Internal, "crash after admission"));
            }
            Ok(admitted)
        }
        fn stop(&self, _: &Ctx, _: &str) -> Result<(), CoreError> {
            Ok(())
        }
        fn new_task_id(&self, _: &Ctx) -> String {
            "unused".into()
        }
    }
    let (_temp, ctx, conn) = fixture();
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id":"t-20261211-000000-aabb","rev":1,"state":"failed","brief":{"repo":"acme/test","goal":"resume"},"createdAt":100,"attempts":[],"result":{"resumeRejected":true},"orchestratorSession":{"id":"old","resume":true}}),100.0).unwrap();
    let tasks = Tasks(Mutex::new((None, true, 0)));
    assert!(planner::reconcile(&ctx, &tasks).is_err());
    let before: String = conn
        .query_row(
            "SELECT session_id FROM workflow_turns WHERE id='turn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    planner::reconcile(&ctx, &tasks).unwrap();
    let (id, session): (String, String) = conn
        .query_row(
            "SELECT task_id, session_id FROM workflow_turns WHERE id='turn'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(id, "fallback-task");
    assert_eq!(session, before);
    let retired_fresh: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_decisions WHERE choice=? AND kind='session_fallback')", [&session], |r| r.get(0)).unwrap();
    assert!(
        !retired_fresh,
        "recovery must retire the refused id, never its fresh assignment"
    );
    let state = tasks.0.lock().unwrap();
    assert_eq!(state.2, 1);
    let task = state.0.as_ref().unwrap();
    assert_eq!(task["extra"]["orchestratorSession"]["resume"], false);
    assert_ne!(task["extra"]["orchestratorSession"]["id"], "old");
    assert!(
        task["input"]["goal"]
            .as_str()
            .unwrap()
            .contains("planner handover")
    );
}

#[test]
fn failed_launched_assignment_is_owned_but_unlaunched_or_retired_ids_are_not() {
    use pacer_foundation::api::CoreError;
    use pacer_workflow_run::{StepDelegation, StepTasks};
    use serde_json::Value;
    struct NoLaunch;
    impl StepTasks for NoLaunch {
        fn delegate(&self, _: &Ctx, _: StepDelegation) -> Result<Value, CoreError> {
            panic!("settlement must not launch")
        }
        fn stop(&self, _: &Ctx, _: &str) -> Result<(), CoreError> {
            Ok(())
        }
        fn new_task_id(&self, _: &Ctx) -> String {
            "unused".into()
        }
    }
    for (launched, retired) in [(true, false), (false, false), (true, true)] {
        let (_temp, ctx, conn) = fixture();
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
        let attempts = if launched {
            json!([{"executor":"claude-code","harnessSession":"assigned","startedAt":101,"endedAt":102}])
        } else {
            json!([])
        };
        store.insert(&json!({"id":"t-20261211-000000-aabb","rev":1,"state":"failed","brief":{"repo":"acme/test","goal":"work"},"createdAt":100,"attempts":attempts,"harnessSession":"assigned","orchestratorSession":{"id":"assigned","resume":false}}),100.0).unwrap();
        if retired {
            conn.execute("INSERT INTO workflow_decisions(id,run_id,step_id,attempt,actor,kind,choice,reason,at) VALUES ('retired','run_a','_planner',0,'engine','session_gone','assigned','gone',100)",[]).unwrap();
        }
        planner::reconcile(&ctx, &NoLaunch).unwrap();
        let stored: Option<String> = conn
            .query_row(
                "SELECT session_id FROM workflow_runs WHERE id='run_a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored.is_some(), launched && !retired);
        assert_eq!(
            ctx.pacer_home.join("planner-sessions/assigned").exists(),
            launched && !retired
        );
    }
    let (_temp, ctx, conn) = fixture();
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id":"t-20261211-000001-aacc","requestId":"workflow/run_a/turn/handover","rev":1,"state":"queued","createdAt":-10000,"brief":{"repo":"acme/test","goal":"handover"},"attempts":[],"orchestratorSession":{"id":"saved-session","resume":false}}),-10000.0).unwrap();
    let choice = planner::choose_session(
        true,
        Some("old"),
        true,
        true,
        true,
        "another-session".into(),
    );
    let task = planner::launch(&ctx, &NoLaunch, "turn", &choice, "").unwrap();
    assert_eq!(task["id"], "t-20261211-000001-aacc");
    let assigned: String = conn
        .query_row(
            "SELECT session_id FROM workflow_turns WHERE id='turn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(assigned, "saved-session");
}
