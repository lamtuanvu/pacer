//! Native `runner.list`, `runner.block`, `runner.unblock` and `runner.add`
//! (`src/core/runners.ts`, `src/executors/blocked.ts`, `src/exec/broken.ts`,
//! `src/core/runners-config.ts`).
//!
//! `runner.list` composes rows from `blocked.json`, `broken.json` and the live
//! provider eligibility the usage-broker bridge supplies. `runner.add` edits the
//! strategy natively. Its check job (`runner.check`, and `runner.add` without
//! `test: false`) is a job of the service that owns the job files: the Rust
//! service when the core is off (S2.7), the TypeScript service otherwise, so a
//! running core keeps those inputs forwarded. The interactive form opens a
//! terminal in TypeScript; without one the Rust service answers with the
//! command to run by hand.
#![allow(clippy::result_large_err)]
use pacer_config::{
    config_writes::{default_account, edit, ensure_migrated, move_rank, parse_runner_ref},
    doc::parse_value,
    strategy::{StrategyError, load_strategy, strategy_path},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
    fsutil::write_private,
};
use pacer_models::{Validation, validate_runner_model};
use serde_json::{Map, Value, json};

#[cfg(test)]
mod tests;

const AGENTS: [&str; 6] = ["claude-code", "codex", "cursor", "grok", "agy", "opencode"];
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
/// Shared with `account.add`: the one refusal text for Orca inputs.
pub use pacer_account_ops::ORCA_REFUSAL;
const RUNNER_HINT: &str = "Check the runner id, account and host configuration.";

pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(crate) fn authorize(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

/// `def.params.safeParse(params ?? {})` for a non-strict object schema.
pub(crate) fn params_object(params: &Value) -> Result<Map<String, Value>, CoreError> {
    match params {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(other)
        ))),
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `z.string().min(1).max(128)`, required.
fn runner_id(p: &Map<String, Value>, issues: &mut Vec<String>) -> String {
    match p.get("id") {
        Some(Value::String(id)) => {
            if id.is_empty() {
                issues.push("id: Too small: expected string to have >=1 characters".into());
            } else if units(id) > 128 {
                issues.push("id: Too big: expected string to have <=128 characters".into());
            }
            id.clone()
        }
        other => {
            issues.push(format!(
                "id: Invalid input: expected string, received {}",
                other.map_or("undefined", type_name)
            ));
            String::new()
        }
    }
}

fn optional_string(p: &Map<String, Value>, key: &str, issues: &mut Vec<String>) -> Option<String> {
    match p.get(key) {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => {
            issues.push(format!(
                "{key}: Invalid input: expected string, received {}",
                type_name(other)
            ));
            None
        }
    }
}

fn done(issues: Vec<String>) -> Result<(), CoreError> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(invalid(issues.join("; ")))
    }
}

fn strategy(ctx: &Ctx) -> Result<Value, CoreError> {
    Ok(load_strategy(&ctx.pacer_home)?)
}

