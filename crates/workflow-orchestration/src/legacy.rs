//! Stored legacy orchestrator/wakeup state detection for startup reconciliation.
use crate::model::RunRow;
use pacer_foundation::api::CoreError;
use pacer_workflow::defs::internal;
use rusqlite::Connection;
use serde_json::Value;
pub fn legacy_shape(db: &Connection, run: &RunRow) -> Result<Option<&'static str>, CoreError> {
    let spent: Value = run
        .spent
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    let scalar = spent
        .get("attention_at")
        .or_else(|| spent.get("attentionAt"))
        .and_then(Value::as_f64)
        .is_some_and(|n| n > 0.0);
    let by_kind = spent
        .get("attention_at_by_kind")
        .or_else(|| spent.get("attentionAtByKind"))
        .is_some_and(Value::is_object);
    if scalar && !by_kind {
        return Ok(Some("a scalar attention time"));
    }
    let blocked_by = spent.get("blocked_by").or_else(|| spent.get("blockedBy"));
    if run.orchestrator_state.as_deref() == Some("blocked")
        && run.reason.as_deref() == Some("turn budget spent")
        && blocked_by.is_none()
    {
        return Ok(Some("a budget block without its cause"));
    }
    let refs: Vec<String> = {
        let mut stmt = db
            .prepare(
                "SELECT ref FROM workflow_wakeups WHERE run_id = ? AND done_at IS NULL AND cause IN ('step_failed', 'step_invalid', 'orchestrator_step', 'question')",
            )
            .map_err(internal)?;
        stmt.query_map([&run.id], |r| r.get(0))
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?
    };
    // `parseWakeRef`: the owning run id comes before the first `#`; a legacy step ref has
    // a `#` and no `/` before it. Question ids (`q_…`) have neither.
    let legacy_ref = refs.iter().any(|r| match (r.find('#'), r.find('/')) {
        (Some(hash), Some(slash)) => slash > hash,
        (Some(_), None) => true,
        _ => false,
    });
    if legacy_ref {
        return Ok(Some("wake-up references without their run"));
    }
    let unattempted: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE archived = 0 AND state IN ('queued', 'running', 'needs_input')
               AND json_extract(record, '$.requestId') LIKE ? ESCAPE '\\'
               AND (length(json_extract(record, '$.requestId')) - length(replace(json_extract(record, '$.requestId'), ':', ''))) = 3)",
            [format!("wfconflict:{}:%", run.id.replace('_', "\\_"))],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if unattempted {
        return Ok(Some("a conflict task without its attempt"));
    }
    let untipped: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_decisions WHERE run_id = ? AND kind = 'publish_approved' AND instr(reason, 'tip=') = 0)",
            [&run.id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    if untipped {
        return Ok(Some("a publish approval without its tip"));
    }
    Ok(None)
}
