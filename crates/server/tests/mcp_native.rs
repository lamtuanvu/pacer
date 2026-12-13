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

#[test]
fn disconnect_while_review_worker_waits_on_task_lock_records_nothing() {
    assert_cancelled_review_records_nothing(false);
    assert_cancelled_review_records_nothing(true);
}

fn assert_cancelled_review_records_nothing(notification: bool) {
    use pacer_foundation::lock::{LockOptions, with_lock};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let root = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        root.path().join("home"),
        root.path().join("pacer"),
        Default::default(),
        100.0,
    );
    let id = "t-20261213-000006-abcd";
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).unwrap();
    store.insert(&json!({"id":id,"rev":1,"state":"done","createdAt":10,"brief":{"repo":root.path(),"goal":"blocked review"},"attempts":[]}),10.0).unwrap();
    let before = store.read(id).unwrap().unwrap();
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let lock_ctx = ctx.clone();
    let holder = std::thread::spawn(move || {
        with_lock(
            &lock_ctx,
            &format!("task-{id}"),
            LockOptions::default(),
            || {
                held_tx.send(()).unwrap();
                // Bounded even if an assertion in the driver fails.
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            },
        )
        .unwrap();
    });
    held_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let mut release = Some(release_tx);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let server = McpServer::new(Mode::Planner, "test", NativeBackend::new(ctx.clone())).unwrap();
        let (mut tx, rx) = tokio::io::duplex(4096);
        let (output, replies) = tokio::io::duplex(4096);
        let connection = tokio::spawn(pacer_server::mcp::run_stdio_cancel_on_eof(server, BufReader::new(rx), output));
        tx.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"task_review","arguments":{"task_id":id,"verdict":"accept","expect_rev":1}}})).as_bytes()).await.unwrap();
        let start = Instant::now();
        // The operation lease proves spawn_blocking entered the real review worker.
        while !ctx.pacer_home.join("desktop-updates/admission.sqlite").exists() {
            assert!(start.elapsed() < Duration::from_secs(3), "review worker did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if notification {
            tx.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":1}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n").await.unwrap();
            let mut lines = BufReader::new(replies).lines();
            let ping = tokio::time::timeout(Duration::from_secs(1), lines.next_line()).await.unwrap().unwrap().unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&ping).unwrap()["id"], 2);
            release.take().unwrap().send(()).unwrap();
            // Keep the connection open as the blocking worker leaves its lock.
            assert!(tokio::time::timeout(Duration::from_millis(150), lines.next_line()).await.is_err());
        }
        tx.shutdown().await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), connection).await.unwrap().unwrap().unwrap();
    });
    if let Some(release) = release {
        release.send(()).unwrap();
    }
    holder.join().unwrap();
    // Dropping the runtime joins started blocking work, so a late write cannot escape this assertion.
    drop(runtime);
    assert_eq!(store.read(id).unwrap().unwrap(), before);
    assert!(!ctx.pacer_home.join("state/activity.jsonl").exists());
}

#[tokio::test]
async fn cancellation_notification_drops_matching_request_and_allows_ping() {
    use pacer_server::mcp::{BackendFuture, run_stdio_cancel_on_eof};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    struct Waiter {
        started: Arc<tokio::sync::Notify>,
        dropped: Arc<AtomicBool>,
    }
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    impl Backend for Waiter {
        fn call(&self, _: &str, _: serde_json::Value) -> BackendFuture<'_> {
            Box::pin(async move {
                let _guard = Dropped(self.dropped.clone());
                self.started.notify_one();
                std::future::pending().await
            })
        }
    }
    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let server = McpServer::new(
        Mode::Planner,
        "test",
        Waiter {
            started: started.clone(),
            dropped: dropped.clone(),
        },
    )
    .unwrap();
    let (mut input, rx) = tokio::io::duplex(4096);
    let (output, replies) = tokio::io::duplex(4096);
    let task = tokio::spawn(run_stdio_cancel_on_eof(server, BufReader::new(rx), output));
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"task_wait\",\"arguments\":{\"task_id\":\"x\"}}}\n").await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .unwrap();
    // A string id is distinct from its numeric spelling, and an unknown id is harmless.
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"7\"}}\n{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n").await.unwrap();
    let mut replies = BufReader::new(replies).lines();
    let first = tokio::time::timeout(Duration::from_secs(1), replies.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&first).unwrap()["id"],
        8
    );
    assert!(!dropped.load(Ordering::SeqCst));
    input.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":7}}\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n").await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(1), replies.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&next).unwrap()["id"],
        9
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    input.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    assert!(replies.next_line().await.unwrap().is_none());
}
