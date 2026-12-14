#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

fn call(rpc: &mut pacer_acceptance::Rpc, name: &str, arguments: Value) -> Value {
    rpc.call("tools/call", json!({"name":name,"arguments":arguments}))["result"].clone()
}

fn assert_structured(reply: &Value, error: bool) {
    let structured = &reply["structuredContent"];
    let text = reply["content"][0]["text"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *structured);
    let mut expected =
        json!({"content":[{"type":"text","text":text}],"structuredContent":structured});
    if error {
        expected["isError"] = json!(true);
    }
    assert_eq!(*reply, expected);
}

fn fixture(sb: &Sandbox) -> (String, [&'static str; 3]) {
    let now = pacer_foundation::ctx::unix_now();
    let ids = [
        "t-20261214-000001-abcd",
        "t-20261214-000002-abcd",
        "t-20261214-000003-abcd",
    ];
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    for (id, parent) in [(ids[0], None), (ids[1], Some(ids[0])), (ids[2], None)] {
        state
            .tasks
            .insert(
                &json!({"id":id,"rev":1,"state":"running","createdAt":now,
            "brief":{"repo":sb.repo(),"goal":"grant fixture"},"attempts":[],"timeoutS":3600}),
                now,
            )
            .unwrap();
        state
            .register(id, &json!({"allowDelegation":true}), parent, now)
            .unwrap();
    }
    let token = pacer_lifecycle::work_grants::issue_work_grant(
        state.tasks.connection().unwrap(),
        ids[0],
        1,
        now,
    )
    .unwrap();
    (token, ids)
}

#[test]
fn grant_tree_hides_ancestors_and_external_dependencies() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (_, [root, child, sibling]) = fixture(&sb);
    let now = pacer_foundation::ctx::unix_now();
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    db.execute(
        "UPDATE work_nodes SET parent_id=?,root_id=?,depth=1 WHERE task_id=?",
        rusqlite::params![root, root, sibling],
    )
    .unwrap();
    db.execute(
        "UPDATE work_nodes SET dependencies=? WHERE task_id=?",
        rusqlite::params![json!([sibling]).to_string(), child],
    )
    .unwrap();
    let token = pacer_lifecycle::work_grants::issue_work_grant(db, child, 1, now).unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    let reply = call(&mut rpc, "work_tree", json!({"task_id":child}));
    assert_ne!(reply["isError"], true, "{reply}");
    let tree = &reply["structuredContent"];
    assert_eq!(tree["rootId"], child, "{tree}");
    let nodes = tree["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["rootId"], child);
    assert_eq!(nodes[0]["parentId"], Value::Null);
    assert_eq!(nodes[0]["dependencies"], json!([]));
    assert!(
        !reply.to_string().contains(root),
        "ancestor leaked: {reply}"
    );
    assert!(
        !reply.to_string().contains(sibling),
        "dependency leaked: {reply}"
    );
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn assistant_credentials_never_gain_owner_access_alone_or_mixed() {
    for mixed in [false, true] {
        let mut sb = Sandbox::new(Opts::core_off());
        let service = sb.serve();
        let (token, [_, child, _]) = fixture(&sb);
        sb.set_env("PACER_ASSISTANT_GRANT", "pag_fixture");
        sb.set_env("PACER_PORT", &service.port.to_string());
        if mixed {
            sb.set_env("PACER_WORK_GRANT", &token);
            sb.set_env("PACER_RUN_GRANT", "prg_fixture");
        }
        let mut rpc = sb.mcp();
        assert_eq!(
            rpc.call("tools/list", json!({}))["result"]["tools"],
            json!([])
        );
        for (name, args) in [
            ("task_status", json!({"task_id":child})),
            ("strategy_list", json!({})),
            ("run_get", json!({"id":"r-fixture"})),
        ] {
            let reply = call(&mut rpc, name, args);
            assert_eq!(reply["isError"], true, "{reply}");
            assert!(
                reply
                    .get("structuredContent")
                    .is_none_or(|v| v.get("id").is_none()),
                "owner detail: {reply}"
            );
        }
        assert_eq!(rpc.finish(), Some(0));
    }
}

#[test]
fn work_status_returns_detail_for_child_and_refuses_sibling_tree() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (token, [root, child, sibling]) = fixture(&sb);
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    let listed = rpc.call("tools/list", json!({}));
    assert!(
        listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "task_status")
    );
    let detail = call(&mut rpc, "task_status", json!({"task_id":child}));
    assert_ne!(detail["isError"], true, "{detail}");
    assert_eq!(detail["structuredContent"]["id"], child);
    assert_eq!(
        detail["structuredContent"]["brief"]["goal"],
        "grant fixture"
    );
    assert!(detail["structuredContent"].get("derived").is_some());
    assert!(detail["structuredContent"].get("nodes").is_none());
    let outside = call(&mut rpc, "task_status", json!({"task_id":sibling}));
    assert_eq!(outside["isError"], true);
    assert!(outside.to_string().contains("not_allowed"), "{outside}");
    for name in ["work_tree", "work_events"] {
        let allowed = call(&mut rpc, name, json!({"task_id":root}));
        assert_ne!(allowed["isError"], true, "{name}: {allowed}");
        let denied = call(&mut rpc, name, json!({"task_id":sibling}));
        assert_eq!(denied["isError"], true, "{name}: {denied}");
        assert!(denied.to_string().contains("not_allowed"));
    }
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn expired_or_revoked_grant_refuses_every_work_tool_with_refresh_hint() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (token, [root, child, _]) = fixture(&sb);
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    assert_ne!(
        call(&mut rpc, "task_status", json!({"task_id":child}))["isError"],
        true
    );
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    state
        .tasks
        .connection()
        .unwrap()
        .execute("UPDATE work_grants SET expires=0", [])
        .unwrap();
    let args = [
        ("delegate", json!({"goal":"child", "requestId":"expiry"})),
        ("task_status", json!({"task_id":child})),
        ("task_wait", json!({"task_id":child,"timeout_s":1})),
        ("task_stop", json!({"task_id":child})),
        (
            "task_review",
            json!({"task_id":child,"accepted":true,"expect_rev":1}),
        ),
        (
            "work_retry",
            json!({"task_id":child,"expect_rev":1,"requestId":"expiry"}),
        ),
        (
            "work_answer",
            json!({"task_id":child,"expect_rev":1,"requestId":"expiry","text":"answer"}),
        ),
        ("work_tree", json!({"task_id":root})),
        ("work_events", json!({"task_id":root})),
        ("msg_send", json!({"to":"human","body":"expired"})),
        ("msg_inbox", json!({})),
        ("msg_wait", json!({"timeout_s":1})),
        ("msg_log", json!({"task":root})),
        ("msg_read", json!({"ids":["m-fixture"]})),
        ("msg_close", json!({"task":child})),
        ("tree_status", json!({"task":root})),
    ];
    for update in [
        "UPDATE work_grants SET expires=0",
        "UPDATE work_grants SET revoked=1",
    ] {
        state
            .tasks
            .connection()
            .unwrap()
            .execute(update, [])
            .unwrap();
        for (name, args) in &args {
            let reply = call(&mut rpc, name, args.clone());
            assert_eq!(reply["isError"], true, "{name}: {reply}");
            assert!(reply.to_string().contains("not_allowed"), "{name}: {reply}");
            assert!(
                reply.to_string().contains("Refresh the grant"),
                "{name}: {reply}"
            );
            assert!(!reply.to_string().contains(&token));
        }
        state
            .tasks
            .connection()
            .unwrap()
            .execute(
                "UPDATE work_grants SET revoked=0,expires=?",
                [pacer_foundation::ctx::unix_now() + 3600.0],
            )
            .unwrap();
        assert_ne!(
            call(&mut rpc, "task_status", json!({"task_id":child}))["isError"],
            true
        );
    }
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn token_is_redacted_from_detail_errors_validation_and_logs() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let (token, [_, child, _]) = fixture(&sb);
    let mut store = pacer_store::TaskStore::open(sb.pacer_home()).unwrap();
    let mut task = store.read(child).unwrap().unwrap();
    task["brief"]["goal"] = json!(format!("echo {token}"));
    store
        .update(child, 1, pacer_foundation::ctx::unix_now(), |record| {
            *record = task
        })
        .unwrap();
    sb.set_env("PACER_WORK_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    let mut rpc = sb.mcp();
    let detail = call(&mut rpc, "task_status", json!({"task_id":child}));
    assert_eq!(
        detail["structuredContent"]["brief"]["goal"],
        "echo [redacted]"
    );
    assert!(!detail.to_string().contains(&token), "credential leaked");
    assert_structured(&detail, false);
    let error = call(&mut rpc, "task_status", json!({"task_id":token}));
    assert!(!error.to_string().contains(&token), "credential leaked");
    assert_structured(&error, true);
    let operation_error: Value =
        serde_json::from_str(error["structuredContent"]["error"].as_str().unwrap()).unwrap();
    assert_eq!(operation_error["error"]["code"], "not_allowed");
    let unknown = call(&mut rpc, &token, json!({}));
    assert_eq!(
        unknown,
        json!({"content":[{"type":"text","text":"MCP error -32602: Tool [redacted] not found"}],"isError":true})
    );
    rpc.send_line(&json!({"jsonrpc":"2.0","id":token,"method":"tools/call","params":{"name":"task_status","arguments":{"task_id":7}}}).to_string());
    let validation = rpc.read(std::time::Duration::from_secs(5)).unwrap();
    assert_eq!(
        validation,
        json!({"jsonrpc":"2.0","id":"[redacted]","result":{"content":[{"type":"text","text":"MCP error -32602: Input validation error: Invalid arguments for tool task_status: Invalid input: expected string, received number at task_id"}],"isError":true}})
    );
    assert_eq!(rpc.finish(), Some(0));
    drop(service);
    for entry in std::fs::read_dir(sb.home().parent().unwrap()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "log") {
            assert!(
                !std::fs::read_to_string(path).unwrap().contains(&token),
                "credential leaked in log"
            );
        }
    }
}

