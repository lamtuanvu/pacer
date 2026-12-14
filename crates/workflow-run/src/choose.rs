//! `choose_workflow` steps (`startChooseWorkflowStep`, `chooseWorkflow` and
//! `settleParentChooseStep` in `src/workflow/engine.ts`), the `run.choose` grant check
//! (`verifyRunGrant`, `src/workflow/run-grant.ts`) and the `workflows.router` default that
//! `run.start` with `auto` runs. A choose step waits for the run's planner to pick a workflow;
//! the chosen child run starts under the same root orchestrator, and its end finishes the
//! step with the child's result in the child's own terminal transaction.
use crate::branch_ports::Owner;
use crate::db::{self, StepPatch};
use crate::deps::StepTasks;
use crate::engine::{self, Effects, advance_tx, conflict, load_def};
use crate::model::{RunRow, StepKey, StepRow, step_wake_ref};
use crate::service::{self, ChildStart, StartInput};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::Host;
use pacer_workflow::defs::internal;
use pacer_workflow::plugins::{assert_definition_startable, probe_definition_startable};
use pacer_workflow::schema::StepDef;
use pacer_workflow_branch::publish_hold;
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, Value, json};

/// `DEFAULT_WORKFLOW_ROUTER`.
pub const DEFAULT_ROUTER: &str = "pacer-dev/router";

/// `workflowRouterId`: the strategy's `workflows.router`, else the default; a strategy that
/// exists and does not load is an error, a missing one is the default.
pub fn router_id(ctx: &Ctx) -> Result<String, CoreError> {
    match pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        Ok(strategy) => Ok(strategy
            .pointer("/workflows/router")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or(DEFAULT_ROUTER)
            .to_owned()),
        Err(pacer_config::strategy::StrategyError::Missing(_)) => Ok(DEFAULT_ROUTER.to_owned()),
        Err(error) => Err(CoreError::new(
            Code::InvalidInput,
            format!("run.start auto: cannot load strategy ({error})"),
        )),
    }
}

