//! The engine's loop body: settle step tasks from the `task_changes` cursor (a full rescan of
//! running steps after a gap), and delegate agent rows written without a task (a door that
//! crashed or failed between its transaction and its delegation; the admission's request-id
//! dedupe makes a concurrent second delegation return the same task). The start-up
//! reconcile repairs what the TypeScript service left and fails runs in a legacy shape.
use crate::db;
use crate::deps::StepTasks;
use crate::engine::{self, Effects, apply};
use crate::model::{RunRow, SETTLE_STATES, step_request_id};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

/// What one pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TickReport {
    pub settled: usize,
    pub delegated: usize,
    pub rescanned: bool,
    pub failed_runs: usize,
    /// Rows a busy store or lock left for a later pass (start-up reruns until none is left).
    pub deferred: usize,
}

const CHANGE_BATCH: i64 = 500;
/// A row this young is most likely still being delegated by the door that wrote it.
const ORPHAN_GRACE_S: f64 = 2.0;

use crate::engine::transient;
use crate::model::StepKey;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// Orphan rows whose delegation hit a busy store or a lock another writer holds: when each may
/// be tried again. A row held by a hung lock owner costs one lock wait per backoff interval
/// (2 s doubling to 60 s), not one per pass. Process memory only: a restart tries at once.
type Backoff = HashMap<(PathBuf, StepKey), (f64, u32)>;
static ORPHAN_BACKOFF: LazyLock<Mutex<Backoff>> = LazyLock::new(|| Mutex::new(HashMap::new()));
const BACKOFF_MAX_S: f64 = 60.0;

#[cfg(test)]
pub(crate) static BUSY_RUNS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(vec![]));

/// A test seam: the start-up passes find run `run_id` busy.
fn busy_seam(run_id: &str) -> Option<CoreError> {
    #[cfg(test)]
    if BUSY_RUNS
        .lock()
        .is_ok_and(|runs| runs.iter().any(|r| r == run_id))
    {
        return Some(CoreError::new(
            pacer_foundation::api::Code::Internal,
            "database is locked",
        ));
    }
    let _ = run_id;
    None
}

/// One row's transaction result: applied, left for the next pass (transient), or its run
/// failed with `engine error: <reason>`. Never stops the pass.
fn row_outcome(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    run_id: &str,
    outcome: Result<Effects, CoreError>,
    report: &mut TickReport,
) {
    match outcome {
        Ok(fx) => apply(ctx, db, tasks, fx),
        Err(error) if transient(&error) => {
            report.deferred += 1;
            eprintln!(
                "workflow: run {run_id} left for the next pass: {}",
                error.message
            );
        }
        Err(error) => {
            eprintln!(
                "workflow: run {run_id} failed: engine error: {}",
                error.message
            );
            fail(
                ctx,
                db,
                tasks,
                run_id,
                &format!("engine error: {}", error.message),
                report,
            );
        }
    }
}

/// Settles one task; a deterministic error fails its run with `engine error: <reason>`.
/// Returns `Err` only for a transient error, which leaves the change for the next pass.
fn settle_one(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    task_id: &str,
    report: &mut TickReport,
) -> Result<(), CoreError> {
    if db::read_task(db, task_id)?
        .as_ref()
        .is_some_and(crate::planner::resume_rejected)
    {
        // Recovery runs outside the settlement transaction: admission may write
        // the task store. Errors retain the live step/turn for the next pass.
        if let Err(error) = crate::planner::reconcile(ctx, tasks) {
            eprintln!("workflow: planner handover pending: {}", error.message);
        }
        return Ok(());
    }
    let settled = db::immediate(db, |tx| {
        let mut fx = Effects::default();
        let claimed = engine::settle_task_tx(tx, task_id, ctx.now, &mut fx)?;
        Ok((claimed, fx))
    });
    match settled {
        Ok((claimed, fx)) => {
            if claimed {
                report.settled += 1;
            }
            apply(ctx, db, tasks, fx);
            Ok(())
        }
        Err(error) if transient(&error) => Err(error),
        Err(error) => {
            let Some(step) = db::step_by_task(db, task_id)? else {
                return Ok(());
            };
            fail(
                ctx,
                db,
                tasks,
                &step.key.run_id,
                &format!("engine error: {}", error.message),
                report,
            );
            Ok(())
        }
    }
}

