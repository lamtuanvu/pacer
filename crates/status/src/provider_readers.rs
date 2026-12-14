//! Usage readers that spawn a provider command (S2.2): Codex live rate limits through
//! `codex app-server`, the Ark CLI coding-plan reader and the metered `opencode stats` reader.
//! Ports of `plugins/pacer-usage/{codex-live,byteplus,metered}.ts` plus the `cachedFetch` of
//! `src/usage/cache.ts`. Each command has a fixed argument vector and timeout (SEC-5).
//!
//! Differences from the plugin: a read in read-only mode never spawns (a stale cache stays
//! stale with the reason; a live Codex read falls back to the session logs), where the plugin
//! spawned and only skipped the cache write (design S2.2 scenario 5).

use crate::provider_proc::{Call, Exchange, READER_LIMIT, RETAINED, minimal_environment, run};
use crate::readers::{AdapterError, ReadRequest, UsageReader, empty, number, parse_ts, to_num};
use crate::usage_spec::NETWORK_ENV;
use chrono::{DateTime, Months, Utc};
use pacer_foundation::fsutil::{read_json, write_json_atomic};
use serde_json::{Value, json};
use std::{collections::HashMap, path::PathBuf, time::Duration};

const CODEX_ARGV: &[&str] = &["codex", "-s", "read-only", "-a", "never", "app-server"];
const CODEX_REQUEST: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"pacer","version":"1"},"capabilities":{}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}"#,
    "\n",
);
const CODEX_STDOUT_CAP: usize = 64_000;
const ARK_KEY: &str = "arkcli-usage-plan";
const ARK_ARGV: &[&str] = &["arkcli", "usage", "plan", "--product", "coding-plan"];
const METERED_KEY: &str = "opencode-stats-7d-cost";
const METERED_ARGV: &[&str] = &[
    "opencode",
    "stats",
    "--standalone",
    "--models",
    "--cost",
    "--json",
    "--days",
    "7",
];

fn obj(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object()
}

/// A cached provider answer: `cachedFetch`'s result.
struct Cached {
    value: Option<Value>,
    captured_at: Option<f64>,
    stale: bool,
    error: Option<String>,
}

/// `cachedFetch`: a hit younger than `ttl` skips the fetch; a failed fetch gives a hit younger
/// than `max_stale` flagged stale. Read-only never fetches or writes.
#[allow(clippy::too_many_arguments)]
fn cached_fetch(
    path: &std::path::Path,
    ttl: f64,
    max_stale: f64,
    now: f64,
    refresh: bool,
    read_only: bool,
    fetch: impl FnOnce() -> Result<Value, String>,
) -> Cached {
    let hit = read_json::<Value>(path).and_then(|file| {
        let at = file.get("capturedAt")?.as_f64()?;
        Some((at, file.get("value").cloned().unwrap_or(Value::Null)))
    });
    if !refresh
        && let Some((at, value)) = &hit
        && now >= *at
        && now - at < ttl
    {
        return Cached {
            value: Some(value.clone()),
            captured_at: Some(*at),
            stale: false,
            error: None,
        };
    }
    let failure = if read_only {
        Err("not refreshed in read-only mode".to_string())
    } else {
        // As `cachedFetch`: a value that cannot be saved is a failed read.
        fetch().and_then(|value| {
            write_json_atomic(path, &json!({"capturedAt": number(now), "value": value}))
                .map(|()| value)
                .map_err(|e| format!("cannot save the usage cache: {e}"))
        })
    };
    match failure {
        Ok(value) => Cached {
            value: Some(value),
            captured_at: Some(now),
            stale: false,
            error: None,
        },
        Err(error) => match hit {
            Some((at, value)) if now >= at && now - at < max_stale => Cached {
                value: Some(value),
                captured_at: Some(at),
                stale: true,
                error: Some(error),
            },
            _ => Cached {
                value: None,
                captured_at: None,
                stale: false,
                error: Some(error),
            },
        },
    }
}

/// One provider command to a JSON answer, for the cache fetchers.
fn run_json(
    request: &ReadRequest<'_>,
    argv: &[&str],
    timeout_ms: u64,
    label: &str,
) -> Result<Value, String> {
    let program = argv[0];
    let env = minimal_environment(&request.ctx.env, program);
    let output = run(
        request.ctx,
        Call {
            argv,
            env,
            timeout: Duration::from_millis(timeout_ms),
            exchange: None,
        },
    );
    let Some(output) = output else {
        return Err(format!("{label} exited 127: {program} not found"));
    };
    if output.too_large {
        return Err("provider output exceeds per-stream limit".to_string());
    }
    if output.refused {
        return Err(READER_LIMIT.to_string());
    }
    if output.retained {
        return Err(RETAINED.to_string());
    }
    // A command stopped at its timeout is a failure whatever it printed or exited with.
    if output.timed_out || output.code != 0 {
        let stderr: String = output.stderr.trim().chars().take(200).collect();
        let code = if output.timed_out && output.code == 0 {
            1
        } else {
            output.code
        };
        return Err(format!("{label} exited {code}: {stderr}"));
    }
    serde_json::from_str(&output.stdout).map_err(|e| format!("{label} gave invalid JSON: {e}"))
}

