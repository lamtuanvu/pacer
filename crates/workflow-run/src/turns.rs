//! Root-run turn claims. Creation and wake-up claims share an immediate transaction;
//! the pinned partial unique index is the final arbiter across threads/processes.
use crate::{db, model::new_id, wakeups};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub id: String,
    pub run_id: String,
    pub planner: String,
    pub task_id: Option<String>,
    pub status: String,
    pub failures: i64,
}
impl Turn {
    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            run_id: r.get("run_id")?,
            planner: r.get("planner")?,
            task_id: r.get("task_id")?,
            status: r.get("status")?,
            failures: r.get("failures")?,
        })
    }
}
pub fn get(db: &Connection, id: &str) -> Result<Option<Turn>, CoreError> {
    db.query_row("SELECT * FROM workflow_turns WHERE id=?", [id], Turn::row)
        .optional()
        .map_err(internal)
}
pub fn live(db: &Connection, run: &str) -> Result<Option<Turn>, CoreError> {
    db.query_row("SELECT * FROM workflow_turns WHERE run_id=? AND status IN ('starting','running') ORDER BY rowid LIMIT 1",[run],Turn::row).optional().map_err(internal)
}

/// Claims only; planner admission runs after commit through W6's existing reconcile.
pub fn start(ctx: &Ctx, conn: &mut Connection, run_id: &str) -> Result<Option<Turn>, CoreError> {
    db::immediate(conn, |tx| {
        let run = db::require_run(tx, run_id)?;
        if run.parent_run_id.is_some()
            || !["running", "waiting"].contains(&run.status.as_str())
            || live(tx, run_id)?.is_some()
            || run.orchestrator_state.as_deref() == Some("blocked")
            || run.next_wake_at.is_some_and(|at| at > ctx.now)
        {
            return Ok(None);
        }
        let wakes = wakeups::open(tx, run_id)?;
        if run.paused().is_some_and(|p| p != "budget") && !wakes.iter().any(|w| w.by_person) {
            return Ok(None);
        }
        if !wakeups::coalesced(ctx.now, &wakes) {
            return Ok(None);
        }
        let planner = run
            .pending_planner
            .or(run.planner)
            .or_else(|| {
                pacer_config::strategy::load_strategy(&ctx.pacer_home)
                    .ok()
                    .and_then(|s| s["planner"]["agent"].as_str().map(str::to_owned))
            })
            .unwrap_or_default();
        if planner.is_empty() {
            return Ok(None);
        }
        let id = new_id("turn_");
        let failures: i64 = tx.query_row("SELECT failures FROM workflow_turns WHERE run_id=? AND status IN ('done','failed','stopped') AND ended_at IS NOT NULL ORDER BY ended_at DESC,seq DESC,id DESC LIMIT 1",[run_id],|r|r.get(0)).optional().map_err(internal)?.unwrap_or(0);
        tx.execute("INSERT INTO workflow_turns(id,run_id,planner,session_id,status,started_at,deadline,failures,seq) VALUES (?,?,?,?,'starting',?,?,?,(SELECT COALESCE(MAX(seq),0)+1 FROM workflow_turns))",params![id,run_id,planner,uuid::Uuid::new_v4().to_string(),ctx.now,ctx.now+1200.0,failures]).map_err(internal)?;
        spend(tx, run_id, 1, ctx.now)?;
        wakeups::claim(tx, run_id, &id)?;
        tx.execute("UPDATE workflow_runs SET orchestrator_state='turn',next_wake_at=NULL,reason=NULL,rev=rev+1,updated_at=? WHERE id=?",params![ctx.now,run_id]).map_err(internal)?;
        get(tx, &id)
    })
}

