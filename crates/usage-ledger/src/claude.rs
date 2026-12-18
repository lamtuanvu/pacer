//! Claude Code's rate-limit object in pacer's window names (`claudeWindows`, `src/usage/claude.ts`),
//! and `parseTs` (`packages/view-model/src/util.ts`).

use crate::ledger::{num, opt_num};
use chrono::DateTime;
use serde_json::{Map, Value, json};

/// `parseTs`: unix seconds from unix s/ms (number or numeric string) or ISO-8601.
pub fn parse_ts(raw: Option<&Value>) -> Option<f64> {
    let secs = |v: f64| if v > 1e12 { v / 1000.0 } else { v };
    match raw? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).map(secs),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
            let unsigned = text.strip_prefix('-').unwrap_or(text);
            let mut parts = unsigned.splitn(2, '.');
            if parts.next().is_some_and(digits)
                && parts.next().is_none_or(digits)
                && let Ok(v) = text.parse::<f64>()
            {
                return Some(secs(v));
            }
            // Like `Date.parse`: RFC 3339, a date-time without a zone (local time, as in
            // JavaScript), or a bare date (UTC).
            if let Ok(d) = DateTime::parse_from_rfc3339(text) {
                return Some(d.timestamp_millis() as f64 / 1000.0);
            }
            for format in [
                "%Y-%m-%dT%H:%M:%S%.f",
                "%Y-%m-%d %H:%M:%S%.f",
                "%Y-%m-%dT%H:%M",
            ] {
                if let Ok(d) = chrono::NaiveDateTime::parse_from_str(text, format) {
                    // A time that does not exist (a clock change) is read as the instant after it.
                    let local = d.and_local_timezone(chrono::Local).earliest().or_else(|| {
                        (d + chrono::Duration::hours(1))
                            .and_local_timezone(chrono::Local)
                            .earliest()
                    });
                    return local.map(|t| t.timestamp_millis() as f64 / 1000.0);
                }
            }
            chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|d| d.and_utc().timestamp() as f64)
        }
        _ => None,
    }
}

/// Claude Code's rate-limit object in pacer's window names. A window that was not reported is left out.
pub fn claude_windows(limits: &Map<String, Value>) -> Vec<Value> {
    let mut windows = Vec::new();
    let mut add = |key: &str, name: &str, length_s: f64, paced: bool| {
        let Some(value) = limits.get(key).filter(|v| v.is_object()) else {
            return;
        };
        let used = value["used_percentage"]
            .as_f64()
            .filter(|u| u.is_finite() && *u >= 0.0);
        windows.push(json!({
            "name": name,
            "usedPct": opt_num(used),
            "resetsAt": opt_num(parse_ts(value.get("resets_at"))),
            "lengthS": num(length_s),
            "paced": paced,
        }));
    };
    add("seven_day", "weekly", 7.0 * 86400.0, true);
    add("five_hour", "5h", 5.0 * 3600.0, false);
    windows
}
