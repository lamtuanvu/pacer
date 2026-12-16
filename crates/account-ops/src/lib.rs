//! Native account operations (`src/core/accounts.ts`, `src/core/endpoints.ts`
//! and `src/core/account-usage-check.ts`).
//!
//! `account.add` (Claude, Codex and managed endpoints, with a key and `test`),
//! `account.edit`, `account.adopt` and `account.remove` own their strategy, endpoint
//! state, key and evidence writes. `account.models` and `account.test` are native (S2.6).
//! `account.list` composes its rows over parts the server computes natively
//! (`pacer_status::parts::account_list_parts`). Orca inputs are refused. The usage job
//! and the sign-in terminal stay forwarded. No handler reads or reports an endpoint key.
#![allow(clippy::result_large_err)]

pub mod account_list_ops;
pub mod caller_policy;
mod endpoint;
mod evidence;
mod js;
mod model;
pub mod net;
mod paid;
mod params;
mod provider;
mod refusals;
mod remove;
mod subscription;
mod telemetry;
pub use telemetry::ensure_managed_claude_status_line;
#[cfg(test)]
mod tests;

/// `accountFolder`: the folder an account's agent keeps its state in, if it has one.
#[must_use]
pub fn account_folder(ctx: &Ctx, account: &serde_json::Value) -> Option<std::path::PathBuf> {
    model::account_folder(ctx, account)
}

/// Whether Rust can rewrite `endpoints/state.json` byte-for-byte as TypeScript
/// would; an operation that must reset a state forwards otherwise.
#[must_use]
pub fn endpoint_states_writable(ctx: &Ctx) -> bool {
    model::endpoint_states_native(ctx)
}

/// `writeEndpointState(ctx, name, {state: "not_tested"})`: a new default model
/// makes the account's saved endpoint test result stale.
///
/// # Errors
/// The state document cannot be read or written.
pub fn reset_endpoint_state(ctx: &Ctx, name: &str) -> Result<(), String> {
    model::write_endpoint_state(ctx, name, serde_json::json!({"state": "not_tested"}))
}

use crate::js::prototype_key;
use pacer_config::{
    doc::parse_value,
    strategy::{load_strategy, strategy_path},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};

pub(crate) const SETTINGS_CONFLICT: &str =
    "Your settings changed while they were being updated. Try again.";

/// TypeScript reports an unreadable or invalid strategy in its parser's words.
pub(crate) fn strategy_loads(ctx: &Ctx) -> bool {
    strategy_path(&ctx.pacer_home)
        .ok()
        .and_then(|(path, _)| std::fs::read_to_string(path).ok())
        .is_some_and(|text| parse_value(&text).is_ok())
        && load_strategy(&ctx.pacer_home).is_ok()
}

/// An input only the TypeScript core words a refusal for. With the core on it forwards and
/// this is never seen; with the core off nothing can take it, so it is refused as input.
pub(crate) fn forwarded() -> CoreError {
    if pacer_foundation::core_off::is_off() {
        return CoreError::new(
            Code::InvalidInput,
            "the account input does not match the operation's parameters",
        )
        .hint("Check the account name and the options of the request.");
    }
    CoreError::new(
        Code::Unavailable,
        "this account input requires the forwarded operation",
    )
}

fn enforcement(ctx: &Ctx) -> bool {
    ctx.env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
}

fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
    if enforcement(ctx) {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

/// Account inputs whose effects only the TypeScript core owns.
pub fn account_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    // Core off, there is no TypeScript core to take an input: the native operation refuses it
    // (a legacy `providers:` strategy as R7a, anything else as invalid input).
    if enforcement(ctx) || pacer_foundation::core_off::is_off() {
        return false;
    }
    match op {
        "account.remove" => remove::stays_forwarded(ctx, params),
        "account.add" if params::orca_requested(params) => false,
        "account.add" if params["source"] == "opencode" => !strategy_loads(ctx),
        // The core migrates a legacy strategy before it saves; the native write refuses it (R7a).
        "account.set" => params["name"].is_string() && !strategy_loads(ctx),
        "account.add" if let Some(p) = params::subscription(params) => {
            prototype_key(&p.name) || !strategy_loads(ctx)
        }
        "account.add" | "account.edit" | "account.adopt" => {
            endpoint::stays_forwarded(ctx, op, params)
        }
        // A strategy that does not load is worded by the TypeScript parser, as for the writes.
        "account.test" => params["name"].is_string() && !strategy_loads(ctx),
        "account.models" => params["name"].is_string() && !strategy_loads(ctx),
        "account.list" => account_list_ops::list_stays_forwarded(ctx, params),
        // Core-off, the service answers the headless command itself (S2.8).
        "account.signin" if pacer_foundation::core_off::is_off() => false,
        "account.signin" => account_list_ops::signin_refusal(ctx, params).is_none(),
        _ => false,
    }
}

/// The caller synchronizes endpoints and publishes `accounts`.
pub fn account_remove(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        remove::remove(ctx, &params)
    })
}

fn save<'a>(ctx: &'a Ctx, op: &'static str, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        authorize(ctx)?;
        endpoint::save(ctx, op, &params).await
    })
}

