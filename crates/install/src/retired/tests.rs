#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;
use std::collections::HashMap;

#[test]
fn the_registry_has_exactly_the_eight_retired_operations() {
    let names: Vec<&str> = ops().iter().map(|op| op.name).collect();
    assert_eq!(names, RETIRED);
}

#[test]
fn each_retired_operation_answers_the_fixed_refusal_whatever_the_params() {
    let home = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        home.path().to_path_buf(),
        home.path().to_path_buf(),
        HashMap::new(),
        0.0,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for op in ops() {
        for params in [
            Value::Null,
            json!({}),
            json!({"id": "x", "garbage": [1, 2]}),
        ] {
            let error = runtime.block_on((op.call)(&ctx, params)).unwrap_err();
            assert_eq!(error.code, Code::NotAllowed, "{}", op.name);
            assert_eq!(
                error.message,
                format!("retired in this version: {}", op.name)
            );
        }
    }
}
