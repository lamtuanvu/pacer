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

/// Only the driver's typed refusal of an actual native resume owes a handover.
pub(crate) fn resume_rejected(task: &Value) -> bool {
    matches!(task["state"].as_str(), Some("failed" | "partial"))
        && task["result"]["resumeRejected"] == true
        && task["orchestratorSession"]["resume"] == true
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
    let mut conn = db::open(ctx)?;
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
        crate::planner_prompt::handover(&conn, &run, turn)?
    } else {
        prompt.to_owned()
    };
    let mut extra = serde_json::Map::new();
    // Public admission validates ordinary work kinds. The engine stamps its internal
    // orchestrator kind through the existing trusted creation metadata seam.
    extra.insert("kind".into(), json!("orchestrate"));
    extra.insert(
        "requestedExecutor".into(),
        json!(canonical_planner(ctx, &planner)),
    );
    if supports_resume(ctx, &planner) {
        extra.insert(
            "orchestratorSession".into(),
            json!({"id": choice.id, "resume": choice.resume}),
        );
    }
    if choice.resume {
        extra.insert("harnessResume".into(), json!(choice.id));
        extra.insert("resumeTurn".into(), json!({"text": goal}));
    }
    if let Some(retired) = &choice.retire {
        retire(
            &conn,
            &run_id,
            retired,
            choice
                .fallback_reason
                .as_deref()
                .unwrap_or("planner switched; started a fresh session"),
            ctx.now,
        )?;
        if valid_session(retired) {
            let _ = std::fs::remove_file(ctx.pacer_home.join("planner-sessions").join(retired));
        }
    }
    let request_id = format!(
        "workflow/{run_id}/{turn}/{}",
        if choice.handover { "handover" } else { "turn" }
    );
    // Repair even after the admission layer's short request-id replay window elapsed.
    let task = match db::task_by_request_id(&conn, &request_id)? {
        Some(task) => task,
        None => tasks.delegate(ctx, StepDelegation {
        input: json!({"request_id": request_id, "kind":"research", "title":run.title, "repo":run.repo, "goal":goal, "interactive":false, "worktree":"current", "worktree_reason":"planner turn", "dispatch":{"allowDelegation":false}}),
        work_parent: run.root_task_id,
        extra,
    })?,
    };
    let id = task["id"]
        .as_str()
        .ok_or_else(|| CoreError::new(Code::Internal, "Planner admission returned no task"))?;
    let assigned_id = task["orchestratorSession"]["id"]
        .as_str()
        .filter(|id| valid_session(id))
        .unwrap_or(&choice.id);
    // The runner only accepts a task after this transaction becomes visible.
    // Replaying a persisted admission repairs all three identities together.
    let attached = db::immediate(&mut conn, |tx| {
        if db::require_run(tx, &run_id)?.is_terminal() {
            return Ok(false);
        }
        let attached = tx.execute("UPDATE workflow_turns SET task_id = ?, session_id = ?, status = 'running', reason = ? WHERE id = ? AND status IN ('starting', 'running')", params![id, assigned_id, if choice.handover { "handover" } else { "launch" }, turn]).map_err(internal)?;
        if attached == 0 {
            return Ok(false);
        }
        let run = db::require_run(tx, &run_id)?;
        if let Some(step) = crate::planner_prompt_data::owning_step(tx, &run)? {
            tx.execute("UPDATE workflow_steps SET task_id = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?", params![id, step.run_id, step.step_id, step.attempt, step.branch]).map_err(internal)?;
        }
        tx.execute(
            "UPDATE workflow_runs SET orchestrator_task_id = ? WHERE id = ?",
            params![id, run_id],
        )
        .map_err(internal)?;
        Ok(true)
    })?;
    if !attached {
        tasks.stop(ctx, id)?;
    }
    Ok(task)
}

/// Settlement is atomic with grant revocation. Ended turns cannot retain a live bearer.
pub fn settle(db: &mut Connection, turn: &str, status: &str, now: f64) -> Result<(), CoreError> {
    crate::turns::settle(db, turn, status, None, false, now)
}

