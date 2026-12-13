//! Found-machine prompt policy over the state document (`src/discovery/policy.ts`, `prune`
//! in `src/discovery/state.ts`).
use serde_json::{Map, Value, json};

/// Later silences a machine for 7 days.
pub const SILENCE_LATER_S: i64 = 7 * 24 * 3600;
pub const PROMPTS_PER_HOUR: usize = 3;
/// SEC-16: untrusted senders control what is seen, so the list is bounded and old entries expire.
pub const SEEN_MAX: usize = 256;
pub const SEEN_EXPIRE_S: i64 = 30 * 24 * 3600;
const PROMPT_KEEP_S: i64 = 7 * 24 * 3600;

/// `^[a-z2-7]{26}$`
pub fn is_discovery_id(id: &str) -> bool {
    id.len() == 26
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

fn num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// Silenced forever, or until a time still ahead.
pub fn is_silenced(silenced: &Map<String, Value>, id: &str, now: f64) -> bool {
    match silenced.get(id) {
        Some(Value::String(v)) => v == "forever",
        Some(Value::Number(v)) => v.as_f64().is_some_and(|v| v > now),
        _ => false,
    }
}

/// One prompt per discovery id per silence period: a machine is offered when first seen, and
/// again once its last prompt is older than a Later silence and it is not silenced.
pub fn prompt_due(
    silenced: &Map<String, Value>,
    id: &str,
    prompted_at: Option<f64>,
    now: f64,
) -> bool {
    prompted_at.is_none_or(|at| at <= now - SILENCE_LATER_S as f64)
        && !is_silenced(silenced, id, now)
}

/// Records the prompt and returns true when fewer than three were shown in the last hour.
pub fn take_prompt(doc: &mut Map<String, Value>, now: f64) -> bool {
    let mut prompts: Vec<Value> = doc
        .get("prompts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|t| t.as_f64().is_some_and(|t| t > now - 3600.0))
        .cloned()
        .collect();
    let allowed = prompts.len() < PROMPTS_PER_HOUR;
    if allowed {
        prompts.push(json!(now as i64));
    }
    doc.insert("prompts".into(), Value::Array(prompts));
    allowed
}

/// Drops machines not seen for 30 days, then evicts the least recently seen beyond `SEEN_MAX`.
/// Machines prompted within the last 7 days and silenced machines are kept while they are recent.
pub fn prune_seen(doc: &mut Map<String, Value>, now: f64) {
    let silenced = doc
        .get("silenced")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let Some(seen) = doc.get_mut("seen").and_then(Value::as_object_mut) else {
        return;
    };
    let last = |x: &Value| num(x.get("lastSeen")).unwrap_or(0.0);
    seen.retain(|_, x| last(x) > now - SEEN_EXPIRE_S as f64);
    if seen.len() <= SEEN_MAX {
        return;
    }
    let kept = |id: &str, x: &Value| {
        num(x.get("promptedAt")).is_some_and(|at| at > now - PROMPT_KEEP_S as f64)
            || silenced.contains_key(id)
    };
    let mut evictable: Vec<(String, f64)> = seen
        .iter()
        .filter(|(id, x)| !kept(id, x))
        .map(|(id, x)| (id.clone(), last(x)))
        .collect();
    evictable.sort_by(|a, b| a.1.total_cmp(&b.1));
    let excess = seen.len() - SEEN_MAX;
    for (id, _) in evictable.into_iter().take(excess) {
        seen.shift_remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn at_most_three_prompts_an_hour() {
        let mut doc = map(json!({"prompts": [100, 200]}));
        assert!(take_prompt(&mut doc, 300.0));
        assert!(!take_prompt(&mut doc, 301.0));
        assert!(
            take_prompt(&mut doc, 3_900.0),
            "the first two are an hour old"
        );
        assert_eq!(doc["prompts"], json!([3900]));
    }

    #[test]
    fn a_machine_is_offered_once_per_silence_period() {
        let silenced = map(json!({"a": "forever", "b": 5000}));
        assert!(!prompt_due(&silenced, "a", None, 1000.0));
        assert!(!prompt_due(&silenced, "b", None, 1000.0));
        assert!(prompt_due(&silenced, "b", None, 6000.0));
        assert!(!prompt_due(&silenced, "c", Some(1000.0), 1000.0 + 1.0));
        assert!(prompt_due(
            &silenced,
            "c",
            Some(1000.0),
            1000.0 + SILENCE_LATER_S as f64
        ));
    }

    #[test]
    fn old_machines_expire_and_the_oldest_unprompted_are_evicted_past_the_bound() {
        let now = 10_000_000.0;
        let mut seen = Map::new();
        for n in 0..(SEEN_MAX + 2) {
            seen.insert(format!("m{n}"), json!({"lastSeen": now - 100.0 + n as f64}));
        }
        seen.insert(
            "stale".into(),
            json!({"lastSeen": now - SEEN_EXPIRE_S as f64 - 1.0}),
        );
        seen.insert(
            "open".into(),
            json!({"lastSeen": now - 1000.0, "promptedAt": now - 5.0}),
        );
        let mut doc = map(json!({"silenced": {}}));
        doc.insert("seen".into(), Value::Object(seen));
        prune_seen(&mut doc, now);
        let seen = doc["seen"].as_object().cloned().unwrap_or_default();
        assert_eq!(seen.len(), SEEN_MAX);
        assert!(!seen.contains_key("stale"));
        assert!(seen.contains_key("open"), "an open prompt is kept");
        assert!(!seen.contains_key("m0") && !seen.contains_key("m1") && !seen.contains_key("m2"));
    }
}
