#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow_run::{StepDelegation, StepTasks, db, planner};
use serde_json::{Value, json};
use std::sync::Mutex;
struct Capture(Mutex<String>);
impl StepTasks for Capture {
    fn delegate(&self, _: &Ctx, r: StepDelegation) -> Result<Value, CoreError> {
        *self.0.lock().unwrap() = r.input["goal"].as_str().unwrap().into();
        Ok(json!({"id":"orch"}))
    }
    fn stop(&self, _: &Ctx, _: &str) -> Result<(), CoreError> {
        Ok(())
    }
    fn new_task_id(&self, _: &Ctx) -> String {
        "unused".into()
    }
}
#[test]
fn handover_contains_owning_child_instructions_answers_and_wake_payloads_with_closed_caps() {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    let def = json!({"id":"test","version":1,"entry":"work","steps":{"work":{"type":"agent","role":"orchestrator","prompt":"Perform {{brief}} and {{steps.done.result}}"},"choose":{"type":"choose_workflow","from":["child"]},"gen":{"type":"generate","prompt":"plan","limits":{"step_types":["agent"],"max_steps":5}},"done":{"type":"end"}},"edges":[]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    for (id, parent) in [("root", None), ("child", Some("root"))] {
        conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id) VALUES (?,'test',1,'repo','untrusted brief','title','running','{}',1,1,1,?)",rusqlite::params![id,parent]).unwrap();
    }
    for step in ["work", "choose", "gen"] {
        conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result) VALUES ('child',?,1,'','running',1,?)",rusqlite::params![step,if step=="gen" {Some(json!({"errors":["fix it"],"reviseNote":"revise"}).to_string())} else {None}]).unwrap();
    }
    conn.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,text,answer_type,blocks,answerer,status,rev,created_at,answer,chain) VALUES ('q_answer','child','work',1,'orchestrator','Question?','text','step','person','answered',2,1,'\"yes\"','[]')",[]).unwrap();
    conn.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES ('root','question','child/work#1',1,1)",[]).unwrap();
    conn.execute("INSERT INTO workflow_turns(id,run_id,planner,status,started_at,deadline) VALUES ('turn','root','claude-code','starting',1,200)",[]).unwrap();
    conn.execute(
        "UPDATE workflow_runs SET branch='pacer/root', conflict=? WHERE id='root'",
        [
            json!([{"taskId":"t-20261211-000002-aadd","resolutionTaskId":"resolve-task"}])
                .to_string(),
        ],
    )
    .unwrap();
    conn.execute(
        "UPDATE workflow_steps SET task_id='t-20261211-000002-aadd' WHERE run_id='child' AND step_id='work'",
        [],
    )
    .unwrap();
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id":"t-20261211-000002-aadd","rev":1,"state":"done","createdAt":1,"brief":{"repo":"repo","goal":"review"},"attempts":[],"harnessSession":"recorded","branch":"pacer/t-20261211-000002-aadd","baseSha":"base-commit"}),1.0).unwrap();
    conn.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES ('root','review_due','child/work#1',1,0)",[]).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result) VALUES ('child','done',1,'','done',1,'\"joined-result\"')",[]).unwrap();
    conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result,trigger) VALUES ('child','done',2,'branch','done',2,'\"stale-branch\"','retry:1:branch')",[]).unwrap();
    pacer_workflow_run::wakeups::claim(&conn, "root", "turn").unwrap();
    let tasks = Capture(Mutex::new(String::new()));
    let choice = planner::choose_session(true, None, true, false, true, "fresh".into());
    planner::launch(&ctx, &tasks, "turn", &choice, "").unwrap();
    let prompt = tasks.0.lock().unwrap();
    for text in [
        "## Orchestrator step child/work#1",
        "## choose_workflow child/choose#1",
        "## generate child/gen#1",
        "answers child/work#1",
        "Question?",
        "reviseNote",
        "fix it",
        "createdAt",
        "byPerson",
        "base-commit",
        "pacer/t-20261211-000002-aadd",
        "pacer/root",
        "resolve-task",
        "canSendBack",
    ] {
        assert!(prompt.contains(text), "missing {text}: {prompt}");
    }
    let instruction = prompt
        .split("## Orchestrator step")
        .nth(1)
        .unwrap()
        .split("When you finish,")
        .next()
        .unwrap();
    assert!(instruction.contains("joined-result"));
    assert!(!instruction.contains("stale-branch"));
    assert!(prompt.len() <= 32768);
    let body = prompt
        .lines()
        .filter(|l| !l.contains("Text between data markers"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        body.matches("--- data ").count(),
        body.matches("--- end data ").count()
    );
    drop(prompt);
    // Restore the review-input fixture: launch above rebound the open work row
    // to the capture-only planner task, which has no persisted review metadata.
    conn.execute("UPDATE workflow_steps SET task_id='t-20261211-000002-aadd' WHERE run_id='child' AND step_id='work'", []).unwrap();
    conn.execute("INSERT INTO workflow_wakeups(run_id,cause,ref,created_at,by_person) VALUES ('root','returned','root',2,1)", []).unwrap();
    pacer_workflow_run::wakeups::claim(&conn, "root", "turn").unwrap();
    planner::reconcile(&ctx, &tasks).unwrap();
    let ordinary = tasks.0.lock().unwrap();
    for text in [
        "You are the orchestrator",
        "Do not delegate new work",
        "## Orchestrator step child/work#1",
        "## choose_workflow child/choose#1",
        "## generate child/gen#1",
        "answers child/work#1",
        "Question?",
        "canSendBack",
        "base-commit",
        "A review_due wake-up",
        "A returned wake-up",
        "since-you-last-looked",
        "run state",
        "pacer step result",
    ] {
        assert!(ordinary.contains(text), "missing {text}: {ordinary}");
    }
    assert!(!ordinary.contains("planner handover"));
}
