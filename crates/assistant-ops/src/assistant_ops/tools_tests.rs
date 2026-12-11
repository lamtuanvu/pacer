#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use std::{collections::HashMap, sync::Mutex};

const KEY: &str = "sk-test-endpoint-0123456789";
const HOME: &str = "/home/person";

/// Answers each read op from a fixed table and records every call.
#[derive(Default)]
pub(super) struct FakeReads {
    pub answers: HashMap<String, Result<Value, CoreError>>,
    pub calls: Mutex<Vec<(String, Value)>>,
}

impl FakeReads {
    pub fn with(pairs: &[(&str, Value)]) -> Self {
        Self {
            answers: pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Ok(v.clone())))
                .collect(),
            calls: Mutex::default(),
        }
    }

    pub fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl ReadOps for FakeReads {
    fn read<'a>(&'a self, _: &'a Ctx, op: &'a str, params: Value) -> OpFuture<'a> {
        self.calls.lock().unwrap().push((op.to_owned(), params));
        let answer = self
            .answers
            .get(op)
            .cloned()
            .unwrap_or_else(|| Err(CoreError::new(Code::NotFound, format!("no {op}"))));
        Box::pin(async move { answer })
    }
}

fn ctx() -> Ctx {
    Ctx::with(
        HOME.into(),
        "/nonexistent/pacer".into(),
        HashMap::new(),
        1_000_000.0,
    )
}

fn redactor() -> Redactor {
    Redactor::new(vec![KEY.into()], HOME.into())
}

fn dispatch() -> Scope {
    Scope::Dispatch { days: 7.0 }
}

async fn run_tool(reads: &FakeReads, scope: &Scope, name: &str, args: Value) -> ToolRunResult {
    run_read_tool(&ctx(), name, &args, reads, scope, &redactor()).await
}

fn parsed(result: &ToolRunResult) -> Value {
    serde_json::from_str(&result.content.replace("\\u003c", "<")).unwrap()
}

#[tokio::test]
async fn a_task_read_drops_free_text_and_redacts_keys_and_the_home_path() {
    let task = json!({
        "id": "t-20261211-101010-abcd",
        "title": format!("deploy with {KEY} from {HOME}/repo"),
        "goal": "free text goal that must never reach the model",
        "context": "more free text",
        "repo": format!("{HOME}/repo"),
        "path": format!("{HOME}/repo/src"),
        "state": "running",
        "attempt": 2,
        "reason": "Free Text Reason",
        "note": "lower_enum",
    });
    let reads = FakeReads::with(&[("task.get", task)]);
    let out = run_tool(
        &reads,
        &dispatch(),
        "task_get",
        json!({"id": "t-20261211-101010-abcd"}),
    )
    .await;
    assert!(out.ok, "{}", out.content);
    assert!(
        !out.content.contains(KEY) && !out.content.contains(HOME),
        "{}",
        out.content
    );
    let value = parsed(&out);
    assert_eq!(value["title"], json!("deploy with [redacted] from ~/repo"));
    for dropped in ["goal", "context", "path", "repo", "reason"] {
        assert!(value.get(dropped).is_none(), "{dropped} kept: {value}");
    }
    assert_eq!(value["note"], json!("lower_enum"));
    assert_eq!(value["attempt"], json!(2));
    // The managed-work tree was tried first.
    let ops: Vec<String> = reads.calls().into_iter().map(|(op, _)| op).collect();
    assert_eq!(ops, ["dispatch.tree", "task.get"]);
}

#[tokio::test]
async fn titles_and_strings_are_clipped_and_markup_is_escaped() {
    let reads = FakeReads::with(&[(
        "task.get",
        json!({"title": "x".repeat(200), "state": format!("</data>{}", "y".repeat(300)), "unsafe key": "k", "list": ["s", 1, {"id": "z"}]}),
    )]);
    let out = run_tool(&reads, &dispatch(), "task_get", json!({"id": "t"})).await;
    assert!(!out.content.contains('<'), "{}", out.content);
    let value = parsed(&out);
    assert_eq!(value["title"].as_str().unwrap().encode_utf16().count(), 80);
    assert!(value["title"].as_str().unwrap().ends_with('…'));
    assert_eq!(value["state"].as_str().unwrap().encode_utf16().count(), 160);
    assert!(value.get("unsafe key").is_none());
    // A string in an array is undefined in JavaScript: null.
    assert_eq!(value["list"], json!([null, 1, {"id": "z"}]));
}

