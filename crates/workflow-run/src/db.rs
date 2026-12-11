//! Store access for runs and steps: the workflow tables in `state/tasks.db`. Every engine
//! transition is one `BEGIN IMMEDIATE` transaction on one connection, so a crash leaves either
//! the state before or the state after it, never a half.
use crate::model::{RunRow, StepKey, StepRow, new_id};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::{self, internal};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Opens the task store's database with the workflow tables in the pinned shape.
pub fn open(ctx: &Ctx) -> Result<Connection, CoreError> {
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let grants: bool = store.connection().map_err(internal)?.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'work_grants')", [], |r| r.get(0)
    ).map_err(internal)?;
    if !grants {
        pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).map_err(internal)?;
    }
    let db = Connection::open(ctx.pacer_home.join("state/tasks.db")).map_err(internal)?;
    db.busy_timeout(Duration::from_millis(5000))
        .map_err(internal)?;
    defs::ensure_schema(&db)?;
    Ok(db)
}

/// Runs `body` in one immediate transaction; an `Err` rolls everything back.
pub fn immediate<T>(
    db: &mut Connection,
    body: impl FnOnce(&Transaction<'_>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(internal)?;
    let out = body(&tx)?;
    tx.commit().map_err(internal)?;
    Ok(out)
}

pub fn not_found_run(id: &str) -> CoreError {
    CoreError::new(Code::NotFound, format!("unknown run {id}"))
}

pub fn get_run(db: &Connection, id: &str) -> Result<Option<RunRow>, CoreError> {
    db.query_row(
        "SELECT * FROM workflow_runs WHERE id = ?",
        [id],
        RunRow::from_row,
    )
    .optional()
    .map_err(internal)
}

pub fn require_run(db: &Connection, id: &str) -> Result<RunRow, CoreError> {
    get_run(db, id)?.ok_or_else(|| not_found_run(id))
}

pub fn list_runs(db: &Connection, status: Option<&str>) -> Result<Vec<RunRow>, CoreError> {
    let (sql, args): (&str, Vec<&str>) = match status {
        Some(s) => (
            "SELECT * FROM workflow_runs WHERE status = ? ORDER BY created_at, id",
            vec![s],
        ),
        None => (
            "SELECT * FROM workflow_runs ORDER BY created_at, id",
            vec![],
        ),
    };
    let mut stmt = db.prepare(sql).map_err(internal)?;
    stmt.query_map(rusqlite::params_from_iter(args), RunRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

pub fn live_runs(db: &Connection) -> Result<Vec<RunRow>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT * FROM workflow_runs WHERE status IN ('running', 'waiting') ORDER BY created_at, id",
        )
        .map_err(internal)?;
    stmt.query_map([], RunRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

pub fn steps_of_run(db: &Connection, run_id: &str) -> Result<Vec<StepRow>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT * FROM workflow_steps WHERE run_id = ? ORDER BY started_at, step_id, attempt, branch",
        )
        .map_err(internal)?;
    stmt.query_map([run_id], StepRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

pub fn step_by_task(db: &Connection, task_id: &str) -> Result<Option<StepRow>, CoreError> {
    db.query_row(
        "SELECT * FROM workflow_steps WHERE task_id = ?",
        [task_id],
        StepRow::from_row,
    )
    .optional()
    .map_err(internal)
}

pub fn get_step(db: &Connection, key: &StepKey) -> Result<Option<StepRow>, CoreError> {
    db.query_row(
        "SELECT * FROM workflow_steps WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?",
        params![key.run_id, key.step_id, key.attempt, key.branch],
        StepRow::from_row,
    )
    .optional()
    .map_err(internal)
}

/// Agent rows written before their delegation: `running` and no task yet.
pub fn orphan_steps(db: &Connection) -> Result<Vec<StepRow>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT * FROM workflow_steps WHERE status = 'running' AND task_id IS NULL ORDER BY started_at",
        )
        .map_err(internal)?;
    stmt.query_map([], StepRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

/// Done rows whose outgoing edges were never processed, in live runs (rows the TypeScript
/// service left; Rust advances in the settlement's own transaction).
pub fn unadvanced_done_steps(db: &Connection) -> Result<Vec<StepRow>, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT s.* FROM workflow_steps s JOIN workflow_runs r ON r.id = s.run_id
             WHERE s.status = 'done' AND s.advanced_at IS NULL AND s.branch = ''
               AND r.status IN ('running', 'waiting') ORDER BY s.started_at",
        )
        .map_err(internal)?;
    stmt.query_map([], StepRow::from_row)
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

/// The task record, read on the same connection (the tasks table shares the file).
pub fn read_task(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
    let text: Option<String> = db
        .query_row("SELECT record FROM tasks WHERE id = ?", [id], |r| r.get(0))
        .optional()
        .map_err(internal)?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

/// `taskByRequestId`: the newest unarchived task with this delegation request id.
pub fn task_by_request_id(db: &Connection, request_id: &str) -> Result<Option<Value>, CoreError> {
    let text: Option<String> = db
        .query_row(
            "SELECT record FROM tasks WHERE archived = 0 AND json_valid(record) AND json_extract(record, '$.requestId') = ? ORDER BY created_at DESC LIMIT 1",
            [request_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

/// `nextAttempt`: one-based and deterministic from the stored rows.
pub fn next_attempt(db: &Connection, run_id: &str, step_id: &str) -> Result<i64, CoreError> {
    let max: Option<i64> = db
        .query_row(
            "SELECT MAX(attempt) FROM workflow_steps WHERE run_id = ? AND step_id = ?",
            params![run_id, step_id],
            |r| r.get(0),
        )
        .map_err(internal)?;
    Ok(max.unwrap_or(0) + 1)
}

pub fn insert_step(
    db: &Connection,
    key: &StepKey,
    status: &str,
    now: f64,
    trigger: Option<&str>,
) -> Result<(), CoreError> {
    db.execute(
        r#"INSERT INTO workflow_steps(run_id, step_id, attempt, branch, task_id, status, result, error, started_at, ended_at, "trigger") VALUES (?, ?, ?, ?, NULL, ?, NULL, NULL, ?, NULL, ?)"#,
        params![key.run_id, key.step_id, key.attempt, key.branch, status, now, trigger],
    )
    .map(|_| ())
    .map_err(internal)
}

/// Stamp `meaningful_at` without bumping `rev` (`touchMeaningful`).
pub fn touch_meaningful(db: &Connection, run_id: &str, now: f64) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_runs SET meaningful_at = ? WHERE id = ? AND status IN ('running', 'waiting')",
        params![now, run_id],
    )
    .map(|_| ())
    .map_err(internal)
}

/// A compare-and-set write on one step row: lands only while its status is `from`.
pub fn set_step_from(
    db: &Connection,
    key: &StepKey,
    from: &str,
    patch: &StepPatch,
    now: f64,
) -> Result<bool, CoreError> {
    let mut sets = vec!["status = ?1".to_owned()];
    let mut args: Vec<rusqlite::types::Value> = vec![patch.status.clone().into()];
    let mut push = |col: &str, v: rusqlite::types::Value| {
        args.push(v);
        sets.push(format!("{col} = ?{}", args.len()));
    };
    if let Some(r) = &patch.result {
        push("result", r.to_string().into());
    }
    if let Some(e) = &patch.error {
        push("error", e.clone().into());
    }
    if let Some(n) = patch.ended_at {
        push("ended_at", n.into());
    }
    if let Some(n) = patch.advanced_at {
        push("advanced_at", n.into());
    }
    let base = args.len();
    args.extend([
        key.run_id.clone().into(),
        key.step_id.clone().into(),
        key.attempt.into(),
        key.branch.clone().into(),
        from.to_owned().into(),
    ]);
    let sql = format!(
        "UPDATE workflow_steps SET {} WHERE run_id = ?{} AND step_id = ?{} AND attempt = ?{} AND branch = ?{} AND status = ?{}",
        sets.join(", "),
        base + 1,
        base + 2,
        base + 3,
        base + 4,
        base + 5
    );
    let changed = db
        .execute(&sql, rusqlite::params_from_iter(args))
        .map_err(internal)?;
    if changed == 1 && patch.status != from {
        touch_meaningful(db, &key.run_id, now)?;
    }
    Ok(changed == 1)
}

#[derive(Default)]
pub struct StepPatch {
    pub status: String,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub ended_at: Option<f64>,
    pub advanced_at: Option<f64>,
}

pub fn mark_advanced(db: &Connection, key: &StepKey, now: f64) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_steps SET advanced_at = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND advanced_at IS NULL",
        params![now, key.run_id, key.step_id, key.attempt, key.branch],
    )
    .map(|_| ())
    .map_err(internal)
}

pub fn set_step_result(db: &Connection, key: &StepKey, result: &Value) -> Result<bool, CoreError> {
    db.execute(
        "UPDATE workflow_steps SET result = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND status = 'running' AND result IS NULL",
        params![result.to_string(), key.run_id, key.step_id, key.attempt, key.branch],
    )
    .map(|n| n == 1)
    .map_err(internal)
}

/// Attaches the delegated task to a row written before its delegation; only an unattached row.
pub fn attach_task(db: &Connection, key: &StepKey, task_id: &str) -> Result<bool, CoreError> {
    db.execute(
        "UPDATE workflow_steps SET task_id = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ? AND task_id IS NULL",
        params![task_id, key.run_id, key.step_id, key.attempt, key.branch],
    )
    .map(|n| n == 1)
    .map_err(internal)
}

/// What a run patch changes; `None` keeps the stored value.
#[derive(Default)]
pub struct RunPatch {
    pub status: Option<String>,
    /// `Some(None)` clears the reason.
    pub reason: Option<Option<String>>,
    pub loops: Option<Map<String, Value>>,
}

/// `updateRun` inside the caller's transaction: rev + 1, `updated_at`, and `meaningful_at`
/// for a status or loop change. `expect_rev` of `None` patches the current row.
pub fn patch_run(
    db: &Connection,
    id: &str,
    expect_rev: Option<i64>,
    patch: &RunPatch,
    now: f64,
) -> Result<RunRow, CoreError> {
    let current = require_run(db, id)?;
    if let Some(rev) = expect_rev
        && rev != current.rev
    {
        return Err(conflict_rev(id, rev));
    }
    let status = patch.status.clone().unwrap_or(current.status.clone());
    let reason = match &patch.reason {
        Some(r) => r.clone(),
        None => current.reason.clone(),
    };
    let loops = patch.loops.clone().unwrap_or(current.loops.clone());
    let meaningful = if patch.status.is_some() || patch.loops.is_some() {
        Some(now)
    } else {
        current.meaningful_at.or(Some(current.updated_at))
    };
    let changed = db
        .execute(
            "UPDATE workflow_runs SET status = ?, reason = ?, loops = ?, rev = rev + 1, updated_at = ?, meaningful_at = ? WHERE id = ? AND rev = ?",
            params![
                status,
                reason,
                Value::Object(loops).to_string(),
                now,
                meaningful,
                id,
                current.rev
            ],
        )
        .map_err(internal)?;
    if changed != 1 {
        return Err(conflict_rev(id, current.rev));
    }
    if crate::model::RUN_TERMINAL.contains(&status.as_str()) {
        crate::grant::revoke_run(db, id)?;
    }
    require_run(db, id)
}

pub fn conflict_rev(id: &str, rev: i64) -> CoreError {
    CoreError::new(
        Code::Conflict,
        format!("conflict: run {id} changed since rev {rev}"),
    )
}

/// `addWakeup` under the root run: insert, or re-open a completed one with the same key.
pub fn enqueue_wakeup(
    db: &Connection,
    root_run_id: &str,
    cause: &str,
    reference: &str,
    now: f64,
) -> Result<(), CoreError> {
    let inserted = db
        .execute(
            "INSERT OR IGNORE INTO workflow_wakeups(run_id, cause, ref, created_at, turn_id, done_at, by_person) VALUES (?, ?, ?, ?, NULL, NULL, 0)",
            params![root_run_id, cause, reference, now],
        )
        .map_err(internal)?;
    if inserted == 0 {
        db.execute(
            "UPDATE workflow_wakeups SET done_at = NULL, turn_id = NULL, created_at = ? WHERE run_id = ? AND cause = ? AND ref = ? AND done_at IS NOT NULL",
            params![now, root_run_id, cause, reference],
        )
        .map_err(internal)?;
    }
    Ok(())
}

pub fn complete_wakeup(
    db: &Connection,
    root_run_id: &str,
    cause: &str,
    reference: &str,
    now: f64,
) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_wakeups SET done_at = ? WHERE run_id = ? AND cause = ? AND ref = ? AND done_at IS NULL",
        params![now, root_run_id, cause, reference],
    )
    .map(|_| ())
    .map_err(internal)
}

