#![allow(clippy::unwrap_used)]
use super::*;
#[test]
fn cleanup_keeps_workflow_code_and_conflict_holds_but_allows_read_only_steps() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        123.0,
    );
    let task = json!({"id":"t","state":"done"});
    {
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch(include_str!(
            "../../../store/tests/fixtures/schema-pin/workflow.sql"
        ))
        .unwrap();
        db.execute(
            "INSERT INTO workflow_runs(id,workflow,version,status) VALUES('r','w',1,'waiting')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO workflow_defs(id,version,def) VALUES('w',1,?1)",
            [json!({"steps":{"build":{"type":"agent","kind":"feature"}}}).to_string()],
        )
        .unwrap();
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,task_id,status,result) VALUES('r','build',1,'t','waiting','{}')",[]).unwrap();
    }
    assert!(review_held(&ctx, &task).unwrap());
    {
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE workflow_defs SET def=?1",
                [
                    json!({"steps":{"build":{"type":"agent","role":"reviewer","kind":"feature"}}})
                        .to_string(),
                ],
            )
            .unwrap();
    }
    assert!(!review_held(&ctx, &task).unwrap());
    {
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        store
            .connection()
            .unwrap()
            .execute(
                "UPDATE workflow_runs SET conflict=?1",
                [json!([{"resolutionTaskId":"t"}]).to_string()],
            )
            .unwrap();
    }
    assert!(review_held(&ctx, &task).unwrap());
    assert!(
        !review_held(
            &ctx,
            &json!({"id":"t","state":"done","review":{"accepted":true}})
        )
        .unwrap()
    );
}
