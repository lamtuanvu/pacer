#![allow(clippy::unwrap_used, clippy::result_large_err)]
use pacer_foundation::{Ctx, api::Code};
use pacer_workflow_run::{budget, budget_attention, db, turns, wakeups};
use rusqlite::Connection;
use serde_json::json;
fn fixture() -> (tempfile::TempDir, Ctx, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        temp.path().into(),
        temp.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let conn = db::open(&ctx).unwrap();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,planner,origin) VALUES ('root','test',1,'repo','brief','title','running','{}',1,1,1,'stub','human')",[]).unwrap();
    (temp, ctx, conn)
}
#[test]
fn sixty_turns_warn_once_block_with_question_and_revisioned_raise() {
    let (_temp, mut ctx, mut conn) = fixture();
    for i in 1..=60 {
        wakeups::enqueue(&conn, "root", "message", &i.to_string(), true, ctx.now).unwrap();
        let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
        assert_eq!(
            db::require_run(&conn, "root")
                .unwrap()
                .orchestrator_state
                .as_deref(),
            Some("turn")
        );
        turns::settle(&mut conn, &turn.id, "done", None, false, ctx.now).unwrap();
        let items = budget_attention::derive(&ctx).unwrap();
        if i < 48 {
            assert!(items.is_empty());
        } else {
            assert_eq!(items.len(), 1);
            let kind = if i == 60 { "spent" } else { "warn" };
            assert_eq!(items[0]["id"], format!("budget_{kind}:root"));
            assert_eq!(
                items[0]["since"],
                if i == 60 { json!(159.0) } else { json!(147.0) }
            );
            assert_eq!(items[0]["kind"], "question");
            assert_eq!(budget_attention::derive(&ctx).unwrap(), items);
        }
        ctx.now += 1.0;
    }
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(run.orchestrator_state.as_deref(), Some("blocked"));
    assert_eq!(run.reason.as_deref(), Some("turn budget spent"));
    let item = &budget_attention::derive(&ctx).unwrap()[0];
    assert_eq!(item["title"], "Workflow \"title\" used its planning budget");
    assert_eq!(item["detail"], "Add 20 planning steps.");
    assert_eq!(item["actions"][0]["op"], "run.set_budget");
    assert_eq!(item["actions"][1]["op"], "run.stop");
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_none());
    assert_eq!(
        budget::set(&mut conn, "root", run.rev - 1, Some(80), None, ctx.now)
            .unwrap_err()
            .code,
        Code::Conflict
    );
    assert_eq!(db::require_run(&conn, "root").unwrap().budget, run.budget);
    let raised = budget::set(&mut conn, "root", run.rev, Some(80), None, ctx.now).unwrap();
    assert_eq!(raised.orchestrator_state.as_deref(), Some("idle"));
    assert!(raised.reason.is_none());
    assert!(budget_attention::derive(&ctx).unwrap().is_empty());
    wakeups::enqueue(&conn, "root", "message", "more", true, ctx.now).unwrap();
    assert!(turns::start(&ctx, &mut conn, "root").unwrap().is_some());
}
#[test]
fn message_thresholds_and_non_budget_blocks_survive_raise() {
    let (_temp, ctx, mut conn) = fixture();
    conn.execute(
        "UPDATE workflow_runs SET spent='{\"messageTurns\":16}' WHERE id='root'",
        [],
    )
    .unwrap();
    let items = budget_attention::derive(&ctx).unwrap();
    assert_eq!(items[0]["id"], "budget_msg_warn:root");
    assert_eq!(items[0]["detail"], "Used 16 of 20 messages.");
    conn.execute(
        "UPDATE workflow_runs SET spent='{\"messageTurns\":20}' WHERE id='root'",
        [],
    )
    .unwrap();
    let items = budget_attention::derive(&ctx).unwrap();
    assert_eq!(items[0]["id"], "budget_msg_spent:root");
    assert_eq!(items[0]["detail"], "Add 20 messages.");
    conn.execute("UPDATE workflow_runs SET orchestrator_state='blocked',reason='unresolved',spent='{\"blocked_by\":\"unresolved\"}' WHERE id='root'",[]).unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    let raised = budget::set(&mut conn, "root", run.rev, Some(80), None, ctx.now).unwrap();
    assert_eq!(raised.orchestrator_state.as_deref(), Some("blocked"));
    assert_eq!(budget::spent(&raised)["blocked_by"], "unresolved");
}
#[test]
fn refund_of_budget_block_clears_only_budget_attention_and_counts_root() {
    let (_temp, ctx, conn) = fixture();
    conn.execute("INSERT INTO workflow_runs(id,workflow,version,repo,brief,title,status,loops,rev,created_at,updated_at,parent_run_id) VALUES ('child','test',1,'repo','','','running','{}',1,1,1,'root')",[]).unwrap();
    conn.execute("UPDATE workflow_runs SET orchestrator_state='blocked',reason='turn budget spent',spent='{\"orchestratorTurns\":60,\"blockedBy\":\"budget\",\"attentionAt\":1,\"attentionAtByKind\":{\"budget_spent\":2,\"budget_warn\":1,\"other\":3}}' WHERE id='root'",[]).unwrap();
    budget::count(&conn, "child", -1, ctx.now).unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(run.orchestrator_state.as_deref(), Some("idle"));
    let s = budget::spent(&run);
    assert_eq!(s["orchestrator_turns"].as_f64(), Some(59.0));
    assert!(s["attention_at_by_kind"].get("budget_spent").is_none());
    assert_eq!(s["attention_at_by_kind"]["other"], 3);
    assert_eq!(
        budget::spent(&db::require_run(&conn, "child").unwrap())["orchestrator_turns"].as_f64(),
        Some(0.0)
    );
}
#[test]
fn failed_last_turn_keeps_failure_identity_instead_of_budget_block() {
    let (_temp, ctx, mut conn) = fixture();
    conn.execute(
        "UPDATE workflow_runs SET spent='{\"orchestrator_turns\":59}' WHERE id='root'",
        [],
    )
    .unwrap();
    wakeups::enqueue(&conn, "root", "message", "last", true, ctx.now).unwrap();
    let turn = turns::start(&ctx, &mut conn, "root").unwrap().unwrap();
    turns::settle(&mut conn, &turn.id, "failed", None, false, ctx.now).unwrap();
    let run = db::require_run(&conn, "root").unwrap();
    assert_eq!(run.orchestrator_state.as_deref(), Some("retrying"));
    assert_ne!(budget::spent(&run)["blocked_by"], "budget");
    assert_eq!(turns::get(&conn, &turn.id).unwrap().unwrap().failures, 1);
}

