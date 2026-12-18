//! Native `statusBrokerPartsFor` (`src/api/status-broker-bridge.ts`): the sealed
//! usage-broker parts each status op consumes, computed from `pacer-status` under
//! the same three modes — `{}` (full, read-write), `{cacheOnly:true}`
//! (read-only cache), and a `strategy.preview` `draft` which yields
//! `{current, draft}` or `{current, errors}`. Both statuses in the draft mode
//! share one readings map, so usage is read at most once per account.

use crate::compute::{Readings, StatusOptions, StatusRuntime, compute_status, status_broker_parts};
use pacer_config::{
    strategy::{StrategyError, load_strategy, parse_strategy, strategy_path},
    strategy_write::{DraftPreview, preview_draft},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Map, Value, json};
use std::{fs, path::Path, sync::Arc};

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The params of the sealed route, mirroring `src/api/status-broker-bridge.ts`:
/// a strict object with an optional `draft` and `cacheOnly`. Unknown keys and
/// values of the wrong type are refused with the text Zod produces at HEAD.
pub fn parse_params(params: &Value) -> Result<(Option<Value>, bool), CoreError> {
    let map = params.as_object().ok_or_else(|| {
        invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(params)
        ))
    })?;
    let mut cache_only = false;
    let mut draft: Option<Value> = None;
    let mut unknown: Vec<String> = Vec::new();
    for (key, value) in map {
        match key.as_str() {
            "draft" => {
                let obj = value.as_object().ok_or_else(|| {
                    invalid(format!(
                        "draft: Invalid input: expected object, received {}",
                        type_name(value)
                    ))
                })?;
                if let Some(from) = obj.get("from") {
                    let text = from.as_str().ok_or_else(|| {
                        invalid(format!(
                            "draft.from: Invalid input: expected string, received {}",
                            type_name(from)
                        ))
                    })?;
                    if text.is_empty() {
                        return Err(invalid(
                            "draft.from: Too small: expected string to have >=1 characters",
                        ));
                    }
                    if text.chars().count() > 128 {
                        return Err(invalid(
                            "draft.from: Too big: expected string to have <=128 characters",
                        ));
                    }
                }
                draft = Some(value.clone());
            }
            "cacheOnly" => {
                cache_only = value.as_bool().ok_or_else(|| {
                    invalid(format!(
                        "cacheOnly: Invalid input: expected boolean, received {}",
                        type_name(value)
                    ))
                })?;
            }
            other => unknown.push(format!("{other:?}")),
        }
    }
    if !unknown.is_empty() {
        return Err(invalid(if unknown.len() == 1 {
            format!("params: Unrecognized key: {}", unknown[0])
        } else {
            format!("params: Unrecognized keys: {}", unknown.join(", "))
        }));
    }
    Ok((draft, cache_only))
}

/// `computeStatus` for the full mode: `readOnly` follows `cacheOnly` (TypeScript
/// calls `computeStatus({...ctx, readOnly: true}, strategy, {cacheOnly: true})`).
async fn compute_full(
    ctx: &Ctx,
    strategy: &Value,
    cache_only: bool,
    planner_sign_in: bool,
    rt: &StatusRuntime,
) -> Result<Value, CoreError> {
    let opts = StatusOptions {
        read_only: cache_only,
        cache_only,
        include_planner_sign_in: planner_sign_in,
        ..Default::default()
    };
    compute_status(ctx, strategy, &opts, rt).await
}

/// `computeStatus` for one of the two draft statuses: both are read-only and
/// share one readings map, so usage is read at most once per account.
async fn compute_draft_status(
    ctx: &Ctx,
    strategy: &Value,
    cache_only: bool,
    planner_sign_in: bool,
    readings: &Arc<Readings>,
    rt: &StatusRuntime,
) -> Result<Value, CoreError> {
    let opts = StatusOptions {
        read_only: true,
        cache_only,
        include_planner_sign_in: planner_sign_in,
        readings: Some(readings.as_ref()),
        ..Default::default()
    };
    compute_status(ctx, strategy, &opts, rt).await
}

