//! Fan-out steps (`startFanout`, `joinFanout` and the branch rules of `src/workflow/engine.ts`,
//! `packages/view-model/src/{failed-branch,workflow/fanout,workflow/retries}.ts`). Every branch
//! row of an attempt is written in the transaction that starts the fan-out, before any branch
//! is delegated, so a branch that settles inside its own delegation never joins while a later
//! branch row does not exist yet. A resolved join is the attempt's branch-less row: both the
//! joined result and the marker that the fan-out advanced (`INSERT OR IGNORE`, so of two
//! concurrent joins exactly one advances the run).
use crate::db;
use crate::engine::{Effects, advance_tx, fail_run_tx};
use crate::model::{StepKey, StepRow, fanout_attempt, step_wake_ref};
use pacer_foundation::api::CoreError;
use pacer_workflow::defs::internal;
use pacer_workflow::schema::{AgentStep, FanoutEach, FanoutStep, Join, WorkflowDef};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// `isHeldBranch`: a fan-out branch the review gate failed. It holds its join until the
/// branch is retried or skipped, instead of failing the fan-out outright.
pub fn is_held(row: &StepRow) -> bool {
    !row.key.branch.is_empty()
        && row.status == "failed"
        && row
            .error
            .as_deref()
            .is_some_and(|e| e.starts_with("review"))
}

/// `settlesOnReject`: under `join: settled` the person's reject settles the branch as failed,
/// owing no retry or skip.
pub fn settles_on_reject(step: &FanoutStep, row: &StepRow) -> bool {
    matches!(&step.join, Join::Word(w) if w == "settled")
        && !row.key.branch.is_empty()
        && row.status == "failed"
        && row.error.as_deref() == Some("review rejected")
}

/// `fanoutJoined`: whether the fan-out attempt `row` belongs to already has its join row.
pub fn joined(rows: &[StepRow], row: &StepRow) -> bool {
    let attempt = fanout_attempt(row);
    rows.iter().any(|j| {
        j.key.branch.is_empty() && j.key.step_id == row.key.step_id && j.key.attempt == attempt
    })
}

/// The agent step one branch runs (`each`).
pub fn each_step(each: &FanoutEach) -> AgentStep {
    AgentStep {
        kind: Some(each.kind.clone()),
        role: None,
        interactive: None,
        difficulty: each.difficulty,
        code: each.code,
        review: each.review,
        needs: each.needs.clone(),
        prompt: each.prompt.clone(),
        result: each.result.clone(),
    }
}

/// `startFanout` inside the transaction: one `running` row per definition branch that has no
/// active row yet, all at once; the caller delegates them after commit. The first row carries
/// the edge trigger, the others the trigger suffixed with their branch (`fireEdge`).
#[allow(clippy::too_many_arguments)]
pub fn start_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    step_id: &str,
    step: &FanoutStep,
    attempt: i64,
    trigger: Option<&str>,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let rows = db::steps_of_run(tx, run_id)?;
    let mut first = true;
    for branch in &step.branches {
        let active = rows.iter().any(|s| {
            s.key.step_id == step_id
                && &s.key.branch == branch
                && (s.status == "running" || s.status == "waiting")
        });
        if active {
            continue;
        }
        let key = StepKey {
            run_id: run_id.to_owned(),
            step_id: step_id.to_owned(),
            attempt,
            branch: branch.clone(),
        };
        let row_trigger = trigger.map(|t| {
            if first {
                t.to_owned()
            } else {
                format!("{t}/{branch}")
            }
        });
        first = false;
        db::insert_step(tx, &key, "running", now, row_trigger.as_deref())?;
        fx.delegate.push(key);
    }
    db::touch_meaningful(tx, run_id, now)?;
    fx.publish(run_id);
    Ok(())
}

/// `insertBranchRetry`: a new attempt of one failed branch only; its trigger names the fan-out
/// attempt it belongs to.
pub fn insert_retry(
    tx: &Transaction<'_>,
    failed: &StepRow,
    attempt: i64,
    now: f64,
) -> Result<StepKey, CoreError> {
    let key = StepKey {
        attempt,
        ..failed.key.clone()
    };
    let trigger = format!(
        "retry:{}:{}/{}/{}#{attempt}",
        fanout_attempt(failed),
        key.run_id,
        key.step_id,
        key.branch
    );
    db::insert_step(tx, &key, "running", now, Some(&trigger))?;
    Ok(key)
}

