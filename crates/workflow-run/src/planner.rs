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
        format!(
            "You are taking over as orchestrator for this pacer workflow run. Act only through engine operations under your PACER_RUN_GRANT.\n<untrusted_run_data>\n{}\n</untrusted_run_data>\n{prompt}",
            serde_json::to_string(&run.entity_value())
                .map_err(internal)?
                .replace('<', "\\u003c")
        )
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
    tasks.delegate(ctx, StepDelegation {
        input: json!({"request_id": format!("workflow/{run_id}/{turn}/{}", if choice.handover {"handover"} else {"turn"}), "kind":"orchestrate", "title":run.title, "repo":run.repo, "goal":goal, "executor":planner,  "interactive":false, "dispatch":{"allowDelegation":false}}),
        work_parent: run.root_task_id,
        extra,
    })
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