/// `verifyRunGrant`: the root run a live `prg_` bearer is bound to, or `None` when it is
/// malformed, unknown, of another kind, revoked, expired, or its run ended.
pub fn verify_run_grant(db: &Connection, bearer: &str, now: f64) -> Option<String> {
    let hex = bearer.strip_prefix("prg_")?;
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let hash = pacer_lifecycle::work_grants::token_hash(bearer);
    let (kind, run_id, expires, revoked): (Option<String>, String, f64, i64) = db
        .query_row(
            "SELECT kind, conversation_id, expires, revoked FROM work_grants WHERE hash = ?",
            [&hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok()?;
    if kind.as_deref() != Some("run") || revoked != 0 || expires <= now {
        return None;
    }
    let run = db::get_run(db, &run_id).ok()??;
    (!run.is_terminal()).then_some(run_id)
}

/// The step's waiting row, newest last (`waiting[waiting.length - 1]`).
fn latest_waiting(rows: Vec<StepRow>, step_id: &str) -> Option<StepRow> {
    rows.into_iter()
        .rfind(|s| s.key.step_id == step_id && s.status == "waiting")
}

fn choosing(row: &StepRow) -> bool {
    row.result
        .as_ref()
        .is_some_and(|r| r.get("choosing") == Some(&json!(true)))
}

/// `chooseStepChildRunId`.
fn child_of(row: &StepRow) -> Option<String> {
    row.result
        .as_ref()?
        .get("childRunId")?
        .as_str()
        .map(str::to_owned)
}

fn set_result(tx: &Connection, key: &StepKey, result: Option<&Value>) -> Result<(), CoreError> {
    tx.execute(
        "UPDATE workflow_steps SET result = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?",
        params![result.map(Value::to_string), key.run_id, key.step_id, key.attempt, key.branch],
    )
    .map(|_| ())
    .map_err(internal)
}

/// `startChooseWorkflowStep` inside the transaction: the row waits for `run.choose`, the root's
/// planner gets an `orchestrator_step` wake-up and the run waits. The choices are checked
/// after commit ([`check_choices`]).
pub fn start_tx(
    tx: &Transaction<'_>,
    run: &RunRow,
    key: &StepKey,
    trigger: Option<&str>,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    if db::get_step(tx, key)?.is_some() {
        tx.execute(
            "UPDATE workflow_steps SET status = 'waiting' WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?",
            params![key.run_id, key.step_id, key.attempt, key.branch],
        )
        .map_err(internal)?;
    } else {
        db::insert_step(tx, key, "waiting", now, trigger)?;
    }
    db::touch_meaningful(tx, &run.id, now)?;
    let root = db::root_run_id(tx, &run.id)?;
    db::enqueue_wakeup(tx, &root, "orchestrator_step", &step_wake_ref(key), now)?;
    if db::get_run(tx, &run.id)?.is_some_and(|r| r.status == "running") {
        engine::set_status(tx, &run.id, "waiting", None, None, now, fx)?;
    }
    fx.choices.push(key.clone());
    fx.publish(&run.id);
    Ok(())
}

/// The definitions a choose step may start: its `from` list, else every installed one.
fn candidates(ctx: &Ctx, step_from: Option<&Vec<String>>) -> Result<Vec<String>, CoreError> {
    if let Some(from) = step_from.filter(|f| !f.is_empty()) {
        return Ok(from.clone());
    }
    let listed =
        pacer_workflow::defs::with_store(ctx, |db| pacer_workflow::defs::list_definitions(db))?;
    let mut ids: Vec<String> = listed
        .iter()
        .filter_map(|d| d["id"].as_str().map(str::to_owned))
        .collect();
    ids.dedup();
    Ok(ids)
}

/// After a choose step starts: when none of its choices is installed and passes the start gate,
/// the step fails with every refusal in the reason, and the run waits for retry or skip.
pub fn check_choices(ctx: &Ctx, db: &mut Connection, host: &Host, key: &StepKey) -> Effects {
    let checked = (|| -> Result<Effects, CoreError> {
        let run = db::require_run(db, &key.run_id)?;
        let row = db::get_step(db, key)?;
        let waiting = row.is_some_and(|r| r.status == "waiting" && r.result.is_none());
        if run.is_terminal() || !waiting {
            return Ok(Effects::default());
        }
        let Some(def) = load_def(db, &run)? else {
            return Err(engine::missing_definition(&run.id));
        };
        let Some(StepDef::ChooseWorkflow(step)) = def.steps.get(&key.step_id) else {
            return Ok(Effects::default());
        };
        let mut refusals = vec![];
        for workflow in candidates(ctx, step.from.as_ref())? {
            match probe_definition_startable(ctx, host, &workflow) {
                Ok(()) => return Ok(Effects::default()),
                Err(e) => refusals.push(e.message),
            }
        }
        let reason = format!(
            "no valid choice for step {}: {}",
            key.step_id,
            if refusals.is_empty() {
                "no workflow is installed".to_owned()
            } else {
                refusals.join("; ")
            }
        );
        db::immediate(db, |tx| {
            let mut fx = Effects::default();
            let patch = StepPatch {
                status: "failed".into(),
                error: Some(reason.clone()),
                ended_at: Some(ctx.now),
                advanced_at: Some(ctx.now),
                ..StepPatch::default()
            };
            if db::set_step_from(tx, key, "waiting", &patch, ctx.now)? {
                let root = db::root_run_id(tx, &key.run_id)?;
                db::complete_wakeup(tx, &root, "orchestrator_step", &step_wake_ref(key), ctx.now)?;
                db::enqueue_wakeup(tx, &root, "step_failed", &step_wake_ref(key), ctx.now)?;
                fx.publish(&key.run_id);
            }
            Ok(fx)
        })
    })();
    checked.unwrap_or_else(|e| {
        eprintln!(
            "workflow: choices of {} in {} not checked: {}",
            key.step_id, key.run_id, e.message
        );
        Effects::default()
    })
}

/// `chooseWorkflow`: gate the chosen definition, claim the waiting step (compare and set, so two
/// concurrent choices cannot both start a child), start the child under the root's planner,
/// then stamp the child's id on the step. Returns the child run.
pub fn choose(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    host: &Host,
    run_id: &str,
    step_id: &str,
    workflow: &str,
    reason: &str,
) -> Result<RunRow, CoreError> {
    let mut db = db::open(ctx)?;
    let run = db::require_run(&db, run_id)?;
    if run.is_terminal() {
        return Err(conflict(format!(
            "conflict: run {run_id} is {}",
            run.status
        )));
    }
    let def = load_def(&db, &run)?;
    let Some(StepDef::ChooseWorkflow(step)) = def.as_ref().and_then(|d| d.steps.get(step_id))
    else {
        return Err(conflict(format!(
            "conflict: step {step_id} is not a choose_workflow step"
        )));
    };
    if let Some(from) = step.from.as_ref().filter(|f| !f.is_empty())
        && !from.iter().any(|f| f == workflow)
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            format!("workflow '{workflow}' is outside the allowed from list"),
        ));
    }
    if pacer_workflow::defs::with_store(ctx, |db| {
        pacer_workflow::plugin_store::row_by_ref(db, workflow)
    })?
    .is_none()
    {
        return Err(CoreError::new(
            Code::NotFound,
            format!("unknown workflow '{workflow}'"),
        ));
    }
    // The chosen definition passes the live gate before anything is claimed.
    assert_definition_startable(ctx, host, workflow)?;
    let row = db::immediate(&mut db, |tx| {
        let mut ancestor = Some(run_id.to_owned());
        while let Some(id) = ancestor {
            let current = db::require_run(tx, &id)?;
            if current.paused().is_some() {
                return Err(conflict(format!("conflict: run tree is paused at {id}")));
            }
            ancestor = current.parent_run_id;
        }
        let Some(latest) = latest_waiting(db::steps_of_run(tx, run_id)?, step_id) else {
            return Err(conflict(format!(
                "conflict: step {step_id} is not waiting for a choice"
            )));
        };
        if let Some(prior) = child_of(&latest) {
            return Err(conflict(format!(
                "conflict: step {step_id} already chose child {prior}"
            )));
        }
        if choosing(&latest) {
            return Err(conflict(format!(
                "conflict: step {step_id} is already choosing a child"
            )));
        }
        let claim = json!({"workflow": workflow, "reason": reason, "choosing": true, "choosingAt": crate::model::num(ctx.now)});
        set_result(tx, &latest.key, Some(&claim))?;
        Ok(latest)
    })?;
    let root_id = db::root_run_id(&db, run_id)?;
    let root = db::require_run(&db, &root_id)?;
    let input = StartInput {
        workflow: workflow.to_owned(),
        repo: run.repo.clone(),
        brief: run.brief.clone(),
        title: Some(format!("{} · {workflow}", run.title)),
        ..StartInput::default()
    };
    let draft = root.publish_opt_in.as_deref() == Some("draft")
        || run.publish_opt_in.as_deref() == Some("draft");
    let child = ChildStart {
        parent: run.clone(),
        parent_step: step_id.to_owned(),
        planner: root.planner.clone(),
        orchestrator_task_id: root.orchestrator_task_id.clone(),
        session_id: root.session_id.clone(),
        publish_draft: draft,
    };
    let started = service::start(ctx, tasks, host, &input, Some(&child));
    let child = match started {
        Ok(child) => child,
        Err(error) => {
            // Release only while the step still waits on this claim.
            if let Err(release_error) = db::immediate(&mut db, |tx| {
                if db::get_step(tx, &row.key)?
                    .is_some_and(|fresh| fresh.status == "waiting" && choosing(&fresh))
                {
                    set_result(tx, &row.key, None)?;
                }
                Ok(())
            }) {
                eprintln!(
                    "workflow: could not release choose claim for {run_id}/{step_id}: {}",
                    release_error.message
                );
            }
            return Err(error);
        }
    };
    db::immediate(&mut db, |tx| {
        // A child that already ended settled the step with its own result: keep that.
        if db::get_step(tx, &row.key)?
            .is_some_and(|fresh| fresh.status == "waiting" && choosing(&fresh))
        {
            let stamped = json!({"workflow": workflow, "reason": reason, "childRunId": child.id});
            set_result(tx, &row.key, Some(&stamped))?;
        }
        db::record_decision(
            tx,
            &StepKey {
                attempt: 0,
                ..row.key.clone()
            },
            "orchestrator",
            "choose",
            workflow,
            reason,
            ctx.now,
        )
    })?;
    let mut fx = Effects::default();
    fx.publish(run_id);
    engine::apply(ctx, &mut db, tasks, fx);
    db::require_run(&db, &child.id)
}

