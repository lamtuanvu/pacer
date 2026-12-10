#![allow(clippy::unwrap_used)]
//! S6.W1 scenarios: workflow definitions are validated and stored by the Rust core with the
//! TypeScript core off.
//!
//! A file with several mistakes returns all of them and stores nothing.
//! A back edge needs a `maxLoops` bound; with one the file is accepted.
//! Adding the same text twice is a no-op; changed text under the same id and version conflicts.
//! A fresh home lists the five bundled definitions, enabled.
//! A `when` over a missing field is false, not an error.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

fn off() -> Sandbox {
    Sandbox::new(Opts::core_off())
}

const LOOP: &str = "id: loopy\nversion: 1\nentry: a\nsteps:\n  a:\n    type: agent\n    kind: debug\n    prompt: do it\n  b:\n    type: agent\n    kind: debug\n    prompt: again\n  done:\n    type: end\nedges:\n  - from: a\n    to: b\n  - from: b\n    to: a\n  - from: b\n    to: done\n";

#[test]
fn a_file_with_three_errors_returns_all_three_and_stores_nothing() {
    let sb = off();
    let service = sb.serve();
    let source = "id: demo\nversion: 0\nentry: ghost\nsteps:\n  a:\n    type: bogus\nedges: []\n";
    let valid = sb.http(&service, "workflow.validate", json!({"source": source}));
    assert_eq!(valid.status, 200, "{}", valid.body);
    let result = valid.json()["result"].clone();
    assert_eq!(result["ok"], false);
    let errors = result["errors"].as_array().unwrap();
    assert!(errors.len() >= 3, "{errors:?}");

    let added = sb.http(&service, "workflow.add", json!({"source": source}));
    assert_eq!(added.status, 400, "{}", added.body);
    let list = sb.http(&service, "workflow.list", json!({}));
    let rows = list.json()["result"].clone();
    assert!(rows.as_array().unwrap().iter().all(|r| r["id"] != "demo"));
}

#[test]
fn a_back_edge_needs_a_loop_bound() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "workflow.validate", json!({"source": LOOP}));
    let result = reply.json()["result"].clone();
    assert_eq!(result["ok"], false, "{result}");
    let bounded = LOOP.replace("    to: a\n", "    to: a\n    maxLoops: 3\n");
    let reply = sb.http(&service, "workflow.validate", json!({"source": bounded}));
    let result = reply.json()["result"].clone();
    assert_eq!(result["ok"], true, "{result}");
}

#[test]
fn adding_twice_is_a_no_op_and_changed_text_conflicts() {
    let sb = off();
    let service = sb.serve();
    let source = "id: demo\nversion: 1\nentry: a\nsteps:\n  a:\n    type: end\nedges: []\n";
    let first = sb.http(&service, "workflow.add", json!({"source": source}));
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(
        first.json()["result"],
        json!({"id": "demo", "version": 1, "created": true})
    );
    let again = sb.http(&service, "workflow.add", json!({"source": source}));
    assert_eq!(again.json()["result"]["created"], false);
    let changed = sb.http(
        &service,
        "workflow.add",
        json!({"source": format!("{source}# edit\n")}),
    );
    assert_eq!(changed.status, 409, "{}", changed.body);
    assert!(
        changed
            .body
            .contains("already exists with a different source"),
        "{}",
        changed.body
    );
}

#[test]
fn a_fresh_home_lists_the_bundled_definitions() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "workflow.list", json!({}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let rows: Value = reply.json()["result"].clone();
    let rows = rows.as_array().unwrap();
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert!(
        rows.iter()
            .all(|r| r["origin"] == "bundled" && r["disabled"] == false)
    );
    let ids: Vec<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert!(
        ["router", "feature", "bug", "ask"]
            .iter()
            .all(|n| ids.contains(&format!("pacer-dev/{n}").as_str()))
    );
}

#[test]
fn a_when_over_a_missing_field_is_false_not_an_error() {
    let sb = off();
    let service = sb.serve();
    let source = "id: cond\nversion: 1\nentry: a\nsteps:\n  a:\n    type: agent\n    kind: debug\n    prompt: go\n    result:\n      required: [verdict]\n  done:\n    type: end\nedges:\n  - from: a\n    to: done\n    when: result.missing.deeper == \"x\"\n";
    let reply = sb.http(&service, "workflow.validate", json!({"source": source}));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json()["result"]["ok"], true, "{}", reply.body);
}

#[test]
fn a_bad_source_parameter_is_refused() {
    let sb = off();
    let service = sb.serve();
    let reply = sb.http(&service, "workflow.validate", json!({"source": ""}));
    assert_eq!(reply.status, 400, "{}", reply.body);
    assert!(reply.body.contains("source: Too small"), "{}", reply.body);
}