/// `Object.keys(s.providers)` without the planner agent.
fn executor_ids(strategy: &Value) -> Vec<String> {
    let planner = strategy["planner"]["agent"].as_str().unwrap_or("");
    strategy["providers"]
        .as_object()
        .map(|providers| {
            providers
                .keys()
                .filter(|id| id.as_str() != planner)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn must_executor(strategy: &Value, id: &str) -> Result<(), CoreError> {
    let ids = executor_ids(strategy);
    if ids.iter().any(|known| known == id) {
        return Ok(());
    }
    Err(
        CoreError::new(Code::UnknownExecutor, format!("unknown executor {id}"))
            .hint(format!("configured: {}", ids.join(", "))),
    )
}

/// An array index key, which JavaScript objects order first.
fn index_key(key: &str) -> Option<u32> {
    let n = key.parse::<u32>().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// `JSON.stringify`: binary64 numbers and array-index keys first.
fn stringify(value: &Value, out: &mut String) {
    match value {
        Value::Number(n) => {
            let n = n.as_f64().unwrap_or(f64::NAN);
            if n.is_finite() {
                out.push_str(ryu_js::Buffer::new().format(n));
            } else {
                out.push_str("null");
            }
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
        Value::Object(fields) => {
            let mut keys: Vec<_> = fields.keys().collect();
            keys.sort_by_key(|k| index_key(k).map_or((1, 0), |n| (0, n)));
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                stringify(&fields[key], out);
            }
            out.push('}');
        }
        _ => out.push_str(&value.to_string()),
    }
}

/// `Object.entries(readJson(path) ?? {})`.
fn entries(ctx: &Ctx, name: &str) -> Vec<(String, Value)> {
    let Ok(bytes) = std::fs::read(ctx.pacer_home.join(name)) else {
        return Vec::new();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => map.into_iter().collect(),
        Ok(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        _ => Vec::new(),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64()
}

/// `readBlocked`: entries with a string reason and a null or future `until`.
fn read_blocked(ctx: &Ctx) -> Map<String, Value> {
    entries(ctx, "blocked.json")
        .into_iter()
        .filter(|(_, m)| {
            m["reason"].is_string()
                && (m.get("until") == Some(&Value::Null)
                    || number(&m["until"]).is_some_and(|until| until > ctx.now))
        })
        .collect()
}

/// `readBroken`: entries with a string reason and a future numeric `until`.
fn read_broken(ctx: &Ctx) -> Map<String, Value> {
    entries(ctx, "broken.json")
        .into_iter()
        .filter(|(_, m)| {
            m["reason"].is_string() && number(&m["until"]).is_some_and(|until| until > ctx.now)
        })
        .collect()
}

fn write_blocked(ctx: &Ctx, blocks: &Map<String, Value>) -> Result<(), CoreError> {
    let mut text = String::new();
    stringify(&Value::Object(blocks.clone()), &mut text);
    write_private(&ctx.pacer_home.join("blocked.json"), text.as_bytes())
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))
}

/// A whole number as an integer, as `JSON.stringify` spells it.
fn js_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() <= MAX_SAFE {
        json!(n as i64)
    } else {
        json!(n)
    }
}

/// `blockExecutor`'s duration: a positive count of s, m, h or d.
fn block_until(now: f64, duration: Option<&str>) -> Result<Value, CoreError> {
    let Some(duration) = duration.filter(|d| !d.is_empty()) else {
        return Ok(Value::Null);
    };
    let refuse = || invalid("duration must be a positive number followed by s, m, h or d");
    let (digits, unit) = duration.split_at(duration.len().saturating_sub(1));
    let scale = match unit {
        "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        _ => return Err(refuse()),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(refuse());
    }
    let count: f64 = digits.parse().map_err(|_| refuse())?;
    if count <= 0.0 {
        return Err(refuse());
    }
    let until = now + count * scale;
    if !until.is_finite() {
        return Err(invalid("invalid duration"));
    }
    Ok(js_number(until))
}

pub fn runner_block(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        let p = params_object(&params)?;
        let mut issues = Vec::new();
        let id = runner_id(&p, &mut issues);
        let duration = optional_string(&p, "for", &mut issues);
        let reason = optional_string(&p, "reason", &mut issues);
        done(issues)?;
        must_executor(&strategy(ctx)?, &id)?;
        let until = block_until(ctx.now, duration.as_deref())?;
        let reason = reason.unwrap_or_else(|| "Paused by user".into());
        let reason = pacer_foundation::js_semantics::js_trim(&reason);
        let mut blocks = read_blocked(ctx);
        blocks.insert(
            id,
            json!({"until": until, "reason": if reason.is_empty() { "Paused by user" } else { reason }}),
        );
        write_blocked(ctx, &blocks)?;
        Ok(json!({"ok": true}))
    })
}

pub fn runner_unblock(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        authorize(ctx)?;
        let p = params_object(&params)?;
        let mut issues = Vec::new();
        let id = runner_id(&p, &mut issues);
        done(issues)?;
        must_executor(&strategy(ctx)?, &id)?;
        let mut blocks = read_blocked(ctx);
        blocks.shift_remove(&id);
        write_blocked(ctx, &blocks)?;
        Ok(json!({"ok": true}))
    })
}