#[test]
fn run_grant_catalog_is_scoped_and_deferred_tools_never_use_owner_calls() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let token = format!("prg_{}", "a".repeat(64));
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_ROLE", "orchestrator");
    let mut rpc = sb.mcp();
    let listed = rpc.call("tools/list", json!({}));
    let reference: Value =
        serde_json::from_str(include_str!("../../mcp/src/run_catalog.json")).unwrap();
    assert_eq!(listed["result"]["tools"], reference);
    let reply = call(
        &mut rpc,
        "run_publish",
        json!({"id":"r-fixture","draft":true,"title":"fixture","body":"fixture","expect_rev":1}),
    );
    assert_eq!(reply["isError"], true, "{reply}");
    assert!(reply.to_string().contains("not_allowed"), "{reply}");
    assert!(reply.to_string().contains("Refresh the grant"));
    assert!(!reply.to_string().contains(&token));
    // A live run grant still cannot turn absent S6 handlers into owner calls.
    let mut state = pacer_lifecycle::AdmissionState::open(sb.pacer_home()).unwrap();
    let db = state.tasks.connection().unwrap();
    db.execute_batch("CREATE TABLE IF NOT EXISTS workflow_runs(id TEXT PRIMARY KEY,status TEXT); CREATE TABLE IF NOT EXISTS workflow_turns(id TEXT PRIMARY KEY,run_id TEXT,task_id TEXT); INSERT INTO workflow_runs(id,status) VALUES('r-fixture','running'); INSERT INTO workflow_turns(id,run_id,task_id) VALUES('turn-fixture','r-fixture','task-fixture');").unwrap();
    db.execute("INSERT INTO work_grants(hash,task_id,attempt,expires,kind,conversation_id) VALUES(?,'turn-fixture',0,?,'run','r-fixture')", rusqlite::params![pacer_lifecycle::work_grants::token_hash(&token), pacer_foundation::ctx::unix_now()+3600.0]).unwrap();
    let deferred = call(
        &mut rpc,
        "run_publish",
        json!({"id":"r-fixture","draft":true,"title":"fixture","body":"fixture","expect_rev":1}),
    );
    assert_eq!(deferred["isError"], true);
    assert!(deferred.to_string().contains("unavailable"), "{deferred}");
    // No owner catalog even when work and run credentials coexist.
    let (work_token, _) = fixture(&sb);
    sb.set_env("PACER_WORK_GRANT", &work_token);
    let mut second = sb.mcp();
    assert_eq!(
        second.call("tools/list", json!({}))["result"]["tools"],
        reference
    );
    let args =
        json!({"id":"r-fixture","draft":true,"title":"fixture","body":"fixture","expect_rev":1});
    let mixed = call(&mut second, "run_publish", args.clone());
    assert_structured(&mixed, true);
    let mixed_error: Value =
        serde_json::from_str(mixed["structuredContent"]["error"].as_str().unwrap()).unwrap();
    assert_eq!(mixed_error["error"]["code"], "unavailable");
    assert_eq!(
        mixed_error["error"]["message"], "Run grant operations are unavailable until S6.W9",
        "run bearer must win on invocation: {mixed}"
    );
    for update in [
        "UPDATE work_grants SET revoked=1 WHERE kind='run'",
        "UPDATE work_grants SET revoked=0,expires=0 WHERE kind='run'",
    ] {
        db.execute(update, []).unwrap();
        for connection in [&mut rpc, &mut second] {
            let refused = call(connection, "run_publish", args.clone());
            assert!(refused.to_string().contains("not_allowed"), "{refused}");
            assert!(
                refused.to_string().contains("Refresh the grant"),
                "{refused}"
            );
            assert_eq!(refused["isError"], true);
        }
        db.execute(
            "UPDATE work_grants SET revoked=0,expires=? WHERE kind='run'",
            [pacer_foundation::ctx::unix_now() + 3600.0],
        )
        .unwrap();
        let live = call(&mut rpc, "run_publish", args.clone());
        assert!(live.to_string().contains("unavailable"), "{live}");
    }
    assert_eq!(
        db.query_row(
            "SELECT status FROM workflow_runs WHERE id='r-fixture'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "running"
    );
    assert_eq!(second.finish(), Some(0));
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn scoped_errors_keep_gate_fields_and_redact_echoed_credentials() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};
    struct Peer(Arc<AtomicBool>, Option<std::thread::JoinHandle<()>>);
    impl Drop for Peer {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
            if let Some(thread) = self.1.take() {
                let joined = thread.join();
                if !std::thread::panicking() {
                    assert!(joined.is_ok(), "HTTP fixture failed");
                }
            }
        }
    }
    let mut sb = Sandbox::new(Opts::core_off());
    let token = format!("prg_{}", "b".repeat(64));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let done = stop.clone();
    // This fixture supplies successful run replies while native S6 handlers are
    // deferred. The service-backed test above separately checks persisted grants.
    let credential_state = Arc::new(AtomicUsize::new(0));
    let peer_state = credential_state.clone();
    let credential = token.clone();
    let gate = json!({"code":"not_allowed","message":"Publishing gate is closed","hint":"Resolve the held review","data":{"gate":"review","rev":7}});
    let expected = gate.clone();
    let thread = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut count = 0;
        while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                if socket.read(&mut byte).unwrap_or(0) == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            // A CLI reachability probe can connect and close without an HTTP request.
            // Keep the seven authenticated operation requests (and redirect check) exact.
            if request.is_empty() {
                continue;
            }
            let length = request
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut body = vec![0; length];
            socket.read_exact(&mut body).unwrap();
            if request
                .to_ascii_lowercase()
                .contains("transfer-encoding: chunked")
            {
                let mut tail = Vec::new();
                while !tail.ends_with(b"0\r\n\r\n") {
                    if socket.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    tail.push(byte[0]);
                }
            }

            assert!(
                request.starts_with("POST /v3/ops/run.publish "),
                "{request}"
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {credential}"))
            );
            let lower = request.to_ascii_lowercase();
            assert!(
                lower.contains(&format!("origin: http://127.0.0.1:{port}\r\n")),
                "{request}"
            );
            assert!(lower.contains("x-pacer-client: mcp/stdio\r\n"), "{request}");
            assert!(
                lower.contains("content-type: application/json\r\n"),
                "{request}"
            );
            assert!(count < 7, "redirect was followed");
            if count == 6 {
                write!(socket, "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/redirect-target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                count += 1;
                continue;
            }
            let state = peer_state.load(Ordering::SeqCst);
            let response = if count < 4 {
                match state {
                    0 => json!({"result":{"id":"r-fixture","rev":1}}),
                    1 | 2 => {
                        json!({"error":{"code":"not_allowed","message":"Expired or revoked run grant"}})
                    }
                    _ => unreachable!(),
                }
            } else if count == 4 {
                json!({"error":gate})
            } else {
                json!({"error":{"code":"internal","message":credential,"data":{"echo":credential}}})
            };
            let status = if response.get("result").is_some() {
                "200 OK"
            } else {
                "403 Forbidden"
            };
            let body = response.to_string();
            write!(socket,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            count += 1;
        }
        assert_eq!(count, 7, "expected seven original calls");
    });
    let _peer = Peer(stop, Some(thread));
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_WORK_GRANT", "pwg_other");
    sb.set_env("PACER_PORT", &port.to_string());
    let mut rpc = sb.mcp();
    let args =
        json!({"id":"r-fixture","draft":true,"title":"fixture","body":"fixture","expect_rev":1});
    for state in [1, 2] {
        credential_state.store(0, Ordering::SeqCst);
        let live = call(&mut rpc, "run_publish", args.clone());
        assert_structured(&live, false);
        assert_eq!(live["structuredContent"], json!({"id":"r-fixture","rev":1}));
        // Change the authoritative peer's credential state after success, without
        // restarting MCP. A cached successful result would now be a security bug.
        credential_state.store(state, Ordering::SeqCst);
        let refused = call(&mut rpc, "run_publish", args.clone());
        assert_structured(&refused, true);
        let error: Value =
            serde_json::from_str(refused["structuredContent"]["error"].as_str().unwrap()).unwrap();
        assert_eq!(error["error"]["code"], "not_allowed");
        assert!(
            error["error"]["hint"]
                .as_str()
                .unwrap()
                .contains("Refresh the grant")
        );
    }
    let reply = call(&mut rpc, "run_publish", args.clone());
    assert_structured(&reply, true);
    let error: Value =
        serde_json::from_str(reply["structuredContent"]["error"].as_str().unwrap()).unwrap();
    assert_eq!(error["error"], expected);
    let echoed = call(&mut rpc, "run_publish", args.clone());
    assert_structured(&echoed, true);
    assert!(!echoed.to_string().contains(&token), "credential leaked");
    assert!(echoed.to_string().contains("[redacted]"));
    let redirect = call(&mut rpc, "run_publish", args);
    assert_eq!(redirect["isError"], true, "{redirect}");
    assert!(redirect.to_string().contains("unavailable"), "{redirect}");
    assert_eq!(rpc.finish(), Some(0));
}
