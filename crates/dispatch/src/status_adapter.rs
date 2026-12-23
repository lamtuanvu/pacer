//! `statusObservationAdapter` as `collectObservations` runs it
//! (`src/dispatch/observations.ts`). The adapter reads the cache-only status and
//! never refreshes timestamps.
use pacer_js_json::stringify;
use serde_json::{Value, json};

use crate::js::{Object, at, js_min, num, number, same_json, truthy};
use crate::observation::{METHODS, parse_observation};

/// The adapter id, which is every observation's `source`.
pub const STATUS_SOURCE: &str = "status-cache";
/// Most rows one adapter may answer for one scope and method.
const MAX_ROWS: usize = 64;

fn find<'a>(list: Option<&'a Value>, key: &str, value: Option<&Value>) -> Option<&'a Value> {
    list.and_then(Value::as_array)?
        .iter()
        .find(|item| item.get(key) == value)
}

/// `statusObservationAdapter(status).observe(ctx, scope, method)` for `health`
/// and `usage`. `Err` stands for a thrown error.
fn observe(status: &Value, scope: &Value, method: &str, now: f64) -> Result<Vec<Value>, ()> {
    if scope.get("binding").is_some() {
        return Ok(Vec::new());
    }
    let provider = find(status.get("providers"), "id", scope.get("runner"));
    let account = find(status.get("accounts"), "name", scope.get("account"));
    let observed = account
        .and_then(|a| a.get("capturedAt"))
        .filter(|v| !v.is_null())
        .or_else(|| status.get("generatedAt"));
    let observed = observed.map_or(f64::NAN, |v| number(Some(v)).unwrap_or(f64::NAN));
    let windows = provider.and_then(|p| p.get("windows"));
    let resets = windows
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|w| w.get("resetsAt") != Some(&Value::Null))
        .map(|w| number(w.get("resetsAt")).unwrap_or(f64::NAN));
    let expires =
        js_min(std::iter::once(observed + pacer_engine::OBSERVATION_EXPIRY_S as f64).chain(resets));
    let base = |state: &str| {
        json!({"source": STATUS_SOURCE, "scope": scope, "method": method,
            "observedAt": num(observed), "expiresAt": num(expires), "state": state})
    };
    let Some(provider) = provider
        .filter(|p| !truthy(p.get("stale")) && !account.is_some_and(|a| truthy(a.get("stale"))))
    else {
        return Ok(vec![base("unknown")]);
    };
    if method == "health" {
        let installed = provider.get("installed");
        let healthy = if !truthy(installed) {
            installed.cloned()
        } else {
            let reason = |key: &str| truthy(provider.get(key));
            let ineligible = provider.pointer("/eligibility/state") == Some(&json!("ineligible"));
            Some(json!(
                !reason("unavailableReason")
                    && !reason("signedOutReason")
                    && !reason("blockedReason")
                    && !reason("brokenReason")
                    && !ineligible
            ))
        };
        let mut value = Object::new();
        if let Some(healthy) = healthy {
            value.insert("healthy".into(), healthy);
        }
        let mut out = base("known");
        out["value"] = Value::Object(value);
        return Ok(vec![out]);
    }
    let all = windows.and_then(Value::as_array).ok_or(())?;
    let usable: Vec<Value> = all
        .iter()
        .filter(|w| !truthy(w.get("stale")) && !truthy(w.get("rolled")))
        .filter(|w| w.get("usedPct") != Some(&Value::Null))
        .map(|w| {
            let mut out = Object::new();
            let name = w.get("name").cloned().unwrap_or(Value::Null);
            let pool = stringify(&json!([scope.get("account").cloned(), name]));
            out.insert("pool".into(), json!(pool));
            if let Some(used) = w.get("usedPct") {
                out.insert("usedPct".into(), used.clone());
            }
            let resets = w.get("resetsAt").filter(|r| !r.is_null());
            if let Some(resets) = number(resets).filter(|r| *r > now) {
                out.insert("hoursLeft".into(), num((resets - now) / 3600.0));
            }
            Value::Object(out)
        })
        .collect();
    let captured = account
        .and_then(|a| a.get("capturedAt"))
        .is_some_and(|c| !c.is_null());
    let complete = !usable.is_empty() && usable.len() == all.len() && captured;
    let unmetered = provider.get("usage") == Some(&json!("unmetered"));
    if !unmetered && !complete {
        return Ok(vec![base("unknown")]);
    }
    let mut out = base("known");
    out["value"] = json!({"windows": usable, "unmetered": unmetered});
    Ok(vec![out])
}

/// The one row `collectObservations` gives when an adapter has no usable answer: `source`'s own row in
/// `state` at `now`.
fn empty(source: &str, scope: &Value, method: &str, state: &str, now: f64) -> Object {
    let value = json!({"source": source, "scope": scope, "method": method,
        "state": state, "observedAt": num(now), "expiresAt": num(now)});
    value.as_object().cloned().unwrap_or_default()
}

/// What `collectObservations` keeps of adapter `source`'s answer for one scope and method. `None`
/// stands for a thrown error or a timeout: like an answer that is no list, is over 64 rows or has a
/// malformed row, it is one `error` row. A row about another source, scope or method, or with
/// impossible times, is an `error` row in its place; a known one already expired is `unknown`.
pub fn observation_rows(
    source: &str,
    scope: &Value,
    method: &str,
    answer: Option<&Value>,
    now: f64,
) -> Vec<Object> {
    let error = || empty(source, scope, method, "error", now);
    let parsed: Option<Vec<Object>> = answer
        .and_then(Value::as_array)
        .filter(|rows| rows.len() <= MAX_ROWS)
        .and_then(|rows| rows.iter().map(parse_observation).collect());
    let Some(parsed) = parsed else {
        return vec![error()];
    };
    parsed
        .into_iter()
        .map(|mut o| {
            let field = |key: &str| o["scope"].get(key);
            if o["source"] != source
                || o["method"] != method
                || field("runner") != scope.get("runner")
                || field("account") != scope.get("account")
                || !same_json(field("binding"), scope.get("binding"))
                || at(&o, "observedAt") > now
                || at(&o, "expiresAt") < at(&o, "observedAt")
            {
                return error();
            }
            if at(&o, "expiresAt") <= now && o["state"] == "known" {
                o.insert("state".into(), json!("unknown"));
                o.remove("value");
            }
            o
        })
        .collect()
}

/// `collectObservations(ctx, [statusObservationAdapter(status)], scopes)`: for each
/// scope and method, `unsupported` for methods the adapter lacks, else its checked rows.
pub fn status_observations(status: &Value, scopes: &[Value], now: f64) -> Vec<Object> {
    let mut out = Vec::new();
    for scope in scopes {
        for method in METHODS {
            if !matches!(*method, "health" | "usage") {
                out.push(empty(STATUS_SOURCE, scope, method, "unsupported", now));
                continue;
            }
            let answer = observe(status, scope, method, now).ok().map(Value::Array);
            out.extend(observation_rows(
                STATUS_SOURCE,
                scope,
                method,
                answer.as_ref(),
                now,
            ));
        }
    }
    out
}
