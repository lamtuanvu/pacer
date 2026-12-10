//! Entity diffs (`entityDiff` in `src/link/pump.ts`): only rows whose value changed are
//! published, and removals come before upserts so the `counts` row stays last in the batch.
use crate::EntityRow;
use serde_json::{Map, Value, json};

/// `link/entities-seen.json`: `<kind>:<id>` to the JSON text last published.
pub type Seen = Map<String, Value>;

pub fn diff(prev: &Seen, rows: &[EntityRow]) -> (Vec<Value>, Seen) {
    let mut next = Seen::new();
    let mut upserts = Vec::new();
    let mut removals = Vec::new();
    for row in rows {
        let key = format!("{}:{}", row.kind, row.id);
        let value = row.value.to_string();
        let changed = prev.get(&key).and_then(Value::as_str) != Some(value.as_str());
        next.insert(key, json!(value));
        if changed {
            upserts.push(
                json!({"type":"entity","data":{"kind":row.kind,"id":row.id,"value":row.value}}),
            );
        }
    }
    for key in prev.keys().filter(|k| !next.contains_key(*k)) {
        let (kind, id) = key.split_once(':').unwrap_or((key, ""));
        removals.push(json!({"type":"entity","data":{"kind":kind,"id":id,"removed":true}}));
    }
    removals.extend(upserts);
    (removals, next)
}

pub fn is_counts(event: &Value) -> bool {
    event["type"] == "entity" && event["data"]["kind"] == "counts"
}
