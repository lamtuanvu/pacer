//! Native `update.apply` (`applyUpdate` in `src/api/ops.ts`).
//! The detached native helper owns download, replacement and restart.
use crate::{Code, CoreError, object, refuse_enforcement};
use pacer_foundation::{Ctx, api::OpFuture};
use serde_json::{Value, json};

const UPGRADE_REFUSAL: &str =
    "PACER_ROLE=executor: upgrades are not allowed from a delegated task.";

/// Work-grant callers, whose scope Core checks while the core is on; with it off nothing forwards.
pub fn stays_forwarded(ctx: &Ctx) -> bool {
    if pacer_foundation::core_off::is_off() {
        return false;
    }
    ctx.env
        .get("PACER_WORK_GRANT")
        .is_some_and(|grant| !grant.is_empty())
}

/// Caller refusals and the non-strict empty schema shared with TypeScript.
pub fn admit(ctx: &Ctx, params: &Value) -> Result<(), CoreError> {
    if ctx.env.get("PACER_ROLE").map(String::as_str) == Some("executor") {
        return Err(CoreError::new(Code::NotAllowed, UPGRADE_REFUSAL));
    }
    refuse_enforcement(ctx)?;
    object(params).map(drop)
}

/// Native job operation; no TypeScript effects bridge is required.
pub fn update_apply(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        admit(ctx, &params)?;
        if let Some(manager) = crate::update_manager(ctx) {
            return Err(CoreError::new(Code::NotAllowed, manager.message)
                .hint("This installation is updated by its own installer, not by this service."));
        }
        crate::runner::preflight(ctx).map_err(|e| CoreError::new(Code::NotAllowed, e))?;
        let target = ctx
            .env
            .get("PACER_BIN")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| CoreError::new(Code::Internal, "cannot locate binary"))?;
        let ctx = ctx.clone();
        let job = tokio::task::spawn_blocking(move || {
            crate::job::start(&ctx, &target, crate::check::current_version())
        })
        .await
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?
        .map_err(|e| {
            if e == "Desktop update maintenance is reserved" {
                CoreError::new(Code::Conflict, e)
                    .hint("Wait for the update to finish or cancel the pending update.")
            } else {
                CoreError::new(Code::NotAllowed, e)
            }
        })?;
        Ok(json!({"job":job}))
    })
}
