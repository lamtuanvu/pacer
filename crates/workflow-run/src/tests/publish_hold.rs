#![allow(clippy::unwrap_used)]
use crate::{
    branch_ports::Owner,
    db,
    engine::tests::{Fx, run_id},
    model::StepKey,
};
use pacer_workflow_branch::publish_hold as hold;
use serde_json::json;
#[test]
fn idle_exhausted_choose_fails_but_planner_questions_keep_tree_busy() {
    let fx = Fx::new();
    fx.add("id: child\nversion: 1\nsteps:\n  q:\n    type: human\n    decision: must\n    question: {text: Continue?, kind: yes_no}\n  end:\n    type: end\nedges:\n  - [q, end]\n");
    fx.add("id: pick\nversion: 1\nsteps:\n  choose:\n    type: choose_workflow\n    from: [child]\n  end:\n    type: end\nedges:\n  - [choose, end]\n");
    let id = run_id(&fx.start("pick").unwrap());
    let mut db = fx.conn();
    db.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,parent_step) SELECT 'run_owed','child',1,repo,brief,title,'failed','{}',1,created_at,updated_at,id,'choose' FROM workflow_runs WHERE id=?",[&id]).unwrap();
    db.execute(
        "UPDATE workflow_steps SET status='failed',advanced_at=1,result=? WHERE run_id=?",
        rusqlite::params![json!({"childRunId":"run_owed"}).to_string(), id],
    )
    .unwrap();
    for attempt in 2..=4 {
        db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,advanced_at,result) VALUES (?,'choose',?,'','failed',1,1,?)",rusqlite::params![id,attempt,json!({"childRunId":"run_owed"}).to_string()]).unwrap();
    }
    let key = StepKey {
        run_id: "run_owed".into(),
        step_id: "q".into(),
        attempt: 1,
        branch: String::new(),
    };
    db::record_decision(
        &db,
        &key,
        "person",
        "publish_approved",
        "yes",
        &format!("tip={}", "a".repeat(40)),
        1000.0,
    )
    .unwrap();
    assert_eq!(hold::dead_ends::<Owner>(&db, &id).unwrap(), vec!["choose"]);
    let live = db::live_runs(&db)
        .unwrap()
        .iter()
        .map(Into::into)
        .collect::<Vec<_>>();
    let held = hold::holds::<Owner>(&db, &live).unwrap();
    assert_eq!(held.len(), 1);
    assert!(!held[0].retryable);
    let qkey = StepKey {
        run_id: id.clone(),
        step_id: "choose".into(),
        attempt: 4,
        branch: String::new(),
    };
    db::insert_human_question(
        &db,
        &qkey,
        "Work continues",
        "text",
        None,
        "orchestrator",
        None,
        1001.0,
    )
    .unwrap();
    assert!(hold::dead_ends::<Owner>(&db, &id).unwrap().is_empty());
    assert!(hold::holds::<Owner>(&db, &live).unwrap().is_empty());
    db.execute(
        "UPDATE workflow_questions SET status='withdrawn' WHERE run_id=?",
        [&id],
    )
    .unwrap();
    assert!(hold::guard_skip::<Owner>(&db, Some(&json!({"childRunId":"run_owed"}))).is_err());
    db.execute("UPDATE workflow_steps SET status='waiting' WHERE run_id=? AND step_id='choose' AND attempt=4",[&id]).unwrap();
    let child = db::require_run(&db, "run_owed").unwrap();
    db::immediate(&mut db, |tx| {
        let mut effects = crate::engine::Effects::default();
        crate::choose::settle_parent_tx(tx, &child, 1002.0, &mut effects)
    })
    .unwrap();
    assert_eq!(db::require_run(&db, &id).unwrap().status, "failed");
    assert_eq!(
        db::require_run(&db, &id).unwrap().reason.as_deref(),
        Some("publishing was approved but did not happen")
    );
    let wakes:i64=db.query_row("SELECT count(*) FROM workflow_wakeups WHERE run_id=? AND cause='step_failed' AND done_at IS NULL",[&id],|r|r.get(0)).unwrap();
    assert_eq!(
        wakes, 0,
        "an exhausted publish-blocked choose cannot wake the planner for retry or skip"
    );
}

#[test]
fn terminal_generated_child_defers_transactional_settlement_until_adoption() {
    let fx = Fx::new();
    fx.add("id: legacy\nversion: 1\nsteps:\n  gate:\n    type: human\n    decision: must\n    question: {text: Wait?, kind: yes_no}\n  plan:\n    type: generate\n    prompt: Plan\n    limits: {step_types: [agent, human], max_steps: 8}\n  next:\n    type: agent\n    kind: feature\n    prompt: Use generated work\n  end:\n    type: end\nedges:\n  - [gate, plan]\n  - [plan, next]\n  - [next, end]\n");
    let id = run_id(&fx.start("legacy").unwrap());
    let mut db = fx.conn();
    db.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id,parent_step,branch) SELECT 'run_legacy','legacy',1,repo,brief,title,'running','{}',1,created_at,updated_at,id,'plan','legacy-child' FROM workflow_runs WHERE id=?", [&id]).unwrap();
    db.execute(
        "UPDATE workflow_steps SET status='done',advanced_at=1 WHERE run_id=?",
        [&id],
    )
    .unwrap();
    db.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,started_at,result) VALUES (?,'plan',1,'','waiting',1,?)", rusqlite::params![id,json!({"childRunId":"run_legacy"}).to_string()]).unwrap();
    let effects = db::immediate(&mut db, |tx| {
        let mut effects = crate::engine::Effects::default();
        crate::engine::set_status(tx, "run_legacy", "done", None, None, 1001.0, &mut effects)?;
        Ok(effects)
    })
    .unwrap();
    assert_eq!(fx.step(&id, "plan").status, "waiting");
    assert!(effects.delegate.is_empty());
    assert!(fx.steps(&id).iter().all(|row| row.key.step_id != "next"));
    // The Git phase clears the child's branch only after adoption succeeds.
    db.execute(
        "UPDATE workflow_runs SET branch=NULL WHERE id='run_legacy'",
        [],
    )
    .unwrap();
    let child = db::require_run(&db, "run_legacy").unwrap();
    let effects = db::immediate(&mut db, |tx| {
        let mut effects = crate::engine::Effects::default();
        crate::choose::settle_parent_tx(tx, &child, 1002.0, &mut effects)?;
        Ok(effects)
    })
    .unwrap();
    assert_eq!(fx.step(&id, "plan").status, "done");
    assert_eq!(effects.delegate.len(), 1);
    assert_eq!(effects.delegate[0].step_id, "next");
}
