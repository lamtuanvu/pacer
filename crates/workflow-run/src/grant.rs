//! Per-turn run grants (API-5b). Only SHA-256 digests are persisted.
use crate::db;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::work_grants::token_hash;
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

pub const OPS: &[&str] = &[
    "task.review",
    "task.stop",
    "step.result",
    "step.artifact",
    "step.skip",
    "step.retry",
    "run.get",
    "run.choose",
    "run.decide",
    "run.submit_graph",
    "run.sync_base",
    "run.publish",
    "question.ask",
    "question.answer",
    "question.escalate",
    "question.get",
    "question.list",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunGrant {
    pub run_id: String,
    pub turn_id: String,
}

pub fn denied(message: &str) -> CoreError {
    CoreError::new(Code::NotAllowed, message)
}

pub fn issue(
    db: &Connection,
    run: &str,
    turn: &str,
    deadline: f64,
    now: f64,
) -> Result<String, CoreError> {
    if run.is_empty()
        || turn.is_empty()
        || !deadline.is_finite()
        || !now.is_finite()
        || deadline <= now
    {
        return Err(CoreError::new(
            Code::InvalidInput,
            "A run grant binds one run and one turn and must expire after now",
        ));
    }
    let bytes: [u8; 32] = rand::random();
    let token = format!(
        "prg_{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    db.execute("INSERT INTO work_grants(hash, task_id, attempt, expires, revoked, kind, conversation_id) VALUES (?, ?, 0, ?, 0, 'run', ?)", params![token_hash(&token), turn, deadline, run]).map_err(internal)?;
    Ok(token)
}

pub fn verify(db: &Connection, token: &str, now: f64) -> Result<Option<RunGrant>, CoreError> {
    if !token.strip_prefix("prg_").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Ok(None);
    }
    db.query_row("SELECT g.conversation_id, g.task_id FROM work_grants g JOIN workflow_runs r ON r.id = g.conversation_id JOIN workflow_turns t ON t.id = g.task_id AND t.run_id = r.id AND t.status IN ('starting', 'running') AND t.deadline > ?2 WHERE g.hash = ?1 AND g.kind = 'run' AND g.revoked = 0 AND g.expires > ?2 AND r.status NOT IN ('done', 'failed', 'stopped')", params![token_hash(token), now], |r| Ok(RunGrant { run_id: r.get(0)?, turn_id: r.get(1)? })).optional().map_err(internal)
}

pub fn revoke_turn(db: &Connection, turn: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE work_grants SET revoked = 1 WHERE kind = 'run' AND task_id = ?",
        [turn],
    )
    .map_err(internal)?;
    Ok(())
}
pub fn revoke_run(db: &Connection, run: &str) -> Result<(), CoreError> {
    db.execute(
        "UPDATE work_grants SET revoked = 1 WHERE kind = 'run' AND conversation_id = ?",
        [run],
    )
    .map_err(internal)?;
    Ok(())
}
pub fn revoke_orphans(db: &Connection) -> Result<(), CoreError> {
    db.execute("UPDATE work_grants SET revoked = 1 WHERE kind = 'run' AND revoked = 0 AND (task_id NOT IN (SELECT id FROM workflow_turns WHERE status IN ('starting', 'running')) OR conversation_id NOT IN (SELECT id FROM workflow_runs WHERE status NOT IN ('done', 'failed', 'stopped')))", []).map_err(internal)?;
    Ok(())
}
pub fn task_id(db: &Connection, grant: &RunGrant) -> Result<Option<String>, CoreError> {
    db.query_row(
        "SELECT task_id FROM workflow_turns WHERE id = ?",
        [&grant.turn_id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
    .map_err(internal)
}
pub fn owns(db: &Connection, grant: &RunGrant, run: &str) -> Result<bool, CoreError> {
    Ok(run == grant.run_id || db::root_run_id(db, run)? == grant.run_id)
}
fn text<'a>(p: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| p[*k].as_str())
        .filter(|s| !s.is_empty())
}
fn required<'a>(p: &'a Value, keys: &[&str], what: &str) -> Result<&'a str, CoreError> {
    text(p, keys)
        .ok_or_else(|| CoreError::new(Code::InvalidInput, format!("{what} id is required")))
}
fn task_run(db: &Connection, task: &str) -> Result<Option<String>, CoreError> {
    db.query_row(
        "SELECT run_id FROM workflow_steps WHERE task_id = ? ORDER BY attempt DESC LIMIT 1",
        [task],
        |r| r.get(0),
    )
    .optional()
    .map_err(internal)
}

