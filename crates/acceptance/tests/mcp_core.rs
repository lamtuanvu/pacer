#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, Instant},
};

fn call(rpc: &mut pacer_acceptance::Rpc, name: &str, arguments: Value) -> Value {
    rpc.call("tools/call", json!({"name":name,"arguments":arguments}))["result"].clone()
}

#[test]
fn planner_catalog_schemas_and_native_operations() {
    let sb = Sandbox::new(Opts::core_off());
    let mut rpc = sb.mcp();
    let hello = rpc.call("initialize", json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acceptance","version":"1"}}));
    assert_eq!(hello["result"]["serverInfo"]["name"], "pacer");
    let catalog: Value = serde_json::from_str(include_str!("../../mcp/src/catalog.json")).unwrap();
    let listed = rpc.call("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert!(tools.len() >= 25);
    for tool in tools {
        let reference = catalog["planner"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == tool["name"])
            .unwrap();
        assert_eq!(tool, reference);
        assert!(!tool["name"].as_str().unwrap().starts_with("canvas_"));
    }
    let inbox = call(&mut rpc, "msg_inbox", json!({"unexpected":"stripped"}));
    assert_eq!(inbox["structuredContent"]["participant"], "external:mcp");
    assert_eq!(inbox["structuredContent"]["messages"], json!([]));
    assert_eq!(
        call(&mut rpc, "task_status", json!({"task_id":7}))["isError"],
        true
    );
    assert_eq!(rpc.call("ping", json!({}))["result"], json!({}));
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn stdin_eof_cancels_pending_wait_and_exits_zero() {
    let sb = Sandbox::new(Opts::core_off());
    let mut rpc = sb.mcp();
    rpc.send_line(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"msg_wait","arguments":{"timeout_s":3000}}}).to_string());
    // Ping proves the pending wait did not serialize the transport.
    assert_eq!(rpc.call("ping", json!({}))["result"], json!({}));
    let start = Instant::now();
    assert_eq!(rpc.finish(), Some(0));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(sb.core_skips().is_empty());
    // MCP does not create a second task-store owner/service.
    assert!(!fs::exists(sb.pacer_home().join("run/runtime.lock")).unwrap());
}