/// Marks a branch handled: its failure wake-ups close and it owes no decision (`closeHeldBranch`).
fn close_branch(tx: &Transaction<'_>, row: &StepRow, now: f64) -> Result<(), CoreError> {
    db::mark_advanced(tx, &row.key, now)?;
    let root = db::root_run_id(tx, &row.key.run_id)?;
    let reference = step_wake_ref(&row.key);
    db::complete_wakeup(tx, &root, "step_failed", &reference, now)?;
    db::complete_wakeup(tx, &root, "step_invalid", &reference, now)
}

/// The joined verdict over done branches: any `revise` wins; `pass`/`ok` tokens collapse to
/// `pass` when one says pass, else `ok`; anything else leaves no verdict.
fn verdict(done: &[&StepRow]) -> Option<&'static str> {
    let tokens: Vec<Option<&str>> = done
        .iter()
        .map(|r| r.result.as_ref().and_then(|v| v.get("verdict")?.as_str()))
        .collect();
    if tokens.contains(&Some("revise")) {
        return Some("revise");
    }
    let named: Vec<&str> = tokens.into_iter().flatten().collect();
    if named.is_empty() || !named.iter().all(|v| *v == "pass" || *v == "ok") {
        return None;
    }
    Some(if named.contains(&"pass") {
        "pass"
    } else {
        "ok"
    })
}

/// `joinFanout` inside the transaction: evaluates the join over the definition's branches (a
/// branch with no row yet counts as still starting) and, once resolved, writes the join row and
/// fails or advances the run. A join `any` that resolved stops the other running branches.
pub fn join_tx(
    tx: &Transaction<'_>,
    def: &WorkflowDef,
    settled: &StepRow,
    step: &FanoutStep,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let run_id = settled.key.run_id.as_str();
    let attempt = fanout_attempt(settled);
    let mut rows: Vec<StepRow> = db::steps_of_run(tx, run_id)?
        .into_iter()
        .filter(|s| s.key.step_id == settled.key.step_id && fanout_attempt(s) == attempt)
        .collect();
    if rows
        .iter()
        .any(|s| s.key.branch.is_empty() && (s.status == "done" || s.status == "failed"))
    {
        return Ok(());
    }
    // The latest row of each branch speaks for it (a retry replaces the failed one).
    rows.sort_by_key(|s| s.key.attempt);
    let mut by_branch: HashMap<&str, &StepRow> = HashMap::new();
    for row in rows.iter().filter(|s| !s.key.branch.is_empty()) {
        by_branch.insert(row.key.branch.as_str(), row);
    }
    let (mut done, mut failed, mut running, mut starting) = (vec![], vec![], vec![], 0usize);
    for branch in &step.branches {
        match by_branch.get(branch.as_str()) {
            None => starting += 1,
            Some(row) if row.status == "done" => done.push(*row),
            Some(row) if is_held(row) => {
                if settles_on_reject(step, row) {
                    failed.push(*row);
                } else {
                    running.push(*row);
                }
            }
            Some(row) if row.status == "failed" => failed.push(*row),
            Some(row) if row.status == "running" || row.status == "waiting" => running.push(*row),
            // Stopped rows are already out of the attempt.
            Some(_) => {}
        }
    }
    let open = running.len() + starting;
    let outcome = match &step.join {
        Join::Word(w) if w == "all" => {
            if !failed.is_empty() {
                Some("failed")
            } else {
                (open == 0).then_some("done")
            }
        }
        Join::Word(w) if w == "settled" => {
            // Waits until no branch is running or starting; fails only when every branch failed.
            (open == 0).then_some(if done.is_empty() { "failed" } else { "done" })
        }
        Join::Word(w) if w == "any" => {
            if !done.is_empty() {
                Some("done")
            } else {
                (open == 0).then_some("failed")
            }
        }
        Join::Quorum { quorum } => {
            let quorum = *quorum as usize;
            if done.len() >= quorum {
                Some("done")
            } else {
                (done.len() + open < quorum).then_some("failed")
            }
        }
        Join::Word(other) => {
            return Err(internal(format!("unknown join '{other}'")));
        }
    };
    let Some(outcome) = outcome else {
        return Ok(());
    };
    if matches!(&step.join, Join::Word(w) if w == "any") && outcome == "done" {
        for b in &running {
            if is_held(b) {
                continue;
            }
            if let Some(task) = &b.task_id {
                fx.stop.push(task.clone());
            }
        }
    }
    let mut branches = Map::new();
    for b in &step.branches {
        let result = by_branch
            .get(b.as_str())
            .and_then(|r| r.result.clone())
            .unwrap_or(Value::Null);
        branches.insert(b.clone(), result);
    }
    let mut result = json!({"branches": branches, "done": done.len(), "failed": failed.len()});
    if matches!(&step.join, Join::Word(w) if w == "settled") {
        let mut names: Vec<&str> = failed.iter().map(|r| r.key.branch.as_str()).collect();
        names.sort_unstable();
        result["failedBranches"] = json!(names);
    }
    if let Some(v) = verdict(&done) {
        result["verdict"] = json!(v);
    }
    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO workflow_steps(run_id, step_id, attempt, branch, task_id, status, result, error, started_at, ended_at) VALUES (?, ?, ?, '', NULL, ?, ?, NULL, ?, ?)",
            params![run_id, settled.key.step_id, attempt, outcome, result.to_string(), now, now],
        )
        .map_err(internal)?;
    if inserted == 0 {
        return Ok(());
    }
    for row in running.iter().filter(|r| is_held(r)).chain(failed.iter()) {
        close_branch(tx, row, now)?;
    }
    fx.publish(run_id);
    if outcome == "failed" {
        let error = failed
            .first()
            .and_then(|r| r.error.clone())
            .unwrap_or_else(|| "failed".into());
        let reason = format!("step {} {error}", settled.key.step_id);
        return fail_run_tx(tx, run_id, &reason, None, now, fx);
    }
    let key = StepKey {
        branch: String::new(),
        attempt,
        ..settled.key.clone()
    };
    let join = db::get_step(tx, &key)?.ok_or_else(|| internal("join row vanished"))?;
    advance_tx(tx, def, &join, Some(&result), now, fx)?;
    Ok(())
}