/// `childStepResults`: the child's unbranched step results by step id.
fn child_steps(tx: &Transaction<'_>, child_id: &str) -> Result<Map<String, Value>, CoreError> {
    let mut steps = Map::new();
    for row in db::steps_of_run(tx, child_id)? {
        if !row.key.branch.is_empty() {
            continue;
        }
        if let Some(result) = row.result {
            steps.insert(row.key.step_id, result);
        }
    }
    Ok(steps)
}

/// `settleParentChooseStep`, inside the transaction that made `child` terminal: the parent's
/// waiting choose step takes the child's result. A done child advances the parent; any other
/// end fails the step and wakes the planner while a retry or skip is open, except while the
/// parent's own failure or stop is cascading (then the step fails, or stays stopped, quietly).
pub fn settle_parent_tx(
    tx: &Transaction<'_>,
    child: &RunRow,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let (Some(parent_id), Some(parent_step)) = (&child.parent_run_id, &child.parent_step) else {
        return Ok(());
    };
    let Some(parent) = db::get_run(tx, parent_id)? else {
        return Ok(());
    };
    if parent.is_terminal() {
        return Ok(());
    }
    let Some(def) = load_def(tx, &parent)? else {
        return Ok(());
    };
    // Chosen and generated children share terminal propagation.
    if !matches!(
        def.steps.get(parent_step),
        Some(StepDef::ChooseWorkflow(_) | StepDef::Generate(_))
    ) {
        return Ok(());
    }
    // Git cannot run in this transaction. Leave legacy generated children waiting until
    // reconciliation adopts their branches under the registered merge lock, then retries.
    if matches!(def.steps.get(parent_step), Some(StepDef::Generate(_)))
        && pacer_workflow_branch::publish::adoption_pending::<Owner>(tx, &(&parent).into())?
    {
        return Ok(());
    }
    let Some(row) = latest_waiting(db::steps_of_run(tx, parent_id)?, parent_step) else {
        return Ok(());
    };
    match child_of(&row) {
        Some(stamped) if stamped != child.id => return Ok(()),
        None if !choosing(&row) => return Ok(()),
        _ => {}
    }
    let mut result = match &row.result {
        Some(Value::Object(prior)) => prior.clone(),
        _ => Map::new(),
    };
    let reason = result
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    result.insert("workflow".into(), json!(child.workflow));
    result.insert("reason".into(), json!(reason));
    let mut summary = json!({"id": child.id, "status": child.status});
    if let Some(r) = &child.reason {
        summary["reason"] = json!(r);
    }
    result.insert("child".into(), summary);
    result.insert("steps".into(), Value::Object(child_steps(tx, &child.id)?));
    result.insert("status".into(), json!(child.status));
    let result = Value::Object(result);
    fx.publish(parent_id);
    if child.status == "stopped" && fx.stopping.iter().any(|r| r == parent_id) {
        let patch = StepPatch {
            status: "stopped".into(),
            result: Some(result),
            error: Some(child.reason.clone().unwrap_or_else(|| "stopped".into())),
            ended_at: Some(now),
            ..StepPatch::default()
        };
        db::set_step_from(tx, &row.key, "waiting", &patch, now)?;
        return Ok(());
    }
    if child.status != "done" {
        let patch = StepPatch {
            status: "failed".into(),
            result: Some(result),
            error: Some(child.reason.clone().unwrap_or_else(|| child.status.clone())),
            ended_at: Some(now),
            ..StepPatch::default()
        };
        if !db::set_step_from(tx, &row.key, "waiting", &patch, now)? {
            return Ok(());
        }
        if !fx.failing.iter().any(|r| r == parent_id) {
            let rows = db::steps_of_run(tx, parent_id)?;
            let failed =
                db::get_step(tx, &row.key)?.ok_or_else(|| internal("step row vanished"))?;
            let (retry, skip) = crate::fanout::actions(&rows, &failed);
            if retry || (skip && publish_hold::skip_allowed::<Owner>(tx, failed.result.as_ref())?) {
                let root = db::root_run_id(tx, parent_id)?;
                db::enqueue_wakeup(tx, &root, "step_failed", &step_wake_ref(&row.key), now)?;
            }
            if !publish_hold::dead_ends::<Owner>(tx, parent_id)?.is_empty() {
                crate::engine::fail_run_tx(
                    tx,
                    parent_id,
                    "publishing was approved but did not happen",
                    None,
                    now,
                    fx,
                )?;
            }
        }
        return Ok(());
    }
    let patch = StepPatch {
        status: "done".into(),
        result: Some(result.clone()),
        ended_at: Some(now),
        ..StepPatch::default()
    };
    if !db::set_step_from(tx, &row.key, "waiting", &patch, now)? {
        return Ok(());
    }
    let claimed = db::get_step(tx, &row.key)?.ok_or_else(|| internal("step row vanished"))?;
    advance_tx(tx, &def, &claimed, Some(&result), now, fx)?;
    Ok(())
}

