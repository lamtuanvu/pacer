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

/// JS `JSON.stringify(value, null, indent)` for the CLI's indent-1/2 output.
pub fn pretty_indent(value: &Value, indent: usize) -> String {
    fn write(value: &Value, depth: usize, indent: usize, out: &mut String) {
        match value {
            Value::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 { out.push(','); }
                    out.push('\n');
                    out.push_str(&" ".repeat((depth + 1) * indent));
                    write(item, depth + 1, indent, out);
                }
                out.push('\n');
                out.push_str(&" ".repeat(depth * indent));
                out.push(']');
            }
            Value::Object(map) => {
                if map.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (index, (key, item)) in map.iter().enumerate() {
                    if index > 0 { out.push(','); }
                    out.push('\n');
                    out.push_str(&" ".repeat((depth + 1) * indent));
                    out.push_str(&compact(&Value::String(key.clone())));
                    out.push_str(": ");
                    write(item, depth + 1, indent, out);
                }
                out.push('\n');
                out.push_str(&" ".repeat(depth * indent));
                out.push('}');
            }
            other => out.push_str(&compact(other)),
        }
    }
    let mut out = String::new();
    write(value, 0, indent, &mut out);
    out
}