/// What the person or planner may do with a failed row (`failedBranchActions`): `(retry, skip)`.
/// A superseded row, or a fan-out branch that was dismissed, closed by its join or whose
/// attempt already joined, allows neither.
pub fn actions(rows: &[StepRow], row: &StepRow) -> (bool, bool) {
    if row.status != "failed" {
        return (false, false);
    }
    let superseded = rows.iter().any(|s| {
        s.key.step_id == row.key.step_id
            && s.key.branch == row.key.branch
            && s.key.attempt > row.key.attempt
    });
    if superseded {
        return (false, false);
    }
    if !row.key.branch.is_empty() && (row.advanced_at.is_some() || joined(rows, row)) {
        return (false, false);
    }
    (!retries_spent(rows, row), true)
}

/// `MAX_STEP_RETRIES`.
pub const MAX_STEP_RETRIES: usize = 3;

/// `stepRetriesSpent`: failed rows of the step and branch that were really retried (a later
/// attempt exists); a fan-out branch counts only within its fan-out visit.
pub fn retries_spent(rows: &[StepRow], failed: &StepRow) -> bool {
    let visit = (!failed.key.branch.is_empty()).then(|| fanout_attempt(failed));
    let same = |s: &StepRow| {
        s.key.step_id == failed.key.step_id
            && s.key.branch == failed.key.branch
            && visit.is_none_or(|v| fanout_attempt(s) == v)
    };
    rows.iter()
        .filter(|s| same(s) && s.status == "failed" && s.advanced_at.is_some())
        .filter(|s| {
            rows.iter()
                .any(|later| same(later) && later.key.attempt > s.key.attempt)
        })
        .count()
        >= MAX_STEP_RETRIES
}

/// Fan-out attempts whose branches all settled without a join row (a join the TypeScript
/// service lost): one settled branch row per attempt, to join again.
pub fn unjoined(rows: &[StepRow], def: &WorkflowDef) -> Vec<StepRow> {
    let mut attempts: HashMap<(String, i64), (bool, Vec<&StepRow>)> = HashMap::new();
    for row in rows {
        if !matches!(
            def.steps.get(&row.key.step_id),
            Some(pacer_workflow::schema::StepDef::Fanout(_))
        ) {
            continue;
        }
        let entry = attempts
            .entry((row.key.step_id.clone(), fanout_attempt(row)))
            .or_default();
        if row.key.branch.is_empty() {
            entry.0 = true;
        } else {
            entry.1.push(row);
        }
    }
    let mut out: Vec<StepRow> = attempts
        .into_values()
        .filter(|(joined, branches)| !joined && !branches.is_empty())
        .filter(|(_, branches)| {
            branches
                .iter()
                .all(|b| b.status != "running" && b.status != "waiting")
        })
        .map(|(_, branches)| branches[0].clone())
        .collect();
    out.sort_by(|a, b| a.started_at.total_cmp(&b.started_at));
    out
}