/// Atomic settlement: terminal replay cannot increment failures or release twice.
pub fn settle(
    conn: &mut Connection,
    id: &str,
    status: &str,
    reason: Option<&str>,
    refund: bool,
    now: f64,
) -> Result<(), CoreError> {
    if !["done", "failed", "stopped"].contains(&status) {
        return Err(pacer_foundation::api::CoreError::new(
            pacer_foundation::api::Code::InvalidInput,
            "Invalid terminal turn status",
        ));
    }
    db::immediate(conn, |tx| {
        let Some(turn) =
            get(tx, id)?.filter(|t| ["starting", "running"].contains(&t.status.as_str()))
        else {
            return Ok(());
        };
        let run = db::require_run(tx, &turn.run_id)?;
        let status = if run.is_terminal() { "stopped" } else { status };
        let failures = if status == "done" {
            0
        } else if status == "failed" {
            turn.failures + 1
        } else {
            turn.failures
        };
        tx.execute(
            "UPDATE workflow_turns SET status=?,reason=?,ended_at=?,failures=? WHERE id=?",
            params![
                status,
                reason.or((status == "failed").then_some("turn failed")),
                now,
                failures,
                id
            ],
        )
        .map_err(internal)?;
        crate::grant::revoke_turn(tx, id)?;
        if status == "done" || run.is_terminal() {
            wakeups::complete(tx, id, now)?
        } else {
            wakeups::release(tx, id)?
        }
        if refund {
            spend(tx, &run.id, -1, now)?;
        }
        let (state, reason, next) = if status == "failed" {
            if failures >= 3 {
                ("blocked", Some(format!("planner failed {failures}×")), None)
            } else {
                (
                    "retrying",
                    Some(format!("planner failed {failures}×, retrying")),
                    Some(now + if failures == 1 { 60.0 } else { 300.0 }),
                )
            }
        } else {
            ("idle", None, None)
        };
        tx.execute("UPDATE workflow_runs SET orchestrator_state=?,reason=?,next_wake_at=?,rev=rev+1,updated_at=? WHERE id=?",params![state,reason,next,now,run.id]).map_err(internal)?;
        Ok(())
    })
}

/// Only the count hook belongs to part 1; budget limits and attention land in part 2.
fn spend(conn: &Connection, run: &str, delta: i64, now: f64) -> Result<(), CoreError> {
    let row = db::require_run(conn, run)?;
    let mut spent = spent_value(row.spent.as_deref());
    let count = spent["orchestrator_turns"].as_i64().unwrap_or(0);
    spent["orchestrator_turns"] = serde_json::json!((count + delta).max(0));
    conn.execute(
        "UPDATE workflow_runs SET spent=?,rev=rev+1,updated_at=? WHERE id=?",
        params![spent.to_string(), now, run],
    )
    .map_err(internal)?;
    Ok(())
}
fn spent_value(text: Option<&str>) -> serde_json::Value {
    let mut spent = text
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    for (wire, legacy) in [
        ("orchestrator_turns", "orchestratorTurns"),
        ("message_turns", "messageTurns"),
        ("attention_at", "attentionAt"),
        ("attention_at_by_kind", "attentionAtByKind"),
        ("blocked_by", "blockedBy"),
        ("unresolved_wakes", "unresolvedWakes"),
    ] {
        if spent.get(wire).is_none()
            && let Some(v) = spent.get(legacy).cloned()
        {
            spent[wire] = v;
        }
        if let Some(obj) = spent.as_object_mut() {
            obj.remove(legacy);
        }
    }
    if spent.get("message_turns").is_none() {
        spent["message_turns"] = serde_json::json!(0);
    }
    spent
}

/// Person-only boundary is enforced by the operation; revision validation precedes reset.
pub fn retry(
    conn: &mut Connection,
    run_id: &str,
    rev: i64,
    now: f64,
) -> Result<crate::model::RunRow, CoreError> {
    db::immediate(conn, |tx| {
        let run = db::require_run(tx, run_id)?;
        if run.rev != rev {
            return Err(db::conflict_rev(run_id, rev));
        }
        let mut spent = spent_value(run.spent.as_deref());
        if spent["blocked_by"] == "budget" || run.reason.as_deref() == Some("turn budget spent") {
            return Err(pacer_foundation::api::CoreError::new(
                pacer_foundation::api::Code::NotAllowed,
                "The planning budget is spent. Add more planning or stop the run.",
            ));
        }
        if let Some(obj) = spent.as_object_mut() {
            obj.remove("unresolved_wakes");
            if obj.get("blocked_by").is_some_and(|v| v == "unresolved") {
                obj.remove("blocked_by");
            }
            if let Some(kinds) = obj
                .get_mut("attention_at_by_kind")
                .and_then(|v| v.as_object_mut())
            {
                kinds.remove("unresolved_wake");
                kinds.remove("orchestrator_failed");
                if kinds.is_empty() {
                    obj.remove("attention_at_by_kind");
                    obj.remove("attention_at");
                }
            } else {
                obj.remove("attention_at");
            }
        }
        tx.execute("UPDATE workflow_turns SET failures=0 WHERE run_id=? AND status IN ('done','failed','stopped') AND ended_at IS NOT NULL",[run_id]).map_err(internal)?;
        tx.execute("UPDATE workflow_runs SET orchestrator_state='idle',reason=NULL,next_wake_at=NULL,spent=?,rev=rev+1,updated_at=? WHERE id=?",params![spent.to_string(),now,run_id]).map_err(internal)?;
        db::require_run(tx, run_id)
    })
}

