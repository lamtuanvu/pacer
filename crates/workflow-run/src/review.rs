//! Code-row classification shared by merge validation and the review gate.
use crate::{db, engine, model::StepRow};
use pacer_foundation::api::CoreError;
use pacer_workflow::schema::{StepDef, WorkflowDef, is_code_step};
use rusqlite::Connection;
pub fn is_code_row(def: &WorkflowDef, row: &StepRow) -> bool {
    match def.steps.get(&row.key.step_id) {
        Some(StepDef::Agent(a)) => is_code_step(a.kind.as_deref(), a.role, a.code),
        Some(StepDef::Fanout(f)) if !row.key.branch.is_empty() => {
            is_code_step(Some(f.each.kind.as_str()), None, f.each.code)
        }
        _ => false,
    }
}
pub fn is_code_task(db: &Connection, id: &str) -> Result<bool, CoreError> {
    let mut id = id.to_owned();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(id.clone()) {
        if let Some(row) = db::step_by_task(db, &id)? {
            let run = db::require_run(db, &row.key.run_id)?;
            return Ok(engine::load_def(db, &run)?.is_some_and(|def| is_code_row(&def, &row)));
        }
        let Some(task) = db::read_task(db, &id)? else {
            break;
        };
        let Some(prior) = task["retryOf"].as_str() else {
            break;
        };
        id = prior.into();
    }
    Ok(false)
}

/// A code row parked with the result it reported, distinct from human/generate waits.
pub fn awaits_review(def: &WorkflowDef, row: &StepRow) -> bool {
    row.status == "waiting"
        && row.task_id.is_some()
        && row.result.is_some()
        && is_code_row(def, row)
}

pub fn needs_review(db: &Connection, def: &WorkflowDef, row: &StepRow) -> Result<bool, CoreError> {
    let run = db::require_run(db, &row.key.run_id)?;
    Ok(is_code_row(def, row) && crate::branch::owner(db, &run)?.branch.is_some())
}