#[test]
fn message_count_stamps_thresholds_once_and_raises_allowance() {
    let (_temp, ctx, mut conn) = fixture();
    for i in 1..=20 {
        assert!(budget::allows_message(&conn, "root").unwrap());
        budget::count_message(&conn, "root", ctx.now + i as f64).unwrap();
        let items = budget_attention::derive(&ctx).unwrap();
        if i < 16 {
            assert!(items.is_empty());
        } else {
            assert_eq!(items.len(), 1);
            assert_eq!(
                items[0]["since"].as_f64(),
                Some(if i == 20 { 120.0 } else { 116.0 })
            );
        }
    }
    assert!(!budget::allows_message(&conn, "root").unwrap());
    let run = db::require_run(&conn, "root").unwrap();
    budget::set(&mut conn, "root", run.rev, None, Some(40), 121.0).unwrap();
    assert!(budget::allows_message(&conn, "root").unwrap());
    assert!(budget_attention::derive(&ctx).unwrap().is_empty());
}

#[test]
fn attention_uses_js_subject_trim_and_shared_stop_name_trim() {
    let (_temp, ctx, conn) = fixture();
    conn.execute(
        "UPDATE workflow_runs SET title=?,spent='{\"orchestrator_turns\":60}' WHERE id='root'",
        ["\u{0085}Title\u{0085}"],
    )
    .unwrap();
    let item = &budget_attention::derive(&ctx).unwrap()[0];
    assert_eq!(
        item["title"],
        "Workflow \"\u{0085}Title\u{0085}\" used its planning budget"
    );
    assert_eq!(
        item["actions"][1]["confirm"],
        "Stop run \"\u{0085}Title\u{0085}\"?"
    );
    conn.execute(
        "UPDATE workflow_runs SET title=? WHERE id='root'",
        ["\u{feff}"],
    )
    .unwrap();
    let item = &budget_attention::derive(&ctx).unwrap()[0];
    assert_eq!(item["title"], "A workflow run used its planning budget");
    assert_eq!(item["actions"][1]["confirm"], "Stop run \"\u{feff}\"?");
}