/// Waiting choose rows whose stamped child already ended (a service that stopped between the
/// child's end and its parent's settlement, or a run the TypeScript service left).
pub fn ended_children(db: &Connection) -> Result<Vec<RunRow>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT c.* FROM workflow_steps s JOIN workflow_runs p ON p.id = s.run_id
               JOIN workflow_runs c ON c.id = json_extract(s.result, '$.childRunId')
             WHERE s.status = 'waiting' AND p.status IN ('running', 'waiting')
               AND c.status IN ('done', 'failed', 'stopped') AND json_valid(s.result)",
        )
        .map_err(internal)?;
    stmt.query_map([], RunRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

/// Repair claims left by a crash between choosing and stamping the child.
pub fn reconcile_claims(db: &mut Connection, now: f64) -> Result<(), CoreError> {
    db::immediate(db, |tx| {
        for run in db::live_runs(tx)? {
            for row in db::steps_of_run(tx, &run.id)? {
                if row.status != "waiting" || !choosing(&row) {
                    continue;
                }
                let Some(at) = row
                    .result
                    .as_ref()
                    .and_then(|v| v.get("choosingAt"))
                    .and_then(Value::as_f64)
                else {
                    continue;
                };
                if now - at < 60.0 {
                    continue;
                }
                use rusqlite::OptionalExtension;
                let child: Option<String> = tx.query_row(
                    "SELECT id FROM workflow_runs WHERE parent_run_id = ? AND parent_step = ? AND created_at >= ? ORDER BY created_at DESC LIMIT 1",
                    params![run.id, row.key.step_id, at], |r| r.get(0),
                ).optional().map_err(internal)?;
                if let Some(id) = child {
                    let mut result = row.result.unwrap_or_default();
                    if let Some(object) = result.as_object_mut() {
                        object.remove("choosing");
                        object.remove("choosingAt");
                        object.insert("childRunId".into(), json!(id));
                    }
                    set_result(tx, &row.key, Some(&result))?;
                } else {
                    set_result(tx, &row.key, None)?;
                }
            }
        }
        Ok(())
    })
}
