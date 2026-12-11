//! Attempt credentials are issued after sanitizing inherited environment. The workflow
//! engine installs its higher-layer issuer; the runner never depends on that engine.
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::Value;
use std::sync::{Arc, OnceLock, RwLock};

pub trait WorkflowCredentials: Send + Sync {
    /// Admission can commit before the engine attaches the task. The drain must
    /// leave it queued until that durable attachment is complete.
    fn ready(&self, ctx: &Ctx, task: &Value) -> Result<bool, CoreError>;
    fn issue(&self, ctx: &Ctx, task: &Value) -> Result<Option<String>, CoreError>;
}
static ISSUER: OnceLock<RwLock<Option<Arc<dyn WorkflowCredentials>>>> = OnceLock::new();
pub fn install(issuer: Arc<dyn WorkflowCredentials>) {
    *ISSUER
        .get_or_init(Default::default)
        .write()
        .unwrap_or_else(|e| e.into_inner()) = Some(issuer);
}

pub(crate) fn planner_ready(ctx: &Ctx, task: &Value) -> Result<bool, CoreError> {
    let issuer = ISSUER
        .get_or_init(Default::default)
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    issuer.map_or(Ok(false), |issuer| issuer.ready(ctx, task))
}

pub(super) fn issue(
    ctx: &Ctx,
    task: &Value,
    attempt: usize,
) -> Result<Vec<(String, String)>, String> {
    let id = task["id"].as_str().unwrap_or_default();
    if task["kind"] == "orchestrate" {
        let issuer = ISSUER
            .get_or_init(Default::default)
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("Workflow credential issuer is unavailable")?;
        let token = issuer
            .issue(ctx, task)
            .map_err(|e| e.message)?
            .ok_or("Planner task has no live turn")?;
        return Ok(vec![
            ("PACER_ROLE".into(), "orchestrator".into()),
            ("PACER_RUN_GRANT".into(), token),
        ]);
    }
    let mut state =
        pacer_lifecycle::AdmissionState::open(&ctx.pacer_home).map_err(|e| e.to_string())?;
    let work = state
        .work(id)
        .map_err(|e| e.to_string())?
        .unwrap_or(Value::Null);
    let db = state.tasks.connection().map_err(|e| e.to_string())?;
    let mut issued = vec![];
    if work["options"]["allowDelegation"] == true {
        let token = pacer_lifecycle::work_grants::issue_work_grant(db, id, attempt as i64, ctx.now)
            .map_err(|e| e.message)?;
        issued.push(("PACER_WORK_GRANT".into(), token));
    }
    if work["options"]["delegationEnforcement"] == "strict" {
        let token =
            pacer_lifecycle::work_grants::issue_enforcement_token(db, id, attempt as i64, ctx.now)
                .map_err(|e| e.message)?;
        issued.push(("PACER_ENFORCEMENT_TOKEN".into(), token));
    }
    Ok(issued)
}
