//! Passive Codex observations have the same cache identity and source pin as remote/usage.ts.
use pacer_foundation::{
    Ctx,
    fsutil::{read_json, write_json_atomic},
};
use pacer_ssh::{HostTarget, Op, management::HostRunner};
use serde_json::{Value, json};
fn timestamp(value: &Value) -> Option<f64> {
    let seconds = |v: f64| if v > 1e12 { v / 1000.0 } else { v };
    if let Some(value) = value.as_f64() {
        return value.is_finite().then(|| seconds(value));
    }
    let text = value.as_str()?.trim();
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let mut parts = unsigned.split('.');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some_and(digits)
        && parts.next().is_none_or(digits)
        && parts.next().is_none()
        && let Ok(value) = text.parse::<f64>()
    {
        return value.is_finite().then(|| seconds(value));
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|v| v.timestamp_millis() as f64 / 1000.0)
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
                .map(|v| v.and_utc().timestamp() as f64)
        })
}
fn limits(root: &Value) -> Option<&Value> {
    let mut stack = vec![root];
    while let Some(v) = stack.pop() {
        match v {
            Value::Array(a) => stack.extend(a),
            Value::Object(o) => {
                if let Some(r) = o.get("rate_limits").filter(|r| r.is_object())
                    && (!r["primary"].is_null() || r["secondary"].is_object())
                {
                    return Some(r);
                }
                stack.extend(o.values());
            }
            _ => {}
        }
    }
    None
}
fn number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite())
}
fn reading(event: &Value) -> Option<Value> {
    let rl = limits(event)?;
    let at = timestamp(&event["timestamp"])?;
    let windows = ["primary","secondary"].into_iter().filter_map(|key| {
        let w = rl.get(key).filter(|v|v.is_object())?;
        let minutes = number(&w["window_minutes"]).unwrap_or(10080.0);
        if minutes <= 0.0 {return None;}
        let resets = timestamp(&w["resets_at"]).or_else(|| number(&w["resets_in_seconds"]).map(|v|at+v));
        Some(json!({"name":if minutes >= 10080.0 {"weekly".into()} else {format!("{}h",(minutes/60.0).round())},
            "usedPct":number(&w["used_percent"]),"resetsAt":resets,"lengthS":minutes*60.0,"paced":minutes>=1440.0}))
    }).collect::<Vec<_>>();
    let mut result =
        json!({"windows":windows,"capturedAt":at,"stale":false,"source":"session-log"});
    if rl["credits"].is_object() {
        let balance = &rl["credits"]["balance"];
        let balance = number(balance).or_else(|| {
            balance
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| s.parse::<f64>().ok())
        });
        result["spending"] = json!({"creditsAvailable":rl["credits"]["has_credits"].as_bool(),"creditBalance":balance,"paidConsumption":"unknown"});
    }
    Some(result)
}
pub(crate) fn probe(
    ctx: &Ctx,
    host: &Value,
    account: &Value,
    runner: &dyn HostRunner,
    target: &HostTarget,
) {
    let name = account["name"].as_str().unwrap_or("");
    if account["kind"] != "codex" || name.is_empty() {
        return;
    }
    let home = host["accounts"][name]["home"].as_str().map(str::to_owned);
    let Ok(out) = runner.run(target, &Op::CodexUsage { home: home.clone() }) else {
        return;
    };
    if !out.ok() {
        return;
    }
    let mut rows = out
        .stdout
        .split_inclusive('\n')
        .filter(|l| l.ends_with('\n'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| reading(&v))
        .filter(|v| v["capturedAt"].as_f64().is_some_and(|at| at <= ctx.now))
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        b["capturedAt"]
            .as_f64()
            .partial_cmp(&a["capturedAt"].as_f64())
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    if rows.is_empty() {
        return;
    }
    let mut latest = rows.remove(0);
    latest["remoteHost"] = host["alias"].clone();
    latest["alternatives"] = rows.into();
    let path = ctx
        .pacer_home
        .join("cache/remote-usage")
        .join(format!("{name}.json"));
    let identity = pacer_config::evidence::evidence_identity(account, &json!({}));
    let source = json!([host["alias"], host["ssh"], home]).to_string();
    let previous: Value = read_json(&path).unwrap_or(Value::Null);
    if previous["version"] == 3
        && previous["identity"] == identity
        && previous["reading"]["windows"].is_array()
        && previous["reading"]["remoteHost"].is_string()
        && (previous["reading"]["remoteHost"] != host["alias"]
            || previous["sourceIdentity"] == source)
        && previous["reading"]["capturedAt"]
            .as_f64()
            .is_some_and(|at| at >= latest["capturedAt"].as_f64().unwrap_or(0.0))
    {
        return;
    }
    if let Err(error) = write_json_atomic(
        &path,
        &json!({"version":3,"identity":identity,"sourceIdentity":source,"reading":latest,"at":ctx.now}),
    ) {
        eprintln!("pacer: remote usage cache not saved: {error}");
    }
}

#[cfg(test)]
mod tests;