/// Durable scans also recover a review write older than the retained task change log.
/// Git stays outside SQLite transactions; the final claim re-reads the task and row.
pub fn settle_reviewed(
    ctx: &pacer_foundation::Ctx,
    db: &mut Connection,
) -> Result<engine::Effects, CoreError> {
    use pacer_workflow::defs::internal;
    let mut effects = engine::Effects::default();
    for run in db::live_runs(db)? {
        let Some(def) = engine::load_def(db, &run)? else {
            continue;
        };
        for row in db::steps_of_run(db, &run.id)? {
            if !awaits_review(&def, &row) {
                continue;
            }
            let id = row.task_id.as_deref().unwrap_or("");
            let Some(task) = db::read_task(db, id)? else {
                continue;
            };
            if task["retriedBy"].is_string() {
                db::immediate(db, |tx| {
                    let Some(fresh) = db::get_step(tx, &row.key)? else {
                        return Ok(());
                    };
                    if fresh.task_id.as_deref() != Some(id) || !awaits_review(&def, &fresh) {
                        return Ok(());
                    }
                    let Some(current) = db::read_task(tx, id)? else {
                        return Ok(());
                    };
                    let Some(next) = current["retriedBy"].as_str() else {
                        return Ok(());
                    };
                    if db::read_task(tx, next)?.is_none() {
                        return Ok(());
                    }
                    tx.execute("UPDATE workflow_steps SET task_id = ?, status = 'running', result = NULL, error = NULL, ended_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND task_id = ? AND status = 'waiting'", rusqlite::params![next, row.key.run_id, row.key.step_id, row.key.attempt, row.key.branch, id]).map_err(internal)?;
                    db::complete_wakeup(
                        tx,
                        &db::root_run_id(tx, &run.id)?,
                        "review_due",
                        &crate::model::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    engine::settle_task_tx(tx, next, ctx.now, &mut effects)?;
                    effects.publish(&run.id);
                    Ok(())
                })?;
                continue;
            }
            let state = task["state"].as_str().unwrap_or("");
            if !crate::model::SETTLE_STATES.contains(&state)
                && !(state == "partial" && task["review"].is_object())
            {
                continue;
            }
            if task["review"].is_null() && state == "done" {
                continue;
            }
            if task["review"]["accepted"] == true {
                let owner = crate::branch::owner(db, &run)?;
                let merged = crate::branch::with_merge_lock_timeout(
                    ctx,
                    &owner.id,
                    std::time::Duration::ZERO,
                    || {
                        if crate::branch::task_work_merged(ctx, db, &owner, &task)? {
                            return Ok(None);
                        }
                        crate::branch::merge_task_under_lock(ctx, db, &owner, &task)
                    },
                );
                match merged {
                    Ok(None) => {}
                    Ok(Some(_)) => continue,
                    Err(error) => {
                        eprintln!(
                            "workflow: accepted task {id} not merged yet: {}",
                            error.message
                        );
                        continue;
                    }
                }
            }
            db::immediate(db, |tx| {
                let Some(fresh) = db::get_step(tx, &row.key)? else {
                    return Ok(());
                };
                if !awaits_review(&def, &fresh)
                    || fresh.task_id.as_deref() != Some(id)
                    || db::require_run(tx, &run.id)?.is_terminal()
                {
                    return Ok(());
                }
                let Some(current) = db::read_task(tx, id)? else {
                    return Ok(());
                };
                // A send-back or retry may have raced the git check.
                if current["rev"] != task["rev"] {
                    return Ok(());
                }
                let error = if current["review"].is_null() {
                    Some(format!("review: task {state}"))
                } else if current["review"]["accepted"] != true {
                    Some("review rejected".into())
                } else {
                    None
                };
                let patch = crate::db::StepPatch {
                    status: if error.is_some() { "failed" } else { "done" }.into(),
                    error: error.clone(),
                    ended_at: Some(ctx.now),
                    ..Default::default()
                };
                if !db::set_step_from(tx, &row.key, "waiting", &patch, ctx.now)? {
                    return Ok(());
                }
                let root = db::root_run_id(tx, &run.id)?;
                db::complete_wakeup(
                    tx,
                    &root,
                    "review_due",
                    &crate::model::step_wake_ref(&row.key),
                    ctx.now,
                )?;
                effects.publish(&run.id);
                if error.is_some() {
                    db::enqueue_wakeup(
                        tx,
                        &root,
                        "step_failed",
                        &crate::model::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    db::mark_advanced(tx, &row.key, ctx.now)?;
                } else {
                    let done = db::get_step(tx, &row.key)?
                        .ok_or_else(|| internal("reviewed row vanished"))?;
                    engine::advance_tx(
                        tx,
                        &def,
                        &done,
                        done.result.as_ref(),
                        ctx.now,
                        &mut effects,
                    )?;
                }
                Ok(())
            })?;
        }
        crate::branch::prune_abandoned(ctx, db, &run)?;
    }
    Ok(effects)
}

/// A retry takes over the live step under the task admission's creation lock, before drain
/// can run the successor. The durable scan also adopts retries left by an older service.
pub fn adopt_retried_step(
    ctx: &pacer_foundation::Ctx,
    db: &Connection,
    id: &str,
    next: &str,
) -> Result<(), CoreError> {
    use pacer_workflow::defs::internal;
    let Some(row) = db::step_by_task(db, id)? else {
        return Ok(());
    };
    let run = db::require_run(db, &row.key.run_id)?;
    if run.is_terminal() {
        return Ok(());
    }
    let def = engine::load_def(db, &run)?;
    if row.status != "running" && !def.as_ref().is_some_and(|d| awaits_review(d, &row)) {
        return Ok(());
    }
    let changed = db.execute("UPDATE workflow_steps SET task_id = ?, status = 'running', result = NULL, error = NULL, ended_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND task_id = ? AND NOT EXISTS(SELECT 1 FROM workflow_steps newer WHERE newer.run_id = workflow_steps.run_id AND newer.step_id = workflow_steps.step_id AND newer.branch = workflow_steps.branch AND newer.attempt > workflow_steps.attempt)", rusqlite::params![next, row.key.run_id, row.key.step_id, row.key.attempt, row.key.branch, id]).map_err(internal)?;
    if changed > 0 {
        db::complete_wakeup(
            db,
            &db::root_run_id(db, &run.id)?,
            "review_due",
            &crate::model::step_wake_ref(&row.key),
            ctx.now,
        )?;
    }
    Ok(())
}
