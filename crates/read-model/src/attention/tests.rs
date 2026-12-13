#![allow(clippy::unwrap_used)]
use super::*;

#[test]
fn captured_questions_survive_later_read_failure_without_pruning_user_choices() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    std::fs::create_dir_all(ctx.pacer_home.join("state")).unwrap();
    let path = ctx.pacer_home.join("state/tasks.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE workflow_runs(id TEXT,workflow TEXT,title TEXT,status TEXT,rev INTEGER,created_at REAL,updated_at REAL);
        INSERT INTO workflow_runs VALUES('run_testxxxx','test','Ship','running',1,10,20);
        CREATE TABLE workflow_questions(id TEXT,run_id TEXT,step_id TEXT,attempt INTEGER,branch TEXT,asker_task_id TEXT,asker_kind TEXT,text TEXT,answer_type TEXT,options TEXT,recommended TEXT,blocks TEXT,artifact TEXT,suggested TEXT,rev INTEGER,created_at REAL,status TEXT,answerer TEXT);
        INSERT INTO workflow_questions VALUES('q_fixture','run_testxxxx','ask',1,NULL,'t_fixture','executor','Ship?','yes_no',NULL,NULL,'step',NULL,NULL,1,30,'open','person');").unwrap();
    drop(db);
    let initial = composition(&ctx, false, workflow::items(&ctx).unwrap()).1;
    let initial: Vec<_> = initial
        .iter()
        .map(pacer_lifecycle::attention::Item::from_value)
        .collect();
    let mut choices = Vec::new();
    for duration in [None, Some("1h")] {
        let mut state = json!({});
        pacer_lifecycle::attention::apply(
            &mut state,
            initial.clone(),
            ctx.now,
            pacer_lifecycle::attention::Prune::All,
        );
        match duration {
            None => pacer_lifecycle::attention::dismiss(
                &mut state,
                "question:q_fixture",
                &initial,
                ctx.now,
            )
            .unwrap(),
            Some(d) => pacer_lifecycle::attention::snooze(
                &mut state,
                "question:q_fixture",
                d,
                &initial,
                ctx.now,
            )
            .unwrap(),
        };
        choices.push(state);
    }
    let captured = workflow::items(&ctx).unwrap();
    // Deterministically fail any later connection, after the workflow capture succeeds.
    std::fs::rename(&path, path.with_extension("saved")).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).is_err());
    let (askers, items) = composition(&ctx, false, captured);
    assert!(items.iter().any(|i| i["id"] == "question:q_fixture"));
    assert!(askers.contains("t_fixture"));
    let items: Vec<_> = items
        .iter()
        .map(pacer_lifecycle::attention::Item::from_value)
        .collect();
    for mut state in choices {
        let before = state.clone();
        let visible = pacer_lifecycle::attention::apply(
            &mut state,
            items.clone(),
            ctx.now,
            pacer_lifecycle::attention::Prune::All,
        );
        assert!(!visible.iter().any(|i| i.get("id") == "question:q_fixture"));
        assert_eq!(
            state, before,
            "captured question must preserve dismissal/snooze"
        );
    }
}
