//! Store adapters for the extracted orchestration domain.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::schema::{HumanStep, WorkflowDef};
use pacer_workflow_orchestration::{model::*, ports::*};
use rusqlite::{Connection, Transaction};
use serde_json::Value;
pub struct Owner;
row_view!(
    RunRow,
    RunRow,
    copy {
        version,
        rev,
        created_at,
        updated_at,
        auto,
        next_wake_at,
        last_seen_at,
        summary_at,
        meaningful_at
    },
    clone {
        id,
        workflow,
        repo,
        brief,
        title,
        status,
        reason,
        loops,
        planner,
        orchestrator_task_id,
        session_id,
        budget,
        spent,
        orchestrator_state,
        parent_run_id,
        parent_step,
        strict_steps,
        pending_planner,
        step_mode,
        root_task_id,
        branch,
        base_ref,
        base_sha,
        publish_opt_in,
        pr_url,
        conflict,
        priority,
        paused_reason,
        summary,
        letter,
        entry_seed,
        origin,
        project_key
    },
    convert {}
);
row_view!(
    StepKey,
    StepKey,
    copy { attempt },
    clone {
        run_id,
        step_id,
        branch
    },
    convert {}
);
row_view!(
    StepRow,
    StepRow,
    copy {
        started_at,
        ended_at,
        advanced_at
    },
    clone {
        task_id,
        status,
        result,
        error,
        trigger
    },
    convert { key }
);

