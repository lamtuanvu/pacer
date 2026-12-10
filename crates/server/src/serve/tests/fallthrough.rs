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
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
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
        core_off: false,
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
async fn non_get_to_an_unknown_v3_path_is_405_invalid_input() {
    let (port, server, core, dir) = front_door_without_core().await;
    for method in ["POST", "PUT", "DELETE"] {
        let response = request(port, method, "/v3/nope", BEARER).await;
        assert!(response.starts_with("HTTP/1.1 405"), "{method}: {response}");
        assert!(
            response.to_ascii_lowercase().contains("x-pacer: 1"),
            "missing X-Pacer header: {method}: {response}"
        );
        assert!(
            response
                .contains(r#"{"error":{"code":"invalid_input","message":"method not allowed"}}"#),
            "wrong body: {method}: {response}"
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

/// The desktop capture image route is native (S4.14): with Core down it still answers, and a
/// request that does not exist is `not_found`, never a proxied 502.
#[tokio::test]
async fn desktop_capture_images_are_answered_without_core() {
    let (port, server, core, dir) = front_door_without_core().await;
    let path = "/v3/desktop/capture/00000000-0000-4000-8000-000000000000/image";
    let response = request(port, "GET", path, BEARER).await;
    assert!(response.starts_with("HTTP/1.1 404"), "{response}");
    assert!(
        response.contains("Desktop capture expired or does not exist"),
        "{response}"
    );
    core.shutdown().await;
    server.abort();
    drop(dir);
}

#[tokio::test]
async fn v2_and_deferred_patterns_still_reach_core() {
    let (port, server, core, dir) = front_door_without_core().await;
    // /v2/* and the routes Core still owns are proxied, so they return 502 with
    // Core unavailable. (`/v2/hello` answers natively while Core is down, and
    // session WebSockets are native on main, so neither belongs here.)
    for (method, path, headers) in [
        ("GET", "/v2/tasks", BEARER),
        // Only v3 snapshots are cached natively; v2 is derived by Core.
        ("GET", "/v2/snapshot", BEARER),
        ("GET", "/v3/assistant/turns/turn-1/stream", BEARER),
        ("POST", "/v3/ops/not.a.native.op", BEARER),
        (
            "GET",
            "/v3/runs/run_aaaaaaaaaa/artifacts/art_aaaaaaaaaa",
            BEARER,
        ),
        (
            "GET",
            "/v3/canvas/report/00000000-0000-4000-8000-000000000000",
            BEARER,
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