pub fn assert_target(
    db: &Connection,
    grant: &RunGrant,
    op: &str,
    p: &Value,
) -> Result<(), CoreError> {
    let outside = || denied("Operation is outside this run grant");
    if op.starts_with("run.") || matches!(op, "step.skip" | "step.retry") {
        let run = required(p, &["id", "run_id", "runId"], "Run")?;
        if !owns(db, grant, run)? {
            return Err(outside());
        }
        if op.starts_with("step.") {
            let step = required(p, &["step", "step_id"], "Step")?;
            // A failed or held branch of a `review: person` step (a variant the person rejected,
            // say) is the person's to resolve: the orchestrator neither dismisses nor skips it.
            // Without a branch the engine picks the open one, so every row of the step counts.
            if op == "step.skip" {
                let branch = text(p, &["branch"]);
                for row in db::steps_of_run(db, run)? {
                    if row.key.step_id == step
                        && branch.is_none_or(|b| row.key.branch == b)
                        && row.task_id.is_some()
                        && crate::review::person_reviewed_row(db, &row)?
                    {
                        return Err(denied(crate::review::PERSON_REVIEW_REFUSAL));
                    }
                }
            }
        }
        return Ok(());
    }
    if matches!(
        op,
        "task.review" | "task.stop" | "step.result" | "step.artifact"
    ) {
        if op == "task.review" && p["verdict"] == "retry" {
            return Err(denied("PACER_ROLE=orchestrator: never delegate via retry"));
        }
        let task = if op.starts_with("step.") {
            task_id(db, grant)?.ok_or_else(outside)?
        } else {
            required(p, &["id"], "Task")?.to_owned()
        };
        let run = task_run(db, &task)?.ok_or_else(outside)?;
        if !owns(db, grant, &run)? {
            return Err(outside());
        }
        if op == "task.review" && p["verdict"] == "send_back" {
            let waiting: bool = db.query_row("SELECT status = 'waiting' AND result IS NOT NULL FROM workflow_steps WHERE task_id = ? ORDER BY attempt DESC LIMIT 1", [&task], |r| r.get(0)).optional().map_err(internal)?.unwrap_or(false);
            let definition = db::require_run(db, &run)?;
            let step_id: String = db.query_row("SELECT step_id FROM workflow_steps WHERE task_id = ? ORDER BY attempt DESC LIMIT 1", [&task], |r| r.get(0)).map_err(internal)?;
            let code = crate::engine::load_def(db, &definition)?.is_some_and(|d| {
                matches!(d.steps.get(&step_id), Some(pacer_workflow::schema::StepDef::Agent(a)) if pacer_workflow::schema::is_code_step(a.kind.as_deref(), a.role, a.code))
            });
            if !waiting || !code {
                return Err(denied(
                    "PACER_ROLE=orchestrator: send_back only continues a step task of this run that waits for review",
                ));
            }
        }
        // Choosing a design variant, say: the step's work is the person's to accept or reject.
        // Stopping its task, running or parked, would reject it for them.
        if matches!(op, "task.review" | "task.stop")
            && crate::review::person_reviewed_task(db, &task)?
        {
            return Err(denied(crate::review::PERSON_REVIEW_REFUSAL));
        }
        return Ok(());
    }
    if op.starts_with("question.") {
        if op == "question.ask" || op == "question.list" {
            let run = if op == "question.list" {
                text(p, &["run", "runId"])
                    .or_else(|| text(p, &["id"]).filter(|id| id.starts_with("run_")))
            } else {
                text(p, &["runId", "run_id", "run"])
            }
            .unwrap_or(&grant.run_id);
            if !owns(db, grant, run)? {
                return Err(db::not_found_run(run));
            }
            return Ok(());
        }
        let id = required(p, &["id"], "Question")?;
        let unknown = || CoreError::new(Code::NotFound, format!("unknown question {id}"));
        let run: String = db
            .query_row(
                "SELECT run_id FROM workflow_questions WHERE id = ?",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(internal)?
            .ok_or_else(unknown)?;
        if !owns(db, grant, &run)? {
            return Err(unknown());
        }
        return Ok(());
    }
    Err(denied("Operation is not allowed by this run grant"))
}

/// Authorizes both the operation and its target. Read operations use the participant policy.
pub fn authorize(ctx: &Ctx, op: &str, p: &Value) -> Result<RunGrant, CoreError> {
    let db = db::open(ctx)?;
    let token = ctx
        .env
        .get("PACER_RUN_GRANT")
        .ok_or_else(|| denied("A run grant is required"))?;
    let grant =
        verify(&db, token, ctx.now)?.ok_or_else(|| denied("Expired or revoked run grant"))?;
    if let (Some(env), Some(task)) = (ctx.env.get("PACER_TASK_ID"), task_id(&db, &grant)?)
        && !env.is_empty()
        && *env != task
    {
        return Err(denied("Credential does not match the task identity"));
    }
    if crate::participant::is_read(op) {
        if op == "run.get" {
            crate::participant::assert_read(ctx, &db, required(p, &["id"], "Run")?)?;
        }
    } else {
        if !OPS.contains(&op) {
            return Err(denied("Operation is not allowed by this run grant"));
        }
        assert_target(&db, &grant, op, p)?;
    }
    Ok(grant)
}