/// `eligibilityPresentation(decision, now).detail`.
fn eligibility_detail(decision: &Value) -> String {
    decision["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|reason| {
            pacer_engine::words::eligibility_reason(reason["code"].as_str().unwrap_or(""))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn row(
    id: &str,
    eligibility: Option<&Value>,
    state: &str,
    until: Option<&Value>,
    reason: Value,
) -> Value {
    let mut row = Map::new();
    row.insert("id".into(), json!(id));
    if let Some(eligibility) = eligibility {
        row.insert("eligibility".into(), eligibility.clone());
    }
    row.insert("state".into(), json!(state));
    if let Some(until) = until {
        row.insert("until".into(), until.clone());
    }
    row.insert("reason".into(), reason);
    Value::Object(row)
}

pub fn runner_list_stub(_: &Ctx, _: Value) -> OpFuture<'_> {
    Box::pin(async move {
        Err(CoreError::new(
            Code::Unavailable,
            "runner.list requires the usage broker bridge",
        ))
    })
}

/// `runners.list` over the usage-broker `providers` (`computeStatus`).
pub async fn runner_list(
    ctx: &Ctx,
    params: Value,
    parts: OpFuture<'_>,
) -> Result<Value, CoreError> {
    authorize(ctx)?;
    params_object(&params)?;
    let strategy = strategy(ctx)?;
    let blocked = read_blocked(ctx);
    let broken = read_broken(ctx);
    let parts = parts.await?;
    let providers = parts["providers"].as_array().cloned().unwrap_or_default();
    let rows = executor_ids(&strategy)
        .into_iter()
        .map(|id| {
            let provider = providers.iter().find(|p| p["id"] == id.as_str());
            let eligibility = provider.and_then(|p| p.get("eligibility"));
            if let Some(block) = blocked.get(&id) {
                return row(
                    &id,
                    eligibility,
                    "blocked",
                    block.get("until"),
                    block["reason"].clone(),
                );
            }
            if let Some(bad) = broken.get(&id) {
                return row(
                    &id,
                    eligibility,
                    "broken",
                    bad.get("until"),
                    bad["reason"].clone(),
                );
            }
            if let Some(reason) = provider
                .and_then(|p| p["brokenReason"].as_str())
                .filter(|s| !s.is_empty())
            {
                return row(
                    &id,
                    eligibility,
                    "broken",
                    Some(&Value::Null),
                    json!(reason),
                );
            }
            match eligibility {
                Some(e) if e["state"] == "ineligible" => {
                    let quota = e["reasons"]
                        .as_array()
                        .is_some_and(|r| r.iter().any(|r| r["code"] == "budget_exhausted"));
                    // The limit lasts until its last exhausted window resets, not the earliest fact deadline.
                    let reset = provider
                        .and_then(|p| p["windows"].as_array())
                        .into_iter()
                        .flatten()
                        .filter(|w| {
                            w["stale"] != true
                                && w["usedPct"]
                                    .as_f64()
                                    .is_some_and(|u| u >= pacer_engine::EXHAUSTED_PCT)
                        })
                        .map(|w| &w["resetsAt"])
                        .filter(|v| v.is_number())
                        .max_by(|a, b| {
                            a.as_f64()
                                .unwrap_or(0.0)
                                .total_cmp(&b.as_f64().unwrap_or(0.0))
                        });
                    let until = if quota { reset } else { None }.or(e.get("validUntil"));
                    row(
                        &id,
                        Some(e),
                        if quota { "exhausted" } else { "broken" },
                        until,
                        json!(eligibility_detail(e)),
                    )
                }
                _ => row(
                    &id,
                    eligibility.filter(|e| truthy(e)),
                    "ok",
                    Some(&Value::Null),
                    Value::Null,
                ),
            }
        })
        .collect::<Vec<_>>();
    Ok(Value::Array(rows))
}

/// The non-interactive `runner.add` params, when they parse (`test` may be true, false or absent).
fn add_params(params: &Value) -> Option<&Map<String, Value>> {
    let p = params.as_object()?;
    let id = |v: &Value| v.as_str().is_some_and(|s| !s.is_empty() && units(s) <= 128);
    let count = |v: &Value, min: f64| {
        v.as_f64()
            .is_some_and(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE && n >= min)
    };
    let kinds = |v: &Value| {
        v.as_array().is_some_and(|kinds| {
            !kinds.is_empty()
                && kinds.iter().all(|k| {
                    k.as_str()
                        .is_some_and(|k| pacer_lifecycle::TASK_KINDS.contains(&k))
                })
        })
    };
    let fine = p.get("test").is_none_or(Value::is_boolean)
        && p.get("agent")
            .and_then(Value::as_str)
            .is_some_and(|a| AGENTS.contains(&a))
        && ["account", "host"]
            .iter()
            .all(|key| p.get(*key).is_none_or(id))
        && p.get("model")
            .is_none_or(|m| m.as_str().is_some_and(|m| !m.is_empty()))
        && p.get("rank").is_none_or(|r| count(r, 0.0))
        && p.get("max_tasks").is_none_or(|n| count(n, 1.0))
        && p.get("kinds").is_none_or(kinds);
    fine.then_some(p)
}

/// The interactive form `{interactive: "runner-add", worktree?, request_id?}`.
fn interactive_params(params: &Value) -> bool {
    let Some(p) = params.as_object() else {
        return false;
    };
    let uuid = |v: &Value| {
        v.as_str().is_some_and(|s| {
            let b = s.as_bytes();
            b.len() == 36
                && [8, 13, 18, 23].iter().all(|&i| b[i] == b'-')
                && b.iter()
                    .enumerate()
                    .all(|(i, c)| [8, 13, 18, 23].contains(&i) || c.is_ascii_hexdigit())
        })
    };
    p.get("interactive") == Some(&json!("runner-add"))
        && p.get("worktree").is_none_or(|w| {
            w.as_str()
                .is_some_and(|w| !w.is_empty() && units(w) <= 4096)
        })
        && p.get("request_id").is_none_or(uuid)
}

/// An Orca link on `runner.add`: the interactive form for an Orca account, an `orca` key or an
/// Orca account source. Orca is not part of this build, whatever else the request holds.
fn orca_requested(params: &Value) -> bool {
    params.as_object().is_some_and(|p| {
        p.contains_key("orca")
            || p.get("source") == Some(&json!("orca"))
            || p.get("interactive") == Some(&json!("account-add-orca"))
    })
}

/// What `runner.add` refuses before it edits or starts anything: the caller policy and Orca.
///
/// # Errors
/// `not_allowed`.
pub fn add_refusal(ctx: &Ctx, params: &Value) -> Result<(), CoreError> {
    authorize(ctx)?;
    if orca_requested(params) {
        return Err(CoreError::new(Code::NotAllowed, ORCA_REFUSAL));
    }
    Ok(())
}

/// Whether a `runner.add` that parses starts a check job (`p.test !== false`).
#[must_use]
pub fn add_starts_check(params: &Value) -> bool {
    add_params(params).is_some_and(|p| p.get("test") != Some(&Value::Bool(false)))
}

/// The `runner.set` model check, which may run OpenCode discovery.
pub(crate) async fn model_check(ctx: &Ctx, strategy: &Value, id: &str, model: &str) -> Validation {
    validate_runner_model(&ctx.pacer_home, ctx.now, strategy, id, model).await
}

/// What stays with TypeScript: an Orca request never does (it is refused here), the interactive
/// form and an add that starts a check job do while the core runs (it owns the job files and the
/// terminal), params outside the schema always do, and so does an unreadable or syntactically
/// invalid strategy file: TypeScript reports it in its own parser's words.
pub fn runner_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    // With the core off nothing takes a forward: params outside the schema and a strategy file
    // TypeScript would word are refused here (`runner_add`), and the check job is the service's.
    if op != "runner.add" || orca_requested(params) || pacer_foundation::core_off::is_off() {
        return false;
    }
    if interactive_params(params) {
        return true;
    }
    match add_params(params) {
        None => true,
        Some(_) => !strategy_parses(ctx) || add_starts_check(params),
    }
}

