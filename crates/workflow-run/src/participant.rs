//! Run participants and reads using stored project identity only (ADR 0011 / 0029).
use crate::{db, grant};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

pub const UNRESOLVED_PROJECT_REASON: &str = "Cross-run read denied: project identity is unresolved";
pub fn is_read(op: &str) -> bool {
    ["run.get", "run.list", "workflow.list", "workflow.validate"].contains(&op)
}

#[derive(Debug, Clone)]
pub struct Participant {
    pub task_id: String,
    pub run_id: String,
}

pub fn for_task(db: &Connection, task: &str) -> Result<Option<Participant>, CoreError> {
    let run = db.query_row("SELECT r.id FROM workflow_runs r WHERE r.status NOT IN ('done', 'failed', 'stopped') AND (r.orchestrator_task_id = ?1 OR r.id IN (SELECT run_id FROM workflow_steps WHERE task_id = ?1) OR r.id IN (SELECT run_id FROM workflow_turns WHERE task_id = ?1 AND status IN ('starting', 'running'))) LIMIT 1", [task], |r| r.get::<_, String>(0)).optional().map_err(internal)?;
    Ok(run.map(|run_id| Participant {
        task_id: task.to_owned(),
        run_id,
    }))
}

/// A presented credential takes precedence over ambient task identity; invalid never falls through.
pub fn caller(ctx: &Ctx, db: &Connection) -> Result<Option<Participant>, CoreError> {
    let ambient = ctx.env.get("PACER_TASK_ID").filter(|v| !v.is_empty());
    let task = if let Some(token) = ctx.env.get("PACER_RUN_GRANT").filter(|v| !v.is_empty()) {
        match grant::verify(db, token, ctx.now)? {
            Some(g) => grant::task_id(db, &g)?,
            None => None,
        }
    } else if let Some(token) = ctx.env.get("PACER_WORK_GRANT").filter(|v| !v.is_empty()) {
        pacer_lifecycle::work_grants::authorize_work_grant(db, token, ctx.now)
            .ok()
            .and_then(|n| n["taskId"].as_str().map(str::to_owned))
    } else if let Some(token) = ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .filter(|v| !v.is_empty())
    {
        pacer_lifecycle::work_grants::authorize_enforcement_token(db, token, ctx.now)
            .ok()
            .map(|(id, _)| id)
    } else if ctx
        .env
        .get("PACER_ASSISTANT_GRANT")
        .is_some_and(|v| !v.is_empty())
    {
        None
    } else {
        ambient.cloned()
    };
    match task {
        Some(task) if ambient.is_none_or(|a| *a == task) => for_task(db, &task),
        _ => Ok(None),
    }
}

pub fn include_decisions(ctx: &Ctx, db: &Connection) -> Result<bool, CoreError> {
    Ok(![
        "PACER_RUN_GRANT",
        "PACER_WORK_GRANT",
        "PACER_ENFORCEMENT_TOKEN",
        "PACER_ASSISTANT_GRANT",
    ]
    .iter()
    .any(|k| ctx.env.get(*k).is_some_and(|v| !v.is_empty()))
        && !ctx
            .env
            .get("PACER_ROLE")
            .is_some_and(|r| r == "executor" || r == "orchestrator")
        && caller(ctx, db)?.is_none())
}

fn root_task(db: &Connection, task: &str) -> Result<String, CoreError> {
    let mut current = task.to_owned();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(current.clone()) && seen.len() <= 64 {
        let parent: Option<String> = db
            .query_row(
                "SELECT parent_id FROM work_nodes WHERE task_id = ?",
                [&current],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .flatten();
        match parent {
            Some(p) => current = p,
            None => break,
        }
    }
    Ok(current)
}

/// First matching tree, stored-project, global, default rule. Message-only constraints do not match.
fn peer_allowed(
    ctx: &Ctx,
    db: &Connection,
    reader: &str,
    scope: Option<&str>,
    project: &str,
) -> Result<bool, CoreError> {
    let mut rules = Vec::new();
    if let Some(task) = scope {
        let root = root_task(db, task)?;
        if let Some(task) = db::read_task(db, &root)? {
            rules.extend(
                task["messaging"]["rules"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
        }
    }
    let projects =
        pacer_config::project_messaging::read_projects(&ctx.pacer_home).map_err(internal)?;
    if let Some(p) = projects.get(project) {
        rules.extend(p["rules"].as_array().into_iter().flatten().cloned());
    }
    let cfg = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| s.get("messaging").cloned())
        .unwrap_or_else(pacer_config::strategy::default_messaging_config);
    rules.extend(cfg["rules"].as_array().into_iter().flatten().cloned());
    if cfg["defaults"].as_bool().unwrap_or(true) {
        rules.push(json!({"effect":"allow", "relation":["run_peer"]}));
    }
    let position = if root_task(db, reader)? == reader {
        "top"
    } else {
        "child"
    };
    let matches = |r: &&Value| {
        !["kinds", "repo", "executor", "grant"]
            .iter()
            .any(|k| r.get(*k).is_some())
            && ["from_kind", "to_kind"]
                .iter()
                .all(|k| r[*k].as_str().is_none_or(|s| s == "any" || s == "launched"))
            && r["from_position"]
                .as_str()
                .is_none_or(|s| s == "any" || s == position)
            && (r.get("relation").is_none()
                || r["relation"] == "any"
                || r["relation"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|s| s == "run_peer")))
    };
    Ok(rules
        .iter()
        .find(matches)
        .is_some_and(|r| r["effect"] == "allow"))
}

pub fn assert_participant_read(
    ctx: &Ctx,
    db: &Connection,
    reader: &Participant,
    target: &str,
) -> Result<(), CoreError> {
    let destination = db::require_run(db, target)?;
    if db::root_run_id(db, &reader.run_id)? == db::root_run_id(db, target)? {
        return Ok(());
    }
    let own = db::require_run(db, &reader.run_id)?;
    let key = |r: &crate::model::RunRow| {
        r.project_key
            .clone()
            .filter(|k| pacer_config::project_messaging::project_key(k))
    };
    let (Some(from), Some(to)) = (key(&own), key(&destination)) else {
        return Err(db::not_found_run(target).hint(UNRESOLVED_PROJECT_REASON));
    };
    let target_task = destination
        .root_task_id
        .or(destination.orchestrator_task_id)
        .or_else(|| {
            db::steps_of_run(db, target)
                .ok()?
                .into_iter()
                .find_map(|s| s.task_id)
        });
    if peer_allowed(ctx, db, &reader.task_id, Some(&reader.task_id), &from)?
        && peer_allowed(ctx, db, &reader.task_id, target_task.as_deref(), &to)?
    {
        return Ok(());
    }
    Err(db::not_found_run(target))
}

pub fn assert_read(ctx: &Ctx, db: &Connection, target: &str) -> Result<(), CoreError> {
    if let Some(token) = ctx.env.get("PACER_RUN_GRANT")
        && let Some(g) = grant::verify(db, token, ctx.now)?
        && grant::owns(db, &g, target)?
    {
        return Ok(());
    }
    let reader = caller(ctx, db)?.ok_or_else(|| db::not_found_run(target))?;
    assert_participant_read(ctx, db, &reader, target)
}
