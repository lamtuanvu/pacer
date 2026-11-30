//! Rendering for `pacer limits` (`src/cli.ts:813-833`).

use serde_json::Value;

fn age(seconds: Option<i64>) -> String {
    match seconds {
        None => "never".to_owned(),
        Some(value) if value < 3600 => format!("{}m ago", (value as f64 / 60.0).round() as i64),
        Some(value) if value < 86400 => format!("{}h ago", (value as f64 / 3600.0).round() as i64),
        Some(value) => format!("{}d ago", (value as f64 / 86400.0).round() as i64),
    }
}

/// The non-JSON `limits check` rows from a `limits.check` op reply.
pub fn check_rows(result: &str) -> String {
    let value: Value = match serde_json::from_str(result) {
        Ok(value) => value,
        Err(_) => return result.to_owned(),
    };
    let rows = value
        .get("accounts")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(rows) = rows else {
        return result.to_owned();
    };
    let lines: Vec<String> = rows
        .iter()
        .flat_map(|row| {
            let account = row.get("account").and_then(Value::as_str).unwrap_or_default();
            let kind = row.get("kind").and_then(Value::as_str).unwrap_or_default();
            let source = row.get("source").and_then(Value::as_str).unwrap_or("no data");
            let stale = if row.get("stale").and_then(Value::as_bool).unwrap_or(false) {
                " · stale"
            } else {
                ""
            };
            let verdict = row.get("verdict").and_then(Value::as_str).unwrap_or_default();
            let used = row
                .get("usedPct")
                .and_then(Value::as_f64)
                .map(|value| format!(" {}%", value.round() as i64))
                .unwrap_or_default();
            let window = row
                .get("window")
                .and_then(Value::as_str)
                .map(|value| format!(" {value}"))
                .unwrap_or_default();
            let mut lines = vec![format!(
                "{account} ({kind}) · {source} · {}{stale} · {verdict}{used}{window}",
                age(row.get("ageS").and_then(Value::as_i64))
            )];
            let detail = row
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| row.get("hint").and_then(Value::as_str));
            if let Some(detail) = detail {
                lines.push(format!("  {detail}"));
            }
            lines
        })
        .collect();
    if lines.is_empty() {
        "no accounts".to_owned()
    } else {
        lines.join("\n")
    }
}

/// The non-JSON `limits refresh` rows from a `limits.refresh` op reply.
pub fn refresh_rows(result: &Value) -> String {
    let rows = result.get("accounts").and_then(Value::as_array);
    let Some(rows) = rows else {
        return crate::api::compact(result);
    };
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let account = row.get("account").and_then(Value::as_str).unwrap_or_default();
            let outcome = row.get("outcome").and_then(Value::as_str).unwrap_or_default();
            let error = row
                .get("error")
                .and_then(Value::as_str)
                .map(|value| format!(" · {value}"))
                .unwrap_or_default();
            format!("{account}: {outcome}{error}")
        })
        .collect();
    lines.join("\n")
}
