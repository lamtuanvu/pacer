//! Native `dispatch.models`, `dispatch.refresh` and `dispatch.enforcement.consent`
//! (`listDispatchModels` and `refreshObservations` in `src/dispatch/refresh.ts`,
//! `recordConsent` in `src/dispatch/certification-schedule.ts`). The model
//! inventory and the observation schema live in `pacer-dispatch`.
//!
//! `dispatch.refresh` owns its refusals, params, the unknown-runner error and the
//! backoff reply. A refresh that would run needs `computeStatus`: the caller computes it
//! (core on it stays forwarded), and [`refresh_observations`] asks the observation plugins. `dispatch.enforcement.consent`
//! forwards a schedule file Rust cannot rewrite with `JSON.stringify` bytes.
//! Callers holding a work grant never reach these handlers.
#![allow(clippy::result_large_err)]
use pacer_config::strategy::load_strategy;
use pacer_dispatch::{
    METHODS, decision_hash, is_exact, model_inventory, observation_rows, status_observations,
    stored_observations,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    fsutil::write_private,
    lock::{LockOptions, with_lock},
};
use pacer_lifecycle::AdmissionState;
use pacer_plugin_ops::consumers::{observers, provider};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::{path::PathBuf, time::Duration};

use crate::dispatch_ops::{authorize, finish, params_object, string_issues, type_name};
use crate::learning_ops::num;

type Object = Map<String, Value>;

fn internal(error: impl ToString) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

/// The request time at the TypeScript clock resolution (`Date.now() / 1000`).
pub(crate) fn now(ctx: &Ctx) -> f64 {
    (ctx.now * 1000.0).floor() / 1000.0
}

/// The context a refresh computes its status under: the clock at the resolution
/// [`refresh_observations`] reads it, so no reading is stamped after the refresh's own `now`
/// (`refreshObservations` passes one `now` to `computeStatus` and the collector).
pub fn refresh_ctx(ctx: &Ctx) -> Ctx {
    Ctx {
        now: now(ctx),
        ..ctx.clone()
    }
}

pub(crate) fn open(ctx: &Ctx) -> Result<AdmissionState, CoreError> {
    AdmissionState::open(&ctx.pacer_home).map_err(|error| internal(error.0))
}

pub fn dispatch_models(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        params_object(&params)?;
        let strategy = load_strategy(&ctx.pacer_home).map_err(internal)?;
        let now = now(ctx);
        let mut state = open(ctx)?;
        let db = state.tasks.connection().map_err(internal)?;
        let observations = stored_observations(db, now).map_err(internal)?;
        let declared = model_inventory(&strategy, &observations, now);
        let mut advertised = Vec::new();
        for o in observations
            .iter()
            .filter(|o| o["method"] == "models" && o["state"] == "known")
        {
            let models = o
                .get("value")
                .and_then(|v| v.get("models"))
                .and_then(Value::as_array);
            for model in models.into_iter().flatten() {
                let runner = &o["scope"]["runner"];
                let authorized = declared.iter().any(|d| is_exact(d, runner, &model["id"]));
                advertised.push(json!({"source": o["source"], "runner": runner, "account": o["scope"]["account"], "model": model, "authorized": authorized}));
            }
        }
        let observed = observations
            .iter()
            .map(|o| o["observedAt"].as_f64().unwrap_or(f64::NAN))
            .reduce(f64::max)
            .map_or(Value::Null, num);
        Ok(json!({"models": declared, "advertised": advertised, "observedAt": observed}))
    })
}

/// What `dispatch.refresh` does with a request.
enum Refresh {
    Reply(Result<Value, CoreError>),
    /// A refresh that reads status and observation plugins in TypeScript.
    Forward,
}

fn refresh_plan(ctx: &Ctx, params: &Value) -> Refresh {
    let checked = authorize(ctx).and_then(|()| {
        let p = params_object(params)?;
        let mut issues = Vec::new();
        if p.contains_key("runner") {
            string_issues("runner", p.get("runner"), Some(128), &mut issues);
        }
        if let Some(force) = p.get("force").filter(|f| !f.is_boolean()) {
            issues.push(format!(
                "force: Invalid input: expected boolean, received {}",
                type_name(force)
            ));
        }
        finish(issues).map(|()| p)
    });
    let p = match checked {
        Ok(p) => p,
        Err(error) => return Refresh::Reply(Err(error)),
    };
    let (Ok(strategy), Ok(mut state)) = (load_strategy(&ctx.pacer_home), open(ctx)) else {
        return Refresh::Forward;
    };
    let runner = p.get("runner").and_then(Value::as_str);
    if let Some(runner) = runner {
        let known = strategy
            .get("runners")
            .and_then(Value::as_object)
            .is_some_and(|runners| {
                runners
                    .values()
                    .any(|r| r.get("id").and_then(Value::as_str) == Some(runner))
            });
        if !known {
            return Refresh::Reply(Err(CoreError::new(Code::InvalidInput, "Unknown runner")));
        }
    }
    let previous = state.tasks.connection().ok().and_then(|db| {
        db.query_row(
            "SELECT retry_at FROM work_refresh WHERE scope=?",
            [runner.unwrap_or("all")],
            |row| row.get::<_, f64>(0),
        )
        .optional()
        .ok()
        .flatten()
    });
    match previous {
        Some(retry) if p.get("force") != Some(&Value::Bool(true)) && retry > ctx.now => {
            Refresh::Reply(Ok(
                json!({"state": "backoff", "retryAt": num(retry), "observations": 0}),
            ))
        }
        _ => Refresh::Forward,
    }
}