/// The message of an Orca input: the build has no Orca backend.
pub const ORCA_REFUSAL: &str = "orca not available in this build";

fn orca_refusal() -> CoreError {
    CoreError::new(Code::NotAllowed, ORCA_REFUSAL)
}

/// `account.add`: the caller synchronizes endpoints and publishes `accounts`. A Claude or Codex
/// account replies `{account: {name}}`; [`account_add_row`] swaps in its list row.
pub fn account_add(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move { account_add_bare(ctx, &params).await })
}

/// Whether an `account.add` reply still needs its list row (a Claude or Codex add).
#[must_use]
pub fn account_add_needs_row(params: &Value) -> bool {
    params::subscription(params).is_some() && !params::orca_requested(params)
}

/// Replaces a bare add reply's `account` with that account's list row, composed over `parts`.
///
/// # Errors
/// The list cannot be composed, or no longer holds the account just added.
pub async fn account_add_row(
    ctx: &Ctx,
    mut reply: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    let name = reply["account"]["name"].as_str().unwrap_or("").to_owned();
    let rows = account_list_ops::account_list(ctx, json!({}), parts).await?;
    let row = rows
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["name"] == name.as_str())
        .cloned()
        .ok_or_else(|| {
            CoreError::new(
                Code::Conflict,
                format!("account {name} was added but is no longer in the account list"),
            )
            .hint("It may have been removed since; run pacer account list.")
        })?;
    reply["account"] = row;
    Ok(reply)
}

/// `account.add` over the list parts the reply row is composed from.
pub async fn account_add_with_parts(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    let bare = account_add_bare(ctx, &params).await?;
    if account_add_needs_row(&params) {
        account_add_row(ctx, bare, parts).await
    } else {
        Ok(bare)
    }
}

/// The add itself; a Claude or Codex add replies with `{account: {name}}` until its row is added.
async fn account_add_bare(ctx: &Ctx, params: &Value) -> Result<Value, CoreError> {
    authorize(ctx)?;
    if params::orca_requested(params) {
        return Err(orca_refusal());
    }
    if params["source"] == "opencode" {
        return provider::add(ctx, params).await;
    }
    let Some(p) = params::subscription(params) else {
        return endpoint::save(ctx, "account.add", params).await;
    };
    let added = subscription::add(ctx, &p)?;
    let mut result = serde_json::Map::new();
    if let Some(migrated) = added.migrated {
        result.insert("migrated".into(), migrated);
    }
    result.insert("diff".into(), json!(added.diff));
    result.insert("account".into(), json!({"name": added.name}));
    Ok(Value::Object(result))
}

/// The caller synchronizes endpoints and publishes `accounts`.
pub fn account_edit(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    save(ctx, "account.edit", params)
}

/// The caller synchronizes endpoints and publishes `accounts`.
pub fn account_adopt(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    save(ctx, "account.adopt", params)
}

fn refuse<'a>(ctx: &'a Ctx, op: &'static str, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        authorize(ctx)?;
        Err(refusals::refusal(ctx, op, &params).unwrap_or_else(forwarded))
    })
}

pub fn account_usage_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    refuse(ctx, "account.usage.check", params)
}

/// What `account.usage.check` will do for a request nothing refuses: the account and
/// whether it runs a probe (a small Claude Code task, consent given) or reads the
/// provider's usage source.
#[derive(Debug, PartialEq, Eq)]
pub struct UsageCheckPlan {
    pub account: String,
    pub probe: bool,
}

/// `checkAccountUsage` up to `startJob`: the refusals, then the plan.
///
/// # Errors
/// What TypeScript refuses before it starts a job.
pub fn usage_check_plan(
    ctx: &Ctx,
    params: &serde_json::Value,
) -> Result<UsageCheckPlan, CoreError> {
    authorize(ctx)?;
    let Some((account, _)) = params::usage_check(params) else {
        return Err(CoreError::new(
            Code::InvalidInput,
            "account: expected a string of 1 to 128 characters",
        ));
    };
    if let Some(error) = refusals::refusal(ctx, "account.usage.check", params) {
        return Err(error);
    }
    // Without a core nothing else answers: a name only `Object.prototype` resolves is unknown, and
    // a strategy that does not load answers with `loadStrategy`'s text.
    if prototype_key(&account) {
        return Err(CoreError::new(
            Code::InvalidInput,
            format!("Unknown account {account}"),
        ));
    }
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)?;
    let a = &strategy["accounts"][account.as_str()];
    Ok(UsageCheckPlan {
        probe: a["kind"] == "claude" && a["usage"] == "quota",
        account,
    })
}

/// Discover an endpoint's models over HTTP (`GET {base}/models`).
pub fn account_models(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        net::models(ctx, &params).await
    })
}

/// Run the endpoint test task and save its state. The test task renders
/// `opencode.json` itself; the front door publishes the `accounts` change
/// (`config_writes::area`) like any account mutation.
pub fn account_test(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        let name = params::test_params(&params)
            .ok_or_else(|| CoreError::new(Code::InvalidInput, "params.name: invalid input"))?;
        net::test_endpoint(ctx, &name).await
    })
}

/// Paid overflow is an explicit account edit, with executor refusal before any write.
pub fn account_set(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        paid::set(ctx, &params)
    })
}
