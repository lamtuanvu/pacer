#![allow(clippy::unwrap_used)]
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn request(port: u16, method: &str, path: &str, headers: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    stream.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{headers}\r\n").as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    String::from_utf8(bytes).unwrap()
}

/// A front door whose Core is unavailable: a native answer succeeds, a
/// forwarded request gets 502 `pacer core is restarting`.
async fn front_door_without_core() -> (
    u16,
    tokio::task::JoinHandle<()>,
    Arc<core_child::CoreChild>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Ctx::with(
        dir.path().into(),
        dir.path().join("pacer"),
        Default::default(),
        1_800_000_000.0,
    );
    let core = Arc::new(core_child::CoreChild::spawn(vec![], HashMap::new(), None));
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(Listener {
        core: core.clone(),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "token".into(),
        registry: service_registry(""),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
    });
    let server = tokio::spawn(async move {
        axum::serve(
            socket,
            Router::new().fallback(any(handle)).with_state(state),
        )
        .await
        .unwrap();
    });
    (port, server, core, dir)
}

const BEARER: &str = "Authorization: Bearer token\r\n";

#[tokio::test]
async fn unknown_v3_paths_get_a_native_json_404() {
    let (port, server, core, dir) = front_door_without_core().await;
    for path in [
        "/v3/nope",
        "/v3/tasks/one/log",
        "/v3/tasks/one/log?follow=0",
    ] {
        let response = request(port, "GET", path, BEARER).await;
        assert!(response.starts_with("HTTP/1.1 404"), "{path}: {response}");
        assert!(
            response.to_ascii_lowercase().contains("x-pacer: 1"),
            "missing X-Pacer header: {path}: {response}"
        );
        assert!(
            response.contains(r#"{"error":{"code":"unknown_op","message":"not found"}}"#),
            "wrong body: {path}: {response}"
        );
    }
    core.shutdown().await;
    server.abort();
    drop(dir);
}

#[tokio::test]
async fn state_and_console_paths_get_a_plain_404() {
    let (port, server, core, dir) = front_door_without_core().await;
    for (method, path) in [
        ("GET", "/state"),
        ("POST", "/state"),
        ("GET", "/console/settings"),
        ("POST", "/console/settings"),
    ] {
        let response = request(port, method, path, BEARER).await;
        assert!(
            response.starts_with("HTTP/1.1 404"),
            "{method} {path}: {response}"
        );
        assert!(
            response.ends_with("not found\n"),
            "{method} {path}: {response}"
        );
    }
    core.shutdown().await;
    server.abort();
    drop(dir);
}

#[tokio::test]
async fn other_bearer_paths_answer_natively() {
    let (port, server, core, dir) = front_door_without_core().await;
    let get = request(port, "GET", "/whatever", BEARER).await;
    assert!(get.starts_with("HTTP/1.1 404"), "{get}");
    assert!(get.ends_with("not found\n"), "{get}");
    let post = request(port, "POST", "/whatever", BEARER).await;
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    assert!(post.ends_with("method not allowed\n"), "{post}");
    core.shutdown().await;
    server.abort();
    drop(dir);
}

#[tokio::test]
async fn v2_and_deferred_patterns_still_reach_core() {
    let (port, server, core, dir) = front_door_without_core().await;
    // /v2/* is still proxied, so it returns 502 with Core unavailable.
    for (method, path, headers) in [
        ("GET", "/v2/hello", BEARER),
        ("GET", "/v3/assistant/turns/turn-1/stream", BEARER),
        (
            "GET",
            "/v3/tasks/one/session",
            "Authorization: Bearer token\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
        ),
    ] {
        let response = request(port, method, path, headers).await;
        assert!(
            response.starts_with("HTTP/1.1 502"),
            "{method} {path}: {response}"
        );
    }
    core.shutdown().await;
    server.abort();
    drop(dir);
}