/// `loadStrategySnapshot` (`src/config/strategy.ts`): the active strategy's
/// path, name and exact source text, parsed once into the strategy every status
/// op in this request uses.
fn load_strategy_snapshot(home: &Path) -> Result<(Value, String, String, String), CoreError> {
    let (path, name) = strategy_path(home).map_err(|error| strategy_error("path", error))?;
    let text = fs::read_to_string(&path)
        .map_err(|error| invalid(format!("strategy read failed: {error}")))?;
    let strategy =
        parse_strategy(&text, &path, &name).map_err(|error| strategy_error("strategy", error))?;
    Ok((strategy, name, text, path.to_string_lossy().into_owned()))
}

fn strategy_error(kind: &str, error: StrategyError) -> CoreError {
    invalid(format!("strategy {kind} {error}"))
}

async fn full_parts(
    ctx: &Ctx,
    cache_only: bool,
    planner_sign_in: bool,
    rt: &StatusRuntime,
) -> Result<Value, CoreError> {
    let (strategy, name, text, path) = load_strategy_snapshot(&ctx.pacer_home)?;
    let status = compute_full(ctx, &strategy, cache_only, planner_sign_in, rt).await?;
    let mut parts = status_broker_parts(&status);
    parts["strategy"] = json!({"name": name, "path": path, "text": text});
    Ok(parts)
}

async fn draft_parts(
    ctx: &Ctx,
    draft: Value,
    cache_only: bool,
    planner_sign_in: bool,
    rt: &StatusRuntime,
) -> Result<Value, CoreError> {
    let current =
        load_strategy(&ctx.pacer_home).map_err(|error| strategy_error("strategy", error))?;
    let readings: Arc<Readings> = Arc::new(Readings::default());
    let current_status =
        compute_draft_status(ctx, &current, cache_only, planner_sign_in, &readings, rt).await?;
    let current_parts = status_broker_parts(&current_status);
    let reply = |draft: Option<Value>, errors: Option<Vec<Value>>| {
        let mut out = Map::new();
        out.insert("current".into(), current_parts.clone());
        if let Some(draft) = draft {
            out.insert("draft".into(), draft);
        }
        if let Some(errors) = errors {
            out.insert("errors".into(), Value::Array(errors));
        }
        Value::Object(out)
    };
    match preview_draft(&ctx.pacer_home, &draft) {
        DraftPreview::Valid { strategy, .. } => {
            let draft_status =
                compute_draft_status(ctx, &strategy, cache_only, planner_sign_in, &readings, rt)
                    .await?;
            Ok(reply(Some(status_broker_parts(&draft_status)), None))
        }
        DraftPreview::Invalid { problems, .. } => Ok(reply(
            None,
            Some(problems.into_iter().map(Value::String).collect()),
        )),
        // A base strategy only Bun reads is forwarded before this route is used;
        // keep the same `{current, errors}` shape if a caller reaches it anyway.
        DraftPreview::Unreadable => Ok(reply(
            None,
            Some(vec![Value::String(
                "the base strategy needs the forwarded operation".into(),
            )]),
        )),
    }
}

/// The reply `statusBrokerPartsFor` gives (`src/api/status-broker-bridge.ts`),
/// computed natively: `{}` is the active strategy's parts plus its snapshot,
/// `{cacheOnly:true}` is the read-only cache-only parts, and `{draft}` is
/// preview's `{current, draft}` (or `{current, errors}`) pair.
///
/// An in-process caller may add `includePlannerSignIn: true`, which TypeScript passes to
/// `computeStatus` for a conversation explanation: it is removed before the strict parse.
pub async fn broker_parts(
    ctx: &Ctx,
    mut params: Value,
    rt: &StatusRuntime,
) -> Result<Value, CoreError> {
    let planner_sign_in = params
        .as_object_mut()
        .and_then(|map| map.remove("includePlannerSignIn"))
        .is_some_and(|flag| flag == Value::Bool(true));
    let (draft, cache_only) = parse_params(&params)?;
    match draft {
        Some(draft) => draft_parts(ctx, draft, cache_only, planner_sign_in, rt).await,
        None => full_parts(ctx, cache_only, planner_sign_in, rt).await,
    }
}