fn cache_path(request: &ReadRequest<'_>, key: &str) -> PathBuf {
    request
        .ctx
        .pacer_home
        .join("cache")
        .join(format!("{key}.json"))
}

fn flag(params: &Value, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// JavaScript truthiness of a configured limit.
fn truthy_limit(value: Option<&Value>) -> Option<f64> {
    to_num(value).filter(|v| *v != 0.0)
}

// ---- Codex live ---------------------------------------------------------------------------

/// One `account/rateLimits/read` window; `None` when it is not a usable window.
fn live_window(value: Option<&Value>) -> Option<Value> {
    let value = obj(value?)?;
    let used = value.get("usedPercent")?.as_f64()?;
    if !used.is_finite() || !(0.0..=100.0).contains(&used) {
        return None;
    }
    let minutes = value.get("windowDurationMins")?.as_f64()?;
    if !minutes.is_finite() || minutes <= 0.0 {
        return None;
    }
    let resets = value
        .get("resetsAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());
    Some(json!({
        "name": if minutes >= 10080.0 { "weekly".to_string() } else { format!("{}h", (minutes / 60.0).round()) },
        "usedPct": number(used),
        "resetsAt": resets.map_or(Value::Null, number),
        "lengthS": number(minutes * 60.0),
        "paced": minutes >= 1440.0,
    }))
}

fn stale_error(error: &str) -> Value {
    json!({"windows": [], "capturedAt": null, "stale": true, "error": error})
}

fn is_rate_limit_answer(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|v| v.get("id") == Some(&json!(2)))
}

/// `readCodexLive`: the fixed read-only `app-server` exchange.
pub fn read_codex_live(request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
    read_codex_live_within(request, Duration::from_millis(10_000))
}

fn read_codex_live_within(
    request: &ReadRequest<'_>,
    timeout: Duration,
) -> Result<Value, AdapterError> {
    let Some(home) = request.account_home else {
        return Ok(stale_error("Codex usage request failed"));
    };
    let ctx = request.ctx;
    let mut env: HashMap<String, String> = ["HOME", "PATH", "TMPDIR", "LANG", "XDG_CONFIG_HOME"]
        .iter()
        .chain(NETWORK_ENV)
        .filter_map(|key| ctx.env.get(*key).map(|v| (key.to_string(), v.clone())))
        .collect();
    env.insert("CODEX_HOME".into(), home.to_string());
    let output = run(
        ctx,
        Call {
            argv: CODEX_ARGV,
            env,
            timeout,
            exchange: Some(Exchange {
                request: CODEX_REQUEST,
                answered: is_rate_limit_answer,
                stdout_cap: CODEX_STDOUT_CAP,
            }),
        },
    );
    let Some(output) = output else {
        return Ok(stale_error("Codex usage request failed"));
    };
    if output.too_large {
        return Err(AdapterError(
            "provider output exceeds per-stream limit".into(),
        ));
    }
    if output.refused {
        return Err(AdapterError(READER_LIMIT.into()));
    }
    if output.retained {
        return Err(AdapterError(RETAINED.into()));
    }
    if output.timed_out {
        return Ok(stale_error("Codex usage request timed out"));
    }
    if output.code != 0 {
        return Ok(stale_error("Codex usage request failed"));
    }
    let mut response: Option<Value> = None;
    for line in output.stdout.split('\n') {
        if let Ok(parsed) = serde_json::from_str::<Value>(line)
            && parsed.get("id") == Some(&json!(2))
        {
            response = Some(parsed);
        }
    }
    let Some(response) = response.filter(|r| !r.get("error").is_some_and(Value::is_object)) else {
        return Ok(stale_error("Codex usage unavailable"));
    };
    let limits = response
        .get("result")
        .and_then(|r| r.get("rateLimits"))
        .cloned()
        .unwrap_or(Value::Null);
    let windows: Vec<Value> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| live_window(limits.get(key)))
        .collect();
    if windows.is_empty() {
        return Ok(stale_error("Codex returned no quota windows"));
    }
    Ok(json!({
        "windows": windows,
        "capturedAt": number(request.now),
        "stale": false,
        "source": "provider-cli",
    }))
}