/// `collectObservations(ctx, [status, ...plugins], scopes)`: for each scope the status cache's rows,
/// then each observation plugin's, method by method. The plugins are asked for everything at once, and
/// each answer has `dispatch.timeoutMs`. Blocks for at most that long.
fn collect_observations(
    ctx: &Ctx,
    strategy: &Value,
    status: &Value,
    scopes: &[Value],
    now: f64,
) -> Result<Vec<Object>, CoreError> {
    let plugins = provider(&ctx.pacer_home);
    let ids = match &plugins {
        Some(plugins) => observers(&plugins.entries(ctx)?),
        None => Vec::new(),
    };
    let mut asks = Vec::new();
    for scope in scopes {
        for id in &ids {
            for method in METHODS {
                asks.push((id.clone(), json!({"scope": scope, "method": method})));
            }
        }
    }
    let wait = strategy["dispatch"]["timeoutMs"].as_u64().unwrap_or(1000);
    let mut answers = match &plugins {
        Some(plugins) if !ids.is_empty() => plugins.observe(ctx, asks, Duration::from_millis(wait)),
        _ => Vec::new(),
    }
    .into_iter();
    let mut out = Vec::new();
    for scope in scopes {
        out.extend(status_observations(
            status,
            std::slice::from_ref(scope),
            now,
        ));
        for id in &ids {
            let source = format!("plugin:{id}");
            for method in METHODS {
                // Whatever source a row names, it is this plugin's.
                let mut answer = answers.next().flatten();
                for row in answer.iter_mut().filter_map(Value::as_array_mut).flatten() {
                    if let Some(row) = row.as_object_mut() {
                        row.insert("source".into(), json!(source));
                    }
                }
                let rows = observation_rows(&source, scope, method, answer.as_ref(), now);
                out.extend(rows);
            }
        }
    }
    Ok(out)
}

/// `refreshObservations` (`src/dispatch/refresh.ts:19-45`) over a status the caller computed:
/// the observations loop passes the service's cached status. Writes the known observations and
/// the backoff row in one immediate transaction. Blocks while the observation plugins answer.
pub fn refresh_observations(
    ctx: &Ctx,
    status: &Value,
    runner: Option<&str>,
    force: bool,
) -> Result<Value, CoreError> {
    let strategy = load_strategy(&ctx.pacer_home).map_err(internal)?;
    let now = now(ctx);
    let mut scopes: Vec<Value> = Vec::new();
    let inventory = model_inventory(&strategy, &[], now);
    for r in strategy
        .get("runners")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|runners| runners.values())
        .filter(|r| runner.is_none() || r.get("id").and_then(Value::as_str) == runner)
    {
        scopes.push(json!({"runner": r["id"], "account": r["account"]}));
        for m in inventory.iter().filter(|m| m.get("runner") == r.get("id")) {
            scopes
                .push(json!({"runner": r["id"], "account": r["account"], "binding": m["binding"]}));
        }
    }
    if runner.is_some() && scopes.is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "Unknown runner"));
    }
    let key = runner.unwrap_or("all");
    let mut state = open(ctx)?;
    let db = state.tasks.connection().map_err(internal)?;
    let previous: Option<(f64, i64)> = db
        .query_row(
            "SELECT retry_at, failures FROM work_refresh WHERE scope=?",
            [key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(internal)?;
    if let Some((retry, _)) = previous
        && !force
        && retry > now
    {
        return Ok(json!({"state": "backoff", "retryAt": num(retry), "observations": 0}));
    }
    // Installed plugins may take a second: nothing is held open while they are asked.
    drop(state);
    let observations = collect_observations(ctx, &strategy, status, &scopes, now)?;
    let mut state = open(ctx)?;
    let db = state.tasks.connection().map_err(internal)?;
    let errors = observations
        .iter()
        .filter(|o| o["state"] == "error")
        .count();
    let known = observations
        .iter()
        .filter(|o| o["state"] == "known")
        .count();
    let failures = if errors > 0 {
        (previous.map_or(0, |(_, f)| f) + 1).min(8)
    } else {
        0
    };
    let retry_at = now
        + if failures > 0 {
            (30.0 * 2f64.powi(failures as i32)).min(3600.0)
        } else {
            60.0
        };
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)
        .map_err(internal)?;
    for o in observations.iter().filter(|o| o["state"] == "known") {
        let text = Value::Object(o.clone()).to_string();
        if text.len() > 256 * 1024 {
            continue;
        }
        let id = decision_hash(
            &json!({"source": o["source"], "scope": o["scope"], "method": o["method"]}),
        );
        tx.execute(
            "INSERT OR REPLACE INTO work_observations(id,at,data) VALUES(?,?,?)",
            rusqlite::params![id, o["observedAt"].as_f64().unwrap_or(now), text],
        )
        .map_err(internal)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO work_refresh(scope,attempted,retry_at,failures) VALUES(?,?,?,?)",
        rusqlite::params![key, now, retry_at, failures],
    )
    .map_err(internal)?;
    tx.commit().map_err(internal)?;
    Ok(json!({
        "state": if errors > 0 { "partial" } else { "ok" },
        "observations": observations.len(), "known": known, "errors": errors, "retryAt": num(retry_at),
    }))
}

