//! Rendering for `pacer api` (`src/commands/api.ts:94-96`).

use serde_json::Value;

/// Human-readable `api list`: one `name\tdescription` line per operation.
pub fn list_tsv(result: &Value) -> String {
    let Some(ops) = result.get("ops").and_then(Value::as_array) else {
        return String::new();
    };
    ops.iter()
        .map(|op| {
            format!(
                "{}\t{}",
                op.get("name").and_then(Value::as_str).unwrap_or_default(),
                op.get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// JS `JSON.stringify(value, null, 2)` for compact result objects.
pub fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// JS `JSON.stringify(value)` (compact, insertion ordered).
pub fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
}
