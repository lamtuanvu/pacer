//! `reviewHolds` from `src/workflow/review.ts`: whether a workflow review waits on a task. Dismiss,
//! archive, host clean and worktree cleanup keep a held task. Reads only. Any state this cannot read
//! or decode is an error, which every caller treats as held (keep, never delete).
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::Path;

const UNREADABLE: &str = "cannot establish workflow review holds";

fn unreadable<E>(_: E) -> String {
    UNREADABLE.to_owned()
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Whether the agent step (or fan-out `each`) uses the run branch (`isCodeStep`).
fn code_step(step: &Value) -> bool {
    if matches!(step["role"].as_str(), Some("orchestrator" | "reviewer")) || step["code"] == false {
        return false;
    }
    step["code"] == true
        || matches!(
            step["kind"].as_str(),
            Some(
                "boilerplate"
                    | "tests"
                    | "rename"
                    | "migration"
                    | "feature"
                    | "debug"
                    | "refactor"
                    | "performance"
                    | "docs"
                    | "unfamiliar-code"
            )
        )
}

/// A step row is a code row (`isCodeRow`) in `def`.
fn code_row(def: &Value, step: &str, branch: bool) -> bool {
    let step = &def["steps"][step];
    match step["type"].as_str() {
        Some("agent") => code_step(step),
        Some("fanout") => branch && code_step(&step["each"]),
        _ => false,
    }
}

/// Whether a workflow review is waiting on `task`: a step's changes without a verdict, or an open
/// conflict and its record, in a run that is still going.
pub fn review_holds(home: &Path, task: &Value) -> Result<bool, String> {
    if truthy(task.get("review")) || truthy(task.get("retriedBy")) {
        return Ok(false);
    }
    let id = task.get("id").and_then(Value::as_str).unwrap_or("");
    let path = home.join("state/tasks.db");
    if std::fs::symlink_metadata(&path).is_err() {
        return Ok(false);
    }
    // A plain read-only open, never the `immutable` snapshot of `open_read_only`: a snapshot taken
    // beside a live writer can miss committed workflow rows, and a miss here deletes.
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(unreadable)?;
    db.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(unreadable)?;
    let tables = |name: &str| {
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |r| r.get::<_, bool>(0),
        )
        .map_err(unreadable)
    };
    if !tables("workflow_steps")? || !tables("workflow_runs")? {
        return Ok(false);
    }
    let db = &db;
    let settled_badly = matches!(task["state"].as_str(), Some("failed" | "stopped" | "limit"));
    if !settled_badly {
        let mut stmt = db
            .prepare(
                "SELECT s.step_id, s.branch, s.status, s.result IS NOT NULL,
                        COALESCE((SELECT def FROM workflow_defs d WHERE d.id = r.workflow AND d.version = r.version),
                                 (SELECT def FROM workflow_defs d WHERE d.id = r.workflow ORDER BY version DESC LIMIT 1))
                 FROM workflow_steps s JOIN workflow_runs r ON r.id = s.run_id
                 WHERE s.task_id = ?1 AND r.status IN ('running', 'waiting')",
            )
            .map_err(unreadable)?;
        let rows = stmt
            .query_map([id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, bool>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })
            .map_err(unreadable)?;
        for row in rows {
            let (step, branch, status, has_result, def) = row.map_err(unreadable)?;
            if status != "waiting" || !has_result {
                continue;
            }
            let Some(def) = def else { continue };
            let def: Value = serde_json::from_str(&def).map_err(|_| UNREADABLE.to_owned())?;
            if code_row(&def, &step, branch.is_some_and(|b| !b.is_empty())) {
                return Ok(true);
            }
        }
    }
    // A database the TypeScript store has not migrated yet has no `conflict` column: no run has a
    // conflict, as after its `ALTER TABLE`. The step rule above has already applied.
    let has_conflict = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('workflow_runs') WHERE name = 'conflict')",
            [],
            |r| r.get::<_, bool>(0),
        )
        .map_err(unreadable)?;
    if !has_conflict {
        return Ok(false);
    }
    let mut stmt = db
        .prepare("SELECT conflict FROM workflow_runs WHERE status IN ('running', 'waiting')")
        .map_err(unreadable)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, Option<String>>(0))
        .map_err(unreadable)?;
    for row in rows {
        let Some(text) = row.map_err(unreadable)? else {
            continue;
        };
        let entries: Value = serde_json::from_str(&text).map_err(|_| UNREADABLE.to_owned())?;
        if entries.is_null() {
            continue;
        }
        let entries = entries.as_array().ok_or_else(|| UNREADABLE.to_owned())?;
        if entries
            .iter()
            .any(|e| e["taskId"] == id || e["resolutionTaskId"] == id)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "review_holds_tests.rs"]
mod tests;