fn strategy_parses(ctx: &Ctx) -> bool {
    strategy_path(&ctx.pacer_home)
        .ok()
        .and_then(|(path, _)| std::fs::read_to_string(path).ok())
        .is_some_and(|text| parse_value(&text).is_ok())
}

fn add_error(error: StrategyError) -> CoreError {
    let message = error.to_string();
    if message == "Your settings changed while they were being updated. Try again." {
        return CoreError::new(Code::Conflict, message).hint(RUNNER_HINT);
    }
    if message.contains(" needs a model: ") {
        return invalid(&message).hint("Choose a model, then add the agent again.");
    }
    let strategy = message.starts_with("invalid strategy ")
        || message.starts_with("bad YAML:")
        || message.contains(" at line ")
        || message.starts_with("while parsing ");
    invalid(&message).hint(if strategy {
        "Check the strategy values and retry."
    } else {
        RUNNER_HINT
    })
}

/// `missingProviderModel` (`src/core/runners-config.ts`): an OpenCode provider
/// account runs one of its provider's models; without one the edit would fail
/// validation with a message about the whole strategy.
fn missing_provider_model(account: &Value, model: Option<&str>) -> Option<String> {
    let provider = account["provider"].as_str().filter(|p| !p.is_empty())?;
    if account["source"] != "opencode" {
        return None;
    }
    let chosen = model.or_else(|| account["model"].as_str());
    (!chosen.is_some_and(|m| m.starts_with(&format!("{provider}/"))))
        .then(|| format!("choose one of {provider}'s models ({provider}/<model>)"))
}