// ---- Ark CLI coding plan -------------------------------------------------------------------

/// Same wall-clock instant one calendar month earlier (UTC), clamped to month end.
fn month_before(ts: f64) -> f64 {
    let Some(at) = DateTime::<Utc>::from_timestamp_millis((ts * 1000.0).round() as i64) else {
        return ts - 30.0 * 86400.0;
    };
    at.checked_sub_months(Months::new(1))
        .map_or(ts - 30.0 * 86400.0, |d| {
            d.timestamp_millis() as f64 / 1000.0
        })
}

fn is_auth_failure(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "auth login",
        "sso sts",
        "refresh_token",
        "authentication",
        "unauthorized",
        "unauthorised",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn plan_reading(
    cached: &Cached,
    extra: impl FnOnce(&mut Value),
    state: &str,
    reason: &str,
    error: Option<String>,
) -> Value {
    let mut reading = json!({
        "windows": [],
        "capturedAt": cached.captured_at.map_or(Value::Null, number),
        "stale": cached.stale,
        "source": "provider-cli",
        "availability": {
            "state": state,
            "reason": reason,
            "validUntil": cached.captured_at.map_or(Value::Null, |at| number(at + 600.0)),
        },
    });
    if let Some(error) = error {
        reading["error"] = json!(error);
    }
    extra(&mut reading);
    reading
}

fn is_coding_plan(item: &Value) -> bool {
    item.get("product") == Some(&json!("coding-plan"))
}

/// `readByteplus`.
pub fn read_arkcli(request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
    let params = request.params;
    let cached = cached_fetch(
        &cache_path(request, ARK_KEY),
        600.0,
        6.0 * 3600.0,
        request.now,
        flag(params, "refresh"),
        flag(params, "readOnly"),
        || run_json(request, ARK_ARGV, 8000, "arkcli"),
    );
    let value = cached.value.as_ref().filter(|v| !v.is_null());
    let Some(value) = value else {
        let mut reading = empty(None);
        if let Some(error) = &cached.error {
            reading["error"] = json!(error);
        }
        return Ok(reading);
    };
    let Some(items) = value.get("items").and_then(Value::as_array) else {
        return Ok(plan_reading(
            &cached,
            |_| {},
            "unknown",
            "subscription_response_invalid",
            Some("invalid coding-plan subscription response".into()),
        ));
    };
    let subscribed = items
        .iter()
        .find(|i| is_coding_plan(i) && i.get("subscribed") == Some(&json!(true)));
    let Some(item) = subscribed else {
        if let Some(failed) = items
            .iter()
            .find(|i| is_coding_plan(i) && i.get("error").is_some_and(Value::is_string))
        {
            let auth = is_auth_failure(failed["error"].as_str().unwrap_or_default());
            return Ok(plan_reading(
                &cached,
                |_| {},
                "unknown",
                if auth {
                    "authentication_failed"
                } else {
                    "subscription_failed"
                },
                Some(
                    if auth {
                        "Ark CLI sign-in required. Run arkcli auth login."
                    } else {
                        "Could not read coding-plan subscription."
                    }
                    .into(),
                ),
            ));
        }
        let explicit = items.is_empty()
            || items
                .iter()
                .any(|i| is_coding_plan(i) && i.get("subscribed") == Some(&json!(false)));
        return Ok(plan_reading(
            &cached,
            |_| {},
            if explicit && !cached.stale {
                "unavailable"
            } else {
                "unknown"
            },
            if explicit {
                "subscription_missing"
            } else {
                "subscription_response_invalid"
            },
            Some(
                cached
                    .error
                    .clone()
                    .unwrap_or_else(|| "no active coding-plan subscription".into()),
            ),
        ));
    };
    let mut windows = Vec::new();
    for period in item
        .get("periods")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|p| p.is_object())
    {
        let used = to_num(period.get("percent")).map_or(Value::Null, number);
        let resets = parse_ts(period.get("reset_at"));
        let resets_value = resets.map_or(Value::Null, number);
        match period.get("label").and_then(Value::as_str) {
            Some("session") => windows.push(json!({"name": "5h", "usedPct": used, "resetsAt": resets_value, "lengthS": 5 * 3600, "paced": false})),
            Some("weekly") => windows.push(json!({"name": "weekly", "usedPct": used, "resetsAt": resets_value, "lengthS": 7 * 86400, "paced": true})),
            Some("monthly") => {
                let length = resets.map_or(30.0 * 86400.0, |at| at - month_before(at));
                windows.push(json!({"name": "monthly", "usedPct": used, "resetsAt": resets_value, "lengthS": number(length), "paced": true}));
            }
            _ => {}
        }
    }
    Ok(plan_reading(
        &cached,
        |reading| reading["windows"] = Value::Array(windows),
        if cached.stale { "unknown" } else { "ready" },
        "subscription_active",
        cached.error.clone(),
    ))
}

