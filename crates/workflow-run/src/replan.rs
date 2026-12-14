//! Failure handoff and completed-result seeding for generated children.
use crate::{
    db, engine, generate,
    model::{RunRow, StepKey, StepRow, step_wake_ref},
};
use pacer_foundation::api::CoreError;
use pacer_workflow::{
    defs::internal,
    schema::{ReplanPolicy, StepDef, WorkflowDef},
};
use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};
use std::collections::{HashSet, VecDeque};

/// Only the child stamped on a waiting generate step can open a re-plan event.
pub fn child_failure_tx(
    tx: &Transaction<'_>,
    child: &RunRow,
    failed: &StepRow,
    now: f64,
    fx: &mut engine::Effects,
) -> Result<bool, CoreError> {
    let (Some(parent_id), Some(step)) = (&child.parent_run_id, &child.parent_step) else {
        return Ok(false);
    };
    let parent = db::require_run(tx, parent_id)?;
    let Some(def) = engine::load_def(tx, &parent)? else {
        return Ok(false);
    };
    if !matches!(def.steps.get(step), Some(StepDef::Generate(_))) {
        return Ok(false);
    }
    let Some(policy) = def.policy.and_then(|p| p.replan) else {
        return Ok(false);
    };
    let Ok(row) = generate::waiting(tx, parent_id, step) else {
        return Ok(false);
    };
    let mut prior = generate::result(&row);
    if prior.get("replanFromChildId").and_then(Value::as_str) == Some(child.id.as_str())
        && prior.get("childRunId").and_then(Value::as_str) != Some(child.id.as_str())
    {
        return Ok(true);
    }
    if prior.get("childRunId").and_then(Value::as_str) != Some(child.id.as_str()) {
        return Ok(false);
    }
    let used = prior
        .get("replanAutosUsed")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max = match policy {
        ReplanPolicy::Auto { auto, .. } => auto,
        _ => 0,
    };
    let mode = if used < max { "auto" } else { "ask" };
    let mut finished = Vec::new();
    for r in db::steps_of_run(tx, &child.id)? {
        if r.status == "done" && r.key.branch.is_empty() && !finished.contains(&r.key.step_id) {
            finished.push(r.key.step_id);
        }
    }
    if let Some(version) = prior.get("graphVersion").and_then(Value::as_i64) {
        tx.execute("UPDATE workflow_graphs SET status = 'superseded' WHERE run_id = ? AND step_id = ? AND attempt = ? AND version = ?", params![parent_id,step,row.key.attempt,version]).map_err(internal)?;
    }
    for (key, value) in [
        ("replanAutosUsed", json!(used + u64::from(mode == "auto"))),
        ("replanMode", json!(mode)),
        ("replanFinished", json!(finished)),
        ("replanFailedStep", json!(failed.key.step_id)),
        ("replanFromChildId", json!(child.id)),
    ] {
        prior.insert(key.into(), value);
    }
    for key in ["childRunId", "choosing", "choosingAt", "pendingApproval"] {
        prior.remove(key);
    }
    generate::write_result(tx, &row.key, &prior)?;
    db::mark_advanced(tx, &failed.key, now)?;
    let mut failed_result = generate::result(failed);
    failed_result.insert("replanHanded".into(), json!(true));
    generate::write_result(tx, &failed.key, &failed_result)?;
    let root = db::root_run_id(tx, parent_id)?;
    for cause in ["step_failed", "step_invalid"] {
        db::complete_wakeup(tx, &root, cause, &step_wake_ref(&failed.key), now)?;
    }
    db::enqueue_wakeup(tx, &root, "replan", &step_wake_ref(&row.key), now)?;
    tx.execute(
        "UPDATE workflow_runs SET rev = rev+1, updated_at = ? WHERE id = ?",
        params![now, parent_id],
    )
    .map_err(internal)?;
    engine::stop_run_tx(tx, &child.id, now, fx)?;
    fx.publish(parent_id);
    Ok(true)
}

