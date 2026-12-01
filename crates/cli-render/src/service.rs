//! Service rendering (`src/commands/service/cli.ts`).

use serde_json::Value;

/// `renderServiceInfo` (`src/commands/service/cli.ts`).
pub fn info(rows: &Value) -> String {
    let Some(rows) = rows.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for row in rows {
        let key = row.get("key").and_then(Value::as_str).unwrap_or("");
        let value = row.get("value").and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!("{key}: {value}\n"));
    }
    out
}