#![allow(clippy::unwrap_used)]
use serde_json::json;
#[test]
fn every_run_tool_has_exactly_one_explicit_operation() {
    for (tool, op) in [
        ("task_review", "task.review"),
        ("task_stop", "task.stop"),
        ("step_result", "step.result"),
        ("step_artifact", "step.artifact"),
        ("step_skip", "step.skip"),
        ("step_retry", "step.retry"),
        ("run_get", "run.get"),
        ("run_publish", "run.publish"),
        ("run_sync_base", "run.sync_base"),
        ("run_decide", "run.decide"),
        ("run_choose", "run.choose"),
        ("run_submit_graph", "run.submit_graph"),
    ] {
        assert_eq!(pacer_mcp::run_operation(tool, &mut json!({})), Some(op));
    }
    assert_eq!(pacer_mcp::run_operation("delegate", &mut json!({})), None);
}
#[test]
fn question_actions_strip_unrelated_fields_and_default_blocks() {
    let mut p = json!({"action":"ask","text":"Which?","id":"foreign","answerType":"text"});
    assert_eq!(
        pacer_mcp::question_operation(&mut p, true),
        Some("question.ask")
    );
    assert_eq!(
        p,
        json!({"text":"Which?","answerType":"text","blocks":"step"})
    );
    let mut p = json!({"action":"convert","id":"task"});
    assert_eq!(pacer_mcp::question_operation(&mut p, true), None);
}