/// Copy finished results as inert rows, then resume only their reachable unfinished frontier.
pub fn seed_tx(
    tx: &Transaction<'_>,
    child: &RunRow,
    def: &WorkflowDef,
    prior: &Map<String, Value>,
    now: f64,
    fx: &mut engine::Effects,
) -> Result<bool, CoreError> {
    let Some(from) = prior.get("replanFromChildId").and_then(Value::as_str) else {
        return Ok(false);
    };
    let finished: HashSet<String> = prior
        .get("replanFinished")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| {
            def.steps
                .get(*id)
                .is_some_and(|s| !matches!(s, StepDef::End {}))
        })
        .map(str::to_owned)
        .collect();
    if finished.is_empty() {
        return Ok(false);
    }
    let old = db::steps_of_run(tx, from)?;
    for id in &finished {
        let value = old
            .iter()
            .rfind(|r| r.key.step_id == *id && r.key.branch.is_empty() && r.status == "done")
            .and_then(|r| r.result.clone())
            .unwrap_or(json!({}));
        let key = StepKey {
            run_id: child.id.clone(),
            step_id: id.clone(),
            attempt: 1,
            branch: String::new(),
        };
        db::insert_step(tx, &key, "done", now, None)?;
        db::set_step_from(
            tx,
            &key,
            "done",
            &db::StepPatch {
                status: "done".into(),
                result: Some(value),
                ended_at: Some(now),
                advanced_at: Some(now),
                ..Default::default()
            },
            now,
        )?;
    }
    if !finished.contains(&def.entry) {
        engine::start_step_tx(tx, child, def, &def.entry, 1, None, now, fx)?;
        return Ok(true);
    }
    let mut queue = VecDeque::from([def.entry.clone()]);
    let mut reached = HashSet::from([def.entry.clone()]);
    let mut frontiers = vec![];
    while let Some(id) = queue.pop_front() {
        let row = db::get_step(
            tx,
            &StepKey {
                run_id: child.id.clone(),
                step_id: id.clone(),
                attempt: 1,
                branch: String::new(),
            },
        )?
        .ok_or_else(|| internal("seed row vanished"))?;
        let matched = engine::matched_edges(def, &child.brief, &id, row.result.as_ref());
        let mut frontier = false;
        for (_, edge) in matched {
            if finished.contains(&edge.to) {
                if reached.insert(edge.to.clone()) {
                    queue.push_back(edge.to.clone());
                }
            } else {
                frontier = true;
            }
        }
        if frontier {
            frontiers.push(row);
        }
    }
    if frontiers.is_empty() {
        engine::fail_run_tx(
            tx,
            &child.id,
            "replan seed has no unfinished frontier and no reachable end",
            None,
            now,
            fx,
        )?;
    } else {
        let mut started = HashSet::new();
        let mut end_reachable = false;
        let mut deferred = false;
        for row in frontiers {
            end_reachable |=
                engine::matched_edges(def, &child.brief, &row.key.step_id, row.result.as_ref())
                    .iter()
                    .any(|(_, edge)| matches!(def.steps.get(&edge.to), Some(StepDef::End {})));
            let mut current = def.clone();
            // Keep original edge indexes for durable trigger IDs and loop accounting.
            for edge in &mut current.edges {
                if matches!(def.steps.get(&edge.to), Some(StepDef::End {})) {
                    // End settlement belongs to the whole seeding pass, never
                    // an individual frontier: a later row may still start work.
                    edge.when = Some("false".into());
                } else if finished.contains(&edge.to) || started.contains(&edge.to) {
                    edge.when = Some("false".into());
                }
            }
            let matched: Vec<_> = engine::matched_edges(
                &current,
                &child.brief,
                &row.key.step_id,
                row.result.as_ref(),
            )
            .into_iter()
            .map(|(index, edge)| (index, edge.to.clone()))
            .collect();
            let mut targets = HashSet::new();
            for (index, target) in matched {
                // TS startedTargets keeps the first matching edge's trigger.
                if !targets.insert(target) {
                    current.edges[index].when = Some("false".into());
                }
            }
            if targets.is_empty() {
                continue;
            }
            match engine::advance_tx(tx, &current, &row, row.result.as_ref(), now, fx)? {
                engine::Advanced::Done => started.extend(targets),
                engine::Advanced::Deferred => {
                    // No successor was fired. Undo the inert seed stamp so
                    // recovery can retry when the successor is supported.
                    tx.execute("UPDATE workflow_steps SET advanced_at=NULL WHERE run_id=? AND step_id=? AND attempt=? AND branch=?", params![row.key.run_id,row.key.step_id,row.key.attempt,row.key.branch]).map_err(internal)?;
                    deferred = true;
                }
                engine::Advanced::Skipped | engine::Advanced::EndDeferred => {}
            }
        }
        if started.is_empty() && !deferred && end_reachable {
            engine::set_status(tx, &child.id, "done", None, None, now, fx)?;
        }
    }
    Ok(true)
}