impl Store for Owner {
    fn complete_wakeup(
        db: &Connection,
        root_run_id: &str,
        cause: &str,
        reference: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::complete_wakeup(db, root_run_id, cause, reference, now)
    }
    fn conflict_rev(id: &str, rev: i64) -> CoreError {
        crate::db::conflict_rev(id, rev)
    }
    fn get_run(db: &Connection, id: &str) -> Result<Option<RunRow>, CoreError> {
        crate::db::get_run(db, id).map(|v| v.map(Into::into))
    }
    fn immediate<T>(
        db: &mut Connection,
        body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        crate::db::immediate::<T>(db, body)
    }
    fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError> {
        crate::db::list_runs(db, status).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError> {
        crate::db::live_runs(db).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn open(ctx: &Ctx) -> Result<Connection, CoreError> {
        crate::db::open(ctx)
    }
    fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::read_task(db, id)
    }
    fn record_decision(
        db: &Connection,
        key: &StepKey,
        actor: &str,
        kind: &str,
        choice: &str,
        reason: &str,
        now: f64,
    ) -> Result<(), CoreError> {
        crate::db::record_decision(db, &key.into(), actor, kind, choice, reason, now)
    }
    fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError> {
        crate::db::require_run(db, id).map(Into::into)
    }
    fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError> {
        crate::db::root_run_id(db, run_id)
    }
    fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError> {
        crate::db::steps_of_run(db, run_id).map(|v| v.into_iter().map(Into::into).collect())
    }
    fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError> {
        crate::db::task_by_request_id(db, request_id)
    }
    fn can_auto_decide(root: &RunRow, step_id: &str, step: &HumanStep) -> bool {
        crate::engine::can_auto_decide(&root.into(), step_id, step)
    }
    fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError> {
        crate::engine::load_def(db, &run.into())
    }
    fn prompt_source(db: &Connection, run: &RunRow, prompt: &str) -> Result<String, CoreError> {
        crate::engine::prompt_source(db, &run.into(), prompt)
    }

    fn revoke_orphans(db: &Connection) -> Result<(), CoreError> {
        crate::grant::revoke_orphans(db)
    }
    fn revoke_turn(db: &Connection, turn: &str) -> Result<(), CoreError> {
        crate::grant::revoke_turn(db, turn)
    }
    fn new_id(prefix: &str) -> String {
        crate::model::new_id(prefix)
    }
    fn num(n: f64) -> Value {
        crate::model::num(n)
    }
    fn step_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<StepRow> {
        crate::model::StepRow::from_row(r).map(Into::into)
    }
    fn step_wake_ref(key: &StepKey) -> String {
        crate::model::step_wake_ref(&key.into())
    }
}

impl pacer_workflow_orchestration::questions::Questions for Owner {
    type Effects = crate::engine::Effects;
    fn actor(
        ctx: &Ctx,
        db: &Connection,
        op: &str,
        p: &Value,
    ) -> Result<pacer_workflow_orchestration::questions::Actor, CoreError> {
        use pacer_workflow_orchestration::questions::Actor;
        if ctx
            .env
            .get("PACER_RUN_GRANT")
            .is_some_and(|s| !s.is_empty())
        {
            let grant = crate::grant::verify(db, &ctx.env["PACER_RUN_GRANT"], ctx.now)?
                .ok_or_else(|| crate::grant::denied("Expired or revoked run grant"))?;
            let task = crate::grant::task_id(db, &grant)?;
            if let (Some(env), Some(task)) = (ctx.env.get("PACER_TASK_ID"), &task)
                && !env.is_empty()
                && env != task
            {
                return Err(crate::grant::denied(
                    "Credential does not match the task identity",
                ));
            }
            return Ok(Actor::Orchestrator {
                root: grant.run_id,
                task,
            });
        }
        if ctx
            .env
            .get("PACER_ROLE")
            .is_some_and(|s| s == "orchestrator")
        {
            return Err(crate::grant::denied("A run grant is required"));
        }
        if op == "question.ask" {
            return question_worker(ctx, db).map(Actor::Executor);
        }
        if crate::ops::executor_session(ctx)
            || [
                "PACER_WORK_GRANT",
                "PACER_ENFORCEMENT_TOKEN",
                "PACER_ASSISTANT_GRANT",
            ]
            .iter()
            .any(|k| ctx.env.get(*k).is_some_and(|s| !s.is_empty()))
        {
            if matches!(op, "question.get" | "question.list") {
                // Verify any supplied worker credential before allowing scoped reads.
                let id = question_worker(ctx, db)?;
                return Ok(Actor::Executor(id));
            }
            return Ok(Actor::Executor(
                ctx.env.get("PACER_TASK_ID").cloned().unwrap_or_default(),
            ));
        }
        let _ = p;
        crate::ops::person(ctx)?;
        Ok(Actor::Person)
    }
    fn update_task(db: &Connection, task: &Value, now: f64) -> Result<(), CoreError> {
        use pacer_workflow::defs::internal;
        use rusqlite::params;
        let id = task["id"].as_str().unwrap_or_default();
        let rev = task["rev"].as_i64().unwrap_or(1);
        let mut task = task.clone();
        task["rev"] = serde_json::json!(rev + 1);
        task["updatedAt"] = serde_json::json!(now);
        if db.execute("UPDATE tasks SET record=?,rev=rev+1,state=?,updated_at=?,settled_at=? WHERE id=? AND rev=?",params![task.to_string(),task["state"].as_str(),now,task["settledAt"].as_f64(),id,rev]).map_err(internal)?!=1 {return Err(crate::engine::conflict("task state changed"));}
        Ok(())
    }
    fn human_answer(
        ctx: &Ctx,
        tx: &Transaction<'_>,
        q: &Value,
        answer: &str,
        note: Option<&str>,
        orchestrator: bool,
    ) -> Result<Self::Effects, CoreError> {
        let run_id = q["runId"].as_str().unwrap_or_default();
        let step = q["stepId"].as_str().unwrap_or_default();
        let run = crate::db::require_run(tx, run_id)?;
        if crate::engine::load_def(tx, &run)?.is_some_and(|d| {
            matches!(
                d.steps.get(step),
                Some(pacer_workflow::schema::StepDef::Generate(_))
            )
        }) {
            crate::generate::answer_tx(ctx, tx, run_id, step, answer, note, run.rev, orchestrator)
        } else {
            let mut fx = Self::Effects::default();
            crate::engine::answer_tx(
                ctx, tx, run_id, step, answer, note, run.rev, ctx.now, &mut fx,
            )?;
            Ok(fx)
        }
    }
    fn apply(ctx: &Ctx, db: &mut Connection, tasks: &dyn crate::StepTasks, fx: Self::Effects) {
        crate::engine::apply(ctx, db, tasks, fx);
    }
}

// Uses the existing transaction's connection: opening TaskStore here would contend
// with the question writer when a strict worker presents an attempt credential.
fn question_worker(ctx: &Ctx, db: &Connection) -> Result<String, CoreError> {
    use rusqlite::OptionalExtension;
    let wrong =
        || crate::grant::denied("This credential does not belong to the calling workflow step");
    let id = ctx
        .env
        .get("PACER_TASK_ID")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| crate::grant::denied("pacer ask works only inside a delegated task"))?;
    if !crate::ops::executor_session(ctx)
        || ctx
            .env
            .get("PACER_ASSISTANT_GRANT")
            .is_some_and(|s| !s.is_empty())
    {
        return Err(wrong());
    }
    let mut credential = false;
    if let Some(token) = ctx.env.get("PACER_WORK_GRANT").filter(|s| !s.is_empty()) {
        credential = true;
        let node = pacer_lifecycle::work_grants::authorize_work_grant(db, token, ctx.now)
            .map_err(|_| wrong())?;
        if node["taskId"].as_str() != Some(id) {
            return Err(wrong());
        }
    }
    if let Some(token) = ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .filter(|s| !s.is_empty())
    {
        credential = true;
        let (task, _) =
            pacer_lifecycle::work_grants::authorize_enforcement_token(db, token, ctx.now)
                .map_err(|_| wrong())?;
        if task != *id {
            return Err(wrong());
        }
    }
    if !credential {
        let options: Option<String> = db
            .query_row(
                "SELECT options FROM work_nodes WHERE task_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(pacer_workflow::defs::internal)?;
        if options
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| v["delegationEnforcement"] == "strict" || v["allowDelegation"] == true)
        {
            return Err(crate::grant::denied(
                "This workflow step reports with its attempt credential",
            ));
        }
    }
    Ok(id.clone())
}
