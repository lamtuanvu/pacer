//! `messagingOverrideSchema` (`packages/protocol-schema/src/client/params/messaging-types.ts`) as
//! the Zod issues `task.delegate` reports, in schema key order. Unrecognized keys follow the
//! issues of the known keys, and an array's size check follows the issues of its items.
use super::{expected, string_issues};
use serde_json::{Map, Value};

const SAFE_MAX: f64 = 9_007_199_254_740_991.0;
const MSG_KINDS: &[&str] = &["message", "question", "answer", "report", "nudge", "close"];
const RELATIONS: &[&str] = &[
    "self",
    "parent",
    "child",
    "sibling",
    "descendant",
    "ancestor",
    "top_peer",
    "same_tree",
    "run_peer",
    "none",
];
const KIND_MATCH: &[&str] = &["human", "external", "launched", "broker", "any"];

/// How a key's value is checked.
enum Check {
    Enum(&'static [&'static str]),
    /// `z.number().int()` with an optional `.positive()`, `.min` and `.max`.
    Int {
        positive: bool,
        min: Option<f64>,
        max: Option<f64>,
    },
    Text,
    Bool,
    Relation,
    Kinds,
    Limits,
    Rules,
    Liveness,
}

const fn int(min: Option<f64>, max: Option<f64>) -> Check {
    Check::Int {
        positive: false,
        min,
        max,
    }
}
const POSITIVE: Check = Check::Int {
    positive: true,
    min: None,
    max: None,
};

const OVERRIDE: &[(&str, Check)] = &[
    ("rules", Check::Rules),
    (
        "max_turns",
        Check::Int {
            positive: true,
            min: None,
            max: Some(10000.0),
        },
    ),
    ("liveness", Check::Liveness),
];
const LIVENESS: &[(&str, Check)] = &[
    ("interval_s", int(Some(10.0), None)),
    ("max_nudges", int(Some(0.0), None)),
    ("escalate_after_s", int(Some(10.0), None)),
];
const RULE: &[(&str, Check)] = &[
    ("effect", Check::Enum(&["allow", "deny"])),
    ("from_kind", Check::Enum(KIND_MATCH)),
    ("to_kind", Check::Enum(KIND_MATCH)),
    ("from_position", Check::Enum(&["top", "child", "any"])),
    ("relation", Check::Relation),
    ("kinds", Check::Kinds),
    ("repo", Check::Text),
    ("executor", Check::Text),
    ("grant", Check::Enum(&["required", "not_required"])),
    ("limits", Check::Limits),
];
const LIMITS: &[(&str, Check)] = &[
    ("per_minute", POSITIVE),
    (
        "max_bytes",
        Check::Int {
            positive: true,
            min: None,
            max: Some(1_048_576.0),
        },
    ),
    ("confirm", Check::Bool),
];

fn options(options: &[&str]) -> String {
    options
        .iter()
        .map(|o| format!("\"{o}\""))
        .collect::<Vec<_>>()
        .join("|")
}

fn int_issues(
    name: &str,
    value: &Value,
    positive: bool,
    min: Option<f64>,
    max: Option<f64>,
    issues: &mut Vec<String>,
) {
    let Some(n) = value.as_f64() else {
        return issues.push(expected(name, "number", value));
    };
    if n.fract() != 0.0 {
        return issues.push(format!(
            "{name}: Invalid input: expected int, received number"
        ));
    }
    if n > SAFE_MAX {
        issues.push(format!(
            "{name}: Too big: expected int to be <=9007199254740991"
        ));
    }
    if n < -SAFE_MAX {
        issues.push(format!(
            "{name}: Too small: expected int to be >=-9007199254740991"
        ));
    }
    if positive && n <= 0.0 {
        issues.push(format!("{name}: Too small: expected number to be >0"));
    }
    if let Some(min) = min.filter(|min| n < *min) {
        issues.push(format!("{name}: Too small: expected number to be >={min}"));
    }
    if let Some(max) = max.filter(|max| n > *max) {
        issues.push(format!("{name}: Too big: expected number to be <={max}"));
    }
}