/// Service-start recovery, before any launch reconciliation. Settling and the refund
/// are one transaction, so a second restart cannot refund the same starting row.
pub fn recover(conn: &mut Connection, now: f64) -> Result<usize, CoreError> {
    let live = {
        let mut stmt=conn.prepare("SELECT * FROM workflow_turns WHERE status IN ('starting','running') ORDER BY rowid").map_err(internal)?;
        stmt.query_map([], Turn::row)
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?
    };
    let mut handled = 0;
    for turn in live {
        let task = turn
            .task_id
            .as_deref()
            .map(|id| db::read_task(conn, id))
            .transpose()?
            .flatten();
        if task
            .as_ref()
            .is_some_and(|t| matches!(t["state"].as_str(), Some("queued" | "running" | "done")))
        {
            continue;
        }
        // W6 owns typed resume refusal and its same-turn handover.
        if task.as_ref().is_some_and(|t| {
            t["result"]["resumeRejected"] == true && t["orchestratorSession"]["resume"] == true
        }) {
            continue;
        }
        settle(
            conn,
            &turn.id,
            "failed",
            Some("orphan turn on restart"),
            turn.status == "starting" && turn.task_id.is_none(),
            now,
        )?;
        handled += 1;
    }
    crate::grant::revoke_orphans(conn)?;
    Ok(handled)
}

/// TS orchestrateRuns reaps overdue turns before considering a new launch. A
/// successful stop request is not proof of termination; retain ownership until
/// the store confirms it. Failed stops retry for ten minutes and at least three
/// attempts before giving up, using the persisted reason across restarts.
pub fn reap(
    ctx: &Ctx,
    conn: &mut Connection,
    tasks: &dyn crate::StepTasks,
) -> Result<(), CoreError> {
    let overdue = {
        let mut stmt = conn.prepare("SELECT id, task_id, deadline, reason FROM workflow_turns WHERE status IN ('starting','running') AND deadline <= ? ORDER BY deadline,id").map_err(internal)?;
        stmt.query_map([ctx.now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?
    };
    for (id, task, deadline, reason) in overdue {
        let mut outcome = "deadline";
        if let Some(task) = task {
            if let Err(error) = tasks.stop(ctx, &task) {
                let attempts = reason
                    .as_deref()
                    .and_then(|r| r.split("; stop pending (").nth(1))
                    .and_then(|r| r.split(')').next())
                    .and_then(|r| r.parse::<u64>().ok())
                    .unwrap_or(0)
                    .saturating_add(1);
                conn.execute("UPDATE workflow_turns SET reason=? WHERE id=? AND status IN ('starting','running')", params![format!("deadline; stop pending ({attempts})"), id]).map_err(internal)?;
                if attempts == 1 || attempts % 20 == 0 {
                    eprintln!(
                        "workflow: planner stop pending ({attempts}): {:?}",
                        error.code
                    );
                }
                if ctx.now <= deadline + 600.0 || attempts < 3 {
                    continue;
                }
                outcome = "deadline; stop failed";
            } else if db::read_task(conn, &task)?.as_ref().is_some_and(|t| {
                !matches!(
                    t["state"].as_str(),
                    Some("done" | "partial" | "failed" | "limit" | "stopped" | "needs_input")
                )
            }) {
                // Preserve any prior failed-stop count for a subsequent retry.
                conn.execute("UPDATE workflow_turns SET reason=CASE WHEN reason LIKE 'deadline; stop pending%' THEN reason ELSE 'deadline; stop pending' END WHERE id=? AND status IN ('starting','running')", [&id]).map_err(internal)?;
                continue;
            }
        }
        settle(conn, &id, "failed", Some(outcome), false, ctx.now)?;
    }
    Ok(())
}