// ---- Metered opencode ----------------------------------------------------------------------

/// `readMetered`.
pub fn read_metered(request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
    let params = request.params;
    let model = params
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty());
    let Some(model) = model else {
        return Ok(empty(Some("metered usage needs a model")));
    };
    let cached = cached_fetch(
        &cache_path(request, METERED_KEY),
        300.0,
        6.0 * 3600.0,
        request.now,
        flag(params, "refresh"),
        flag(params, "readOnly"),
        || run_json(request, METERED_ARGV, 15_000, "opencode stats"),
    );
    let value = cached.value.as_ref().filter(|v| !v.is_null());
    let Some(value) = value else {
        let mut reading = empty(None);
        if let Some(error) = &cached.error {
            reading["error"] = json!(error);
        }
        return Ok(reading);
    };
    let invalid = || {
        json!({"source": "metered", "windows": [], "capturedAt": cached.captured_at.map_or(Value::Null, number),
            "stale": true, "error": "Metered usage response is incomplete"})
    };
    let Some(models) = value.get("models").and_then(Value::as_array) else {
        return Ok(invalid());
    };
    // `model.indexOf("/")`; with no slash JavaScript slices off the last character.
    let (provider_id, model_id): (String, String) = match model.find('/') {
        Some(at) => (model[..at].to_string(), model[at + 1..].to_string()),
        None => {
            let mut chars: Vec<char> = model.chars().collect();
            chars.pop();
            (chars.into_iter().collect(), model.to_string())
        }
    };
    let (mut tokens, mut cost, mut cost_known) = (0.0_f64, 0.0_f64, true);
    for entry in models {
        let Some(info) = entry.get("model").filter(|m| m.is_object()) else {
            return Ok(invalid());
        };
        if info.get("providerID") != Some(&json!(provider_id))
            || info.get("id") != Some(&json!(model_id))
        {
            continue;
        }
        let Some(counts) = entry.get("tokens").filter(|t| t.is_object()) else {
            return Ok(invalid());
        };
        let parts: Vec<Option<&Value>> = ["input", "output", "reasoning"]
            .iter()
            .map(|k| counts.get(k))
            .collect();
        let bad = parts
            .iter()
            .flatten()
            .any(|v| to_num(Some(v)).is_none_or(|n| n < 0.0));
        if bad || parts.iter().all(Option::is_none) {
            return Ok(invalid());
        }
        tokens += parts.iter().map(|p| to_num(*p).unwrap_or(0.0)).sum::<f64>();
        match to_num(entry.get("cost")) {
            Some(c) if c >= 0.0 => cost += c,
            _ => cost_known = false,
        }
    }
    let weekly_usd = truthy_limit(params.get("weeklyUsd"));
    let weekly_tokens = truthy_limit(params.get("weeklyTokens"));
    if !cost_known && (weekly_usd.is_some() || weekly_tokens.is_none()) {
        return Ok(invalid());
    }
    let week = |name: &str, used: f64, limit: f64| json!({"name": name, "usedPct": number(100.0 * used / limit), "resetsAt": null, "lengthS": 7 * 86400, "paced": false});
    let windows = match (weekly_usd, weekly_tokens) {
        (Some(limit), _) => vec![week("7d $", cost, limit)],
        (None, Some(limit)) => vec![week("7d", tokens, limit)],
        (None, None) => vec![],
    };
    let mut reading = json!({
        "source": "metered",
        "windows": windows,
        "capturedAt": cached.captured_at.map_or(Value::Null, number),
        "stale": cached.stale,
    });
    if cost_known {
        reading["spendUsd"] = number(cost);
    }
    if let Some(error) = &cached.error {
        reading["error"] = json!(error);
    }
    Ok(reading)
}

pub struct ArkcliReader;

impl UsageReader for ArkcliReader {
    fn id(&self) -> &str {
        "arkcli"
    }
    fn supports(&self, provider: &str, usage: &str) -> bool {
        provider == "arkcli" && usage == "quota"
    }
    fn read(&self, request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
        read_arkcli(request)
    }
}

pub struct MeteredReader;

impl UsageReader for MeteredReader {
    fn id(&self) -> &str {
        "metered"
    }
    fn supports(&self, _: &str, usage: &str) -> bool {
        usage == "metered"
    }
    fn read(&self, request: &ReadRequest<'_>) -> Result<Value, AdapterError> {
        read_metered(request)
    }
}

#[cfg(test)]
mod tests;
