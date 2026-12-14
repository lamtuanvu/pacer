#![allow(clippy::unwrap_used)]
//! Actual TS deriveWorkflowAttention outputs; generator retained in build evidence.
use pacer_foundation::Ctx;
use pacer_read_model::ReadModel;
use serde_json::{Value, json};

fn check(raw: &str) {
    let fixture: Value = serde_json::from_str(raw).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1000.0,
    );
    let mut model = ReadModel::new();
    for task in fixture["tasks"].as_array().unwrap() {
        model.store(&ctx).unwrap().insert(task, ctx.now).unwrap();
    }
    let db = model.store(&ctx).unwrap().connection().unwrap();
    db.execute_batch("CREATE TABLE workflow_runs(id TEXT PRIMARY KEY,workflow TEXT,version INTEGER,repo TEXT,brief TEXT,title TEXT,status TEXT,reason TEXT,loops TEXT,rev INTEGER,created_at REAL,updated_at REAL,origin TEXT,letter TEXT,priority TEXT,orchestrator_state TEXT,parent_run_id TEXT,planner TEXT,budget TEXT,spent TEXT,conflict TEXT,branch TEXT);
        CREATE TABLE workflow_steps(run_id TEXT,step_id TEXT,attempt INTEGER,branch TEXT,task_id TEXT,status TEXT,result TEXT,error TEXT,started_at REAL,ended_at REAL,advanced_at REAL,trigger TEXT);
        CREATE TABLE workflow_defs(id TEXT,version INTEGER,source TEXT,def TEXT,added_at REAL);
        CREATE TABLE workflow_decisions(id TEXT,run_id TEXT,step_id TEXT,attempt INTEGER,actor TEXT,kind TEXT,choice TEXT,reason TEXT,at REAL);
        CREATE TABLE workflow_questions(id TEXT,run_id TEXT,step_id TEXT,attempt INTEGER,branch TEXT,asker_task_id TEXT,asker_kind TEXT,text TEXT,answer_type TEXT,options TEXT,recommended TEXT,blocks TEXT,artifact TEXT,answerer TEXT,chain TEXT,suggested TEXT,status TEXT,rev INTEGER,created_at REAL);
        CREATE TABLE workflow_turns(id TEXT,run_id TEXT,status TEXT,planner TEXT,started_at REAL,deadline REAL);
        CREATE TABLE workflow_wakeups(run_id TEXT,cause TEXT,ref TEXT,turn_id TEXT,done_at REAL,created_at REAL);").unwrap();
    for sql in fixture["sql"].as_array().unwrap() {
        db.execute_batch(sql.as_str().unwrap()).unwrap();
    }
    let before = db.total_changes();
    let items = model
        .attention_facts(&ctx, &json!({}), false, &Value::Null, &|_| false)
        .unwrap()
        .derive(ctx.now);
    assert_eq!(
        items.iter().filter(|i| i.get("run").is_some()).count(),
        fixture["expected"].as_array().unwrap().len(),
        "extra workflow items: {items:?}"
    );
    for expected in fixture["expected"].as_array().unwrap() {
        let actual = items
            .iter()
            .find(|i| i["id"] == expected["id"])
            .unwrap_or_else(|| panic!("missing {}: {items:?}", expected["id"]));
        assert_eq!(actual, expected, "TS parity for {}", expected["id"]);
    }
    pacer_foundation::fsutil::write_private(
        &ctx.pacer_home.join("settings.json"),
        br#"{"notifications":"all"}"#,
    )
    .unwrap();
    let recorder = std::sync::Arc::new(pacer_events::RecordingNotifier::new());
    let notifier: std::sync::Arc<dyn pacer_events::Notifier> = recorder.clone();
    let facts = model
        .attention_facts(&ctx, &json!({}), false, &Value::Null, &|_| false)
        .unwrap();
    let visible = pacer_notify::apply_attention(&ctx, &facts.derive(ctx.now)).unwrap();
    if let Some(expected) = fixture["expectedTick"].as_array() {
        let workflow_visible: Vec<_> = visible
            .into_iter()
            .filter(|i| i.get("run").is_some())
            .collect();
        // Compare JSON wire values: serde distinguishes 1000.0 from 1000,
        // while the JS-compatible serializer emits the same number for both.
        let actual: Value =
            serde_json::from_str(&pacer_js_json::stringify(&json!(workflow_visible))).unwrap();
        assert_eq!(actual, json!(expected), "TS applyStore tick parity");
    }
    pacer_notify::decide_and_notify(&ctx, &facts, &[], &notifier).unwrap();
    for expected in fixture["expected"].as_array().unwrap() {
        assert!(
            recorder
                .messages()
                .iter()
                .any(|m| m.title == expected["title"].as_str().unwrap()),
            "workflow item did not notify: {expected}"
        );
    }
    assert_eq!(
        model
            .store(&ctx)
            .unwrap()
            .connection()
            .unwrap()
            .total_changes(),
        before,
        "fact derivation must be read-only"
    );
    model
        .store(&ctx)
        .unwrap()
        .connection()
        .unwrap()
        .execute_batch("DELETE FROM workflow_runs")
        .unwrap();
    let cleared = model
        .attention_facts(&ctx, &json!({}), false, &Value::Null, &|_| false)
        .unwrap();
    pacer_notify::decide_and_notify(&ctx, &cleared, &[], &notifier).unwrap();
    let state: Value =
        pacer_foundation::fsutil::read_json(&ctx.pacer_home.join("state/attention.json"))
            .unwrap_or(json!({}));
    for expected in fixture["expected"].as_array().unwrap() {
        assert!(
            state.get(expected["id"].as_str().unwrap()).is_none(),
            "stale workflow generation: {state}"
        );
    }
}
macro_rules! scenario {
    ($name:ident) => {
        #[test]
        fn $name() {
            check(include_str!(concat!(
                "golden/workflow/",
                stringify!($name),
                ".json"
            )));
        }
    };
}
scenario!(orchestrator_failed);
scenario!(unresolved_wake);
scenario!(budget_spent);
scenario!(budget_blocked);
scenario!(budget_warn);
scenario!(budget_msg_spent);
scenario!(budget_msg_warn);
scenario!(step_failed);
scenario!(run_review);
scenario!(branch_conflict);
scenario!(adoption);
scenario!(missing_tool);
scenario!(publish_hold);

scenario!(review_conflict);
scenario!(review_sendback);
scenario!(review_gone);

scenario!(clock_map);
scenario!(clock_other_kind);
scenario!(stale_budget_marker);
scenario!(failed_superseded);
scenario!(failed_wake);
scenario!(failed_acting);
scenario!(failed_returned);
scenario!(failed_retries_spent);
scenario!(failed_branch);
scenario!(failed_dismissed);

scenario!(budget_blocked_zero);

scenario!(equal_approval_publication);
scenario!(equal_publication_approval);
scenario!(child_skip_approval_publication);
scenario!(child_skip_publication_approval);
scenario!(replacement_approval_publication);
scenario!(replacement_publication_approval);
scenario!(person_question);
scenario!(person_question_nothing);
scenario!(person_question_hold);
