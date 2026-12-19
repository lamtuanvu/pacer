//! Code-row classification shared by merge validation and the review gate.
use crate::ports::Store;
use crate::{model::StepRow, ports::Effects};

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
pub fn is_code_task<S: Store>(db: &Connection, id: &str) -> Result<bool, CoreError> {
    let mut id = id.to_owned();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(id.clone()) {
        if let Some(row) = S::step_by_task(db, &id)? {
            let run = S::require_run(db, &row.key.run_id)?;
            return Ok(S::load_def(db, &run)?.is_some_and(|def| is_code_row(&def, &row)));
        }
        let Some(task) = S::read_task(db, &id)? else {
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

pub fn needs_review<S: Store>(
    db: &Connection,
    def: &WorkflowDef,
    row: &StepRow,
) -> Result<bool, CoreError> {
    let run = S::require_run(db, &row.key.run_id)?;
    Ok(is_code_row(def, row) && crate::branch::owner::<S>(db, &run)?.branch.is_some())
}

/// Durable scans also recover a review write older than the retained task change log.
/// Git stays outside SQLite transactions; the final claim re-reads the task and row.
pub fn settle_reviewed<S: Store>(
    ctx: &pacer_foundation::Ctx,
    db: &mut Connection,
) -> Result<S::Effects, CoreError> {
    use pacer_workflow::defs::internal;
    let mut effects = S::Effects::default();
    for run in S::live_runs(db)? {
        let Some(def) = S::load_def(db, &run)? else {
            continue;
        };
        for row in S::steps_of_run(db, &run.id)? {
            if !awaits_review(&def, &row) {
                continue;
            }
            let id = row.task_id.as_deref().unwrap_or("");
            let Some(task) = S::read_task(db, id)? else {
                continue;
            };
            if task["retriedBy"].is_string() {
                S::immediate(db, |tx| {
                    let Some(fresh) = S::get_step(tx, &row.key)? else {
                        return Ok(());
                    };
                    if fresh.task_id.as_deref() != Some(id) || !awaits_review(&def, &fresh) {
                        return Ok(());
                    }
                    let Some(current) = S::read_task(tx, id)? else {
                        return Ok(());
                    };
                    let Some(next) = current["retriedBy"].as_str() else {
                        return Ok(());
                    };
                    if S::read_task(tx, next)?.is_none() {
                        return Ok(());
                    }
                    tx.execute("UPDATE workflow_steps SET task_id = ?, status = 'running', result = NULL, error = NULL, ended_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND task_id = ? AND status = 'waiting'", rusqlite::params![next, row.key.run_id, row.key.step_id, row.key.attempt, row.key.branch, id]).map_err(internal)?;
                    S::complete_wakeup(
                        tx,
                        &S::root_run_id(tx, &run.id)?,
                        "review_due",
                        &S::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    S::settle_task_tx(tx, next, ctx.now, &mut effects)?;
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
                let owner = crate::branch::owner::<S>(db, &run)?;
                let merged = crate::branch::with_merge_lock_timeout(
                    ctx,
                    &owner.id,
                    std::time::Duration::ZERO,
                    || {
                        if crate::branch::task_work_merged::<S>(ctx, db, &owner, &task)? {
                            return Ok(None);
                        }
                        crate::branch::merge_task_under_lock::<S>(ctx, db, &owner, &task)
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
            S::immediate(db, |tx| {
                let Some(fresh) = S::get_step(tx, &row.key)? else {
                    return Ok(());
                };
                if !awaits_review(&def, &fresh)
                    || fresh.task_id.as_deref() != Some(id)
                    || S::require_run(tx, &run.id)?.is_terminal()
                {
                    return Ok(());
                }
                let Some(current) = S::read_task(tx, id)? else {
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
                let patch = crate::ports::StepPatch {
                    status: if error.is_some() { "failed" } else { "done" }.into(),
                    error: error.clone(),
                    ended_at: Some(ctx.now),
                    ..Default::default()
                };
                if !S::set_step_from(tx, &row.key, "waiting", &patch, ctx.now)? {
                    return Ok(());
                }
                let root = S::root_run_id(tx, &run.id)?;
                S::complete_wakeup(
                    tx,
                    &root,
                    "review_due",
                    &S::step_wake_ref(&row.key),
                    ctx.now,
                )?;
                effects.publish(&run.id);
                // Under `join: settled` the person's reject settles a fan-out branch: nothing is owed,
                // and the join decides with the branches that are left.
                let settles = error.as_deref() == Some("review rejected")
                    && !row.key.branch.is_empty()
                    && matches!(def.steps.get(&row.key.step_id), Some(StepDef::Fanout(f))
                        if matches!(&f.join, pacer_workflow::schema::Join::Word(w) if w == "settled"));
                if settles {
                    S::mark_advanced(tx, &row.key, ctx.now)?;
                    S::complete_wakeup(
                        tx,
                        &root,
                        "step_failed",
                        &S::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    S::complete_wakeup(
                        tx,
                        &root,
                        "step_invalid",
                        &S::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    let failed = S::get_step(tx, &row.key)?
                        .ok_or_else(|| internal("reviewed row vanished"))?;
                    // `fanoutJoined`: a branch of an attempt that already has its join row is only
                    // closed; the join is not decided twice.
                    let attempt = failed
                        .trigger
                        .as_deref()
                        .and_then(|t| t.strip_prefix("retry:"))
                        .and_then(|rest| rest.split_once(':'))
                        .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|(n, _)| n.parse().ok())
                        .unwrap_or(failed.key.attempt);
                    let joined = S::steps_of_run(tx, &run.id)?.iter().any(|j| {
                        j.key.branch.is_empty()
                            && j.key.step_id == failed.key.step_id
                            && j.key.attempt == attempt
                    });
                    if !joined {
                        S::join_fanout_tx(tx, &def, &failed, ctx.now, &mut effects)?;
                    }
                } else if error.is_some() {
                    S::enqueue_wakeup(
                        tx,
                        &root,
                        "step_failed",
                        &S::step_wake_ref(&row.key),
                        ctx.now,
                    )?;
                    S::mark_advanced(tx, &row.key, ctx.now)?;
                } else {
                    let done = S::get_step(tx, &row.key)?
                        .ok_or_else(|| internal("reviewed row vanished"))?;
                    if !S::join_fanout_tx(tx, &def, &done, ctx.now, &mut effects)? {
                        S::advance_tx(
                            tx,
                            &def,
                            &done,
                            done.result.as_ref(),
                            ctx.now,
                            &mut effects,
                        )?;
                    }
                }
                Ok(())
            })?;
        }
        crate::branch::prune_abandoned::<S>(ctx, db, &run)?;
    }
    Ok(effects)
}

/// A retry takes over the live step under the task admission's creation lock, before drain
/// can run the successor. The durable scan also adopts retries left by an older service.
pub fn adopt_retried_step<S: Store>(
    ctx: &pacer_foundation::Ctx,
    db: &Connection,
    id: &str,
    next: &str,
) -> Result<(), CoreError> {
    use pacer_workflow::defs::internal;
    let Some(row) = S::step_by_task(db, id)? else {
        return Ok(());
    };
    let run = S::require_run(db, &row.key.run_id)?;
    if run.is_terminal() {
        return Ok(());
    }
    let def = S::load_def(db, &run)?;
    if row.status != "running" && !def.as_ref().is_some_and(|d| awaits_review(d, &row)) {
        return Ok(());
    }
    let changed = db.execute("UPDATE workflow_steps SET task_id = ?, status = 'running', result = NULL, error = NULL, ended_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND task_id = ? AND NOT EXISTS(SELECT 1 FROM workflow_steps newer WHERE newer.run_id = workflow_steps.run_id AND newer.step_id = workflow_steps.step_id AND newer.branch = workflow_steps.branch AND newer.attempt > workflow_steps.attempt)", rusqlite::params![next, row.key.run_id, row.key.step_id, row.key.attempt, row.key.branch, id]).map_err(internal)?;
    if changed > 0 {
        S::complete_wakeup(
            db,
            &S::root_run_id(db, &run.id)?,
            "review_due",
            &S::step_wake_ref(&row.key),
            ctx.now,
        )?;
    }
    Ok(())
}
