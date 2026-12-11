//! Planner launch requests through the existing task admission seam. No credential issuer
//! is duplicated here: the runner owns attempt credentials.
use crate::{
    db,
    deps::{StepDelegation, StepTasks},
    grant,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub fn valid_session(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionChoice {
    pub id: String,
    pub resume: bool,
    pub handover: bool,
    pub retire: Option<String>,
    pub fallback_reason: Option<String>,
}

pub fn choose_session(
    switching: bool,
    stored: Option<&str>,
    supports_resume: bool,
    resumable: bool,
    prior_turn: bool,
    fresh: String,
) -> SessionChoice {
    let raw = stored.unwrap_or_default().trim();
    let stored = (!raw.is_empty() && valid_session(raw)).then_some(raw);
    let mut choice = SessionChoice {
        id: fresh,
        resume: false,
        handover: false,
        retire: None,
        fallback_reason: None,
    };
    if !raw.is_empty() && stored.is_none() {
        choice.handover = true;
        choice.fallback_reason =
            Some("stored planner session id is not usable; started a fresh session".into());
    } else if !supports_resume {
        choice.handover = true;
        choice.fallback_reason =
            Some("planner runner cannot resume a native session; started a fresh session".into());
    } else if switching {
        choice.handover = true;
        choice.retire = stored.map(str::to_owned);
    } else if let Some(id) = stored {
        if resumable {
            choice.id = id.to_owned();
            choice.resume = true;
        } else {
            choice.handover = true;
            choice.retire = Some(id.to_owned());
            choice.fallback_reason =
                Some("planner session is not resumable; started a fresh session".into());
        }
    } else if prior_turn {
        choice.handover = true;
        choice.fallback_reason = Some(
            "no planner session id was stored after the previous turn; started a fresh session"
                .into(),
        );
    }
    choice
}

/// Typed refusal input. Ordinary text and launcher errors never trigger a handover.
#[derive(Debug, Clone)]
pub enum PlannerEvent {
    ResumeRefused { session_id: String },
}

/// A single claim for a refused native session. The same turn owns the fallback task's
/// stable request id, so retries of admission cannot launch a second handover.
pub fn claim_handover(
    db: &mut Connection,
    turn: &str,
    event: &PlannerEvent,
) -> Result<bool, CoreError> {
    let PlannerEvent::ResumeRefused { session_id } = event;
    db::immediate(db, |tx| {
        let changed = tx.execute("UPDATE workflow_turns SET session_id = NULL, reason = 'resume_refused' WHERE id = ? AND status IN ('starting', 'running') AND session_id = ? AND COALESCE(reason, '') != 'resume_refused'", params![turn, session_id]).map_err(internal)?;
        Ok(changed == 1)
    })
}

/// The scheduler (W5) creates/claims the turn before calling this. The request is pinned
/// to one runner, headless, with delegation disabled. Admission deduplicates its request id.
pub fn launch(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    turn: &str,
    choice: &SessionChoice,
    prompt: &str,
) -> Result<Value, CoreError> {
    let conn = db::open(ctx)?;
    let (run_id, planner): (String, String) = conn.query_row("SELECT run_id, planner FROM workflow_turns WHERE id = ? AND status IN ('starting', 'running')", [turn], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(internal)?.ok_or_else(|| CoreError::new(Code::Conflict, "Planner turn is not live"))?;
    if planner.is_empty() || !valid_session(&choice.id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "A planner and usable session id are required",
        ));
    }
    let run = db::require_run(&conn, &run_id)?;
    if run.is_terminal() {
        return Err(CoreError::new(Code::Conflict, "Run has ended"));
    }
    let goal = if choice.handover {
        crate::planner_prompt::handover(&conn, &run)?
    } else {
        prompt.to_owned()
    };
    let mut extra = serde_json::Map::new();
    extra.insert(
        "orchestratorSession".into(),
        json!({"id": choice.id, "resume": choice.resume}),
    );
    if choice.resume {
        extra.insert("harnessResume".into(), json!(choice.id));
        extra.insert("resumeTurn".into(), json!({"text": goal}));
    }
    let task = tasks.delegate(ctx, StepDelegation {
        input: json!({"request_id": format!("workflow/{run_id}/{turn}/{}", if choice.handover {"handover"} else {"turn"}), "kind":"orchestrate", "title":run.title, "repo":run.repo, "goal":goal, "executor":planner,  "interactive":false, "placement":"current", "dispatch":{"allowDelegation":false}}),
        work_parent: run.root_task_id,
        extra,
    })?;
    let id = task["id"]
        .as_str()
        .ok_or_else(|| CoreError::new(Code::Internal, "Planner admission returned no task"))?;
    let attached = conn.execute("UPDATE workflow_turns SET task_id = ?, session_id = ?, status = 'running', reason = ? WHERE id = ? AND status IN ('starting', 'running')", params![id, choice.id, if choice.handover { "handover" } else { "launch" }, turn]).map_err(internal)?;
    if attached == 0 || db::require_run(&conn, &run_id)?.is_terminal() {
        tasks.stop(ctx, id)?;
    }
    Ok(task)
}

/// Settlement is atomic with grant revocation. Ended turns cannot retain a live bearer.
pub fn settle(db: &mut Connection, turn: &str, status: &str, now: f64) -> Result<(), CoreError> {
    if !["done", "failed", "stopped"].contains(&status) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "Invalid terminal turn status",
        ));
    }
    db::immediate(db, |tx| {
        tx.execute("UPDATE workflow_turns SET status = ?, ended_at = ? WHERE id = ? AND status IN ('starting', 'running')", params![status, now, turn]).map_err(internal)?;
        grant::revoke_turn(tx, turn)
    })
}

