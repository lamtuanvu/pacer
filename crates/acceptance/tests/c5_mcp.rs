#![cfg(feature = "test-seams")]
#![allow(clippy::unwrap_used)]
//! C5 uses crates/mcp for both catalogs; never starts an agent or uses owner credentials.
use pacer_acceptance::{Opts, Sandbox};
use serde_json::{Value, json};
#[path = "support/c5_oracle.rs"]
mod oracle;
use std::{
    io::{Read, Write},
    net::TcpListener,
    time::{Duration, Instant},
};

#[test]
fn native_stdio_uses_existing_catalog_and_refuses_a_bad_work_grant() {
    let mut sb = Sandbox::new(Opts::core_off());
    let service = sb.serve();
    let mut rpc = sb.mcp();
    let tools = rpc.call("tools/list", json!({}))["result"]["tools"].clone();
    let oracle = sb.run_on_path(
        oracle::bun().to_str().unwrap(),
        &[
            oracle::source("crates/acceptance/tests/support/c5_registry.ts")
                .to_str()
                .unwrap(),
        ],
    );
    assert_eq!(oracle.code, 0, "{oracle:?}");
    let registry: Value = serde_json::from_str(&oracle.stdout).unwrap();
    // Canvas, questions and feedback/report-limit belong to other cutover slices.
    // Compare the entire in-scope app registry, including descriptions and schemas.
    let mut expected: Vec<Value> = registry
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| {
            let name = tool["name"].as_str().unwrap();
            !name.starts_with("canvas_")
                && !["pacer_question", "guard_feedback", "report_limit"].contains(&name)
        })
        .cloned()
        .collect();
    let mut actual: Vec<Value> = tools
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| !tool["name"].as_str().unwrap().starts_with("canvas_"))
        .cloned()
        .collect();
    expected.sort_by_key(|t| t["name"].as_str().unwrap().to_owned());
    actual.sort_by_key(|t| t["name"].as_str().unwrap().to_owned());
    assert_eq!(actual, expected);
    assert_eq!(rpc.finish(), Some(0));
    sb.set_env("PACER_PORT", &service.port.to_string());
    sb.set_env("PACER_WORK_GRANT", &format!("pwg_{}", "0".repeat(64)));
    let mut rpc = sb.mcp();
    let refused = rpc.call("tools/call", json!({"name":"msg_inbox","arguments":{}}));
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(refused.to_string().contains("grant"), "{refused}");
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn assistant_without_a_link_lists_nothing_and_refuses_calls() {
    let sb = Sandbox::new(Opts::core_off());
    let mut rpc = sb.assistant_mcp();
    assert_eq!(
        rpc.call("tools/list", json!({}))["result"]["tools"],
        json!([])
    );
    let refused = rpc.call("tools/call", json!({"name":"snapshot","arguments":{}}));
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"],
        "This assistant MCP server has no live grant."
    );
    assert_eq!(rpc.finish(), Some(0));
}

#[test]
fn assistant_lists_the_ts_tools_and_calls_only_its_turn_service() {
    let mut sb = Sandbox::new(Opts::core_off());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let grant = format!("pag_{}", "a".repeat(64));
    sb.set_env("PACER_ASSISTANT_GRANT", &grant);
    sb.set_env("PACER_ASSISTANT_TURN", "c5-turn");
    sb.set_env("PACER_ASSISTANT_URL", &format!("http://127.0.0.1:{port}/"));
    // A tempting owner token exists but may never be used by this door.
    std::fs::write(sb.pacer_home().join("token"), "never-use-owner").unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("assistant request missing: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&buf[..n]);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&bytes[..end]);
                let len = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|n| n.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + len {
                    break;
                }
            }
        }
        let request = String::from_utf8(bytes).unwrap();
        assert!(request.starts_with("POST /v3/ops/assistant.tool "));
        assert!(request.contains(&format!("Bearer {grant}")));
        assert!(!request.contains("never-use-owner"));
        let body: Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"turnId":"c5-turn","name":"snapshot","params":{"unstripped":"value"}})
        );
        let body = json!({"result":{"fixture":"one turn"}}).to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    });
    let mut rpc = sb.assistant_mcp();
    let init=rpc.call("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"c5","version":"1"}}));
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    let catalog: Value =
        serde_json::from_str(include_str!("../../mcp/src/assistant_catalog.json")).unwrap();
    assert_eq!(
        rpc.call("tools/list", json!({}))["result"]["tools"],
        catalog
    );
    let value = rpc.call(
        "tools/call",
        json!({"name":"snapshot","arguments":{"unstripped":"value"}}),
    );
    assert_eq!(
        value["result"]["structuredContent"],
        json!({"fixture":"one turn"})
    );
    assert_eq!(rpc.finish(), Some(0));
    server.join().unwrap();
}

#[test]
fn native_assistant_door_obeys_real_turn_grants_and_catalog_is_not_authority() {
    let mut sb = Sandbox::new(Opts::core_off());
    sb.set_env(
        "PACER_ACCEPTANCE_PACER",
        &std::env::var("PACER_ACCEPTANCE_PACER").unwrap(),
    );
    let out = sb.run_on_path(
        oracle::bun().to_str().unwrap(),
        &[
            oracle::source("crates/acceptance/tests/support/c5_assistant_grants.ts")
                .to_str()
                .unwrap(),
        ],
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("PASS:"), "{out:?}");
}
