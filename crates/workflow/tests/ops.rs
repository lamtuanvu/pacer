//! The three operations against a temporary home: storing, listing, the bundled
//! definitions, the stored schema against the pin, and the condition and template rules.
#![allow(clippy::result_large_err)]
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
    let anyone: ops::Guard = |_| Ok(());
    let reply = match op {
        "workflow.validate" => ops::validate(ctx, params, anyone),
        "workflow.add" => ops::add(ctx, params, anyone),
        "workflow.list" => ops::list(ctx, params, anyone),
        other => panic!("{other}"),
    };
    rt.block_on(reply)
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

#[test]
fn eight_concurrent_first_callers_all_succeed() {
    let (_dir, ctx) = ctx();
    let ctx = std::sync::Arc::new(ctx);
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let ctx = ctx.clone();
            std::thread::spawn(move || call(&ctx, "workflow.list", json!({})))
        })
        .collect();
    for handle in handles {
        let rows = handle
            .join()
            .unwrap_or_else(|_| panic!("thread"))
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(rows.as_array().map(Vec::len), Some(5));
    }
}

#[test]
fn an_older_partial_schema_is_upgraded_in_place() {
    let (dir, ctx) = ctx();
    std::fs::create_dir_all(dir.path().join(".pacer/state")).unwrap_or_else(|e| panic!("{e}"));
    {
        let db = Connection::open(dir.path().join(".pacer/state/tasks.db"))
            .unwrap_or_else(|e| panic!("{e}"));
        db.execute_batch(
            "CREATE TABLE workflow_defs(id TEXT NOT NULL, version INTEGER NOT NULL, source TEXT NOT NULL, def TEXT NOT NULL, added_at REAL NOT NULL, PRIMARY KEY(id, version));
             CREATE TABLE workflow_runs(id TEXT PRIMARY KEY, workflow TEXT NOT NULL, version INTEGER NOT NULL, status TEXT NOT NULL, created_at REAL NOT NULL);
             INSERT INTO workflow_runs VALUES('r1','w',1,'done',1.0);
             CREATE TABLE workflow_steps(run_id TEXT, step_id TEXT, attempt INTEGER, branch TEXT, task_id TEXT UNIQUE, status TEXT, result TEXT, error TEXT, started_at REAL, ended_at REAL, PRIMARY KEY(run_id, step_id, attempt, branch));
             INSERT INTO workflow_steps VALUES('r1','a',1,'','t1','done',NULL,NULL,5.0,9.0);
             INSERT INTO workflow_steps VALUES('r1','b',1,'','t2','running',NULL,NULL,7.0,NULL);
             ALTER TABLE workflow_runs ADD COLUMN conflict TEXT;
             UPDATE workflow_runs SET conflict = '{\"branch\":\"x\"}';",
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    let rows = call(&ctx, "workflow.list", json!({})).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(rows.as_array().map(Vec::len), Some(5));
    let db = Connection::open(dir.path().join(".pacer/state/tasks.db"))
        .unwrap_or_else(|e| panic!("{e}"));
    let letter: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('workflow_runs') WHERE name = 'letter'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(letter, 1);
    let kept: i64 = db
        .query_row("SELECT COUNT(*) FROM workflow_runs", [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(kept, 1);
    let advanced: Vec<(String, Option<f64>)> = db
        .prepare("SELECT step_id, advanced_at FROM workflow_steps ORDER BY step_id")
        .and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        advanced,
        vec![("a".to_owned(), Some(9.0)), ("b".to_owned(), None)]
    );
    let conflict: String = db
        .query_row("SELECT conflict FROM workflow_runs", [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(conflict, "[{\"branch\":\"x\"}]");
}

#[test]
fn text_after_length_renders_nothing_and_the_source_cap_counts_utf16_units() {
    let mut steps = HashMap::new();
    steps.insert("a".to_owned(), Some(json!({"items": [1, 2, 3]})));
    let scope = RenderScope {
        brief: String::new(),
        steps,
        branch: None,
        run_id: "r".to_owned(),
        step_id: "s".to_owned(),
    };
    let ok = render_prompt_with_nonce("n={{steps.a.result.items.length}}", &scope, None, "x");
    assert!(ok.contains("\n3\n"), "{ok}");
    let more = render_prompt_with_nonce("n={{steps.a.result.items.length.x}}", &scope, None, "x");
    assert!(!more.contains("--- data x from step"), "{more}");
    // 150,000 astral characters are 300,000 UTF-16 units, over the 262,144 cap.
    let (_dir, ctx) = ctx();
    let (code, message) = call(
        &ctx,
        "workflow.validate",
        json!({"source": "\u{1F600}".repeat(150_000)}),
    )
    .err()
    .unwrap_or_default();
    assert_eq!(code, "InvalidInput");
    assert!(message.contains("Too big"), "{message}");
}

#[test]
fn an_astral_character_outside_a_string_in_a_condition_shows_a_replacement_character() {
    // TypeScript prints the lone high surrogate here, which JSON cannot carry, so this is
    // pinned on the Rust side only (recorded deviation).
    let err = parse_condition("result.x == \u{1F600}")
        .err()
        .unwrap_or_default();
    assert!(err.contains('\u{FFFD}'), "{err}");
}

fn forwarded(env: &[(&str, &str)], op: &str) -> bool {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let env = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    let ctx = Ctx::with("/nonexistent".into(), dir.path().join(".pacer"), env, 1.0);
    pacer_workflow::workflow_defs_stay_forwarded(&ctx, op)
}

#[test]
fn credentialed_role_and_task_callers_stay_forwarded() {
    assert!(!forwarded(&[], "workflow.list"));
    for op in ["workflow.validate", "workflow.add", "workflow.list"] {
        assert!(forwarded(&[("PACER_RUN_GRANT", "g")], op), "{op}");
        assert!(forwarded(&[("PACER_ROLE", "orchestrator")], op), "{op}");
    }
    assert!(forwarded(&[("PACER_TASK_ID", "t")], "workflow.list"));
    assert!(forwarded(&[("PACER_TASK_ID", "t")], "workflow.validate"));
    assert!(!forwarded(&[("PACER_TASK_ID", "t")], "workflow.add"));
    assert!(!forwarded(&[("PACER_RUN_GRANT", "g")], "workflow.other"));
}
