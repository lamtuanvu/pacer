//! The refusals of `account.usage.check` (`src/core/account-usage-check.ts`).
//! The usage job stays forwarded.
use crate::{js::prototype_key, params, strategy_loads};
use pacer_config::strategy::load_strategy;
use pacer_config::usage_refresh::refresh_capability;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;

pub(crate) fn strategy_of(ctx: &Ctx, name: &str) -> Option<Value> {
    strategy(ctx, Some(name))
}

fn strategy(ctx: &Ctx, name: Option<&str>) -> Option<Value> {
    if name.is_some_and(prototype_key) || !strategy_loads(ctx) {
        return None;
    }
    load_strategy(&ctx.pacer_home).ok()
}

/// `accountUsageCapability` for an account the check cannot start a job for.
fn usage_refusal(ctx: &Ctx, params: &Value) -> Option<CoreError> {
    let (name, consent) = params::usage_check(params)?;
    let s = strategy(ctx, Some(&name))?;
    let Some(account) = s["accounts"].get(&name) else {
        return Some(CoreError::new(
            Code::InvalidInput,
            format!("Unknown account {name}"),
        ));
    };
    let message = if account["usage"] == "unmetered" {
        "Unmetered. This account has no quota to check."
    } else if account["kind"] == "claude" && account["usage"] == "quota" {
        if consent {
            return None;
        }
        "This usage check consumes account quota. Confirm Run usage check to continue."
    } else if crate::account_list_ops::metered_without_model(&s, &name, account) {
        crate::account_list_ops::METERED_WITHOUT_MODEL
    } else if refresh_capability(account) != "unavailable" {
        return None;
    } else {
        "Only limit hits are observable for this account. A current quota balance is unavailable."
    };
    Some(CoreError::new(Code::NotAllowed, message))
}

pub(crate) fn refusal(ctx: &Ctx, op: &str, params: &Value) -> Option<CoreError> {
    match op {
        "account.usage.check" => usage_refusal(ctx, params),
        _ => None,
    }
}