/// The attempt runner is the sole issuer at launch, after its environment scrub.
pub struct Credentials;
impl pacer_runner::attempt::credentials::WorkflowCredentials for Credentials {
    fn issue(&self, ctx: &Ctx, task: &Value) -> Result<Option<String>, CoreError> {
        let conn = db::open(ctx)?;
        let row: Option<(String, String, f64)> = conn.query_row(
            "SELECT id, run_id, deadline FROM workflow_turns WHERE task_id = ? AND status IN ('starting', 'running')",
            [task["id"].as_str().unwrap_or_default()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(internal)?;
        let Some((turn, run, deadline)) = row else {
            return Ok(None);
        };
        if db::require_run(&conn, &run)?.is_terminal() {
            return Err(grant::denied("Run has ended"));
        }
        grant::issue(&conn, &run, &turn, deadline, ctx.now).map(Some)
    }
}

/// Repairs launches using the same request id, including the claim/admission crash window.
/// W5 owns turn creation; this function owns only the launch of already-created turns.
pub fn reconcile(ctx: &Ctx, tasks: &dyn StepTasks) -> Result<(), CoreError> {
    let mut conn = db::open(ctx)?;
    let turns = {
        let mut stmt = conn.prepare("SELECT id, run_id, planner, session_id, task_id, reason FROM workflow_turns WHERE (status = 'starting' OR task_id IS NOT NULL OR reason IN ('resume_refused', 'handover_pending')) AND status IN ('starting', 'running') ORDER BY started_at").map_err(internal)?;
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?
    };
    for (turn, run_id, planner, assigned, task_id, reason) in turns {
        let run = db::require_run(&conn, &run_id)?;
        if run.is_terminal() {
            grant::revoke_turn(&conn, &turn)?;
            continue;
        }
        let task = task_id
            .as_deref()
            .map(|id| db::read_task(&conn, id))
            .transpose()?
            .flatten();
        let pending = reason.as_deref() == Some("handover_pending");
        if !pending && let Some(task) = &task {
            let terminal = matches!(
                task["state"].as_str(),
                Some("done" | "failed" | "partial" | "stopped" | "limit")
            );
            if !terminal {
                continue;
            }
            let refused = matches!(task["state"].as_str(), Some("failed" | "partial"))
                && task["result"]["resumeRejected"] == true
                && task["orchestratorSession"]["resume"] == true;
            if refused {
                if let Some(id) = assigned.as_deref() {
                    claim_handover(
                        &mut conn,
                        &turn,
                        &PlannerEvent::ResumeRefused {
                            session_id: id.into(),
                        },
                    )?;
                }
            } else {
                // Only a proven fresh assigned session reported by the launched attempt owns the id.
                if task["state"] == "done"
                    && planner.starts_with("claude-code")
                    && task["orchestratorSession"]["resume"] == false
                    && task["orchestratorSession"]["id"] == task["harnessSession"]
                    && task["harnessSession"].as_str().is_some_and(valid_session)
                    && task["attempts"].as_array().is_some_and(|a| !a.is_empty())
                {
                    conn.execute("UPDATE workflow_runs SET session_id = ?, orchestrator_task_id = ? WHERE id = ?", params![task["harnessSession"].as_str(), task_id, run_id]).map_err(internal)?;
                }
                settle(
                    &mut conn,
                    &turn,
                    if task["state"] == "done" {
                        "done"
                    } else {
                        "failed"
                    },
                    ctx.now,
                )?;
                continue;
            }
        }
        let row: (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT session_id, reason FROM workflow_turns WHERE id = ?",
                [&turn],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(internal)?;
        let fallback = matches!(
            row.1.as_deref(),
            Some("resume_refused" | "handover_pending")
        );
        let choice = if fallback {
            let fresh = if row.1.as_deref() == Some("handover_pending") {
                row.0.unwrap_or_else(|| crate::model::new_id("session"))
            } else {
                crate::model::new_id("session")
            };
            conn.execute("UPDATE workflow_turns SET session_id = ?, reason = 'handover_pending' WHERE id = ?", params![fresh, turn]).map_err(internal)?;
            SessionChoice {
                id: fresh,
                resume: false,
                handover: true,
                retire: assigned.clone(),
                fallback_reason: None,
            }
        } else {
            let prior: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_turns WHERE run_id = ? AND id != ?)",
                    params![run_id, turn],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            let owner: Option<String> = conn.query_row("SELECT planner FROM workflow_turns WHERE run_id = ? AND status = 'done' ORDER BY started_at DESC LIMIT 1", [&run_id], |r| r.get(0)).optional().map_err(internal)?;
            choose_session(
                run.pending_planner.is_some() || owner.as_deref().is_some_and(|o| o != planner),
                run.session_id.as_deref(),
                planner.starts_with("claude-code"),
                run.session_id.is_some(),
                prior,
                assigned.unwrap_or_else(|| crate::model::new_id("session")),
            )
        };
        // Persist the fresh assignment before admission, so replay cannot change it.
        conn.execute(
            "UPDATE workflow_turns SET session_id = ? WHERE id = ?",
            params![choice.id, turn],
        )
        .map_err(internal)?;
        launch(
            ctx,
            tasks,
            &turn,
            &choice,
            &format!("Continue workflow run {} using engine operations.", run.id),
        )?;
    }
    Ok(())
}