fn fail(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    run_id: &str,
    reason: &str,
    report: &mut TickReport,
) {
    let failed = db::immediate(db, |tx| {
        let mut fx = Effects::default();
        engine::fail_run_tx(tx, run_id, reason, None, ctx.now, &mut fx)?;
        Ok(fx)
    });
    match failed {
        Ok(fx) => {
            report.failed_runs += 1;
            apply(ctx, db, tasks, fx);
        }
        Err(e) => eprintln!("workflow: could not fail run {run_id}: {}", e.message),
    }
}

/// Running rows of live runs: attach what their request id reserved, settle what settled.
fn rescan(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    report: &mut TickReport,
) -> Result<(), CoreError> {
    for run in db::live_runs(db)? {
        for row in db::steps_of_run(db, &run.id)? {
            if row.status != "running" {
                continue;
            }
            let task_id = match &row.task_id {
                Some(id) => id.clone(),
                None => match db::task_by_request_id(db, &step_request_id(&row.key))? {
                    Some(task) => {
                        let id = task["id"].as_str().unwrap_or_default().to_owned();
                        let mut fx = Effects::default();
                        engine::attach(ctx, db, &row.key, &id, &mut fx)?;
                        apply(ctx, db, tasks, fx);
                        continue;
                    }
                    None => continue,
                },
            };
            let state = db::read_task(db, &task_id)?
                .and_then(|t| t["state"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if SETTLE_STATES.contains(&state.as_str()) {
                settle_one(ctx, db, tasks, &task_id, report)?;
            }
        }
    }
    Ok(())
}

/// Walks the change log from the stored cursor; the cursor stays at the last change fully
/// handled when a transient error stops the walk.
fn process_changes(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    report: &mut TickReport,
) -> Result<(), CoreError> {
    let mut cursor = db::get_cursor(db)?;
    loop {
        let (changes, head, gap) = db::task_changes_since(db, cursor, CHANGE_BATCH)?;
        if gap {
            report.rescanned = true;
            rescan(ctx, db, tasks, report)?;
            db::set_cursor(db, head)?;
            return Ok(());
        }
        if changes.is_empty() {
            if cursor != head {
                db::set_cursor(db, head)?;
            }
            return Ok(());
        }
        for change in changes {
            if (SETTLE_STATES.contains(&change.state.as_str()) || change.state == "partial")
                && db::step_by_task(db, &change.task_id)?.is_some()
                && let Err(error) = settle_one(ctx, db, tasks, &change.task_id, report)
            {
                db::set_cursor(db, cursor)?;
                return Err(error);
            }
            cursor = change.seq;
        }
        db::set_cursor(db, cursor)?;
        if cursor >= head {
            return Ok(());
        }
    }
}

/// Agent rows of live runs with no task: attach a reserved task, or delegate again under
/// the same attempt and request id.
fn reconcile_orphans(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    report: &mut TickReport,
) -> Result<(), CoreError> {
    for row in db::orphan_steps(db)? {
        let live = db::get_run(db, &row.key.run_id)?.is_some_and(|r| !r.is_terminal());
        if !live || ctx.now - row.started_at < ORPHAN_GRACE_S {
            continue;
        }
        let slot = (ctx.pacer_home.clone(), row.key.clone());
        let waiting = ORPHAN_BACKOFF
            .lock()
            .ok()
            .and_then(|b| b.get(&slot).copied());
        if waiting.is_some_and(|(next, _)| ctx.now < next) {
            continue;
        }
        let outcome = engine::delegate_row(ctx, db, tasks, &row.key);
        if let Ok(mut backoff) = ORPHAN_BACKOFF.lock() {
            match &outcome {
                Err(error) if transient(error) => {
                    let tries = waiting.map_or(0, |(_, n)| n) + 1;
                    let delay = 2f64.powi(tries.min(6) as i32).min(BACKOFF_MAX_S);
                    backoff.insert(slot, (ctx.now + delay, tries));
                }
                _ => {
                    backoff.remove(&slot);
                }
            }
        }
        match outcome {
            Ok(fx) => {
                apply(ctx, db, tasks, fx);
                if db::get_step(db, &row.key)?.is_some_and(|s| s.task_id.is_some()) {
                    report.delegated += 1;
                }
            }
            Err(error) if transient(&error) => {
                eprintln!(
                    "workflow: step {} of {} left for the next pass: {}",
                    row.key.step_id, row.key.run_id, error.message
                );
            }
            Err(error) => {
                let reason = format!("start failed: {}: {}", row.key.step_id, error.message);
                fail(ctx, db, tasks, &row.key.run_id, &reason, report);
            }
        }
    }
    Ok(())
}

/// Resume transitions that completed while paused, plus entries paused at start.
fn resume_unpaused(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    report: &mut TickReport,
) -> Result<(), CoreError> {
    for row in db::unadvanced_done_steps(db)? {
        if busy_seam(&row.key.run_id).is_some() {
            continue;
        }
        if db::require_run(db, &row.key.run_id)?.paused().is_some() {
            continue;
        }
        let outcome = db::immediate(db, |tx| {
            let mut fx = Effects::default();
            if let Some(fresh) = db::get_step(tx, &row.key)?
                && fresh.status == "done"
                && fresh.advanced_at.is_none()
            {
                let run = db::require_run(tx, &row.key.run_id)?;
                if let Some(def) = engine::load_def(tx, &run)? {
                    engine::advance_tx(tx, &def, &fresh, fresh.result.as_ref(), ctx.now, &mut fx)?;
                }
            }
            Ok(fx)
        });
        row_outcome(ctx, db, tasks, &row.key.run_id, outcome, report);
    }
    for run in db::live_runs(db)? {
        if run.paused().is_none()
            && engine::load_def(db, &run)?.is_some()
            && db::steps_of_run(db, &run.id)?.is_empty()
        {
            let outcome = crate::service::start_missing_entry(ctx, db, &run);
            row_outcome(ctx, db, tasks, &run.id, outcome, report);
        }
    }
    Ok(())
}

/// One pass of the 1 s loop.
pub fn tick(ctx: &Ctx, tasks: &dyn StepTasks) -> Result<TickReport, CoreError> {
    let mut db = db::open(ctx)?;
    if !db::live_runs(&db)?.is_empty() {
        crate::pacing::apply(&mut db, &crate::pacing::mode(ctx), ctx.now)?;
    }
    crate::turns::reap(ctx, &mut db, tasks)?;
    if let Err(error) = crate::planner::reconcile(ctx, tasks) {
        eprintln!("workflow: planner launch pending: {}", error.message);
    }
    let mut report = TickReport::default();
    if let Err(error) = crate::choose::reconcile_claims(&mut db, ctx.now) {
        eprintln!("workflow: choose claims not reconciled: {}", error.message);
    }
    // An orphan the store cannot read now must not hold back the settlements.
    let orphans = reconcile_orphans(ctx, &mut db, tasks, &mut report);
    if let Err(error) = &orphans {
        eprintln!("workflow: orphan rows not reconciled: {}", error.message);
    }
    process_changes(ctx, &mut db, tasks, &mut report)?;
    resume_unpaused(ctx, &mut db, tasks, &mut report)?;
    crate::needs_orchestrator::scan(&mut db)?;
    let mut started = false;
    for run in db::live_runs(&db)? {
        started |= crate::turns::start(ctx, &mut db, &run.id)?.is_some();
    }
    if started {
        crate::planner::reconcile(ctx, tasks)?;
    }
    crate::generate::reconcile(ctx, &mut db, tasks)?;
    let reviews = crate::review::settle_reviewed(ctx, &mut db)?;
    apply(ctx, &mut db, tasks, reviews);
    Ok(report)
}

// ---- start-up reconcile ------------------------------------------------------------------

/// What makes a live run's rows a legacy shape (decision B10), or `None`.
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

/// Step tasks still live in runs that ended within the last day (a crash between a stop's
/// commit and the task stop), and their roots.
type Leftovers = (Vec<String>, Vec<(String, String)>);

fn ended_run_leftovers(db: &Connection, now: f64) -> Result<Leftovers, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT s.task_id FROM workflow_steps s JOIN workflow_runs r ON r.id = s.run_id JOIN tasks t ON t.id = s.task_id
             WHERE r.status IN ('done', 'failed', 'stopped') AND r.updated_at > ? AND s.status = 'stopped'
               AND t.state IN ('queued', 'running', 'needs_input')",
        )
        .map_err(internal)?;
    let tasks: Vec<String> = stmt
        .query_map([now - 86_400.0], |r| r.get(0))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)?;
    let mut stmt = db
        .prepare(
            "SELECT r.root_task_id, r.status FROM workflow_runs r JOIN tasks t ON t.id = r.root_task_id
             WHERE r.status IN ('done', 'failed', 'stopped') AND t.state IN ('queued', 'running')",
        )
        .map_err(internal)?;
    let roots: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)?;
    Ok((tasks, roots))
}