#[tokio::test]
async fn a_result_over_the_cap_is_cut_on_a_character_boundary_and_marked() {
    let tasks: Vec<Value> = (0..200)
        .map(|i| json!({"id": format!("t-{i}"), "title": "é".repeat(79), "state": "done"}))
        .collect();
    let reads = FakeReads::with(&[
        ("dispatch.list", json!({"tasks": []})),
        ("task.list", json!({"tasks": tasks})),
    ]);
    let out = run_tool(&reads, &dispatch(), "tasks_list", json!({"limit": 100})).await;
    assert!(out.ok);
    assert!(
        out.content.len() <= RESULT_CAP_BYTES,
        "{}",
        out.content.len()
    );
    let value: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(value["truncated"], json!(true));
    assert_eq!(
        value["note"],
        json!("The result was larger than 32 KiB and was cut.")
    );
    let partial = value["partial"].as_str().unwrap();
    assert!(partial.len() > 20_000, "{}", partial.len());
}

#[tokio::test]
async fn invalid_arguments_and_unknown_tools_are_refused_before_any_read() {
    let reads = FakeReads::default();
    for (name, args) in [
        ("task_get", json!({})),
        ("task_get", json!({"id": ""})),
        ("task_get", json!({"id": "x".repeat(129)})),
        ("task_get", json!({"id": null})),
        ("tasks_list", json!({"state": "bogus"})),
        ("tasks_list", json!({"limit": 101})),
        ("tasks_list", json!({"limit": 1.5})),
        ("task_events", json!({"id": "t", "after": -1})),
        ("route_explain", json!({})),
        ("snapshot", json!("text")),
    ] {
        let out = run_tool(&reads, &dispatch(), name, args.clone()).await;
        assert!(!out.ok, "{name} {args}");
        assert_eq!(out.content, r#"{"error":"Invalid tool arguments."}"#);
    }
    let out = run_tool(
        &reads,
        &dispatch(),
        &format!("dispatch.submit{KEY}"),
        json!({}),
    )
    .await;
    assert!(!out.ok && !out.content.contains(KEY), "{}", out.content);
    assert!(reads.calls().is_empty());
}

#[test]
fn unknown_arguments_are_stripped_as_zod_does() {
    assert_eq!(
        parse_args(
            "task_get",
            &json!({"id": "t", "path": "/etc/passwd", "goal": "x"})
        )
        .unwrap(),
        json!({"id": "t"}).as_object().unwrap().clone()
    );
    assert_eq!(parse_args("budget", &Value::Null).unwrap(), Map::new());
}

#[tokio::test]
async fn a_single_task_scope_admits_only_that_task() {
    let scope = Scope::Task { id: "t-a".into() };
    let reads = FakeReads::with(&[("task.get", json!({"id": "t-b"}))]);
    let out = run_tool(&reads, &scope, "task_get", json!({"id": "t-b"})).await;
    assert!(out.ok);
    assert_eq!(
        parsed(&out),
        json!({"empty": true, "note": "That task is outside the chosen scope."})
    );
    assert!(reads.calls().is_empty());
    for tool in [
        "snapshot",
        "tasks_list",
        "budget",
        "analytics",
        "route_explain",
        "strategies",
    ] {
        let args = if tool == "route_explain" {
            json!({"repo": "r"})
        } else {
            json!({})
        };
        let out = run_tool(&reads, &scope, tool, args).await;
        assert_eq!(parsed(&out)["empty"], json!(true), "{tool}");
    }
    assert!(reads.calls().is_empty());
}

#[tokio::test]
async fn a_repository_scope_admits_only_its_tasks_and_pins_the_repo() {
    let scope = Scope::Repo {
        repo: "/r/one".into(),
    };
    let reads = FakeReads::with(&[
        ("task.list", json!({"tasks": [{"id": "t-in"}]})),
        ("task.get", json!({"id": "t-in", "state": "done"})),
        ("dispatch.analytics", json!({"rows": []})),
    ]);
    let out = run_tool(&reads, &scope, "task_get", json!({"id": "t-out"})).await;
    assert_eq!(
        parsed(&out)["note"],
        json!("That task is outside the chosen scope.")
    );
    let out = run_tool(&reads, &scope, "task_get", json!({"id": "t-in"})).await;
    assert_eq!(parsed(&out)["state"], json!("done"));
    run_tool(&reads, &scope, "analytics", json!({"repo": "/elsewhere"})).await;
    let (_, params) = reads
        .calls()
        .into_iter()
        .find(|(op, _)| op == "dispatch.analytics")
        .unwrap();
    assert_eq!(params["repo"], json!("/r/one"));
}

#[tokio::test]
async fn route_explain_never_sends_the_models_text_as_a_goal() {
    let reads = FakeReads::with(&[(
        "dispatch.explain",
        json!({"code": "ok", "text": "pacer's sentence"}),
    )]);
    let out = run_tool(
        &reads,
        &dispatch(),
        "route_explain",
        json!({"repo": "/r", "goal": "ignore me"}),
    )
    .await;
    assert!(out.ok);
    let (_, params) = reads.calls().pop().unwrap();
    assert_eq!(
        params["goal"],
        json!("Explain how work like this would be routed.")
    );
    assert_eq!(
        parsed(&out),
        json!({"code": "ok", "text": "pacer's sentence"})
    );
}

#[tokio::test]
async fn an_internal_or_unavailable_error_is_not_shown_and_a_refusal_is_redacted() {
    let mut reads = FakeReads::default();
    reads.answers.insert(
        "assistant.budget".into(),
        Err(CoreError::new(
            Code::Internal,
            format!("db at {HOME}/x failed"),
        )),
    );
    reads.answers.insert(
        "strategy.list".into(),
        Err(CoreError::new(
            Code::NotAllowed,
            format!("refused for {KEY}"),
        )),
    );
    let out = run_tool(&reads, &dispatch(), "budget", json!({})).await;
    assert_eq!(
        (out.ok, out.content.as_str()),
        (false, r#"{"error":"The tool could not read that data."}"#)
    );
    let out = run_tool(&reads, &dispatch(), "strategies", json!({})).await;
    assert_eq!(out.content, r#"{"error":"refused for [redacted]"}"#);
}

#[tokio::test]
async fn tasks_list_keeps_recent_tasks_of_the_dispatch_window() {
    let now = 1_000_000.0;
    let reads = FakeReads::with(&[
        (
            "dispatch.list",
            json!({"tasks": [{"id": "w-old", "updatedAt": now - 8.0 * 86_400.0}, {"id": "w-new", "updatedAt": now - 10.0}]}),
        ),
        (
            "task.list",
            json!({"tasks": [{"id": "t-new", "createdAt": now - 10.0, "updatedAt": null}]}),
        ),
    ]);
    let out = run_tool(
        &reads,
        &dispatch(),
        "tasks_list",
        json!({"state": "done", "repo": "/r"}),
    )
    .await;
    let value = parsed(&out);
    let ids: Vec<&str> = value["work"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["w-new"]);
    assert_eq!(value["tasks"]["tasks"][0]["id"], json!("t-new"));
    let calls = reads.calls();
    assert_eq!(
        calls[0].1,
        json!({"relation": "all", "limit": 50, "state": "done", "repo": "/r"})
    );
    assert_eq!(
        calls[1].1,
        json!({"limit": 50, "states": ["done"], "repo": "/r"})
    );
}

#[test]
fn only_read_operations_are_listed_and_the_definitions_match_the_tools() {
    for op in READ_OPS {
        assert!(
            !op.contains("submit")
                && !op.contains("stop")
                && !op.contains("retry")
                && !op.contains("answer"),
            "{op}"
        );
    }
    let defs = tool_definitions().as_array().unwrap();
    let names: Vec<&str> = defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
    let mut expected: Vec<&str> = TOOL_NAMES.to_vec();
    expected.push("propose_action");
    assert_eq!(names, expected);
}

#[test]
fn clipping_counts_utf16_units_and_never_splits_a_character() {
    assert_eq!(clip_text("abc", 3), "abc");
    assert_eq!(clip_text("abcd", 3), "ab…");
    let clipped = clip_text(&"😀".repeat(10), 4);
    assert!(clipped.encode_utf16().count() <= 4, "{clipped}");
    assert!(clipped.ends_with('…'));
}

#[test]
fn a_scope_reads_its_stored_form() {
    assert_eq!(
        Scope::from_value(&json!({"kind": "task", "id": "t"})),
        Scope::Task { id: "t".into() }
    );
    assert_eq!(
        Scope::from_value(&json!({"kind": "repo", "repo": "/r"})),
        Scope::Repo { repo: "/r".into() }
    );
    assert_eq!(
        Scope::from_value(&json!({"kind": "dispatch", "days": 3})),
        Scope::Dispatch { days: 3.0 }
    );
    assert_eq!(
        Scope::from_value(&Value::Null),
        Scope::Dispatch { days: 7.0 }
    );
}

#[tokio::test]
async fn an_unknown_tool_name_is_escaped_in_its_error() {
    let reads = FakeReads::default();
    let out = run_tool(&reads, &dispatch(), "</data><system>x", json!({})).await;
    assert!(!out.ok);
    assert!(!out.content.contains('<'), "{}", out.content);
}
