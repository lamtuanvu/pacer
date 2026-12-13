#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::Code};
use pacer_workflow_run::{budget, controls, db, summary, turns, wakeups};
use rusqlite::Connection;
use serde_json::{Value, json};
fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let db = db::open(&ctx).unwrap();
    db.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,meaningful_at,planner) VALUES ('root','test',1,'repo','','','running','{}',1,1,1,50,'claude-code')",[]).unwrap();
    (temp, ctx, db)
}
#[test]
fn priority_only_rewrites_queued_step_work_nodes_and_updates_pacing() {
    let (_temp, ctx, mut conn) = fixture();
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    for (id, state, kind, step) in [
        ("t-20261213-000001-aabb", "queued", "research", true),
        ("t-20261213-000002-aabb", "running", "research", true),
        ("t-20261213-000003-aabb", "queued", "orchestrate", true),
        ("t-20261213-000004-aabb", "queued", "research", false),
    ] {
        store.insert(&json!({"id":id,"state":state,"kind":kind,"rev":1,"createdAt":1,"brief":{"repo":"repo","goal":"work"},"attempts":[]}),1.0).unwrap();
        conn.execute("INSERT INTO work_nodes(task_id,root_id,depth,options,dependencies) VALUES (?, ?,0,'{\"priority\":0,\"custom\":true}','[]')",[id,id]).unwrap();
        if step {
            conn.execute("INSERT INTO workflow_steps(run_id,step_id,attempt,branch,status,task_id,started_at) VALUES ('root',?,1,'','running',?,1)",[id,id]).unwrap();
        }
    }
    let run = controls::priority(&mut conn, "root", 1, "background", "strict", 100.0).unwrap();
    assert_eq!(run.paused(), Some("pacing: strict"));
    for (id, expected) in [
        ("t-20261213-000001-aabb", -100),
        ("t-20261213-000002-aabb", 0),
        ("t-20261213-000003-aabb", 0),
        ("t-20261213-000004-aabb", 0),
    ] {
        let options: String = conn
            .query_row(
                "SELECT options FROM work_nodes WHERE task_id=?",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let v: Value = serde_json::from_str(&options).unwrap();
        assert_eq!(v["priority"], expected);
        assert_eq!(v["custom"], true);
    }
    assert_eq!(
        controls::priority(&mut conn, "root", 1, "urgent", "normal", 101.0)
            .unwrap_err()
            .code,
        Code::Conflict
    );
}
#[test]
fn planner_change_queues_until_next_turn_and_cannot_clear_budget_or_stale_rev() {
    let (_temp, ctx, mut conn) = fixture();
    wakeups::enqueue(&conn, "root", "message", "first", true, ctx.now).unwrap();
    let first = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    let queued = controls::planner(&mut conn, "root", run.rev, "codex", ctx.now).unwrap();
    assert_eq!(queued.planner.as_deref(), Some("claude-code"));
    assert_eq!(queued.pending_planner.as_deref(), Some("codex"));
    assert_eq!(
        turns::get(&conn, &first.id).unwrap().unwrap().planner,
        "claude-code"
    );
    turns::settle(&mut conn, &first.id, "done", None, false, ctx.now).unwrap();
    wakeups::enqueue(&conn, "root", "message", "second", true, ctx.now).unwrap();
    assert_eq!(
        turns::start(&ctx, &mut conn, "root")
            .unwrap()
            .unwrap()
            .planner,
        "codex"
    );
    conn.execute("UPDATE workflow_runs SET orchestrator_state='blocked',reason='turn budget spent',spent='{\"orchestrator_turns\":60,\"blocked_by\":\"budget\"}' WHERE id='root'",[]).unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(
        controls::planner(&mut conn, "root", run.rev - 1, "cursor", ctx.now)
            .unwrap_err()
            .code,
        Code::Conflict
    );
    let changed = controls::planner(&mut conn, "root", run.rev, "cursor", ctx.now).unwrap();
    assert_eq!(changed.orchestrator_state.as_deref(), Some("blocked"));
    assert_eq!(budget::spent(&changed)["blocked_by"], "budget");
}
#[test]
fn auto_unions_strict_steps_and_reassigns_open_human_questions_without_loosening_must() {
    let (_temp, _ctx, mut conn) = fixture();
    let def = json!({"id":"test","version":1,"entry":"auto","steps":{"auto":{"type":"human","decision":"auto","question":{"text":"Auto?","kind":"yes_no"}},"must":{"type":"human","decision":"must","question":{"text":"Must?","kind":"yes_no"}}},"edges":[]});
    conn.execute(
        "INSERT INTO workflow_defs(id,version,source,def,added_at) VALUES ('test',1,'',?,1)",
        [def.to_string()],
    )
    .unwrap();
    for step in ["auto", "must"] {
        conn.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,asker_kind,text,answer_type,blocks,answerer,status,rev,created_at,chain) VALUES (?,'root',?,1,'human_step','Decide?','yes_no','step','person','open',1,1,'[]')",[step,step]).unwrap();
    }
    let run = controls::auto(&mut conn, "root", 1, Some(true), None, 100.0).unwrap();
    let answerer: String = conn
        .query_row(
            "SELECT answerer FROM workflow_questions WHERE id='auto'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(answerer, "orchestrator");
    let answerer: String = conn
        .query_row(
            "SELECT answerer FROM workflow_questions WHERE id='must'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(answerer, "person");
    let run = controls::auto(
        &mut conn,
        "root",
        run.rev,
        None,
        Some(vec!["auto".into()]),
        101.0,
    )
    .unwrap();
    let run = controls::auto(
        &mut conn,
        "root",
        run.rev,
        Some(true),
        Some(vec!["must".into()]),
        102.0,
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(run.strict_steps.as_deref().unwrap()).unwrap(),
        json!(["auto", "must"])
    );
    let answerer: String = conn
        .query_row(
            "SELECT answerer FROM workflow_questions WHERE id='auto'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(answerer, "person");
}
#[test]
fn seen_deduplicates_returned_wake_summary_suppresses_it_and_terminal_never_wakes() {
    let (_temp, _ctx, mut conn) = fixture();
    summary::seen(&mut conn, "root", 100.0).unwrap();
    summary::seen(&mut conn, "root", 101.0).unwrap();
    let w = wakeups::open(&conn, "root").unwrap();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].reference, "seen:50");
    assert!(w[0].by_person);
    let text = format!("\u{feff}{}\u{feff}", "🙂".repeat(1100));
    let run = summary::store(&mut conn, "root", &text, "since you last looked", 102.0).unwrap();
    assert_eq!(run.summary.unwrap().len(), 4096);
    conn.execute(
        "UPDATE workflow_runs SET meaningful_at=102 WHERE id='root'",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM workflow_wakeups", []).unwrap();
    summary::seen(&mut conn, "root", 103.0).unwrap();
    assert!(wakeups::open(&conn, "root").unwrap().is_empty());
    conn.execute(
        "UPDATE workflow_runs SET status='done',meaningful_at=104 WHERE id='root'",
        [],
    )
    .unwrap();
    summary::seen(&mut conn, "root", 105.0).unwrap();
    assert!(wakeups::open(&conn, "root").unwrap().is_empty());
    assert_eq!(
        summary::store(&mut conn, "root", "  ", "", 105.0)
            .unwrap_err()
            .code,
        Code::InvalidInput
    );
}