fn refuse(message: impl Into<String>) -> StrategyError {
    StrategyError::Other(message.into())
}

fn path(parts: &[Value]) -> Vec<Value> {
    parts.to_vec()
}

/// `runnersConfig.add` without the check job: the runner declaration, its
/// routing rule and its pacing rank, in one validated strategy edit.
fn add_runner(ctx: &Ctx, p: &Map<String, Value>) -> Result<Value, StrategyError> {
    let home = &ctx.pacer_home;
    let migrated = ensure_migrated(home)?;
    let strategy = load_strategy(home)?;
    let agent = p["agent"].as_str().unwrap_or("");
    let text = |key: &str| p.get(key).and_then(Value::as_str);
    let reference = format!(
        "{agent}{}{}",
        text("account").map_or(String::new(), |a| format!("#{a}")),
        text("host").map_or(String::new(), |h| format!("@{h}"))
    );
    let (agent, named, host) =
        parse_runner_ref(&reference).ok_or_else(|| refuse("invalid runner id"))?;
    if let Some(host) = host
        && strategy["hosts"].get(host).is_none()
    {
        let names = strategy["hosts"]
            .as_object()
            .map(|hosts| hosts.keys().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        return Err(refuse(format!(
            "unknown host {host} (hosts: {})",
            if names.is_empty() { "none" } else { &names }
        )));
    }
    let default = default_account(&strategy, agent);
    let create_grok =
        reference == "grok" && default.is_none() && strategy["accounts"].get("grok").is_none();
    let default = default.or(create_grok.then_some("grok"));
    let kind = match agent {
        "claude-code" => "claude",
        "opencode" => "endpoint",
        other => other,
    };
    let account = named
        .or(default)
        .filter(|name| create_grok || strategy["accounts"][*name]["kind"] == kind)
        .ok_or_else(|| refuse("agent/account pairing not allowed or account not found"))?;
    let id = format!(
        "{agent}{}{}",
        if default == Some(account) {
            String::new()
        } else {
            format!("#{account}")
        },
        host.map_or(String::new(), |h| format!("@{h}"))
    );
    if strategy["runners"].get(&id).is_some() {
        return Err(refuse(format!("runner {id} already exists")));
    }
    if let Some(problem) = missing_provider_model(&strategy["accounts"][account], text("model")) {
        return Err(StrategyError::Other(format!(
            "{id} needs a model: {problem}"
        )));
    }
    let mut settings = Map::new();
    for key in ["model", "max_tasks", "test"] {
        if let Some(value) = p.get(key) {
            settings.insert(key.into(), value.clone());
        }
    }
    let kinds = p.get("kinds").and_then(Value::as_array);
    let rank = p.get("rank").and_then(Value::as_f64).map(|r| r as usize);
    edit(home, |doc, current| {
        let e = |error: pacer_config::doc::EditError| refuse(error.to_string());
        if create_grok {
            doc.add_mapping_entry(
                "accounts",
                "grok",
                &json!({"kind":"grok", "usage":"reactive"}),
            )
            .map_err(e)?;
        }
        doc.add_mapping_entry("runners", &id, &Value::Object(settings))
            .map_err(e)?;
        let raw = doc.get_in(&path(&[json!("routing")])).map_err(e)?;
        if !raw.as_ref().is_some_and(Value::is_array) {
            let rules: Vec<Value> = current["routing"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|rule| match rule.get("kinds") {
                    Some(kinds) if !kinds.is_null() => {
                        json!({"kinds": kinds, "executors": rule["executors"]})
                    }
                    _ => json!({"default": rule["executors"]}),
                })
                .collect();
            doc.set_in(&path(&[json!("routing")]), &json!(rules))
                .map_err(e)?;
        }
        let rules = doc
            .get_in(&path(&[json!("routing")]))
            .map_err(e)?
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let same = |rule: &Value| match kinds {
            Some(kinds) => rule["kinds"].as_array().is_some_and(|have| {
                have.len() == kinds.len() && kinds.iter().all(|k| have.contains(k))
            }),
            None => rule["default"].is_array(),
        };
        if let Some(index) = rules.iter().position(same) {
            let key = if kinds.is_some() {
                "executors"
            } else {
                "default"
            };
            let mut list = rules[index][key].as_array().cloned().unwrap_or_default();
            list.push(json!(id));
            doc.set_list(&path(&[json!("routing"), json!(index), json!(key)]), &list)
                .map_err(e)?;
        } else if let Some(kinds) = kinds {
            let at = rules
                .iter()
                .position(|rule| rule["default"].is_array())
                .unwrap_or(rules.len());
            let rule = json!({"kinds": kinds, "executors": [id]});
            let insert = json!({"kind": "insertAt", "index": at, "value": rule});
            if doc
                .replace_node(&path(&[json!("routing")]), &insert)
                .is_err()
            {
                // Flow sequences are re-rendered whole, as the TS YAML writer does.
                let mut rules = rules;
                rules.insert(at, rule);
                doc.set_in(&path(&[json!("routing")]), &json!(rules))
                    .map_err(e)?;
            }
        } else {
            let mut rules = rules;
            rules.push(json!({"default": [id]}));
            doc.set_in(&path(&[json!("routing")]), &json!(rules))
                .map_err(e)?;
        }
        if let Some(rank) = rank {
            move_rank(doc, &strategy, &id, rank)?;
        }
        Ok(())
    })?;
    let mut result = json!({"id": id});
    if let Some(migrated) = migrated {
        result["migrated"] = migrated;
    }
    Ok(result)
}

/// The command the interactive form would open in a terminal, for a person to run by hand.
fn interactive_command(ctx: &Ctx) -> String {
    let exe = ctx
        .env
        .get("PACER_BIN")
        .filter(|bin| !bin.is_empty())
        .cloned()
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "pacer".into());
    format!("{} runner add", pacer_config::host::shell_quote(&exe))
}

