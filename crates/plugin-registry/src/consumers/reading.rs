//! `usageReading` (`packages/protocol-schema/src/plugin/usage-protocol.ts`): unknown keys pass at every
//! layer, a known key must have its type, and an optional one may be absent but not null.
use serde_json::Value;

type Check = fn(&Value) -> bool;

fn required(value: &Value, key: &str, check: impl Fn(&Value) -> bool) -> bool {
    value.get(key).is_some_and(check)
}

fn optional(value: &Value, key: &str, check: impl Fn(&Value) -> bool) -> bool {
    value.get(key).is_none_or(check)
}

fn number_or_null(value: &Value) -> bool {
    value.is_number() || value.is_null()
}

fn list(value: &Value, check: impl Fn(&Value) -> bool) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(check))
}

fn one_of(value: &Value, names: &[&str]) -> bool {
    value.as_str().is_some_and(|name| names.contains(&name))
}

fn window(value: &Value) -> bool {
    required(value, "name", Value::is_string)
        && required(value, "usedPct", number_or_null)
        && required(value, "resetsAt", number_or_null)
        && required(value, "lengthS", Value::is_number)
        && required(value, "paced", Value::is_boolean)
        && optional(value, "stale", Value::is_boolean)
}

fn spending(value: &Value) -> bool {
    required(value, "creditsAvailable", |v| v.is_boolean() || v.is_null())
        && required(value, "creditBalance", number_or_null)
        && required(value, "paidConsumption", |v| {
            one_of(v, &["observed", "not_observed", "unknown"])
        })
}

fn state(value: &Value) -> bool {
    one_of(value, &["ready", "unavailable", "unknown"])
}

const FACTS: [&str; 8] = [
    "status-line",
    "session-log",
    "provider-cli",
    "metered",
    "reactive",
    "unmetered",
    "execution",
    "configuration",
];

fn fact(value: &Value, of: Check) -> bool {
    required(value, "id", Value::is_string)
        && required(value, "scope", |scope| {
            required(scope, "account", Value::is_string)
                && required(scope, "identity", Value::is_string)
                && ["runner", "model", "host"]
                    .iter()
                    .all(|key| optional(scope, key, Value::is_string))
        })
        && required(value, "source", |v| one_of(v, &FACTS))
        && required(value, "observedAt", number_or_null)
        && required(value, "validUntil", number_or_null)
        && required(value, "reason", Value::is_string)
        && optional(value, "budgetPolicy", Value::is_string)
        && required(value, "value", of)
}

fn evidence(value: &Value) -> bool {
    let facts = |key: &str, of: Check| required(value, key, |v| list(v, |item| fact(item, of)));
    facts("availability", state) && facts("budget", window) && facts("spending", spending)
}

pub(super) fn valid(value: &Value) -> bool {
    required(value, "windows", |v| list(v, window))
        && required(value, "capturedAt", number_or_null)
        && required(value, "stale", Value::is_boolean)
        && optional(value, "alternatives", |v| list(v, valid))
        && optional(value, "evidence", evidence)
        && optional(value, "availability", |v| {
            required(v, "state", state)
                && required(v, "reason", Value::is_string)
                && required(v, "validUntil", number_or_null)
        })
        && optional(value, "spending", spending)
        && optional(value, "source", |v| one_of(v, &FACTS[..6]))
        && optional(value, "remoteHost", Value::is_string)
        && optional(value, "error", Value::is_string)
        && optional(value, "spendUsd", Value::is_number)
}
