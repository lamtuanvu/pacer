//! Person-only run settings; every mutation validates the targeted revision first.
use crate::{
    budget, db, engine,
    model::{RunRow, StepKey},
    pacing, priority,
};
use pacer_foundation::api::{Code, CoreError};
use pacer_workflow::{defs::internal, schema::StepDef};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
pub fn priority(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    value: &str,
    mode: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    db::immediate(conn, |tx| {
        check(tx, id, rev)?;
        tx.execute(
            "UPDATE workflow_runs SET priority=?,rev=rev+1,meaningful_at=?,updated_at=? WHERE id=?",
            params![value, now, now, id],
        )
        .map_err(internal)?;
        let run = db::require_run(tx, id)?;
        priority::apply(tx, &run)?;
        pacing::sync(tx, &run, mode, now)
    })
}
fn check(conn: &Connection, id: &str, rev: i64) -> Result<RunRow, CoreError> {
    let run = db::require_run(conn, id)?;
    if run.rev != rev {
        return Err(db::conflict_rev(id, rev));
    }
    Ok(run)
}
pub fn planner(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    value: &str,
    now: f64,
) -> Result<RunRow, CoreError> {
    if !["claude-code", "codex", "cursor", "opencode"].contains(&value) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "planner must be one of claude-code, codex, cursor, opencode",
        ));
    }
    db::immediate(conn, |tx| {
        let run = check(tx, id, rev)?;
        let mut s = budget::spent(&run);
        let b = budget::limits(&run);
        let budget_block = run.orchestrator_state.as_deref() == Some("blocked")
            && s["orchestrator_turns"].as_f64().unwrap_or(0.0)
                >= b["orchestrator_turns"].as_f64().unwrap_or(60.0)
            && (s["blocked_by"] == "budget" || run.reason.as_deref() == Some("turn budget spent"));
        if run.orchestrator_state.as_deref() == Some("blocked") && !budget_block {
            if let Some(obj) = s.as_object_mut() {
                obj.remove("unresolved_wakes");
                if obj.get("blocked_by").is_some_and(|v| v == "unresolved") {
                    obj.remove("blocked_by");
                }
                if let Some(kinds) = obj
                    .get_mut("attention_at_by_kind")
                    .and_then(Value::as_object_mut)
                {
                    kinds.remove("unresolved_wake");
                    kinds.remove("orchestrator_failed");
                    if kinds.is_empty() {
                        obj.remove("attention_at_by_kind");
                        obj.remove("attention_at");
                    }
                } else {
                    obj.remove("attention_at");
                }
            }
            tx.execute("UPDATE workflow_runs SET orchestrator_state='idle',reason=NULL,next_wake_at=NULL,spent=? WHERE id=?",params![s.to_string(),id]).map_err(internal)?;
            tx.execute("UPDATE workflow_turns SET failures=0 WHERE run_id=? AND status IN ('done','failed','stopped') AND ended_at IS NOT NULL",[id]).map_err(internal)?;
        }
        tx.execute(
            "UPDATE workflow_runs SET pending_planner=?,rev=rev+1,meaningful_at=COALESCE(meaningful_at,updated_at),updated_at=? WHERE id=?",
            params![value, now, id],
        )
        .map_err(internal)?;
        db::record_decision(
            tx,
            &StepKey {
                run_id: id.into(),
                step_id: "_planner".into(),
                attempt: 0,
                branch: String::new(),
            },
            "person",
            "set_planner",
            value,
            &format!("switch planner to {value} at next turn"),
            now,
        )?;
        db::require_run(tx, id)
    })
}
pub fn auto(
    conn: &mut Connection,
    id: &str,
    rev: i64,
    auto: Option<bool>,
    strict: Option<Vec<String>>,
    now: f64,
) -> Result<RunRow, CoreError> {
    db::immediate(conn, |tx| {
        let run = check(tx, id, rev)?;
        let mut steps = run
            .strict_steps
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .unwrap_or_default();
        let change_strict = strict.is_some();
        if let Some(new) = strict {
            for step in new {
                if !steps.contains(&step) {
                    steps.push(step);
                }
            }
        }
        tx.execute("UPDATE workflow_runs SET auto=COALESCE(?,auto),strict_steps=COALESCE(?,strict_steps),rev=rev+1,meaningful_at=?,updated_at=? WHERE id=?",params![auto.map(i64::from),change_strict.then(||json!(steps).to_string()),now,now,id]).map_err(internal)?;
        let root_id = db::root_run_id(tx, id)?;
        let root = db::require_run(tx, &root_id)?;
        for owner in db::list_runs(tx, None)?
            .into_iter()
            .filter(|r| r.id == root_id || r.parent_run_id.as_deref() == Some(&root_id))
        {
            let Some(def) = engine::load_def(tx, &owner)? else {
                continue;
            };
            let questions = {
                let mut stmt=tx.prepare("SELECT id,step_id,attempt,branch,chain,answerer FROM workflow_questions WHERE run_id=? AND status='open' AND asker_kind='human_step'").map_err(internal)?;
                stmt.query_map([&owner.id], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })
                .map_err(internal)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(internal)?
            };
            for (qid, step, attempt, branch, chain, answerer) in questions {
                if answerer == "person"
                    && chain
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .and_then(|v| v.as_array().map(|a| a.contains(&json!("orchestrator"))))
                        .unwrap_or(false)
                {
                    continue;
                }
                let Some(StepDef::Human(human)) = def.steps.get(&step) else {
                    continue;
                };
                let next = if engine::can_auto_decide(&root, &step, human) {
                    "orchestrator"
                } else {
                    "person"
                };
                if next == answerer {
                    continue;
                }
                tx.execute(
                    "UPDATE workflow_questions SET answerer=?,rev=rev+1 WHERE id=?",
                    params![next, qid],
                )
                .map_err(internal)?;
                if next == "person" {
                    let reference = crate::model::step_wake_ref(&StepKey {
                        run_id: owner.id.clone(),
                        step_id: step,
                        attempt,
                        branch: branch.unwrap_or_default(),
                    });
                    for reference in [&qid, &reference] {
                        db::complete_wakeup(tx, &root_id, "question", reference, now)?;
                    }
                }
            }
        }
        db::require_run(tx, id)
    })
}