/// The caller performs the endpoint synchronization and the `runners`
/// publication, as for `runner.set`; the check job of an add that starts one is
/// the service's (`pacer-server`).
pub fn runner_add(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        add_refusal(ctx, &params)?;
        if interactive_params(&params) {
            // No terminal is opened here (S5); the command is what the headless fallback says.
            return Ok(
                json!({"opened": false, "target": "none", "command": interactive_command(ctx)}),
            );
        }
        let p = add_params(&params).ok_or_else(|| {
            // With the core on this never arrives (the operation forwards); core off it is a
            // fixed refusal (docs/testing/m3-sw2-divergences.md, SW2-1).
            if pacer_foundation::core_off::is_off() {
                return invalid("the runner.add params do not match the operation's schema")
                    .hint("Check the agent, account, model, rank, max_tasks and kinds.");
            }
            CoreError::new(
                Code::Unavailable,
                "runner.add params outside the schema require the forwarded operation",
            )
        })?;
        if let Some(kinds) = p.get("kinds").and_then(Value::as_array) {
            let mut seen = std::collections::HashSet::new();
            if !kinds.iter().all(|k| seen.insert(k.as_str())) {
                return Err(invalid("kinds must be a nonempty set"));
            }
        }
        add_runner(ctx, p).map_err(add_error)
    })
}
