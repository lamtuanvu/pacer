//! Frame evidence schema (`src/workflow/evidence.ts`), including run-scoped artifact IDs.
use pacer_foundation::{api::CoreError, js_semantics::JsTrim};
use rusqlite::Connection;
use serde_json::Value;
fn nonempty(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.js_trim().is_empty())
}
fn strings(v: &Value) -> bool {
    v.as_array().is_some_and(|a| a.iter().all(Value::is_string))
}
pub fn validate(db: &Connection, run: &str, result: &Value) -> Result<Vec<String>, CoreError> {
    if !result.is_object() {
        return Ok(vec!["result must be a JSON object".into()]);
    }
    let mut errors = vec![];
    if !nonempty(&result["summary"]) {
        errors.push("missing required key 'summary'".into());
    }
    let keys = ["passed", "failed", "unverified"];
    for key in keys {
        if !result[key]
            .as_f64()
            .is_some_and(|n| n >= 0.0 && n.fract() == 0.0)
        {
            errors.push(format!("'{key}' must be a non-negative integer"));
        }
    }
    let Some(surfaces) = result["surfaces"].as_array() else {
        errors.push("'surfaces' must be an array".into());
        return Ok(errors);
    };
    let mut counts = [0; 3];
    let mut ids = vec![];
    for (i, s) in surfaces.iter().enumerate() {
        let path = format!("surfaces[{i}]");
        if !s.is_object() {
            errors.push(format!("{path} must be an object"));
            continue;
        }
        if !nonempty(&s["name"]) {
            errors.push(format!("{path}.name is required"));
        }
        match s["status"].as_str() {
            Some("pass") => counts[0] += 1,
            Some("fail") => counts[1] += 1,
            Some("unverified") => counts[2] += 1,
            _ => errors.push(format!("{path}.status must be pass, fail or unverified")),
        }
        if !strings(&s["steps"]) {
            errors.push(format!("{path}.steps must be an array of strings"));
        }
        if !strings(&s["artifacts"]) {
            errors.push(format!("{path}.artifacts must be an array of artifact ids"));
        } else if let Some(a) = s["artifacts"].as_array() {
            ids.extend(a.iter().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    for ((key, count), status) in keys
        .into_iter()
        .zip(counts)
        .zip(["pass", "fail", "unverified"])
    {
        if let Some(n) = result[key].as_f64()
            && n != f64::from(count)
        {
            errors.push(format!(
                "{key} count {} does not match {count} {status} surface(s)",
                n
            ));
        }
    }
    if let Some(report) = result.get("report") {
        if let Some(id) = report.as_str() {
            ids.push(id.into());
        } else {
            errors.push("'report' must be an artifact id".into());
        }
    }
    if !crate::artifacts::exist(db, run, &ids)? {
        errors.push("unknown artifact id in evidence".into());
    }
    Ok(errors)
}
