#![allow(clippy::unwrap_used)]
use super::*;
use serde_json::json;

#[test]
fn a_list_row_pads_state_and_executor_and_clips_the_goal() {
    let task = json!({"id": "t-1", "state": "queued", "goal": "g".repeat(80),
        "executor": null, "account": null, "model": null});
    assert_eq!(
        list_line(&task),
        format!("t-1  queued    -             {}", "g".repeat(60))
    );
    let running = json!({"id": "t-2", "state": "running", "goal": "fix", "executor": "codex",
        "account": "team", "model": "m1", "placement": {"mode": "new", "why": "isolated"}});
    assert_eq!(
        list_line(&running),
        "t-2  running   codex         team · m1  fix  new (isolated)"
    );
}

#[test]
fn a_task_shows_its_attempts_and_result() {
    let task = json!({"id": "t-3", "state": "done", "executor": "codex", "account": null, "model": null,
        "brief": {"goal": "add x"}, "repo": {"path": "/r"},
        "attempts": [{"executor": "cursor", "exitCode": 1, "limitHit": true, "timedOut": false},
                     {"executor": "codex", "exitCode": 0}],
        "files": ["M a.rs"], "summary": "did it",
        "acceptance": {"cmd": "make test", "state": "failed"}});
    assert_eq!(
        render_task(&task),
        "t-3  done  executor: codex\ngoal: add x\nrepo: /r\nattempts: cursor (exit 1, limit) > codex (exit 0)\nfiles:\nM a.rs\nacceptance: make test -> FAIL\nreport:\ndid it"
    );
}

#[test]
fn a_queued_task_has_no_result_section() {
    let task = json!({"id": "t-4", "state": "queued", "brief": {"goal": "g"}, "repo": {"path": "/r"},
        "attempts": [], "files": [], "summary": null, "acceptance": {"state": "none", "cmd": null}});
    assert_eq!(
        render_task(&task),
        "t-4  queued  executor: -\ngoal: g\nrepo: /r"
    );
}

#[test]
fn the_report_keeps_its_last_1500_characters() {
    let report = format!("{}{}", "a".repeat(10), "b".repeat(1500));
    assert_eq!(tail(&report), "b".repeat(1500));
    assert_eq!(tail("short"), "short");
}

#[test]
fn json_rows_are_the_typescript_summary_shape() {
    let view = json!({"id": "t-0001", "title": "add x", "goal": "add x", "state": "done", "kind": "feature",
        "executor": "codex", "account": "team", "model": "m1",
        "placement": {"mode": "new", "why": "isolated"}, "queue": null,
        "attempts": [{"executor": "codex", "model": "m1", "usageAtStart": {"account": "team"},
            "exitCode": 0, "limitHit": false, "timedOut": false, "log": "runs/t-0001/1/log"}],
        "summary": "did it", "acceptance": {"cmd": "make test", "state": "passed"}});
    let mut golden: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test/fixtures/cli-loop/tasks-json-ts.json"
    )))
    .unwrap();
    // What `task.list` and `task.get` do not carry.
    let row = &mut golden[0];
    row.as_object_mut()
        .unwrap()
        .shift_remove("requested_executor");
    row["placement"]
        .as_object_mut()
        .unwrap()
        .shift_remove("requested");
    row["result"].as_object_mut().unwrap().shift_remove("files");
    row["result"]["acceptance"]
        .as_object_mut()
        .unwrap()
        .shift_remove("exitCode");
    let ours = Value::Array(vec![summarize(&view, &view)]);
    assert_eq!(ours, golden);
    assert_eq!(
        ours[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        golden[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        "keys keep the TypeScript order"
    );
    // A queued task has no result.
    let queued = json!({"id": "t-2", "title": "t", "goal": "g", "state": "queued", "kind": null,
        "attempts": [], "summary": null});
    let one = summarize(&queued, &queued);
    assert_eq!(one["result"], Value::Null);
    assert_eq!(one["attempts"], json!([]));
}

#[test]
fn acceptance_details_and_viewer_names() {
    let task = json!({"id": "t-5", "state": "done", "brief": {"goal": "g"}, "repo": {"path": "/r"},
        "attempts": [], "files": [], "summary": "ok",
        "acceptance": {"cmd": "make", "state": "failed", "exitCode": 2, "shell": "bash", "hint": "see log"}});
    assert!(
        render_task(&task).contains("acceptance: make -> FAIL (exit 2, bash)\n  hint: see log")
    );
    assert_eq!(viewer("app:Mac"), "Mac");
    assert_eq!(viewer("cli:"), "another viewer");
    assert_eq!(viewer("we\u{7}b"), "web");
}

fn page(ids: &[&str], next: Option<&str>) -> Value {
    json!({"tasks": ids.iter().map(|i| json!({"id": i})).collect::<Vec<_>>(), "next": next})
}

#[test]
fn all_follows_cursors_and_stops_when_one_repeats_or_a_page_is_empty() {
    // A cursor that never advances ends the walk.
    let mut calls = 0;
    let mut rows = Vec::new();
    list_pages(
        |_| {
            calls += 1;
            Ok(page(&["t-1"], Some("c1")))
        },
        json!({}),
        true,
        &mut rows,
    )
    .unwrap();
    assert_eq!(calls, 2, "the second page repeats cursor c1");
    // An empty page ends it even with a fresh cursor.
    let mut n = 0;
    let mut rows = Vec::new();
    list_pages(
        |_| {
            n += 1;
            Ok(if n == 1 {
                page(&["t-1"], Some("c1"))
            } else {
                page(&[], Some("c2"))
            })
        },
        json!({}),
        true,
        &mut rows,
    )
    .unwrap();
    assert_eq!((n, rows.len()), (2, 1));
    // Without --all a cursor is not followed; a normal chain is read to its end.
    let mut calls = 0;
    list_pages(
        |_| {
            calls += 1;
            Ok(page(&["t-1"], Some("c1")))
        },
        json!({}),
        false,
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(calls, 1);
    let mut seen = Vec::new();
    let mut rows = Vec::new();
    list_pages(
        |p| {
            seen.push(p["before"].clone());
            Ok(match p["before"].as_str() {
                None => page(&["a"], Some("c1")),
                Some("c1") => page(&["b"], Some("c2")),
                _ => page(&["c"], None),
            })
        },
        json!({}),
        true,
        &mut rows,
    )
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(seen, [Value::Null, json!("c1"), json!("c2")]);
}

#[test]
fn json_details_abort_on_service_errors_and_tolerate_a_vanished_task() {
    let rows = vec![
        json!({"id": "t-1", "state": "done"}),
        json!({"id": "t-2"}),
        json!({"id": "t-3"}),
    ];
    // A transport or service error aborts at the first failing row.
    let mut calls = 0;
    let err = detail_rows(&rows, Duration::from_secs(60), |_| {
        calls += 1;
        Err(CliError::new(Code::Unavailable, "service down"))
    })
    .unwrap_err();
    assert_eq!((calls, err.code), (1, Code::Unavailable));
    // A task deleted between list and get keeps its list row.
    let out = detail_rows(&rows, Duration::from_secs(60), |id| {
        if id == "t-2" {
            Err(CliError::new(Code::NotFound, "gone"))
        } else {
            Ok(json!({"id": id, "state": "done", "attempts": []}))
        }
    })
    .unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(out[1]["task_id"], "t-2");
    // Past the time budget the command fails rather than printing a partial list.
    let err = detail_rows(&rows, Duration::ZERO, |_| Ok(json!({}))).unwrap_err();
    assert_eq!(err.code, Code::Unavailable);
}
