//! Zod-compatible question bounds, issue order and UTF-16 lengths.
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;

pub fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}
pub fn text<'a>(p: &'a Value, key: &str) -> &'a str {
    p[key].as_str().unwrap_or_default()
}
fn kind(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}
pub fn integer(v: &Value) -> Option<i64> {
    v.as_f64()
        .filter(|n| n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
        .map(|n| n as i64)
}
fn string(
    p: &Value,
    key: &str,
    path: &str,
    min: usize,
    max: usize,
    required: bool,
    out: &mut Vec<String>,
) {
    if !required && p.get(key).is_none() {
        return;
    }
    match p[key].as_str() {
        None => out.push(format!(
            "{path}: Invalid input: expected string, received {}",
            kind(p.get(key))
        )),
        Some(s) => {
            let len = s.encode_utf16().count();
            if len < min {
                out.push(format!(
                    "{path}: Too small: expected string to have >={min} characters"
                ));
            }
            if len > max {
                out.push(if key == "note" && max == 4000 {
                    format!("{path}: note must be at most 4000 characters")
                } else {
                    format!("{path}: Too big: expected string to have <={max} characters")
                });
            }
        }
    }
}
fn enumeration(p: &Value, key: &str, values: &[&str], required: bool, out: &mut Vec<String>) {
    if !required && p.get(key).is_none() {
        return;
    }
    if !p[key].as_str().is_some_and(|s| values.contains(&s)) {
        out.push(format!(
            "{key}: Invalid option: expected one of {}",
            values
                .iter()
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join("|")
        ));
    }
}
fn positive(p: &Value, key: &str, required: bool, out: &mut Vec<String>) {
    if !required && p.get(key).is_none() {
        return;
    }
    match p.get(key) {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() != 0.0 {
                out.push(format!(
                    "{key}: Invalid input: expected int, received number"
                ));
            } else if f > 9_007_199_254_740_991.0 {
                out.push(format!(
                    "{key}: Too big: expected int to be <=9007199254740991"
                ));
            } else if f < -9_007_199_254_740_991.0 {
                out.push(format!(
                    "{key}: Too small: expected int to be >=-9007199254740991"
                ));
            } else if f <= 0.0 {
                out.push(format!("{key}: Too small: expected number to be >0"));
            }
        }
        v => out.push(format!(
            "{key}: Invalid input: expected number, received {}",
            kind(v)
        )),
    }
}
fn id(p: &Value, key: &str, prefix: &str, required: bool, out: &mut Vec<String>) {
    if !required && p.get(key).is_none() {
        return;
    }
    if p[key].is_string() {
        if text(p, key).strip_prefix(prefix).is_none_or(|s| {
            s.len() != 10
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || (b'2'..=b'7').contains(&c))
        }) {
            out.push(format!(
                "{key}: Invalid string: must match pattern /^{prefix}[a-z2-7]{{10}}$/"
            ));
        }
    } else {
        out.push(format!(
            "{key}: Invalid input: expected string, received {}",
            kind(p.get(key))
        ));
    }
}
fn strict(p: &Value, keys: &[&str], path: &str, out: &mut Vec<String>) {
    let unknown: Vec<_> = p
        .as_object()
        .into_iter()
        .flat_map(|o| o.keys())
        .filter(|k| !keys.contains(&k.as_str()))
        .map(|s| format!("\"{s}\""))
        .collect();
    if !unknown.is_empty() {
        out.push(format!(
            "{path}: Unrecognized {}: {}",
            if unknown.len() == 1 { "key" } else { "keys" },
            unknown.join(", ")
        ));
    }
}
pub fn check(op: &str, p: &Value) -> Result<(), CoreError> {
    if !p.is_object() {
        return Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            kind(Some(p))
        )));
    }
    let mut out = vec![];
    match op {
        "question.ask" => {
            string(p, "text", "text", 1, 1000, true, &mut out);
            enumeration(
                p,
                "answerType",
                &["single", "multi", "text", "yes_no", "approve_revise"],
                true,
                &mut out,
            );
            let mut refinement = true;
            if let Some(value) = p.get("options") {
                if let Some(options) = value.as_array() {
                    if options.len() > 12 {
                        out.push("options: Too big: expected array to have <=12 items".into());
                    }
                    for (i, o) in options.iter().enumerate() {
                        if !o.is_object() {
                            out.push(format!(
                                "options.{i}: Invalid input: expected object, received {}",
                                kind(Some(o))
                            ));
                            refinement = false;
                            continue;
                        }
                        string(
                            o,
                            "value",
                            &format!("options.{i}.value"),
                            1,
                            usize::MAX,
                            true,
                            &mut out,
                        );
                        string(
                            o,
                            "note",
                            &format!("options.{i}.note"),
                            0,
                            500,
                            false,
                            &mut out,
                        );
                        strict(o, &["value", "note"], &format!("options.{i}"), &mut out);
                    }
                } else {
                    out.push(format!(
                        "options: Invalid input: expected array, received {}",
                        kind(Some(value))
                    ));
                    refinement = false;
                }
            }
            string(
                p,
                "recommended",
                "recommended",
                1,
                usize::MAX,
                false,
                &mut out,
            );
            enumeration(p, "blocks", &["step", "branch", "nothing"], true, &mut out);
            string(p, "artifact", "artifact", 1, usize::MAX, false, &mut out);
            string(p, "stepId", "stepId", 1, 128, false, &mut out);
            positive(p, "attempt", false, &mut out);
            string(p, "branch", "branch", 1, 128, false, &mut out);
            id(p, "runId", "run_", false, &mut out);
            strict(
                p,
                &[
                    "text",
                    "answerType",
                    "options",
                    "recommended",
                    "blocks",
                    "artifact",
                    "stepId",
                    "attempt",
                    "branch",
                    "runId",
                ],
                "params",
                &mut out,
            );
            if refinement
                && !out
                    .iter()
                    .any(|s| s.contains("Invalid input:") || s.contains("Invalid option:"))
            {
                let options = p["options"].as_array().cloned().unwrap_or_default();
                if p["recommended"].is_string()
                    && !options.iter().any(|v| v["value"] == p["recommended"])
                {
                    out.push("recommended: recommended must be one of the option values".into());
                }
                if matches!(text(p, "answerType"), "single" | "multi" | "approve_revise")
                    && options.is_empty()
                {
                    out.push(format!(
                        "options: {} questions need at least one option",
                        text(p, "answerType")
                    ));
                }
            }
        }
        "question.list" => {
            id(p, "run", "run_", false, &mut out);
            enumeration(
                p,
                "status",
                &["open", "answered", "withdrawn"],
                false,
                &mut out,
            );
        }
        _ => {
            id(p, "id", "q_", true, &mut out);
            if op == "question.answer" {
                string(p, "answer", "answer", 1, 2000, true, &mut out);
                string(p, "note", "note", 0, 4000, false, &mut out);
            }
            if op == "question.escalate" {
                string(p, "suggested", "suggested", 1, 4000, true, &mut out);
                string(p, "reason", "reason", 1, 4000, true, &mut out);
            }
            if op != "question.get" {
                positive(p, "expect_rev", true, &mut out);
            }
        }
    }
    if out.is_empty() {
        Ok(())
    } else {
        Err(invalid(out.join("; ")))
    }
}
pub fn sanitize_note(note: &str) -> String {
    note.chars()
        .filter(|c| !matches!(*c as u32,0..=8|11|12|14..=31|127..=159))
        .collect()
}
pub fn note(p: &Value) -> Option<String> {
    p["note"]
        .as_str()
        .map(sanitize_note)
        .filter(|n| !pacer_foundation::js_semantics::js_trim(n).is_empty())
}
pub fn validate_answer(q: &Value, answer: &str) -> Result<(), CoreError> {
    let values: Vec<_> = q["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["value"].as_str())
        .collect();
    match text(q, "answerType") {
        "yes_no"
            if !["yes", "no"].contains(
                &pacer_foundation::js_semantics::js_trim(answer)
                    .to_lowercase()
                    .as_str(),
            ) =>
        {
            Err(invalid("yes_no answers must be yes or no"))
        }
        "single" | "approve_revise" if !values.is_empty() && !values.contains(&answer) => Err(
            invalid(format!("answer must be one of: {}", values.join(", "))),
        ),
        "multi"
            if !values.is_empty()
                && answer
                    .split(',')
                    .map(pacer_foundation::js_semantics::js_trim)
                    .filter(|s| !s.is_empty())
                    .any(|s| !values.contains(&s)) =>
        {
            Err(invalid(format!(
                "each multi answer must be one of: {}",
                values.join(", ")
            )))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schema_issues_match_the_typescript_oracle() {
        let cases = json!([
            ["question.ask",{}],
            ["question.ask",{"text":"x","answerType":"single","blocks":"step","options":[],"recommended":"x","bad":1}],
            ["question.answer",{"id":"no","answer":"","note":"x".repeat(4001),"expect_rev":1.1}],
            ["question.ask",{"text":"x","answerType":"single","blocks":"step","options":[{"value":"","note":"x".repeat(501),"extra":true}]}],
            ["question.list",{"run":"no","status":"bad"}],
            ["question.answer",{"id":"q_abcdefghij","answer":"yes","expect_rev":1.0}]
        ]);
        let script = r#"import {workflowOps} from "./packages/protocol-schema/src/client/op-schemas/workflow";const cases=JSON.parse(process.argv.at(-1));console.log(JSON.stringify(cases.map(([op,p])=>{const r=workflowOps[op].params.safeParse(p);return r.success?null:r.error.issues.map(i=>(i.path.join(".")||"params")+": "+i.message).join("; ")})));"#;
        let result = std::process::Command::new("bun")
            .args(["-e", script, &cases.to_string()])
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let expected: Vec<Option<String>> = serde_json::from_slice(&result.stdout).unwrap();
        for (case, expected) in cases.as_array().unwrap().iter().zip(expected) {
            let actual = check(case[0].as_str().unwrap(), &case[1])
                .err()
                .map(|e| e.message);
            assert_eq!(actual, expected, "{case}");
        }
    }
    #[test]
    fn bounds_and_controls() {
        let p = json!({"text":"🙂".repeat(501),"answerType":"text","blocks":"step"});
        assert!(check("question.ask", &p).is_err());
        assert_eq!(sanitize_note("a\0\u{9f}\t\n\rb"), "a\t\n\rb");
        assert!(validate_answer(&json!({"answerType":"yes_no"}), " YES ").is_ok());
        assert!(validate_answer(&json!({"answerType":"yes_no"}), "y").is_err());
        let q = json!({"answerType":"multi","options":[{"value":"a"}]});
        assert!(validate_answer(&q, ",a,,").is_ok());
        assert!(validate_answer(&q, "a,b").is_err());
        assert!(
            check(
                "question.ask",
                &json!({"text":"x","answerType":"single","blocks":"step"})
            )
            .is_err()
        );
        assert!(check("question.ask",&json!({"text":"x","answerType":"single","blocks":"step","options":[{"value":"a"}],"recommended":"b"})).is_err());
    }
}
