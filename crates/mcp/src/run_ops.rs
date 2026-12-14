//! Explicit tool adapters; authentication and run confinement remain service-owned.
use serde_json::{Value, json};

/// Tool-to-operation adaptation only; the service owns the run-grant rules.
pub fn run_operation(name: &str, params: &mut Value) -> Option<&'static str> {
    Some(match name {
        "task_review" => "task.review",
        "task_stop" => "task.stop",
        "step_result" => "step.result",
        "step_artifact" => "step.artifact",
        "step_skip" => "step.skip",
        "step_retry" => "step.retry",
        "run_get" => "run.get",
        "run_sync_base" => "run.sync_base",
        "run_publish" => "run.publish",
        "run_decide" => "run.decide",
        "run_choose" => "run.choose",
        "run_submit_graph" => "run.submit_graph",
        "pacer_question" => question_operation(params, true)?,
        _ => return None,
    })
}

pub fn question_operation(params: &mut Value, run_grant: bool) -> Option<&'static str> {
    let action = params.as_object_mut()?.remove("action")?;
    let (op, keys): (&str, &[&str]) = match action.as_str()? {
        "convert" if !run_grant => ("question.convert_prompt", &["id"]),
        "ask" => (
            "question.ask",
            &[
                "text",
                "answerType",
                "options",
                "recommended",
                "blocks",
                "stepId",
                "attempt",
                "runId",
                "artifact",
            ],
        ),
        "answer" => ("question.answer", &["id", "answer", "note", "expect_rev"]),
        "escalate" => (
            "question.escalate",
            &["id", "suggested", "reason", "expect_rev"],
        ),
        "get" => ("question.get", &["id"]),
        "list" => ("question.list", &["run", "status"]),
        _ => return None,
    };
    params
        .as_object_mut()?
        .retain(|key, _| keys.contains(&key.as_str()));
    if op == "question.ask" && params.get("blocks").is_none() {
        params["blocks"] = json!("step");
    }
    Some(op)
}