/// The one start-up reconcile (spec W-3, B10).
pub fn startup(ctx: &Ctx, tasks: &dyn StepTasks) -> Result<TickReport, CoreError> {
    let mut db = db::open(ctx)?;
    if !db::live_runs(&db)?.is_empty() {
        crate::pacing::apply(&mut db, &crate::pacing::mode(ctx), ctx.now)?;
    }
    crate::turns::recover(&mut db, ctx.now)?;
    crate::grant::revoke_orphans(&db)?;
    let mut report = TickReport::default();
    crate::choose::reconcile_claims(&mut db, ctx.now)?;
    let (stale, roots) = ended_run_leftovers(&db, ctx.now)?;
    apply(
        ctx,
        &mut db,
        tasks,
        Effects {
            stop: stale,
            roots,
            ..Effects::default()
        },
    );
    if let Err(e) = crate::root::sweep_orphan_roots(ctx, &db) {
        eprintln!("workflow: orphan roots not swept: {}", e.message);
    }
    for run in db::live_runs(&db)? {
        let shape = match legacy_shape(&db, &run) {
            Ok(shape) => shape,
            Err(error) => {
                report.deferred += 1;
                eprintln!("workflow: run {} shape not read: {}", run.id, error.message);
                continue;
            }
        };
        if let Some(shape) = shape {
            fail(
                ctx,
                &mut db,
                tasks,
                &run.id,
                &format!("created by an older release ({shape}); start it again"),
                &mut report,
            );
        }
    }
    // Claimed failures whose wake-up never landed, done rows never advanced.
    let lost: Vec<crate::model::StepRow> = {
        let mut stmt = db
            .prepare(
                "SELECT s.* FROM workflow_steps s JOIN workflow_runs r ON r.id = s.run_id
                 WHERE s.status = 'failed' AND s.advanced_at IS NULL AND s.branch = ''
                   AND r.status IN ('running', 'waiting')",
            )
            .map_err(internal)?;
        stmt.query_map([], crate::model::StepRow::from_row)
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?
    };
    for row in lost {
        if let Some(busy) = busy_seam(&row.key.run_id) {
            row_outcome(ctx, &mut db, tasks, &row.key.run_id, Err(busy), &mut report);
            continue;
        }
        let outcome = db::immediate(&mut db, |tx| {
            let mut fx = Effects::default();
            let cause = if row.error.as_deref() == Some("no step result") {
                "step_invalid"
            } else {
                "step_failed"
            };
            let root = db::root_run_id(tx, &row.key.run_id)?;
            db::enqueue_wakeup(
                tx,
                &root,
                cause,
                &crate::model::step_wake_ref(&row.key),
                ctx.now,
            )?;
            db::mark_advanced(tx, &row.key, ctx.now)?;
            if db::get_run(tx, &row.key.run_id)?.is_some_and(|r| r.status == "running") {
                db::patch_run(
                    tx,
                    &row.key.run_id,
                    None,
                    &db::RunPatch {
                        status: Some("waiting".into()),
                        ..Default::default()
                    },
                    ctx.now,
                )?;
                fx.publish(&row.key.run_id);
            }
            Ok(fx)
        });
        row_outcome(ctx, &mut db, tasks, &row.key.run_id, outcome, &mut report);
    }
    for row in db::unadvanced_done_steps(&db)? {
        if let Some(busy) = busy_seam(&row.key.run_id) {
            row_outcome(ctx, &mut db, tasks, &row.key.run_id, Err(busy), &mut report);
            continue;
        }
        let outcome = db::immediate(&mut db, |tx| {
            let mut fx = Effects::default();
            let Some(fresh) = db::get_step(tx, &row.key)? else {
                return Ok(fx);
            };
            if fresh.status != "done" || fresh.advanced_at.is_some() {
                return Ok(fx);
            }
            let run = db::require_run(tx, &row.key.run_id)?;
            let Some(def) = engine::load_def(tx, &run)? else {
                return Err(engine::missing_definition(&run.id));
            };
            engine::advance_tx(tx, &def, &fresh, fresh.result.as_ref(), ctx.now, &mut fx)?;
            Ok(fx)
        });
        row_outcome(ctx, &mut db, tasks, &row.key.run_id, outcome, &mut report);
    }
    // Fan-out attempts whose join was lost, and choose steps whose child ended unseen.
    for run in db::live_runs(&db)? {
        let outcome = db::immediate(&mut db, |tx| {
            let mut fx = Effects::default();
            let Some(def) = engine::load_def(tx, &run)? else {
                return Ok(fx);
            };
            let rows = db::steps_of_run(tx, &run.id)?;
            for settled in crate::fanout::unjoined(&rows, &def) {
                if let Some(pacer_workflow::schema::StepDef::Fanout(step)) =
                    def.steps.get(&settled.key.step_id)
                {
                    crate::fanout::join_tx(tx, &def, &settled, step, ctx.now, &mut fx)?;
                }
            }
            Ok(fx)
        });
        row_outcome(ctx, &mut db, tasks, &run.id, outcome, &mut report);
    }
    for child in crate::choose::ended_children(&db)? {
        let parent = child.parent_run_id.clone().unwrap_or_default();
        let outcome = db::immediate(&mut db, |tx| {
            let mut fx = Effects::default();
            crate::choose::settle_parent_tx(tx, &child, ctx.now, &mut fx)?;
            Ok(fx)
        });
        row_outcome(ctx, &mut db, tasks, &parent, outcome, &mut report);
    }
    // Running rows whose task settled while no service watched.
    let settled: Vec<String> = {
        let mut stmt = db
            .prepare(
                "SELECT s.task_id FROM workflow_steps s JOIN workflow_runs r ON r.id = s.run_id JOIN tasks t ON t.id = s.task_id
                 WHERE s.status = 'running' AND r.status IN ('running', 'waiting')
                   AND t.state IN ('done', 'failed', 'stopped', 'limit')",
            )
            .map_err(internal)?;
        stmt.query_map([], |r| r.get(0))
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?
    };
    for task_id in settled {
        if let Err(error) = settle_one(ctx, &mut db, tasks, &task_id, &mut report) {
            report.deferred += 1;
            eprintln!(
                "workflow: task {task_id} left for the next pass: {}",
                error.message
            );
        }
    }
    for run in db::live_runs(&db)? {
        let has_rows: Option<i64> = db
            .query_row(
                "SELECT 1 FROM workflow_steps WHERE run_id = ? LIMIT 1",
                params![run.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?;
        if has_rows.is_none() {
            let outcome = crate::service::start_missing_entry(ctx, &mut db, &run);
            row_outcome(ctx, &mut db, tasks, &run.id, outcome, &mut report);
        }
    }
    // The pass after the reconcile: its failure is the loop's to retry, never the start-up's.
    let rest = match tick(ctx, tasks) {
        Ok(rest) => rest,
        Err(error) => {
            eprintln!(
                "workflow: first pass after start-up failed: {}",
                error.message
            );
            TickReport::default()
        }
    };
    report.settled += rest.settled;
    report.delegated += rest.delegated;
    report.rescanned |= rest.rescanned;
    report.failed_runs += rest.failed_runs;
    // A row left for later is not covered by `tick` (its change is already behind the cursor,
    // or it is not an orphan): the loop runs the whole reconcile again next second. Every pass
    // re-reads its row's state, so a rerun redoes nothing.
    if report.deferred > 0 {
        return Err(CoreError::new(
            pacer_foundation::api::Code::Unavailable,
            format!(
                "workflow start-up left {} row(s) for its next run",
                report.deferred
            ),
        ));
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