/// The attempt runner is the sole issuer at launch, after its environment scrub.
pub struct Credentials;
impl pacer_runner::attempt::credentials::WorkflowCredentials for Credentials {
    fn ready(&self, ctx: &Ctx, task: &Value) -> Result<bool, CoreError> {
        let conn = db::open(ctx)?;
        conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_turns t JOIN workflow_runs r ON r.id = t.run_id WHERE t.task_id = ? AND t.status IN ('starting','running') AND t.deadline > ? AND r.orchestrator_task_id = t.task_id AND r.status NOT IN ('done','failed','stopped'))", params![task["id"].as_str().unwrap_or_default(), ctx.now], |r| r.get(0)).map_err(internal)
    }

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
        let mut stmt = conn.prepare("SELECT id, run_id, planner, session_id, task_id, reason FROM workflow_turns WHERE (status = 'starting' OR task_id IS NOT NULL OR reason IN ('resume_refused', 'handover_pending')) AND status IN ('starting', 'running') AND deadline > ? ORDER BY started_at").map_err(internal)?;
        stmt.query_map([ctx.now], |r| {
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
            let refused = resume_rejected(task);
            if refused {
                if let Some(id) = assigned.as_deref() {
                    retire(
                        &conn,
                        &run_id,
                        id,
                        "planner session is gone; this turn continues with a fresh handover",
                        ctx.now,
                    )?;
                    claim_handover(
                        &mut conn,
                        &turn,
                        &PlannerEvent::ResumeRefused {
                            session_id: id.into(),
                        },
                    )?;
                }
            } else {
                let turn_started: f64 = conn
                    .query_row(
                        "SELECT started_at FROM workflow_turns WHERE id = ?",
                        [&turn],
                        |r| r.get(0),
                    )
                    .map_err(internal)?;
                // Only a proven fresh assigned session reported by the launched attempt owns the id.
                if supports_resume(ctx, &planner)
                    && task["orchestratorSession"]["resume"] == false
                    && task["orchestratorSession"]["id"] == task["harnessSession"]
                    && task["harnessSession"].as_str().is_some_and(valid_session)
                    && task["attempts"].as_array().is_some_and(|a| {
                        a.iter().any(|attempt| {
                            attempt["harnessSession"] == task["harnessSession"]
                                && attempt["executor"].as_str().is_some_and(|id| {
                                    canonical_planner(ctx, id) == canonical_planner(ctx, &planner)
                                })
                                && attempt["startedAt"]
                                    .as_f64()
                                    .is_some_and(|at| at >= turn_started)
                        })
                    })
                    && !retired(
                        &conn,
                        &run_id,
                        task["harnessSession"].as_str().unwrap_or_default(),
                    )?
                {
                    let marker = ctx
                        .pacer_home
                        .join("planner-sessions")
                        .join(task["harnessSession"].as_str().unwrap_or_default());
                    let _ = pacer_foundation::fsutil::write_private(&marker, b"resumable\n");
                    conn.execute(
                        "UPDATE workflow_turns SET session_id = ? WHERE id = ?",
                        params![task["harnessSession"].as_str(), turn],
                    )
                    .map_err(internal)?;
                    conn.execute("UPDATE workflow_runs SET session_id = ?, orchestrator_task_id = ? WHERE id = ?", params![task["harnessSession"].as_str(), task_id, run_id]).map_err(internal)?;
                }
                if task["state"] == "limit" || crate::planner_hold::budget_refusal(task) {
                    crate::planner_hold::settle(ctx, &mut conn, &turn, &planner)?;
                    continue;
                }
                if task["state"] == "done" {
                    conn.execute("UPDATE workflow_runs SET planner = ?, pending_planner = NULL WHERE id = ? AND pending_planner = ?", params![planner, run_id, planner]).map_err(internal)?;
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
                row.0.unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
            } else {
                uuid::Uuid::new_v4().to_string()
            };
            conn.execute("UPDATE workflow_turns SET session_id = ?, reason = 'handover_pending' WHERE id = ?", params![fresh, turn]).map_err(internal)?;
            SessionChoice {
                id: fresh,
                resume: false,
                handover: true,
                retire: task
                    .as_ref()
                    .filter(|task| task["orchestratorSession"]["resume"] == true)
                    .and_then(|task| {
                        task["orchestratorSession"]["id"]
                            .as_str()
                            .map(str::to_owned)
                    }),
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
            let owner: Option<String> = conn.query_row("SELECT planner FROM workflow_turns WHERE run_id = ? AND session_id = ? AND id != ? ORDER BY started_at DESC, seq DESC LIMIT 1", params![run_id, run.session_id, turn], |r| r.get(0)).optional().map_err(internal)?;
            let switched: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_decisions WHERE run_id = ?1 AND kind = 'set_planner' AND at >= COALESCE((SELECT MIN(started_at) FROM workflow_turns WHERE run_id = ?1 AND session_id = ?2 AND id != ?3), 0))", params![run_id, run.session_id, turn], |r| r.get(0)).map_err(internal)?;
            choose_session(
                (run.pending_planner
                    .as_deref()
                    .is_some_and(|p| Some(p) != run.planner.as_deref())
                    && owner.as_deref() != Some(&planner))
                    || switched
                    || owner.as_deref().is_some_and(|o| o != planner),
                run.session_id.as_deref(),
                supports_resume(ctx, &planner),
                run.session_id.as_deref().is_some_and(|id| {
                    valid_session(id) && ctx.pacer_home.join("planner-sessions").join(id).is_file()
                }) && owner.as_deref() == Some(&planner)
                    && !retired(
                        &conn,
                        &run_id,
                        run.session_id.as_deref().unwrap_or_default(),
                    )?,
                prior,
                assigned.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            )
        };
        // Persist fresh assignments before admission. A resume keeps the fresh
        // candidate until attachment commits: if admission fails and the stored
        // marker disappears, replay must still have a distinct fallback id.
        if !choice.resume {
            conn.execute(
                "UPDATE workflow_turns SET session_id = ? WHERE id = ?",
                params![choice.id, turn],
            )
            .map_err(internal)?;
        }
        launch(
            ctx,
            tasks,
            &turn,
            &choice,
            &crate::planner_prompt::turn(&conn, &run, &turn)?,
        )?;
    }
    Ok(())
}

