//! Plugin rendering (`src/commands/plugins.ts`).

use serde_json::Value;

/// `renderPlugins` (`src/commands/plugins.ts:32-41`).
pub fn plugins(list: &Value) -> String {
    let Some(list) = list.as_array() else {
        return String::new();
    };
    let mut out = String::new();
    for item in list {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("");
        let label = item.get("label").and_then(Value::as_str).unwrap_or("");
        let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        out.push_str(&format!("{id}\t{label}\t{}\n", if enabled { "on" } else { "off" }));
    }
    out
}