/// `rootRunId`: follow `parent_run_id` to the top.
pub fn root_run_id(db: &Connection, run_id: &str) -> Result<String, CoreError> {
    let mut id = run_id.to_owned();
    for _ in 0..64 {
        let parent: Option<String> = db
            .query_row(
                "SELECT parent_run_id FROM workflow_runs WHERE id = ?",
                [&id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .flatten()
            .filter(|p: &String| !p.is_empty());
        match parent {
            Some(p) => id = p,
            None => return Ok(id),
        }
    }
    Ok(id)
}

/// `insertQuestion` for a human step (`raiseHumanStepQuestion`).
#[allow(clippy::too_many_arguments)]
pub fn insert_human_question(
    db: &Connection,
    key: &StepKey,
    text: &str,
    answer_type: &str,
    options: Option<&[String]>,
    answerer: &str,
    now: f64,
) -> Result<String, CoreError> {
    let id = new_id("q_");
    let options = options
        .filter(|o| !o.is_empty())
        .map(|o| Value::Array(o.iter().map(|v| json!({"value": v})).collect()).to_string());
    db.execute(
        "INSERT INTO workflow_questions(id, run_id, step_id, attempt, branch, asker_task_id, asker_kind, text, answer_type, options, recommended, blocks, artifact, answerer, chain, suggested, answer, answered_by, status, rev, created_at, answered_at) VALUES (?, ?, ?, ?, ?, NULL, 'human_step', ?, ?, ?, NULL, 'step', NULL, ?, '[]', NULL, NULL, NULL, 'open', 1, ?, NULL)",
        params![
            id,
            key.run_id,
            key.step_id,
            key.attempt,
            Some(key.branch.as_str()).filter(|b| !b.is_empty()),
            text,
            answer_type,
            options,
            answerer,
            now
        ],
    )
    .map_err(internal)?;
    touch_meaningful(db, &key.run_id, now)?;
    Ok(id)
}

/// `resolveHumanStepQuestion`: answers the newest open human-step question of the instance.
/// Returns the person questions answered, for the attention wake-ups they clear.
pub fn answer_human_question(
    db: &Connection,
    key: &StepKey,
    answer: &str,
    note: Option<&str>,
    answered_by: &str,
    now: f64,
) -> Result<Option<String>, CoreError> {
    let id: Option<String> = db
        .query_row(
            "SELECT id FROM workflow_questions WHERE run_id = ? AND step_id = ? AND attempt = ? AND COALESCE(branch, '') = ? AND asker_kind = 'human_step' AND status = 'open' ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![key.run_id, key.step_id, key.attempt, key.branch],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(id) = id else { return Ok(None) };
    let stored = match note {
        Some(n) => json!({"answer": answer, "note": n}).to_string(),
        None => answer.to_owned(),
    };
    db.execute(
        "UPDATE workflow_questions SET answer = ?, answered_by = ?, status = 'answered', rev = rev + 1, answered_at = ? WHERE id = ? AND status = 'open'",
        params![stored, answered_by, now, id],
    )
    .map_err(internal)?;
    let root = root_run_id(db, &key.run_id)?;
    complete_wakeup(db, &root, "question", &id, now)?;
    complete_wakeup(
        db,
        &root,
        "question",
        &crate::model::step_wake_ref(key),
        now,
    )?;
    touch_meaningful(db, &key.run_id, now)?;
    Ok(Some(id))
}

/// `withdrawOpenQuestionsForRun` / `...ForStep`: open questions become `withdrawn`.
pub fn withdraw_questions(
    db: &Connection,
    run_id: &str,
    key: Option<&StepKey>,
) -> Result<Vec<String>, CoreError> {
    let ids: Vec<String> = match key {
        None => {
            let mut stmt = db
                .prepare("SELECT id FROM workflow_questions WHERE run_id = ? AND status = 'open'")
                .map_err(internal)?;
            stmt.query_map([run_id], |r| r.get(0))
                .map_err(internal)?
                .collect::<Result<_, _>>()
                .map_err(internal)?
        }
        Some(k) => {
            let mut stmt = db
                .prepare("SELECT id FROM workflow_questions WHERE run_id = ? AND step_id = ? AND attempt = ? AND COALESCE(branch, '') = ? AND status = 'open'")
                .map_err(internal)?;
            stmt.query_map(params![k.run_id, k.step_id, k.attempt, k.branch], |r| {
                r.get(0)
            })
            .map_err(internal)?
            .collect::<Result<_, _>>()
            .map_err(internal)?
        }
    };
    for id in &ids {
        db.execute(
            "UPDATE workflow_questions SET status = 'withdrawn', rev = rev + 1 WHERE id = ? AND status = 'open'",
            [id],
        )
        .map_err(internal)?;
    }
    Ok(ids)
}

pub fn record_decision(
    db: &Connection,
    key: &StepKey,
    actor: &str,
    kind: &str,
    choice: &str,
    reason: &str,
    now: f64,
) -> Result<(), CoreError> {
    db.execute(
        "INSERT INTO workflow_decisions(id, run_id, step_id, attempt, actor, kind, choice, reason, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![new_id("dec_"), key.run_id, key.step_id, key.attempt, actor, kind, choice, reason, now],
    )
    .map(|_| ())
    .map_err(internal)
}

pub fn get_cursor(db: &Connection) -> Result<i64, CoreError> {
    db.query_row("SELECT seq FROM workflow_cursor WHERE id = 1", [], |r| {
        r.get::<_, Option<i64>>(0)
    })
    .optional()
    .map(|v| v.flatten().unwrap_or(0))
    .map_err(internal)
}

pub fn set_cursor(db: &Connection, seq: i64) -> Result<(), CoreError> {
    db.execute(
        "INSERT OR REPLACE INTO workflow_cursor(id, seq) VALUES (1, ?)",
        [seq],
    )
    .map(|_| ())
    .map_err(internal)
}

/// One row of `task_changes`.
pub struct TaskChange {
    pub seq: i64,
    pub task_id: String,
    pub state: String,
}

/// `taskChangesSince`: up to `limit` changes after `cursor`; `gap` when the cursor is older
/// than the retained window or ahead of the log.
pub fn task_changes_since(
    db: &Connection,
    cursor: i64,
    limit: i64,
) -> Result<(Vec<TaskChange>, i64, bool), CoreError> {
    let head: i64 = db
        .query_row("SELECT COALESCE(MAX(seq), 0) FROM task_changes", [], |r| {
            r.get(0)
        })
        .map_err(internal)?;
    if cursor > head {
        return Ok((vec![], head, true));
    }
    if head == 0 {
        return Ok((vec![], head, false));
    }
    let oldest: i64 = db
        .query_row("SELECT COALESCE(MIN(seq), 0) FROM task_changes", [], |r| {
            r.get(0)
        })
        .map_err(internal)?;
    if cursor < oldest - 1 {
        return Ok((vec![], head, true));
    }
    let mut stmt = db
        .prepare(
            "SELECT seq, task_id, state FROM task_changes WHERE seq > ? ORDER BY seq ASC LIMIT ?",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map(params![cursor, limit], |r| {
            Ok(TaskChange {
                seq: r.get(0)?,
                task_id: r.get(1)?,
                state: r.get(2)?,
            })
        })
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)?;
    Ok((rows, head, false))
}

/// Run letters in use (`insertRun` assigns the first free one).
pub fn used_letters(db: &Connection) -> Result<std::collections::HashSet<String>, CoreError> {
    let mut stmt = db
        .prepare("SELECT letter FROM workflow_runs WHERE letter IS NOT NULL AND letter != ''")
        .map_err(internal)?;
    stmt.query_map([], |r| r.get::<_, String>(0))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

pub fn set_root_task_id(db: &Connection, run_id: &str, task_id: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_runs SET root_task_id = ? WHERE id = ?",
        params![task_id, run_id],
    )
    .map(|_| ())
    .map_err(internal)
}
