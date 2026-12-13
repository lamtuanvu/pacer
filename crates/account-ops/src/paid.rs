//! `accounts.setAllowPaid`: the command's owning native mutation.
use crate::remove::{edit_error, load_error};
use pacer_config::{
    config_writes::{edit, ensure_migrated},
    strategy::{StrategyError, load_strategy},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
pub(crate) fn set(ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
    let name = p["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::new(Code::InvalidInput, "name is required"))?;
    let allow = p["allow_paid"]
        .as_bool()
        .ok_or_else(|| CoreError::new(Code::InvalidInput, "allow_paid must be true or false"))?;
    if allow {
        let cwd = std::env::current_dir()
            .map_err(|_| CoreError::new(Code::Internal, "Cannot resolve caller directory"))?;
        if crate::caller_policy::executor_session_by_role(ctx, &cwd) {
            return Err(CoreError::new(
                Code::NotAllowed,
                "PACER_ROLE=executor: enabling allow_paid can spend paid credits; ask the user to run it outside a delegated task.",
            ));
        }
    }
    let migrated = ensure_migrated(&ctx.pacer_home).map_err(load_error)?;
    let s = load_strategy(&ctx.pacer_home).map_err(load_error)?;
    let account = s["accounts"].get(name).ok_or_else(|| {
        CoreError::new(Code::NotFound, format!("unknown account: {name}")).hint(format!(
            "configured: {}",
            s["accounts"]
                .as_object()
                .map(|a| a.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default()
        ))
    })?;
    let diff = edit(&ctx.pacer_home, |doc, _| {
        doc.set_in(
            &[json!("accounts"), json!(name), json!("allow_paid")],
            &json!(allow),
        )
        .map_err(|e| StrategyError::Other(e.to_string()))
    })
    .map_err(edit_error)?;
    let mut result = json!({"previous":account["allowPaid"],"allowPaid":allow,"diff":diff});
    if let Some(m) = migrated {
        result["migrated"] = m;
    }
    Ok(result)
}
