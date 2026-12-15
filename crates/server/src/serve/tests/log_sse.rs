#![allow(clippy::unwrap_used)]
use super::*;
use axum::http::Method;
use http_body_util::BodyExt;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde_json::json;
use std::{path::Path, time::Duration};

const ID: &str = "t-20261102-101125-16a9";

async fn listener(home: &Path, forwarded: bool) -> (u16, tokio::task::JoinHandle<()>) {
    listener_with_core(
        home,
        forwarded,
        Arc::new(core_child::CoreChild::unavailable()),
    )
    .await
}
async fn listener_with_core(
    home: &Path,
    forwarded: bool,
    core: Arc<core_child::CoreChild>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let ctx = Ctx::with(home.into(), home.into(), Default::default(), 1000.0);
    let state = Arc::new(Listener {
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        core,
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "test-token".into(),
        registry: service_registry("*"),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: forwarded,
        forward_events: false,
        snapshot: read_cache::ReadCache::new(),
        forward_hello: false,
        forward_snapshot: false,
        forward_session_exchange: false,
        core_off: false,
    });
    let app = Router::new()
        .fallback(any(handle))
        .with_state(state.clone());
    struct StopCore(Arc<core_child::CoreChild>);
    impl Drop for StopCore {
        fn drop(&mut self) {
            let core = self.0.clone();
            tokio::spawn(async move {
                core.shutdown().await;
            });
        }
    }
    let guard = StopCore(state.core.clone());
    let task = tokio::spawn(async move {
        let _guard = guard;
        axum::serve(socket, app).await.unwrap();
    });
    (port, task)
}

fn request(port: u16, path: &str, method: Method, authorized: bool) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://127.0.0.1:{port}{path}"));
    if authorized {
        builder = builder.header("authorization", "Bearer test-token");
    }
    builder.body(Body::empty()).unwrap()
}

fn client() -> Client<HttpConnector, Body> {
    Client::builder(TokioExecutor::new()).build_http()
}

fn task(home: &Path, run: &Path, state: &str) {
    std::fs::create_dir(run).unwrap();
    let mut store = pacer_store::TaskStore::open(home).unwrap();
    store.insert(&json!({"id":ID,"rev":1,"state":state,"createdAt":1000.0,"brief":{"repo":"/tmp/repo"},"attempts":[],"run":{"dir":run}}), 1000.0).unwrap();
}

#[tokio::test]
async fn authenticated_listener_dispatch_and_fallback() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    task(home.path(), &run, "done");
    std::fs::write(run.join("stdout"), "hello\n").unwrap();
    let (port, server) = listener(home.path(), false).await;
    let client = client();
    let path = format!("/v3/tasks/{ID}/log?follow=1");
    let unauth = client
        .request(request(port, &path, Method::GET, false))
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .request(request(port, &path, Method::GET, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let body = tokio::time::timeout(Duration::from_secs(4), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    let body = String::from_utf8(body.to_vec()).unwrap();
    assert!(body.starts_with(": connected\n\nevent: log\n"));
    assert!(body.ends_with("event: done\ndata: {}\n\n"));
    for (path, method, status) in [
        (
            format!("/v3/tasks/{ID}/log"),
            Method::GET,
            // B9-5: without follow=1 this is TS's unknown_op 404, not a forward.
            StatusCode::NOT_FOUND,
        ),
        ("/v3/events?since=0".into(), Method::GET, StatusCode::OK),
        (path.clone(), Method::POST, StatusCode::METHOD_NOT_ALLOWED),
        (
            "/v3/tasks/missing/log?follow=1".into(),
            Method::GET,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let response = client
            .request(request(port, &path, method, true))
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{path}");
    }
    server.abort();
    let (port, server) = listener(home.path(), true).await;
    let response = client
        .request(request(port, &path, Method::GET, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    server.abort();
}

#[tokio::test]
async fn listener_appends_and_drains_bounded_chunks_before_done() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    task(home.path(), &run, "running");
    let (port, server) = listener(home.path(), false).await;
    let client = client();
    let path = format!("/v3/tasks/{ID}/log?follow=1");
    let response = client
        .request(request(port, &path, Method::GET, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let first = tokio::time::timeout(Duration::from_secs(2), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.into_data().unwrap(), ": connected\n\n");
    std::fs::write(run.join("stdout"), "a".repeat(256 * 1024 * 5)).unwrap();
    std::fs::write(run.join("exit"), "0").unwrap();
    let rest = tokio::time::timeout(Duration::from_secs(5), body.collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    let rest = String::from_utf8(rest.to_vec()).unwrap();
    let frames: Vec<_> = rest
        .split("\n\n")
        .filter(|frame| !frame.is_empty())
        .collect();
    assert_eq!(frames.len(), 6);
    assert!(
        frames[..5]
            .iter()
            .all(|frame| frame.starts_with("event: log\n"))
    );
    assert_eq!(frames[5], "event: done\ndata: {}");
    server.abort();
}

#[tokio::test]
async fn followers_continue_reading_while_the_run_writes() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    task(home.path(), &run, "running");
    let (port, server) = listener(home.path(), false).await;
    let path = format!("/v3/tasks/{ID}/log?follow=1");
    let client = client();
    let mut bodies = Vec::new();
    for _ in 0..2 {
        let response = client
            .request(request(port, &path, Method::GET, true))
            .await
            .unwrap();
        let mut body = response.into_body();
        body.frame().await.unwrap().unwrap();
        bodies.push(body);
    }
    // A follower that connects while the others are attached reads the same file.
    let response = client
        .request(request(port, &path, Method::GET, true))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut initial = response.into_body();
    initial.frame().await.unwrap().unwrap();
    bodies.push(initial);
    std::fs::write(run.join("stdout"), "while locked").unwrap();
    for body in &mut bodies {
        let frame = tokio::time::timeout(Duration::from_secs(3), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&frame.into_data().unwrap()).contains("while locked"));
    }
    server.abort();
}

#[tokio::test]
async fn a_native_run_follows_as_rendered_text() {
    let home = tempfile::tempdir().unwrap();
    let run = home.path().join("run");
    task(home.path(), &run, "done");
    std::fs::write(run.join("launch.json"), r#"{"driver":"claude"}"#).unwrap();
    let line = json!({"seq":1,"dir":"out","at":0,"msg":{"type":"assistant","message":{"content":[{"type":"text","text":"rendered"}]}}});
    std::fs::write(run.join("protocol.jsonl"), format!("{line}\n")).unwrap();
    std::fs::write(run.join("stdout"), "legacy").unwrap();
    let (port, server) = listener(home.path(), false).await;
    let response = client()
        .request(request(
            port,
            &format!("/v3/tasks/{ID}/log?follow=1"),
            Method::GET,
            true,
        ))
        .await
        .unwrap();
    let body = tokio::time::timeout(Duration::from_secs(4), response.into_body().collect())
        .await
        .unwrap()
        .unwrap()
        .to_bytes();
    assert_eq!(
        String::from_utf8(body.to_vec()).unwrap(),
        ": connected\n\nevent: log\ndata: {\"stdout\":\"rendered\\n\",\"stderr\":\"\"}\n\nevent: done\ndata: {}\n\n"
    );
    server.abort();
}
