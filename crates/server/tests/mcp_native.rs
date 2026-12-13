#![allow(clippy::unwrap_used)]
use pacer_foundation::Ctx;
use pacer_server::{
    mcp::{Backend, McpServer, Mode},
    mcp_server::NativeBackend,
};
use serde_json::json;

#[tokio::test]
async fn native_owner_routes_store_reads_and_preserves_planner_inbox() {
    let root = tempfile::tempdir().unwrap();
    let mut ctx = Ctx::with(
        root.path().into(),
        root.path().join("pacer"),
        Default::default(),
        100.0,
    );
    ctx.env
        .insert("PACER_PLANNER_SESSION".into(), "codex:one".into());
    let backend = NativeBackend::new(ctx);
    let inbox = backend.call("msg_inbox", json!({})).await.unwrap();
    assert!(inbox["participant"].as_str().unwrap().contains("codex"));
    let missing = backend
        .call("task_status", json!({"task_id":"missing"}))
        .await
        .unwrap_err();
    assert!(missing.contains("unknown_task"));
}

#[tokio::test]
async fn native_tool_validation_precedes_backend_and_unknown_keys_are_stripped() {
    let root = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        root.path().into(),
        root.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let server = McpServer::new(Mode::Planner, "test", NativeBackend::new(ctx)).unwrap();
    let reply = server.handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"msg_inbox","arguments":{"unexpected":true}}})).await.unwrap();
    assert_eq!(
        reply["result"]["structuredContent"]["participant"],
        "external:mcp"
    );
    let bad = server.handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"task_status","arguments":{"task_id":3}}})).await.unwrap();
    assert_eq!(bad["result"]["isError"], true);
    assert!(bad.to_string().contains("Input validation error"));
}

#[tokio::test]
async fn production_transport_cancels_a_pending_call_at_disconnect() {
    use pacer_server::mcp::{BackendFuture, run_stdio_cancel_on_eof};
    use tokio::io::{AsyncWriteExt, BufReader};
    struct Pending {
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
        started: std::sync::Arc<tokio::sync::Notify>,
    }
    struct Dropped(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    impl Backend for Pending {
        fn call(&self, _: &str, _: serde_json::Value) -> BackendFuture<'_> {
            Box::pin(async move {
                let _guard = Dropped(self.cancelled.clone());
                self.started.notify_one();
                std::future::pending().await
            })
        }
    }
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let server = McpServer::new(
        Mode::Planner,
        "test",
        Pending {
            cancelled: cancelled.clone(),
            started: started.clone(),
        },
    )
    .unwrap();
    let (mut tx, rx) = tokio::io::duplex(4096);
    let task = tokio::spawn(run_stdio_cancel_on_eof(
        server,
        BufReader::new(rx),
        tokio::io::sink(),
    ));
    tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"task_wait\",\"arguments\":{\"task_id\":\"x\"}}}\n").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
        .await
        .unwrap();
    tx.shutdown().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(cancelled.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn orchestrator_without_grant_exposes_only_the_fail_closed_tool() {
    struct Refuse;
    impl Backend for Refuse {
        fn call(&self, _: &str, _: serde_json::Value) -> pacer_server::mcp::BackendFuture<'_> {
            panic!("fail-closed tool must not invoke backend")
        }
    }
    let server = McpServer::new(Mode::RunGrantRequired, "test", Refuse).unwrap();
    let list = server
        .handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
        .await
        .unwrap();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["tools"][0]["name"], "run_grant_required");
    let reply = server.handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_grant_required","arguments":{}}})).await.unwrap();
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["structuredContent"]["error"],
        "PACER_ROLE=orchestrator requires a live PACER_RUN_GRANT"
    );
}

#[tokio::test]
async fn native_boundary_decodes_reserved_scalars_and_refuses_unrepresentable_values() {
    let root = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        root.path().into(),
        root.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let backend = NativeBackend::new(ctx);
    let scalar = "\u{f0000}";
    let error = backend
        .call(
            "task_status",
            pacer_server::mcp::from_value(json!({"task_id":scalar})),
        )
        .await
        .unwrap_err();
    let wire = pacer_server::mcp::stringify_json(&serde_json::Value::String(error), None);
    assert!(wire.contains(scalar), "{wire}");
    let arguments = pacer_server::mcp::parse_json(r#"{"task_id":"\ud800"}"#).unwrap();
    assert!(
        backend
            .call("task_status", arguments)
            .await
            .unwrap_err()
            .contains("invalid_input")
    );
}