fn retired(conn: &Connection, run: &str, session: &str) -> Result<bool, CoreError> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM workflow_decisions WHERE run_id = ? AND kind IN ('session_fallback', 'session_gone') AND choice = ?)", params![run, session], |r| r.get(0)).map_err(internal)
}
fn retire(
    conn: &Connection,
    run: &str,
    session: &str,
    reason: &str,
    now: f64,
) -> Result<(), CoreError> {
    if !retired(conn, run, session)? {
        db::record_decision(
            conn,
            &crate::model::StepKey {
                run_id: run.into(),
                step_id: "_planner".into(),
                attempt: 0,
                branch: String::new(),
            },
            "engine",
            "session_fallback",
            session,
            reason,
            now,
        )?;
    }
    conn.execute(
        "UPDATE workflow_runs SET session_id = NULL WHERE id = ? AND session_id = ?",
        params![run, session],
    )
    .map_err(internal)?;
    Ok(())
}

fn canonical_planner(ctx: &Ctx, planner: &str) -> String {
    pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .map(|config| crate::planner_hold::runner_id(&config, planner))
        .unwrap_or_else(|| planner.to_owned())
}

fn supports_resume(ctx: &Ctx, planner: &str) -> bool {
    let canonical = canonical_planner(ctx, planner);
    let config = pacer_config::strategy::load_strategy(&ctx.pacer_home).ok();
    if config
        .as_ref()
        .is_some_and(|c| c["providers"][&canonical]["via"] == "opencode")
    {
        return false;
    }
    pacer_config::config_writes::parse_runner_ref(&canonical)
        .map_or(canonical.as_str(), |(agent, _, _)| agent)
        == "claude-code"
}