/// What a service that can compute status does with `dispatch.refresh`.
pub enum RefreshStep {
    /// Answered without reading status (refusals, the backoff).
    Done(Result<Value, CoreError>),
    /// The caller computes status and calls [`refresh_observations`].
    NeedsStatus { runner: Option<String>, force: bool },
}

/// `dispatch.refresh` up to the status read (S1.J: the core-off service computes it).
pub fn refresh_step(ctx: &Ctx, params: &Value) -> RefreshStep {
    match refresh_plan(ctx, params) {
        Refresh::Reply(reply) => RefreshStep::Done(reply),
        Refresh::Forward => {
            let p = params.as_object();
            RefreshStep::NeedsStatus {
                runner: p
                    .and_then(|p| p.get("runner"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                force: p.and_then(|p| p.get("force")) == Some(&Value::Bool(true)),
            }
        }
    }
}

pub fn dispatch_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        match refresh_plan(ctx, &params) {
            Refresh::Reply(reply) => reply,
            Refresh::Forward => Err(CoreError::new(
                Code::Unavailable,
                "The observation backoff ended while the refresh was being routed",
            )
            .hint("Try again.")),
        }
    })
}

fn schedule_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home
        .join("state")
        .join("certification-schedule.json")
}

/// `readScheduleState` as TypeScript reads it (`readJson` answers null for any file it cannot
/// read or parse): such a file, or JSON that is not an object, holds nothing. `consent` is
/// spread into a new object, so a string spreads its characters, an array its elements and any
/// other value that is not an object nothing.
pub(crate) fn read_schedule_js(ctx: &Ctx) -> (Object, Value) {
    let stored = std::fs::read(schedule_path(ctx))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let Some(Value::Object(stored)) = stored else {
        return (Object::new(), json!({}));
    };
    let consent = match stored.get("consent") {
        Some(Value::Object(consent)) => consent.clone(),
        Some(Value::String(text)) => text
            .encode_utf16()
            .enumerate()
            .map(|(i, unit)| (i.to_string(), json!(String::from_utf16_lossy(&[unit]))))
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| (i.to_string(), item.clone()))
            .collect(),
        _ => Object::new(),
    };
    let attempts = match stored.get("attempts") {
        None | Some(Value::Null) => json!({}),
        Some(attempts) => attempts.clone(),
    };
    (consent, attempts)
}

/// `JSON.stringify`: ECMAScript numbers and integer-index keys first.
fn stringify(value: &Value, out: &mut String) {
    fn index(key: &str) -> Option<u32> {
        key.parse::<u32>()
            .ok()
            .filter(|n| *n != u32::MAX && n.to_string() == key)
    }
    match value {
        Value::Number(n) => {
            out.push_str(ryu_js::Buffer::new().format(n.as_f64().unwrap_or(f64::NAN)))
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                stringify(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by_key(|key| index(key).map_or((1, 0), |n| (0, n)));
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                stringify(&map[key], out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

pub fn dispatch_enforcement_consent(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        let p = params_object(&params)?;
        let mut issues = Vec::new();
        string_issues("account", p.get("account"), Some(128), &mut issues);
        if !p.get("granted").is_some_and(Value::is_boolean) {
            issues.push(format!(
                "granted: Invalid input: expected boolean, received {}",
                p.get("granted").map_or("undefined", type_name)
            ));
        }
        finish(issues)?;
        let account = p["account"].as_str().unwrap_or_default();
        let answer = if p["granted"] == true {
            "granted"
        } else {
            "declined"
        };
        let options = LockOptions {
            timeout: Duration::from_secs(10),
            stale: Duration::from_secs(30),
        };
        with_lock(ctx, "certification-schedule", options, || {
            let (mut consent, attempts) = read_schedule_js(ctx);
            consent.insert(account.into(), json!(answer));
            let mut text = String::new();
            stringify(
                &json!({"consent": consent, "attempts": attempts}),
                &mut text,
            );
            write_private(&schedule_path(ctx), text.as_bytes()).map_err(internal)
        })
        .map_err(internal)??;
        Ok(json!({"account": account, "consent": answer}))
    })
}

#[cfg(test)]
#[path = "planning_ops/tests.rs"]
mod tests;
