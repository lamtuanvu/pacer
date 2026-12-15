//! The `dispatch.preview` and `dispatch.explain` params as zod parses them (`previewInputSchema`,
//! `explainInputSchema`): the input with its defaults, or the issues the schema reports, joined as
//! the operation registry joins them. This is the whole input check for a core-off service; the
//! cheaper [`super::preview_ops`] `parse` still decides what a core must keep seeing.
use crate::dispatch_ops::{enum_issues, positive_int_issues, string_issues, type_name};
use serde_json::{Map, Value, json};

type Object = Map<String, Value>;

const MIN_TIERS: &[&str] = &["small", "medium", "frontier"];
const DRAFT_KEYS: &[&str] = &["from", "set", "unset", "description"];

fn unrecognized(path: &str, map: &Object, known: &[&str], issues: &mut Vec<String>) {
    let unknown: Vec<String> = map
        .keys()
        .filter(|key| !known.contains(&key.as_str()))
        .map(|key| format!("\"{key}\""))
        .collect();
    match unknown.len() {
        0 => {}
        1 => issues.push(format!("{path}: Unrecognized key: {}", unknown[0])),
        _ => issues.push(format!("{path}: Unrecognized keys: {}", unknown.join(", "))),
    }
}

fn expected(path: &str, what: &str, value: &Value, issues: &mut Vec<String>) {
    issues.push(format!(
        "{path}: Invalid input: expected {what}, received {}",
        type_name(value)
    ));
}

fn boolean(path: &str, value: &Value, issues: &mut Vec<String>) {
    if !value.is_boolean() {
        expected(path, "boolean", value, issues);
    }
}

/// `z.array(name).max(max)`, `name` being `z.string().min(1).max(256)`.
fn names(path: &str, value: &Value, max: usize, issues: &mut Vec<String>) {
    let Some(items) = value.as_array() else {
        return expected(path, "array", value, issues);
    };
    for (index, item) in items.iter().enumerate() {
        string_issues(&format!("{path}.{index}"), Some(item), Some(256), issues);
    }
    if items.len() > max {
        issues.push(format!(
            "{path}: Too big: expected array to have <={max} items"
        ));
    }
}

fn requirements(value: &Value, issues: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return expected("requirements", "object", value, issues);
    };
    if let Some(tier) = map.get("minTier") {
        enum_issues("requirements.minTier", tier, MIN_TIERS, issues);
    }
    if let Some(tools) = map.get("tools") {
        boolean("requirements.tools", tools, issues);
    }
    if let Some(context) = map.get("context") {
        positive_int_issues("requirements.context", Some(context), issues);
    }
    unrecognized(
        "requirements",
        map,
        &["minTier", "tools", "context"],
        issues,
    );
}

fn preferences(value: &Value, issues: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return expected("preferences", "object", value, issues);
    };
    for (key, max) in [("models", 256), ("strengths", 64)] {
        if let Some(list) = map.get(key) {
            names(&format!("preferences.{key}"), list, max, issues);
        }
    }
    unrecognized("preferences", map, &["models", "strengths"], issues);
}

/// `draftSchema`; keys it does not name are stripped, not refused.
fn draft(value: &Value, issues: &mut Vec<String>) {
    let Some(map) = value.as_object() else {
        return expected("strategyDraft", "object", value, issues);
    };
    let before = issues.len();
    string_issues("strategyDraft.from", map.get("from"), Some(128), issues);
    match map.get("set") {
        None => {}
        Some(Value::Object(set)) => {
            for key in set.keys().filter(|key| key.chars().count() > 256) {
                issues.push(format!("strategyDraft.set: Invalid key in record: {key}"));
            }
        }
        Some(other) => expected("strategyDraft.set", "record", other, issues),
    }
    match map.get("unset") {
        None => {}
        Some(Value::Array(keys)) => {
            for (index, key) in keys.iter().enumerate() {
                match key.as_str() {
                    Some(text) if text.chars().count() > 256 => issues.push(format!(
                        "strategyDraft.unset.{index}: Too big: expected string to have <=256 characters"
                    )),
                    Some(_) => {}
                    None => expected(&format!("strategyDraft.unset.{index}"), "string", key, issues),
                }
            }
            if keys.len() > 256 {
                issues.push(
                    "strategyDraft.unset: Too big: expected array to have <=256 items".into(),
                );
            }
        }
        Some(other) => expected("strategyDraft.unset", "array", other, issues),
    }
    if let Some(text) = map.get("description") {
        match text.as_str() {
            Some(text) if text.chars().count() > 1000 => issues.push(
                "strategyDraft.description: Too big: expected string to have <=1000 characters"
                    .into(),
            ),
            Some(_) => {}
            None => expected("strategyDraft.description", "string", text, issues),
        }
    }
    if issues.len() == before && value.to_string().encode_utf16().count() > 64 * 1024 {
        issues.push("strategyDraft: strategyDraft exceeds 64 KiB".into());
    }
}

