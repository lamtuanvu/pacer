//! The validation corpus: every source was answered by the TypeScript `workflow.validate`
//! (`tests/oracle/corpus.ts` regenerates it), and the Rust operation must answer the same
//! errors, in the same order and text, and store the same definition.
#![allow(clippy::result_large_err)]
use pacer_foundation::Ctx;
use pacer_workflow::{
    WorkflowError, definition_json, ops, schema::WorkflowDef, validate::check_source,
};
use serde_json::{Value, json};
use std::collections::HashMap;

fn ctx() -> (tempfile::TempDir, Ctx) {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let ctx = Ctx::with(
        dir.path().to_path_buf(),
        dir.path().join(".pacer"),
        HashMap::new(),
        1.0,
    );
    (dir, ctx)
}

fn apply(base: &str, patch: &Value) -> String {
    let mut doc: Value = serde_json::from_str(base).unwrap_or_else(|e| panic!("{e}"));
    let path = patch["path"].as_array().cloned().unwrap_or_default();
    let op = patch["op"].as_str().unwrap_or("");
    let walk = if op == "zz" {
        &path[..]
    } else {
        &path[..path.len() - 1]
    };
    let mut cur = &mut doc;
    for seg in walk {
        cur = match seg {
            Value::String(k) => cur.get_mut(k.as_str()),
            Value::Number(n) => cur.get_mut(n.as_u64().unwrap_or(0) as usize),
            _ => None,
        }
        .unwrap_or_else(|| panic!("patch path {path:?}"));
    }
    match (op, path.last()) {
        ("zz", _) => {
            cur["zz"] = json!(1);
        }
        ("set", Some(Value::String(k))) => cur[k.as_str()] = patch["value"].clone(),
        ("set", Some(Value::Number(n))) => {
            cur[n.as_u64().unwrap_or(0) as usize] = patch["value"].clone()
        }
        ("del", Some(Value::String(k))) => {
            cur.as_object_mut().map(|m| m.shift_remove(k.as_str()));
        }
        ("del", Some(Value::Number(n))) => {
            cur.as_array_mut()
                .map(|a| a.remove(n.as_u64().unwrap_or(0) as usize));
        }
        _ => panic!("patch {patch}"),
    }
    serde_json::to_string(&doc).unwrap_or_default()
}

fn run_op(ctx: &Ctx, source: &str) -> Result<Value, (String, String)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    rt.block_on(ops::validate(ctx, json!({"source": source}), |_| Ok(())))
        .map_err(|e| (format!("{:?}", e.code), e.message))
}

#[test]
fn rust_answers_what_the_typescript_validator_answered() {
    let corpus: Value = serde_json::from_str(include_str!("fixtures/validation-corpus.json"))
        .unwrap_or_else(|e| panic!("{e}"));
    let bases = corpus["bases"].as_object().cloned().unwrap_or_default();
    let (_dir, ctx) = ctx();
    let mut failures = Vec::new();
    let cases = corpus["cases"].as_array().cloned().unwrap_or_default();
    for (i, case) in cases.iter().enumerate() {
        let source = match case.get("s") {
            Some(s) => s.as_str().unwrap_or("").to_owned(),
            None => apply(
                bases[case["b"].as_str().unwrap_or("")]
                    .as_str()
                    .unwrap_or(""),
                &case["p"],
            ),
        };
        let label = case
            .get("n")
            .and_then(Value::as_str)
            .map_or_else(|| format!("#{i} {}", case["p"]), str::to_owned);
        let want_errors: Vec<(String, String)> = case["e"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|e| {
                        (
                            e[0].as_str().unwrap_or("").to_owned(),
                            e[1].as_str().unwrap_or("").to_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        match run_op(&ctx, &source) {
            Err((code, message)) => {
                let want = case.get("x").map(|x| {
                    (
                        x[0].as_str().unwrap_or("").to_owned(),
                        x[1].as_str().unwrap_or("").to_owned(),
                    )
                });
                let got = Some((code.to_lowercase(), message));
                let want = want.map(|(c, m)| (c.replace('_', ""), m));
                if got.as_ref().map(|(c, m)| (c.replace('_', ""), m.clone())) != want {
                    failures.push(format!("{label}: refused {got:?}, want {want:?}"));
                }
            }
            Ok(reply) => {
                if case.get("x").is_some() {
                    failures.push(format!(
                        "{label}: answered, TypeScript refused {}",
                        case["x"]
                    ));
                    continue;
                }
                let got: Vec<(String, String)> = reply["errors"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|e| {
                                (
                                    e["path"].as_str().unwrap_or("").to_owned(),
                                    e["message"].as_str().unwrap_or("").to_owned(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if got != want_errors {
                    failures.push(format!("{label}:\n  got  {got:?}\n  want {want_errors:?}"));
                    continue;
                }
                let checked = check_source(&source);
                let def = checked
                    .def
                    .filter(|_| checked.errors.is_empty())
                    .map(|d| definition_json(&d));
                let want_def = case.get("d").and_then(Value::as_str).map(str::to_owned);
                if def != want_def {
                    failures.push(format!(
                        "{label}: definition\n  got  {def:?}\n  want {want_def:?}"
                    ));
                } else if let Some(text) = def {
                    // The typed definition reads the stored text and writes it back unchanged.
                    match WorkflowDef::from_json(&text) {
                        Ok(typed) if typed.to_json() == text => {}
                        Ok(typed) => failures.push(format!(
                            "{label}: typed round trip\n  got  {}\n  want {text}",
                            typed.to_json()
                        )),
                        Err(e) => failures.push(format!("{label}: typed read {e}")),
                    }
                }
            }
        }
    }
    let _ = WorkflowError::new("", "");
    // Recorded deviations (see the ledger): the Rust YAML parser words two rejections
    // differently. Both are still rejected; the exact Rust answers are pinned here, so any
    // other change to them fails.
    let known = [
        (
            "bad yaml 2",
            "invalid YAML or JSON: mapping values are not allowed in this context at byte 4 line 1 column 5",
        ),
        (
            "merge keys",
            "invalid YAML or JSON: YAML merge keys (<<) are not supported; write the merged keys out",
        ),
    ];
    let mut pinned = 0;
    let mut unexpected = Vec::new();
    for failure in failures {
        let hit = known
            .iter()
            .find(|(k, _)| failure.starts_with(&format!("{k}:")));
        match hit {
            Some((_, text)) if failure.contains(&format!("got  [(\"\", {text:?})]")) => pinned += 1,
            _ => unexpected.push(failure),
        }
    }
    assert_eq!(
        pinned,
        known.len(),
        "known deviations changed: {unexpected:?}"
    );
    let failures = unexpected;
    assert!(
        failures.is_empty(),
        "{} of {} corpus cases differ; first {}:\n{}",
        failures.len(),
        cases.len(),
        failures.len().min(80),
        failures
            .iter()
            .take(80)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
