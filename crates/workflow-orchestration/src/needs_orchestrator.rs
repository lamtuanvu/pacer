//! Recreate lost durable decisions. Existing open keys (including claimed keys)
//! are left untouched, preserving their age and coalescing order.
use crate::ports::Store;
use crate::{turns, wakeups};

use pacer_foundation::api::CoreError;
use pacer_workflow::{
    defs::internal,
    schema::{AgentRole, Decision, StepDef},
};
use rusqlite::{Connection, OptionalExtension, params};

fn ensure<S: Store>(
    conn: &Connection,
    root: &str,
    cause: &str,
    reference: &str,
    at: f64,
) -> Result<usize, CoreError> {
    let exists: bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_wakeups WHERE run_id=? AND cause=? AND ref=? AND done_at IS NULL)",params![root,cause,reference],|r|r.get(0)).map_err(internal)?;
    if exists {
        return Ok(0);
    }
    wakeups::enqueue::<S>(conn, root, cause, reference, false, at)?;
    Ok(1)
}

pub fn scan<S: Store>(conn: &mut Connection) -> Result<usize, CoreError> {
    S::immediate(conn, |tx| {
        let mut handled = 0;
        for run in S::live_runs(tx)? {
            let root = S::root_run_id(tx, &run.id)?;
            if turns::live(tx, &root)?.is_some() {
                continue;
            }
            let root_run = S::require_run(tx, &root)?;
            let def = S::load_def(tx, &run)?;
            let rows = S::steps_of_run(tx, &run.id)?;
            for step in &rows {
                let held:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id=? AND step_id=? AND attempt=? AND COALESCE(branch,'')=? AND asker_kind='orchestrator' AND blocks IN ('step','branch') AND status='open')",params![run.id,step.key.step_id,step.key.attempt,step.key.branch],|r|r.get(0)).map_err(internal)?;
                let step_def = def.as_ref().and_then(|d| d.steps.get(&step.key.step_id));
                if held && !matches!(step_def, Some(StepDef::Human(_))) {
                    continue;
                }
                let reference = S::step_wake_ref(&step.key);
                // W2 stamps advanced_at when it queues a failure. The later-attempt
                // check is the action rule; advanced_at alone cannot close this cause.
                if step.status == "failed"
                    && step.key.branch.is_empty()
                    && !rows.iter().any(|later| {
                        later.key.step_id == step.key.step_id
                            && later.key.branch == step.key.branch
                            && later.key.attempt > step.key.attempt
                    })
                {
                    handled += ensure::<S>(
                        tx,
                        &root,
                        if step.error.as_deref() == Some("no step result") {
                            "step_invalid"
                        } else {
                            "step_failed"
                        },
                        &reference,
                        step.started_at,
                    )?;
                    continue;
                }
                let human_answerer:Option<String>=tx.query_row("SELECT answerer FROM workflow_questions WHERE run_id=? AND step_id=? AND attempt=? AND asker_kind='human_step' AND status='open' ORDER BY created_at DESC,id DESC LIMIT 1",params![run.id,step.key.step_id,step.key.attempt],|r|r.get(0)).optional().map_err(internal)?;
                let result = step.result.as_ref();
                let child = result.is_some_and(|v| v["childRunId"].is_string());
                let code = match step_def {
                    Some(StepDef::Agent(a)) => {
                        pacer_workflow::schema::is_code_step(a.kind.as_deref(), a.role, a.code)
                    }
                    Some(StepDef::Fanout(f)) if !step.key.branch.is_empty() => {
                        pacer_workflow::schema::is_code_step(Some(&f.each.kind), None, f.each.code)
                    }
                    _ => false,
                };
                if code
                    && step.status == "waiting"
                    && step.result.is_some()
                    && let Some(task_id) = &step.task_id
                    && let Some(task) = S::read_task(tx, task_id)?
                    && matches!(task["state"].as_str(), Some("done" | "partial"))
                    && task["review"].is_null()
                    && task["retriedBy"].is_null()
                {
                    let payload = crate::planner_prompt_data::wake_payload::<S>(
                        tx,
                        &root_run,
                        &rows,
                        "review_due",
                        &reference,
                        step.started_at,
                        false,
                    )?;
                    let review = &payload["review"];
                    if review["mergeConflict"].is_null() || review["canSendBack"] == true {
                        handled +=
                            ensure::<S>(tx, &root, "review_due", &reference, step.started_at)?;
                    }
                    continue;
                }
                let cause = match step_def {
                    Some(StepDef::Human(h))
                        if step.status == "waiting"
                            && S::can_auto_decide(&root_run, &step.key.step_id, h)
                            && human_answerer.as_deref() != Some("person") =>
                    {
                        Some("question")
                    }
                    Some(StepDef::ChooseWorkflow(_)) if step.status == "waiting" && !child => {
                        Some("orchestrator_step")
                    }
                    Some(StepDef::Generate(g))
                        if step.status == "waiting"
                            && !child
                            && !result.is_some_and(|v| v["choosing"] == true) =>
                    {
                        if result.is_some_and(|v| v["pendingApproval"] == true) {
                            let strict: Vec<String> = root_run
                                .strict_steps
                                .as_deref()
                                .and_then(|s| serde_json::from_str(s).ok())
                                .unwrap_or_default();
                            if root_run.auto == Some(1)
                                && g.approval == Some(Decision::Auto)
                                && !strict.contains(&step.key.step_id)
                                && !result.is_some_and(|v| v["replanMode"] == "ask")
                                && human_answerer.as_deref() != Some("person")
                            {
                                handled += ensure::<S>(
                                    tx,
                                    &root,
                                    "question",
                                    &reference,
                                    step.started_at,
                                )?;
                            }
                            continue;
                        }
                        Some(
                            if result.is_some_and(|v| {
                                matches!(v["replanMode"].as_str(), Some("auto" | "ask"))
                            }) {
                                "replan"
                            } else {
                                "orchestrator_step"
                            },
                        )
                    }
                    Some(StepDef::Agent(a))
                        if step.status == "running" && a.role == Some(AgentRole::Orchestrator) =>
                    {
                        Some("orchestrator_step")
                    }
                    _ => None,
                };
                if let Some(cause) = cause {
                    handled += ensure::<S>(tx, &root, cause, &reference, step.started_at)?;
                }
            }
        }
        let questions = {
            let mut stmt=tx.prepare("SELECT q.id,q.run_id,q.created_at FROM workflow_questions q JOIN workflow_runs r ON r.id=q.run_id WHERE q.status='open' AND q.answerer='orchestrator' AND q.asker_kind IN ('executor','orchestrator') AND r.status IN ('running','waiting') ORDER BY q.created_at,q.id").map_err(internal)?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?
        };
        for (id, run, at) in questions {
            let root = S::root_run_id(tx, &run)?;
            if turns::live(tx, &root)?.is_none() {
                handled += ensure::<S>(tx, &root, "question", &id, at)?;
            }
        }
        Ok(handled)
    })
}