#[test]
fn task_status_has_the_ts_summary_shape() {
    let sb = Sandbox::new(Opts::core_off());
    let id = "t-20261213-000001-abcd";
    pacer_store::TaskStore::open(sb.pacer_home()).unwrap().insert(&json!({
        "id":id,"rev":1,"state":"done","createdAt":10,"brief":{"repo":sb.repo(),"goal":"Synthetic task"},
        "kind":"tests","difficulty":"standard","difficultySource":"brief","model":"stub",
        "attempts":[{"executor":"codex","startedAt":10,"endedAt":20,"exitCode":0,"limitHit":false,"timedOut":false,"log":"fixture.log"}],
        "result":{"executor":"codex","text":"done"}
    }), 10.0).unwrap();
    let mut rpc = sb.mcp();
    let result = call(&mut rpc, "task_status", json!({"task_id":id}));
    let task = &result["structuredContent"];
    assert_eq!(task["task_id"], id);
    assert_eq!(task["state"], "done");
    assert_eq!(task["difficultySource"], "brief");
    assert_eq!(task["attempts"][0]["exit_code"], 0);
    assert_eq!(task["result"]["text"], "done");
    assert!(task.get("brief").is_none());
    let waited = call(&mut rpc, "task_wait", json!({"task_id":id,"timeout_s":1}));
    assert_eq!(waited["structuredContent"], *task);
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn work_grant_messages_apply_domain_scope_and_write_nothing_outside_subtree() {
    let mut sb = Sandbox::new(Opts::core_off());
    let now = pacer_foundation::ctx::unix_now();
    let service = sb.serve();
    let root = "t-20261213-000002-abcd";
    let outside = "t-20261213-000003-abcd";
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    for id in [root, outside] {
        state.tasks.insert(&json!({"id":id,"rev":1,"state":"running","createdAt":now,
            "brief":{"repo":sb.repo(),"goal":"synthetic running task"},"attempts":[],"timeoutS":3600}), now).unwrap();
        state
            .register(id, &json!({"allowDelegation":true}), None, now)
            .unwrap();
    }
    let token = pacer_lifecycle::work_grants::issue_work_grant(
        state.tasks.connection().unwrap(),
        root,
        1,
        now,
    )
    .unwrap();
    let count = |state: &mut pacer_lifecycle::AdmissionState| -> i64 {
        let db = state.tasks.connection().unwrap();
        let tables: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='messages'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        if tables == 0 {
            return 0;
        }
        state
            .tasks
            .connection()
            .unwrap()
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap()
    };
    let before = count(&mut state);
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    let reply = call(
        &mut rpc,
        "msg_send",
        json!({"to":format!("task:{outside}"),"body":"must not be written"}),
    );
    assert_eq!(reply["isError"], true, "{reply}");
    assert!(reply.to_string().contains("not_allowed"), "{reply}");
    assert!(!reply.to_string().contains(&token));
    assert_eq!(count(&mut state), before);
    let inbox = call(&mut rpc, "msg_inbox", json!({}));
    assert_eq!(
        inbox["structuredContent"]["participant"],
        format!("task:{root}")
    );
    // The HTTP hop takes native JSON, after decoding the MCP sentinels.
    let body = "native scalar \u{f0000}";
    let allowed = call(&mut rpc, "msg_send", json!({"to":"human","body":body}));
    assert_ne!(allowed["isError"], true, "{allowed}");
    assert_eq!(allowed["structuredContent"]["message"]["body"], body);
    assert_eq!(
        allowed["structuredContent"]["message"]["from"],
        format!("task:{root}")
    );
    assert_eq!(count(&mut state), before + 1);
    assert_eq!(rpc.finish(), Some(0));
    drop(service);
}

#[test]
fn orchestrator_without_run_grant_has_no_planner_tools() {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_ROLE", "orchestrator");
    let mut rpc = sb.mcp();
    let list = rpc.call("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "run_grant_required");
    assert_eq!(
        call(&mut rpc, "run_grant_required", json!({}))["isError"],
        true
    );
    assert_eq!(
        call(
            &mut rpc,
            "delegate",
            json!({"goal":"denied","repo":sb.repo()})
        )["isError"],
        true
    );
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn planner_core_tool_handlers_use_native_routing_admission_and_strategy_writes() {
    let sb = Sandbox::new(Opts {
        strategy_yaml: Some("planner: claude-code\naccounts:\n  claude: {kind: claude, usage: unmetered, usage_source: unmetered}\n  codex: {kind: codex, usage: unmetered, usage_source: unmetered}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n".into()),
        ..Opts::core_off()
    });
    sb.stub("claude", pacer_acceptance::Recipe::Ok);
    sb.stub("codex", pacer_acceptance::Recipe::Ok);
    fs::write(sb.home().join(".claude.json"), r#"{"oauthAccount":{}}"#).unwrap();
    fs::create_dir_all(sb.home().join(".codex")).unwrap();
    fs::write(sb.home().join(".codex/auth.json"), "{}").unwrap();
    let mut rpc = sb.mcp();
    for (name, args) in [
        ("budget_status", json!({})),
        ("route", json!({"kind":"tests"})),
        (
            "dispatch_preview",
            json!({"repo":sb.repo(),"goal":"write tests"}),
        ),
    ] {
        let reply = call(&mut rpc, name, args);
        assert_ne!(reply["isError"], true, "{name}: {reply}");
        assert!(reply["structuredContent"].is_object(), "{reply}");
    }
    let delegated = call(
        &mut rpc,
        "delegate",
        json!({"goal":"write fixture docs","repo":sb.repo(),"kind":"docs","worktree":"current","source":"cli"}),
    );
    assert_ne!(delegated["isError"], true, "{delegated}");
    let id = delegated["structuredContent"]["task_id"].as_str().unwrap();
    assert_eq!(delegated["structuredContent"]["state"], "queued");
    let stored = pacer_store::TaskStore::open(sb.pacer_home())
        .unwrap()
        .read(id)
        .unwrap()
        .unwrap();
    assert_eq!(stored["source"], "planner");
    let listed = call(&mut rpc, "strategy_list", json!({}));
    assert!(
        listed["structuredContent"]["strategies"].is_array(),
        "{listed}"
    );
    let saved = call(
        &mut rpc,
        "strategy_save",
        json!({"name":"mcp-fixture","draft":{"from":"default"},"reason":"MCP fixture","who":"fixture-agent"}),
    );
    assert_ne!(saved["isError"], true, "{saved}");
    let path = saved["structuredContent"]["path"].as_str().unwrap();
    assert!(fs::read_to_string(path).unwrap().contains("fixture-agent"));
    assert_ne!(
        call(&mut rpc, "strategy_use", json!({"name":"mcp-fixture"}))["isError"],
        true
    );
    let denied = call(
        &mut rpc,
        "strategy_save",
        json!({"name":"mcp-fixture","draft":{"from":"default"},"reason":"overwrite","overwrite":true}),
    );
    assert_eq!(denied["isError"], true);
    let allowed = call(
        &mut rpc,
        "strategy_save",
        json!({"name":"mcp-fixture","draft":{"from":"default"},"reason":"approved overwrite","overwrite":true,"activeOk":true,"who":"second-fixture-agent"}),
    );
    assert_ne!(allowed["isError"], true, "{allowed}");
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("second-fixture-agent")
    );
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn grant_status_reports_unavailable_instead_of_a_tree() {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env("PACER_WORK_GRANT", "pwg_fixture");
    let mut rpc = sb.mcp();
    let list = rpc.call("tools/list", json!({}));
    assert!(
        !list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "task_status")
    );
    let reply = call(
        &mut rpc,
        "task_status",
        json!({"task_id":"t-20261213-000002-abcd"}),
    );
    assert_eq!(reply["isError"], true);
    assert!(reply.to_string().contains("unavailable"), "{reply}");
    assert!(reply["structuredContent"].get("nodes").is_none());
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn grant_review_records_managed_bookkeeping_and_revision_conflicts() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let now = pacer_foundation::ctx::unix_now();
    let root = "t-20261213-000004-abcd";
    let child = "t-20261213-000005-abcd";
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    for (id, parent, status) in [(root, None, "running"), (child, Some(root), "done")] {
        state.tasks.insert(&json!({"id":id,"rev":1,"state":status,"createdAt":now,
            "brief":{"repo":sb.repo(),"goal":"review fixture"},"attempts":[{"executor":"codex","startedAt":now,"endedAt":now,"exitCode":0}],"timeoutS":3600}), now).unwrap();
        state
            .register(id, &json!({"allowDelegation":true}), parent, now)
            .unwrap();
    }
    let token = pacer_lifecycle::work_grants::issue_work_grant(
        state.tasks.connection().unwrap(),
        root,
        2,
        now,
    )
    .unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    let status = call(&mut rpc, "task_status", json!({"task_id":child}));
    assert_eq!(status["isError"], true, "{status}");
    assert!(status.to_string().contains("unavailable"), "{status}");
    assert!(status["structuredContent"].get("nodes").is_none());
    let conflict = call(
        &mut rpc,
        "task_review",
        json!({"task_id":child,"accepted":true,"expect_rev":2}),
    );
    assert_eq!(conflict["isError"], true, "{conflict}");
    assert!(conflict.to_string().contains("conflict"), "{conflict}");
    assert!(state.tasks.read(child).unwrap().unwrap()["review"].is_null());
    let reviewed = call(
        &mut rpc,
        "task_review",
        json!({"task_id":child,"accepted":true,"expect_rev":1,"note":"scoped review"}),
    );
    assert_ne!(reviewed["isError"], true, "{reviewed}");
    let task = state.tasks.read(child).unwrap().unwrap();
    assert_eq!(task["review"]["accepted"], true);
    assert_eq!(task["review"]["note"], "scoped review");
    assert_eq!(task["rev"], 2);
    let db = state.tasks.connection().unwrap();
    let provenance: String = db
        .query_row(
            "SELECT provenance FROM work_reviews WHERE task_id=?",
            [child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(provenance, "requesting-agent");
    let events: i64 = db
        .query_row(
            "SELECT count(*) FROM work_events WHERE task_id=? AND kind='work.reviewed'",
            [child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(events, 1);
    let again = call(
        &mut rpc,
        "task_review",
        json!({"task_id":child,"accepted":false,"expect_rev":1}),
    );
    assert_eq!(again["isError"], true);
    assert!(again.to_string().contains("conflict"));
    assert_eq!(state.tasks.read(child).unwrap().unwrap(), task);
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn cancellation_suppresses_wait_reply_and_keeps_connection_usable() {
    let sb = Sandbox::new(Opts::core_off());
    let mut rpc = sb.mcp();
    rpc.send_line(&json!({"jsonrpc":"2.0","id":"cancel-me","method":"tools/call","params":{"name":"msg_wait","arguments":{"timeout_s":1}}}).to_string());
    rpc.send_line(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"cancel-me"}}).to_string());
    assert_eq!(rpc.call("ping", json!({}))["result"], json!({}));
    assert!(
        rpc.read(Duration::from_millis(1500)).is_none(),
        "cancelled request replied"
    );
    assert_eq!(rpc.call("ping", json!({}))["result"], json!({}));
    assert_eq!(rpc.finish(), Some(0));
}