/// The per-account reads of `account.list` (`accountListPart` in
/// `src/core/accounts.ts`), composed natively: `{strategy: {path, name, text},
/// accounts: [{name, signedIn, usageReading, usageState?, diagnostics, endpoint}]}`.
/// Orca labels are dropped (no Orca in this build), so no part carries a `label`.
/// One status computation feeds every row, as TypeScript does.
///
/// # Errors
/// The strategy cannot be loaded, or the status computation fails.
pub async fn account_list_parts(ctx: &Ctx, rt: &StatusRuntime) -> Result<Value, CoreError> {
    use crate::compute::Endpoints;
    use crate::{
        endpoint::endpoint_cell,
        evidence::account_scope,
        freshness::mark_freshness,
        marks::account_auth_failure,
        signin::account_sign_in,
        usage::{ReadMode, UsageReads},
    };
    // Strategy errors keep the loader's own words, as `accounts.list` reports them.
    let (path, name) = strategy_path(&ctx.pacer_home)?;
    let text = fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => CoreError::from(StrategyError::Missing(path.clone())),
        _ => invalid(format!("strategy read failed: {e}")),
    })?;
    let strategy = parse_strategy(&text, &path, &name)?;
    let (name, path) = (name, path.to_string_lossy().into_owned());
    let readings: Readings = Readings::default();
    let endpoints: Endpoints = Endpoints::default();
    let opts = StatusOptions {
        read_only: true,
        readings: Some(&readings),
        endpoints: Some(&endpoints),
        ..Default::default()
    };
    let status = compute_status(ctx, &strategy, &opts, rt).await?;
    let hosts = &strategy["hosts"];
    let planner = &strategy["planner"];
    let runners_all: Vec<Value> = strategy["runners"]
        .as_object()
        .into_iter()
        .flat_map(|runners| runners.values().cloned())
        .collect();
    let accounts: Vec<Value> = strategy["accounts"]
        .as_object()
        .into_iter()
        .flat_map(|accounts| accounts.values().cloned())
        .collect();
    // Where each account's reading lives in the usage ledger, resolved once per listing.
    let owners: Vec<(String, pacer_usage_ledger::AccountOwner)> = accounts
        .iter()
        .filter_map(|a| {
            pacer_usage_ledger::account_owners(ctx, a, hosts)
                .into_iter()
                .find(|candidate| candidate.host.is_none())
                .map(|own| (a["name"].as_str().unwrap_or("").to_owned(), own))
        })
        .collect();
    let unlinked = pacer_usage_ledger::unlinked_ledger_owners(
        ctx,
        &pacer_usage_ledger::ledger_owners_in_home(ctx),
    )
    .iter()
    .filter(|(agent, _)| *agent == pacer_usage_ledger::LedgerAgent::Claude)
    .count();
    let mut parts = Vec::with_capacity(accounts.len());
    for account in &accounts {
        let account_name = account["name"].as_str().unwrap_or("");
        let runners: Vec<Value> = runners_all
            .iter()
            .filter(|r| r["account"] == account_name)
            .cloned()
            .collect();
        let held = readings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account_name)
            .cloned();
        let reading = match held {
            Some(reading) => reading,
            None => rt
                .usage
                .read_account_usage(
                    ctx,
                    account,
                    &runners,
                    hosts,
                    ReadMode {
                        read_only: true,
                        ..ReadMode::default()
                    },
                )
                .await
                .unwrap_or_else(|e| {
                    json!({"windows": [], "capturedAt": Value::Null, "stale": false, "error": format!("{e}")})
                }),
        };
        let usage_reading = mark_freshness(&reading, ctx.now);
        let scope = account_scope(account, hosts);
        let kind = account["kind"].as_str().unwrap_or("");
        let checked: Vec<Value> = runners
            .iter()
            .filter(|r| {
                r["host"].is_null()
                    && kind != "endpoint"
                    && !(r["agent"] == planner["agent"] && r["account"] == planner["account"])
            })
            .map(|r| {
                let provider = status["providers"]
                    .as_array()
                    .and_then(|ps| ps.iter().find(|p| p["id"] == r["id"]));
                if let Some(provider) = provider.filter(|p| p.get("cliSignedIn").is_some()) {
                    return provider["cliSignedIn"].clone();
                }
                let mut run_scope = scope.clone();
                run_scope["runner"] = r["name"].clone();
                run_scope["model"] = if r["model"].is_null() {
                    json!("default")
                } else {
                    r["model"].clone()
                };
                run_scope["host"] = json!("local");
                account_sign_in(ctx, account, &run_scope)
                    .get("signedIn")
                    .cloned()
                    .unwrap_or(Value::Null)
            })
            .collect();
        let signed_in = if kind == "endpoint" {
            Value::Null
        } else if !runners.is_empty() && runners.iter().all(|r| !r["host"].is_null()) {
            if account_auth_failure(ctx, &scope) {
                json!(false)
            } else {
                Value::Null
            }
        } else if checked.iter().any(|v| *v == json!(false)) {
            json!(false)
        } else if checked.iter().any(Value::is_null) && matches!(kind, "grok" | "cursor") {
            Value::Null
        } else if !checked.is_empty() {
            json!(true)
        } else {
            match account_sign_in(ctx, account, &scope).get("signedIn") {
                Some(v) if !v.is_null() => v.clone(),
                _ if account_auth_failure(ctx, &scope) => json!(false),
                _ => Value::Null,
            }
        };
        let usage_state = status["accounts"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["name"] == account_name))
            .and_then(|row| row.get("usageState"))
            .cloned();
        // Diagnostics keep the first reading as the place clients look for the source's own word on the account.
        let observed_availability = usage_reading
            .get("availability")
            .filter(|a| !a.is_null())
            .or_else(|| {
                usage_reading["alternatives"]
                    .as_array()?
                    .iter()
                    .find_map(|r| r.get("availability").filter(|a| !a.is_null()))
            })
            .cloned();
        let mut first = usage_reading.clone();
        if let Some(availability) = observed_availability {
            first["availability"] = availability;
        }
        let mut diagnostics = vec![first];
        diagnostics.extend(
            usage_reading["alternatives"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        let held = endpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account_name)
            .cloned();
        let endpoint = match held {
            Some(endpoint) => endpoint,
            None => endpoint_cell(ctx, account, false).await,
        };
        let mut part = Map::new();
        part.insert("name".into(), json!(account_name));
        part.insert("signedIn".into(), signed_in);
        part.insert("usageReading".into(), usage_reading);
        if let Some(usage_state) = usage_state {
            part.insert("usageState".into(), usage_state);
        }
        // The kind of owner, whether another account reads the same owner (two accounts on one
        // login), and for Claude accounts how many owners report usage without belonging to any
        // account. No owner id is exposed.
        let own = owners.iter().find(|(name, _)| name == account_name);
        let shared = own.is_some_and(|(_, own)| {
            owners.iter().any(|(name, other)| {
                name != account_name && other.agent == own.agent && other.owner.id == own.owner.id
            })
        });
        let mut diagnostics = json!({"readings": diagnostics});
        diagnostics["owner"] = match own {
            Some((_, own)) => json!({"kind": own.owner.kind, "shared": shared}),
            None => Value::Null,
        };
        if kind == "claude" {
            diagnostics["unlinkedOwners"] = json!(unlinked);
        }
        part.insert("diagnostics".into(), diagnostics);
        part.insert("endpoint".into(), endpoint);
        parts.push(Value::Object(part));
    }
    Ok(json!({"strategy": {"path": path, "name": name, "text": text}, "accounts": parts}))
}

/// Re-exports for `crates/status/tests/parts.rs` (the same `pub(crate)` under
/// `testing` pattern as `compute::testing`).
pub mod testing {
    pub use super::{broker_parts, parse_params, type_name};
}
