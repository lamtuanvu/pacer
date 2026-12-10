//! The three operations against a temporary home: storing, listing, the bundled
//! definitions, the stored schema against the pin, and the condition and template rules.
use pacer_foundation::Ctx;
use pacer_workflow::condition::{CondScope, eval_condition, parse_condition};
use pacer_workflow::template::{RenderScope, render_prompt_with_nonce};
use pacer_workflow::{defs, ops};
use rusqlite::Connection;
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

fn call(ctx: &Ctx, op: &str, params: Value) -> Result<Value, (String, String)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let found = ops()
        .iter()
        .find(|o| o.name == op)
        .unwrap_or_else(|| panic!("{op}"));
    rt.block_on((found.call)(ctx, params))
        .map_err(|e| (format!("{:?}", e.code), e.message))
}

const GOOD: &str = "id: demo\nversion: 1\nentry: a\nsteps:\n  a:\n    type: end\nedges: []\n";

#[test]
fn a_fresh_home_lists_the_five_bundled_definitions() {
    let (_dir, ctx) = ctx();
    let list = call(&ctx, "workflow.list", json!({})).unwrap_or_else(|e| panic!("{e:?}"));
    let rows = list.as_array().cloned().unwrap_or_default();
    assert_eq!(rows.len(), 5, "{rows:?}");
    for row in &rows {
        assert_eq!(row["origin"], "bundled");
        assert_eq!(row["disabled"], false);
        assert_eq!(row["invalid"], false);
    }
}

#[test]
fn adding_the_same_text_twice_is_a_no_op_and_other_text_conflicts() {
    let (_dir, ctx) = ctx();
    let first =
        call(&ctx, "workflow.add", json!({"source": GOOD})).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(first, json!({"id": "demo", "version": 1, "created": true}));
    let again =
        call(&ctx, "workflow.add", json!({"source": GOOD})).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(again["created"], false);
    let changed = format!("{GOOD}# edited\n");
    let (code, message) = call(&ctx, "workflow.add", json!({"source": changed}))
        .err()
        .unwrap_or_default();
    assert_eq!(code, "Conflict");
    assert_eq!(
        message,
        "conflict: definition demo@1 already exists with a different source"
    );
}

#[test]
fn an_invalid_source_is_refused_with_every_error_and_stores_nothing() {
    let (_dir, ctx) = ctx();
    let bad = "id: demo\nversion: 0\nsteps: {}\nedges: []\n";
    let (code, message) = call(&ctx, "workflow.add", json!({"source": bad}))
        .err()
        .unwrap_or_default();
    assert_eq!(code, "InvalidInput");
    assert!(message.contains("; "), "{message}");
    let list = call(&ctx, "workflow.list", json!({})).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        list.as_array()
            .is_some_and(|a| a.iter().all(|r| r["id"] != "demo"))
    );
}

#[test]
fn the_stored_tables_have_exactly_the_pinned_shape() {
    let (dir, ctx) = ctx();
    call(&ctx, "workflow.list", json!({})).unwrap_or_else(|e| panic!("{e:?}"));
    let live = Connection::open(dir.path().join(".pacer/state/tasks.db"))
        .unwrap_or_else(|e| panic!("{e}"));
    let pin = Connection::open_in_memory().unwrap_or_else(|e| panic!("{e}"));
    pin.execute_batch(defs::SCHEMA_PIN)
        .unwrap_or_else(|e| panic!("{e}"));
    let shape = |db: &Connection, table: &str| -> Vec<(String, String, i64, Option<String>, i64)> {
        let mut stmt = db
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap_or_else(|e| panic!("{e}"));
        stmt.query_map([], |r| {
            Ok((r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })
        .unwrap_or_else(|e| panic!("{e}"))
        .filter_map(Result::ok)
        .collect()
    };
    let mut stmt = pin
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap_or_else(|e| panic!("{e}"));
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{e}"))
        .filter_map(Result::ok)
        .collect();
    assert_eq!(tables.len(), 13);
    for table in tables {
        assert_eq!(shape(&live, &table), shape(&pin, &table), "{table}");
    }
}

#[test]
fn params_are_checked_like_the_typescript_schema() {
    let (_dir, ctx) = ctx();
    let (code, message) = call(&ctx, "workflow.validate", json!({"source": ""}))
        .err()
        .unwrap_or_default();
    assert_eq!(code, "InvalidInput");
    assert!(
        message.contains("source: Too small: expected string to have >=1 characters"),
        "{message}"
    );
    let (_, message) = call(&ctx, "workflow.validate", json!([]))
        .err()
        .unwrap_or_default();
    assert!(
        message.contains("params: Invalid input: expected object, received array"),
        "{message}"
    );
}

fn holds(src: &str, result: Option<&Value>) -> bool {
    let ast = parse_condition(src).unwrap_or_else(|e| panic!("{e}"));
    eval_condition(&ast, &CondScope { result, brief: "" })
}

#[test]
fn a_condition_over_a_missing_field_is_false_and_never_errors() {
    let result = json!({"verdict": "pass", "items": [1, 2]});
    assert!(holds("result.verdict == \"pass\"", Some(&result)));
    assert!(!holds("result.nope == \"pass\"", Some(&result)));
    assert!(!holds("result.nope.deeper == 1", Some(&result)));
    assert!(!holds("result.verdict == \"pass\"", None));
    assert!(holds("result.items.length == 2", Some(&result)));
}

#[test]
fn a_prompt_wraps_data_in_nonce_markers_and_ends_with_the_result_instruction() {
    let scope = RenderScope {
        brief: "do it".to_owned(),
        steps: HashMap::new(),
        branch: None,
        run_id: "r1".to_owned(),
        step_id: "s1".to_owned(),
    };
    let text = render_prompt_with_nonce("Task: {{brief}}", &scope, None, "abcd1234");
    assert!(text.contains("--- data abcd1234 "), "{text}");
    assert!(text.contains("do it"));
    assert!(text.contains("r1") && text.contains("s1"));
}