/// The input as zod parses it, with its defaults (`requirements`, `preferences`, and `via` for an
/// explain), or the issues the schema reports in its key order.
pub(crate) fn validate(explain: bool, params: &Value) -> Result<Object, Vec<String>> {
    let given = match params {
        Value::Null => Object::new(),
        Value::Object(map) => map.clone(),
        other => {
            return Err(vec![format!(
                "params: Invalid input: expected object, received {}",
                type_name(other)
            )]);
        }
    };
    let mut issues = Vec::new();
    let goal_max = if explain { 20_000 } else { 8_000 };
    string_issues("repo", given.get("repo"), Some(4096), &mut issues);
    string_issues("goal", given.get("goal"), Some(goal_max), &mut issues);
    let text = |key: &str, max: usize, issues: &mut Vec<String>| {
        if let Some(value) = given.get(key) {
            string_issues(key, Some(value), Some(max), issues);
        }
    };
    text("kind", 256, &mut issues);
    if explain {
        text("executor", 128, &mut issues);
    }
    text("model", 256, &mut issues);
    if let Some(value) = given.get("requirements") {
        requirements(value, &mut issues);
    }
    if let Some(value) = given.get("preferences") {
        preferences(value, &mut issues);
    }
    if let Some(value) = given.get("delegationEnforcement") {
        enum_issues(
            "delegationEnforcement",
            value,
            &["strict", "cooperative"],
            &mut issues,
        );
    }
    if explain {
        for (key, options) in [
            ("difficulty", &["simple", "standard", "complex"][..]),
            ("via", &["dispatch", "delegate"]),
            ("interactionMode", &["delegated", "conversation"]),
        ] {
            if let Some(value) = given.get(key) {
                enum_issues(key, value, options, &mut issues);
            }
        }
        if let Some(value) = given.get("allowDelegation") {
            boolean("allowDelegation", value, &mut issues);
        }
        if let Some(value) = given.get("strategyDraft") {
            draft(value, &mut issues);
        }
    }
    let mut known = vec![
        "repo",
        "goal",
        "kind",
        "model",
        "requirements",
        "preferences",
        "delegationEnforcement",
    ];
    if explain {
        known.extend([
            "executor",
            "difficulty",
            "via",
            "interactionMode",
            "allowDelegation",
            "strategyDraft",
        ]);
    }
    unrecognized("params", &given, &known, &mut issues);
    if !issues.is_empty() {
        return Err(issues);
    }
    let mut input = given;
    let wanted = |key: &str, default: Value| input_default(&input, key, default);
    let requirements = wanted("requirements", json!({}));
    let preferences = wanted("preferences", json!({"models": [], "strengths": []}));
    input.insert(
        "requirements".into(),
        super::preview_ops::requirements(&requirements).unwrap_or(json!({})),
    );
    input.insert(
        "preferences".into(),
        super::preview_ops::preferences(&preferences)
            .unwrap_or(json!({"models": [], "strengths": []})),
    );
    if explain && !input.contains_key("via") {
        input.insert("via".into(), json!("delegate"));
    }
    if let Some(Value::Object(draft)) = input.get("strategyDraft").cloned() {
        let kept: Object = draft
            .into_iter()
            .filter(|(key, _)| DRAFT_KEYS.contains(&key.as_str()))
            .collect();
        input.insert("strategyDraft".into(), Value::Object(kept));
    }
    Ok(input)
}

fn input_default(input: &Object, key: &str, default: Value) -> Value {
    input.get(key).cloned().unwrap_or(default)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn issues(explain: bool, params: Value) -> String {
        validate(explain, &params).unwrap_err().join("; ")
    }

    #[test]
    fn issues_come_in_the_schemas_key_order_with_unknown_keys_last() {
        assert_eq!(
            issues(true, json!({"zzz": 1, "kind": 4, "via": "x"})),
            "repo: Invalid input: expected string, received undefined; \
             goal: Invalid input: expected string, received undefined; \
             kind: Invalid input: expected string, received number; \
             via: Invalid option: expected one of \"dispatch\"|\"delegate\"; \
             params: Unrecognized key: \"zzz\""
        );
        assert_eq!(
            issues(false, json!("x")),
            "params: Invalid input: expected object, received string"
        );
        // A preview has no explain-only keys, and its goal is shorter.
        assert!(
            issues(false, json!({"repo": "r", "goal": "g", "via": "dispatch"}))
                .contains("Unrecognized key: \"via\"")
        );
        assert!(issues(false, json!({"repo": "r", "goal": "g".repeat(8001)})).contains("<=8000"));
        assert!(validate(true, &json!({"repo": "r", "goal": "g".repeat(8001)})).is_ok());
    }

    #[test]
    fn nested_objects_report_their_paths() {
        let text = issues(
            true,
            json!({"repo": "r", "goal": "g", "requirements": {"minTier": "huge", "tools": 1, "x": 1},
                "preferences": {"models": [1], "strengths": "s"}, "strategyDraft": {"set": [], "unset": [3]}}),
        );
        for expected in [
            "requirements.minTier: Invalid option: expected one of \"small\"|\"medium\"|\"frontier\"",
            "requirements.tools: Invalid input: expected boolean, received number",
            "requirements: Unrecognized key: \"x\"",
            "preferences.models.0: Invalid input: expected string, received number",
            "preferences.strengths: Invalid input: expected array, received string",
            "strategyDraft.from: Invalid input: expected string, received undefined",
            "strategyDraft.set: Invalid input: expected record, received array",
            "strategyDraft.unset.0: Invalid input: expected string, received number",
        ] {
            assert!(text.contains(expected), "{expected} not in {text}");
        }
    }

    #[test]
    fn defaults_fill_in_and_a_draft_loses_the_keys_zod_strips() {
        let input = validate(
            true,
            &json!({"repo": "r", "goal": "g", "strategyDraft": {"from": "default", "extra": 1}}),
        )
        .unwrap();
        assert_eq!(input["requirements"], json!({}));
        assert_eq!(input["preferences"], json!({"models": [], "strengths": []}));
        assert_eq!(input["via"], "delegate");
        assert_eq!(input["strategyDraft"], json!({"from": "default"}));
        let input = validate(false, &json!({"repo": "r", "goal": "g"})).unwrap();
        assert!(input.get("via").is_none());
    }
}
