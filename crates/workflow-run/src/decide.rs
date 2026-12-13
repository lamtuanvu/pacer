//! Native `run.decide` summary and human forms; graph approvals keep their transaction owner.
use crate::{db, deps::StepTasks, engine, model::StepKey};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::{defs::internal, schema::StepDef};
use rusqlite::params;
use serde_json::Value;

pub fn summary(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    id: &str,
    text: &str,
    reason: Option<&str>,
) -> Result<Value, CoreError> {
    let text = pacer_foundation::js_semantics::js_trim(text);
    if text.is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "Summary body is empty"));
    }
    let mut db = db::open(ctx)?;
    let fx = db::immediate(&mut db, |tx| {
        db::require_run(tx, id)?;
        tx.execute(
            "UPDATE workflow_runs SET summary=?,summary_at=?,rev=rev+1,updated_at=? WHERE id=?",
            params![text, ctx.now, ctx.now, id],
        )
        .map_err(internal)?;
        db::record_decision(
            tx,
            &StepKey {
                run_id: id.into(),
                step_id: "summary".into(),
                attempt: 0,
                branch: String::new(),
            },
            "orchestrator",
            "summary",
            text,
            reason.unwrap_or("since you last looked"),
            ctx.now,
        )?;
        let mut fx = engine::Effects::default();
        fx.publish(id);
        Ok(fx)
    })?;
    engine::apply(ctx, &mut db, tasks, fx);
    Ok(db::require_run(&db, id)?.to_value())
}

pub fn step(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    id: &str,
    step: &str,
    choice: &str,
    reason: &str,
) -> Result<Value, CoreError> {
    let mut db = db::open(ctx)?;
    let run = db::require_run(&db, id)?;
    // Refusal decisions must survive the returned error, so commit their log
    // separately from the operation result rather than rolling back that result.
    let outcome = db::immediate(&mut db, |tx| {
        let run = db::require_run(tx, id)?;
        let row = db::steps_of_run(tx, id)?
            .into_iter()
            .rfind(|r| r.key.step_id == step && r.status == "waiting");
        if let Some(row) = &row {
            let blocked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id=? AND step_id=? AND attempt=? AND COALESCE(branch,'')=? AND asker_kind='orchestrator' AND status='open' AND blocks IN ('step','branch'))", params![id,step,row.key.attempt,row.key.branch], |r|r.get(0)).map_err(internal)?;
            if blocked {
                return Err(engine::conflict(format!("conflict: step {step} has an open blocking question")).hint("End the turn without a result: the step waits, and continues once the question is answered."));
            }
        }
        let def = engine::load_def(tx, &run)?;
        let root = db::require_run(tx, &db::root_run_id(tx, id)?)?;
        let key = row.as_ref().map(|r| r.key.clone()).unwrap_or(StepKey {
            run_id: id.into(),
            step_id: step.into(),
            attempt: 0,
            branch: String::new(),
        });
        if let Some(StepDef::Generate(generate)) = def.as_ref().and_then(|d| d.steps.get(step)) {
            let prior = row
                .as_ref()
                .map(crate::generate::result)
                .unwrap_or_default();
            if !crate::generate::may_approve(&root, step, generate, &prior) {
                db::record_decision(tx, &key, "orchestrator", "refused", choice, reason, ctx.now)?;
                return Ok(Err(CoreError::new(
                    Code::NotAllowed,
                    "Orchestrator cannot answer this step (must, strict, or auto off)",
                )));
            }
            return Ok(Ok(None));
        }
        let Some(StepDef::Human(human)) = def.as_ref().and_then(|d| d.steps.get(step)) else {
            return Err(engine::conflict(format!(
                "conflict: step {step} is not a human step"
            )));
        };
        let refused = if !engine::can_auto_decide(&root, step, human) {
            Some("Orchestrator cannot answer this step (must, strict, or auto off)")
        } else if let Some(row) = &row {
            let escalated: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions q, json_each(q.chain) c WHERE q.run_id=? AND q.step_id=? AND q.attempt=? AND COALESCE(q.branch,'')=? AND q.asker_kind='human_step' AND q.status='open' AND q.answerer='person' AND c.value='orchestrator')",params![id,step,row.key.attempt,row.key.branch],|r|r.get(0)).map_err(internal)?;
            escalated.then_some("Only the person can answer this question")
        } else {
            None
        };
        if let Some(message) = refused {
            db::record_decision(tx, &key, "orchestrator", "refused", choice, reason, ctx.now)?;
            return Ok(Err(CoreError::new(Code::NotAllowed, message)));
        }
        let mut fx = engine::Effects::default();
        engine::answer_tx(tx, id, step, choice, None, run.rev, ctx.now, &mut fx)?;
        db::record_decision(tx, &key, "orchestrator", "decide", choice, reason, ctx.now)?;
        Ok(Ok(Some(fx)))
    })?;
    match outcome? {
        Some(fx) => engine::apply(ctx, &mut db, tasks, fx),
        None => {
            return crate::generate::answer(
                ctx,
                tasks,
                id,
                step,
                choice,
                Some(reason),
                run.rev,
                true,
            );
        }
    }
    Ok(db::require_run(&db, id)?.to_value())
}