fn array<'a>(name: &str, value: &'a Value, issues: &mut Vec<String>) -> Option<&'a Vec<Value>> {
    let items = value.as_array();
    if items.is_none() {
        issues.push(expected(name, "array", value));
    }
    items
}

fn object_issues(name: &str, value: &Value, shape: &[(&str, Check)], issues: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return issues.push(expected(name, "object", value));
    };
    for (key, check) in shape {
        match map.get(*key) {
            Some(value) => check_issues(&format!("{name}.{key}"), value, check, issues),
            // `effect` is the one required key; a missing enum is an invalid option.
            None if *key == "effect" => {
                check_issues(&format!("{name}.{key}"), &Value::Null, check, issues)
            }
            None => {}
        }
    }
    let unknown = unrecognized(map, shape);
    match unknown.as_slice() {
        [] => {}
        [one] => issues.push(format!("{name}: Unrecognized key: {one}")),
        many => issues.push(format!("{name}: Unrecognized keys: {}", many.join(", "))),
    }
}

fn unrecognized(map: &Map<String, Value>, shape: &[(&str, Check)]) -> Vec<String> {
    map.keys()
        .filter(|key| !shape.iter().any(|(known, _)| known == key))
        .map(|key| Value::from(key.as_str()).to_string())
        .collect()
}

fn too_few(name: &str, issues: &mut Vec<String>) {
    issues.push(format!(
        "{name}: Too small: expected array to have >=1 items"
    ));
}

fn check_issues(name: &str, value: &Value, check: &Check, issues: &mut Vec<String>) {
    match check {
        Check::Enum(list) => {
            if !value.as_str().is_some_and(|text| list.contains(&text)) {
                issues.push(format!(
                    "{name}: Invalid option: expected one of {}",
                    options(list)
                ));
            }
        }
        Check::Int { positive, min, max } => int_issues(name, value, *positive, *min, *max, issues),
        Check::Text => string_issues(name, value, Some(1), None, issues),
        Check::Bool if value.is_boolean() => {}
        Check::Bool => issues.push(expected(name, "boolean", value)),
        // `z.union([z.literal("any"), z.array(z.enum(RELATIONS)).min(1)])`: an empty array is the
        // one failure Zod words itself.
        Check::Relation => match value {
            Value::String(text) if text == "any" => {}
            Value::Array(items) if items.is_empty() => too_few(name, issues),
            Value::Array(items)
                if items
                    .iter()
                    .all(|i| i.as_str().is_some_and(|r| RELATIONS.contains(&r))) => {}
            _ => issues.push(format!("{name}: Invalid input")),
        },
        Check::Kinds => {
            let Some(items) = array(name, value, issues) else {
                return;
            };
            for (index, item) in items.iter().enumerate() {
                check_issues(
                    &format!("{name}.{index}"),
                    item,
                    &Check::Enum(MSG_KINDS),
                    issues,
                );
            }
            if items.is_empty() {
                too_few(name, issues);
            }
        }
        Check::Limits => object_issues(name, value, LIMITS, issues),
        Check::Liveness => object_issues(name, value, LIVENESS, issues),
        Check::Rules => {
            let Some(items) = array(name, value, issues) else {
                return;
            };
            for (index, item) in items.iter().enumerate() {
                object_issues(&format!("{name}.{index}"), item, RULE, issues);
            }
            if items.len() > 50 {
                issues.push(format!(
                    "{name}: Too big: expected array to have <=50 items"
                ));
            }
        }
    }
}

/// The issues of a `messaging` value; `name` is the params key.
pub(super) fn issues(name: &str, value: &Value, out: &mut Vec<String>) {
    object_issues(name, value, OVERRIDE, out);
}
