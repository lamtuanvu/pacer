#![allow(clippy::unwrap_used)]
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};

fn call(rpc: &mut pacer_acceptance::Rpc, name: &str, arguments: Value) -> Value {
    rpc.call("tools/call", json!({"name":name,"arguments":arguments}))["result"].clone()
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
fn expired_grant_refuses_every_work_tool_with_refresh_hint() {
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
    for (name, args) in args {
        let reply = call(&mut rpc, name, args);
        assert_eq!(reply["isError"], true, "{name}: {reply}");
        assert!(reply.to_string().contains("not_allowed"), "{name}: {reply}");
        assert!(
            reply.to_string().contains("Refresh the grant"),
            "{name}: {reply}"
        );
        assert!(!reply.to_string().contains(&token));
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
    for (name, args) in [
        ("task_status", json!({"task_id":child})),
        ("task_status", json!({"task_id":token})),
        (&*token, json!({})),
    ] {
        let reply = call(&mut rpc, name, args);
        assert!(!reply.to_string().contains(&token), "credential leaked");
    }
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
    sb.set_env("PACER_WORK_GRANT", "pwg_other");
    let mut second = sb.mcp();
    assert_eq!(
        second.call("tools/list", json!({}))["result"]["tools"],
        reference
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
        atomic::{AtomicBool, Ordering},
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
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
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

            assert!(request.starts_with("POST /v3/ops/run.publish "));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains(&format!("authorization: bearer {credential}"))
            );
            let error = if count == 0 {
                gate.clone()
            } else {
                json!({"code":"internal","message":credential,"data":{"echo":credential}})
            };
            let body = json!({"error":error}).to_string();
            write!(socket,"HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
            count += 1;
            if count == 2 {
                return;
            }
        }
    });
    let _peer = Peer(stop, Some(thread));
    sb.set_env("PACER_RUN_GRANT", &token);
    sb.set_env("PACER_PORT", &port.to_string());
    let mut rpc = sb.mcp();
    let args =
        json!({"id":"r-fixture","draft":true,"title":"fixture","body":"fixture","expect_rev":1});
    let reply = call(&mut rpc, "run_publish", args.clone());
    assert_eq!(reply["isError"], true);
    let error: Value =
        serde_json::from_str(reply["structuredContent"]["error"].as_str().unwrap()).unwrap();
    assert_eq!(error["error"], expected);
    let echoed = call(&mut rpc, "run_publish", args);
    assert_eq!(echoed["isError"], true);
    assert!(!echoed.to_string().contains(&token), "credential leaked");
    assert!(echoed.to_string().contains("[redacted]"));
    assert_eq!(rpc.finish(), Some(0));
}
