//! Passive Codex observations of a host, filed in the usage ledger as remote/usage.ts does.
use pacer_foundation::Ctx;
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
    let Ok(out) = runner.run(target, &Op::CodexUsage { home }) else {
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
    let latest = rows.remove(0);
    // Filed in the usage ledger under this host's folder (ADR 0035); the reader finds it there.
    // Filing must not fail a probe that succeeded.
    let folder = pacer_usage_ledger::remote_codex_folder(host, account);
    let windows: Vec<Value> = latest["windows"]
        .as_array()
        .map(|w| w.iter().filter(|w| w["name"] != "limit").cloned().collect())
        .unwrap_or_default();
    let entry = json!({"capturedAt": latest["capturedAt"],
        "source": latest.get("source").cloned().unwrap_or_else(|| json!("session-log")), "windows": windows});
    pacer_usage_ledger::write_ledger(
        ctx,
        false,
        pacer_usage_ledger::LedgerAgent::Codex,
        &pacer_usage_ledger::codex_folder_owner(host["alias"].as_str(), &folder),
        &entry,
        false,
    );
}

#[cfg(test)]
mod tests;
