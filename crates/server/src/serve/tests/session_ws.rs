//! End-to-end tests for the native session WebSocket handler (`session_ws.rs`).
//!
//! These mirror the removed `src/serve/session-ws.ts` behavior through the TCP
//! listener: live relay with viewer admission, offline replay of a recording,
//! the auth and status matrices, and the close codes for invalid client frames.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use axum::{
    Router,
    http::{HeaderValue, Method},
    routing::any,
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioExecutor;
use pacer_sessions::framing::{LogHeader, WireDecoder, encode_header, encode_record, wire};
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// Numeric value of a close code (CloseCode is non-field-less, so no `as` cast).
fn close_number(code: CloseCode) -> u16 {
    match code {
        CloseCode::Normal => 1000,
        CloseCode::Away => 1001,
        CloseCode::Protocol => 1002,
        CloseCode::Unsupported => 1003,
        CloseCode::Invalid => 1007,
        CloseCode::Policy => 1008,
        CloseCode::Size => 1009,
        CloseCode::Error => 1011,
        _ => 0,
    }
}
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};

use std::sync::atomic::{AtomicUsize, Ordering};
static SOCK_N: AtomicUsize = AtomicUsize::new(0);

/// Bind a socket on a short path (the deep session dir can exceed SUN_LEN). Writes
/// `session.sock.path` so `session_socket(dir)` points the relay at this path.
fn short_socket(dir: &std::path::Path, tag: &str) -> std::path::PathBuf {
    let n = SOCK_N.fetch_add(1, Ordering::SeqCst);
    let sock = std::env::temp_dir().join(format!("ts-{}-{tag}-{n}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("session.sock.path"), sock.to_str().unwrap()).unwrap();
    sock
}

use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

const HELLO: u8 = 1;
const SNAPSHOT: u8 = 2;
const OUTPUT: u8 = 3;
const CONTROL: u8 = 5;
const INPUT: u8 = 10;
const DELIVER: u8 = 13;

type WsClient =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type WsWrite = futures_util::stream::SplitSink<WsClient, Message>;
type WsRead = futures_util::stream::SplitStream<WsClient>;

fn task_id() -> String {
    "t-20261201-125338-eab1".to_string()
}

fn uuid() -> String {
    "11111111-1111-4111-8111-111111111111".to_string()
}

/// Boot the listener with a sandboxed home and the given env overrides.
async fn listener(home: &std::path::Path, env: HashMap<String, String>) -> (u16, JoinHandle<()>) {
    let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = socket.local_addr().unwrap().port();
    let ctx = Ctx::with(home.into(), home.into(), env, 1000.0);
    let state = Arc::new(Listener {
        core: Arc::new(core_child::CoreChild::unavailable()),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "test-token".into(),
        registry: service_registry("*"),
        scoped_work: false,
        plugins: crate::native::plugins::Service::default(),
        forward_log_follow: false,
        forward_events: false,
    });
    let app = Router::new().fallback(any(handle)).with_state(state);
    let server = tokio::spawn(async move {
        axum::serve(socket, app).await.unwrap();
    });
    (port, server)
}

/// Register a running (non-hosted) task whose current run lives in `run_dir`.
fn install_task(home: &std::path::Path, id: &str, run_dir: &std::path::Path) {
    let task = json!({
        "id": id,
        "rev": 1,
        "createdAt": 1000.0,
        "state": "running",
        "brief": {"repo": "org/repo"},
        "attempts": [],
        "run": {"dir": run_dir.to_str().unwrap()}
    });
    let mut store = pacer_store::TaskStore::open(home).unwrap();
    store.insert(&task, 1000.0).unwrap();
}

/// A sandboxed run directory under `home` for `id`, created up front.
fn run_dir(home: &std::path::Path, id: &str) -> std::path::PathBuf {
    let dir = home.join("sandbox").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write a recording (log + checkpoint + exit) so `offline` can replay it.
fn write_recording(dir: &std::path::Path, outputs: &[&[u8]]) {
    std::fs::create_dir_all(dir).unwrap();
    let header = encode_header(&LogHeader {
        cols: 80,
        rows: 24,
        started_at: 1000.0,
        generation: 1,
        output_offset: Some(0),
    })
    .unwrap();
    let mut log = header;
    for output in outputs {
        log.extend_from_slice(&encode_record(1, 1001.0, output));
    }
    std::fs::write(dir.join("session.log"), log).unwrap();
    let ckpt = json!({"outputOffset": outputs.iter().map(|o| o.len() as u64).sum::<u64>(), "generation": 1, "cols": 80, "rows": 24});
    std::fs::write(dir.join("session.ckpt"), serde_json::to_vec(&ckpt).unwrap()).unwrap();
    std::fs::write(dir.join("exit"), "0").unwrap();
    std::fs::write(dir.join("session.ended"), "3000.0").unwrap();
}

/// Open a WebSocket to the listener as the service bearer.
async fn connect_ws(port: u16, path: &str) -> (WsWrite, WsRead) {
    let url = format!("ws://127.0.0.1:{port}{path}");
    let mut request = url.into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_static("Bearer test-token"),
    );
    let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    socket.split()
}

async fn next_msg(source: &mut WsRead) -> Message {
    tokio::time::timeout(Duration::from_secs(3), source.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

/// HTTP round trip for status-only assertions (carries WS upgrade headers so the
/// session route matches, but answers a plain 4xx over HTTP).
async fn ws_status(port: u16, path: &str, auth: bool) -> StatusCode {
    let client = hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http();
    let mut builder = hyper::Request::builder()
        .method(Method::GET)
        .uri(format!("http://127.0.0.1:{port}{path}"))
        .header("upgrade", "websocket")
        .header("connection", "Upgrade")
        .header("host", format!("127.0.0.1:{port}"));
    if auth {
        builder = builder.header("authorization", "Bearer test-token");
    }
    client
        .request(builder.body(String::new()).unwrap())
        .await
        .unwrap()
        .status()
}

// ---------------------------------------------------------------------------
// Live relay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_relay_forwards_snapshot_output_and_control_and_rewrites_hello() {
    let home = tempfile::tempdir().unwrap();
    let dir = run_dir(home.path(), &task_id());
    install_task(home.path(), &task_id(), &dir);
    // A non-bridged live socket straight from the core.
    let host = tokio::spawn({
        let dir = dir.clone();
        async move {
            let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
            let (mut stream, _) = listener.accept().await.unwrap();
            let snap = wire(
                SNAPSHOT,
                json!({"cols":80,"rows":24}).to_string().as_bytes(),
            )
            .unwrap();
            stream.write_all(&snap).await.unwrap();
            // Echo the (rewritten) hello back as a control frame for verification.
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let mut decoder = WireDecoder::default();
            let frames = decoder.push(&buf[..n]).unwrap();
            for frame in frames {
                if frame.kind == HELLO {
                    let body: serde_json::Value = serde_json::from_slice(&frame.data).unwrap();
                    let echo = json!({
                        "echoClient": body["client"],
                        "echoFrom": body["from"],
                        "readOnly": body["readOnly"]
                    });
                    stream
                        .write_all(&wire(CONTROL, echo.to_string().as_bytes()).unwrap())
                        .await
                        .unwrap();
                }
            }
            stream
                .write_all(&wire(OUTPUT, b"hello-output").unwrap())
                .await
                .unwrap();
            stream
                .write_all(&wire(CONTROL, b"{\"cursor\":1}").unwrap())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) =
        connect_ws(port, &format!("/v2/tasks/{}/session?from=4", task_id())).await;
    let hello = wire(HELLO, b"{\"geometry\":{}}").unwrap();
    sink.send(Message::binary(hello)).await.unwrap();

    // Snapshot arrives as JSON text.
    let snap = next_msg(&mut source).await;
    let Message::Text(text) = snap else {
        panic!("snapshot must be text")
    };
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["type"], "snapshot");

    // Hello echo shows the client rewrite (client=app, from spliced in).
    let echo = next_msg(&mut source).await;
    let Message::Text(text) = echo else {
        panic!("echo must be text")
    };
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["echoClient"], "app");
    assert_eq!(value["echoFrom"], 4);

    // Output crosses as binary, control as text.
    let out = next_msg(&mut source).await;
    let Message::Binary(bytes) = out else {
        panic!("output must be binary")
    };
    let mut d = WireDecoder::default();
    let frame = d.push(&bytes).unwrap().remove(0);
    assert_eq!(frame.kind, OUTPUT);
    assert_eq!(frame.data, b"hello-output");

    let ctrl = next_msg(&mut source).await;
    let Message::Text(text) = ctrl else {
        panic!("control must be text")
    };
    assert!(text.contains("\"cursor\":1"));

    server.abort();
    host.abort();
}

#[tokio::test]
async fn deliver_from_client_closes_1002() {
    let home = tempfile::tempdir().unwrap();
    let dir = run_dir(home.path(), &task_id());
    install_task(home.path(), &task_id(), &dir);
    let _host = tokio::spawn({
        let dir = dir.clone();
        async move {
            let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) =
        connect_ws(port, &format!("/v3/tasks/{}/session", task_id())).await;
    let deliver = wire(DELIVER, b"{}").unwrap();
    sink.send(Message::binary(deliver)).await.unwrap();
    let reply = next_msg(&mut source).await;
    let Message::Close(frame) = reply else {
        panic!("expected close, got {reply:?}")
    };
    assert_eq!(close_number(frame.as_ref().unwrap().code), 1002);
    server.abort();
}

#[tokio::test]
async fn incomplete_binary_frame_closes_1002() {
    let home = tempfile::tempdir().unwrap();
    let dir = run_dir(home.path(), &task_id());
    install_task(home.path(), &task_id(), &dir);
    let _host = tokio::spawn({
        let dir = dir.clone();
        async move {
            let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) =
        connect_ws(port, &format!("/v3/tasks/{}/session", task_id())).await;
    // A binary message that is not a full wire frame (kind + 3 of 4 length bytes).
    sink.send(Message::binary(vec![OUTPUT, 0, 0, 0]))
        .await
        .unwrap();
    let reply = next_msg(&mut source).await;
    let Message::Close(frame) = reply else {
        panic!("expected close, got {reply:?}")
    };
    assert_eq!(close_number(frame.as_ref().unwrap().code), 1002);
    server.abort();
}

// ---------------------------------------------------------------------------
// Offline replay
// ---------------------------------------------------------------------------

#[tokio::test]
async fn replay_splices_from_the_requested_offset() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    write_recording(&dir, &[b"pre", b"post"]);
    let (port, server) = listener(home.path(), HashMap::new()).await;
    // `from=3` should skip the 3-byte "pre" prefix and start at "post".
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session?from=3")).await;
    sink.send(Message::binary(wire(HELLO, b"{}").unwrap()))
        .await
        .unwrap();
    let mut seen_post = false;
    let mut saw_pre = false;
    loop {
        match next_msg(&mut source).await {
            Message::Binary(b) => {
                let mut d = WireDecoder::default();
                let frame = d.push(&b).unwrap().remove(0);
                if frame.kind == OUTPUT {
                    if frame.data == b"post" {
                        seen_post = true;
                    }
                    if frame.data == b"pre" {
                        saw_pre = true;
                    }
                }
            }
            Message::Close(_) => break,
            Message::Text(_) => {} // exit
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(seen_post, "replay did not start at the from offset");
    assert!(!saw_pre, "replay must skip output before the from offset");
    server.abort();
}

#[tokio::test]
async fn replay_ends_with_exit_then_normal_close() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    write_recording(&dir, &[b"only"]);
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v2/tasks/{id}/session")).await;
    let hello = wire(HELLO, b"{}").unwrap();
    sink.send(Message::binary(hello)).await.unwrap();
    let mut saw_exit = false;
    loop {
        match next_msg(&mut source).await {
            Message::Close(_) => break,
            Message::Text(t) if t.contains("\"type\":\"exit\"") => saw_exit = true,
            _ => {}
        }
    }
    assert!(saw_exit, "replay must end with an exit frame");
    server.abort();
}

// ---------------------------------------------------------------------------
// Status matrix
// ---------------------------------------------------------------------------

#[test]
fn route_matches_only_the_ts_id_classes() {
    use crate::serve::session_ws::{Route, route};
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("upgrade", "websocket".parse().unwrap());
    headers.insert("connection", "Upgrade".parse().unwrap());
    let u = "12345678-1234-1234-1234-123456789abc";
    assert!(matches!(
        route("/v3/tasks/a_b-9/session", &headers),
        Some(Route::Task { .. })
    ));
    assert!(matches!(
        route("/v2/tasks/a_b-9/session", &headers),
        Some(Route::Task { .. })
    ));
    assert!(matches!(
        route(&format!("/v3/terminals/{u}/session"), &headers),
        Some(Route::Terminal { .. })
    ));
    assert!(matches!(
        route(&format!("/v3/tasks/t/agent-sessions/{u}/session"), &headers),
        Some(Route::Agent { .. })
    ));
    for bad in [
        "/v3/tasks/../session",
        "/v3/tasks/a.b/session",
        "/v3/tasks/a%2Fb/session",
        "/v3/tasks//session",
        "/v3/tasks/a//session",
        "/v3/tasks/a/session/",
        "//v3/tasks/a/session",
        "/v3/terminals/ABCDEF78-1234-1234-1234-123456789abc/session",
        "/v3/terminals/short/session",
        "/v2/terminals/12345678-1234-1234-1234-123456789abc/session",
    ] {
        assert!(route(bad, &headers).is_none(), "{bad}");
    }
    assert!(route("/v3/tasks/a/session", &axum::http::HeaderMap::new()).is_none());
}

#[tokio::test]
async fn unauthenticated_session_answers_401() {
    let home = tempfile::tempdir().unwrap();
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let status = ws_status(port, &format!("/v2/tasks/{}/session", task_id()), false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    server.abort();
}

#[tokio::test]
async fn unknown_task_answers_404() {
    let home = tempfile::tempdir().unwrap();
    // No task installed.
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let status = ws_status(port, &format!("/v2/tasks/{}/session", task_id()), true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    server.abort();
}

#[tokio::test]
async fn unknown_or_closed_terminal_and_agent_session_answer_404() {
    let home = tempfile::tempdir().unwrap();
    let (port, server) = listener(home.path(), HashMap::new()).await;
    // The TS handlers catch every directory lookup failure as a plain 404.
    let terminal = ws_status(port, &format!("/v3/terminals/{}/session", uuid()), true).await;
    assert_eq!(terminal, StatusCode::NOT_FOUND);
    let agent = ws_status(
        port,
        &format!("/v3/tasks/{}/agent-sessions/{}/session", task_id(), uuid()),
        true,
    )
    .await;
    assert_eq!(agent, StatusCode::NOT_FOUND);
    server.abort();
}

#[tokio::test]
async fn task_without_socket_or_recording_answers_409() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id); // exists but empty: no socket, no replay
    install_task(home.path(), &id, &dir);
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let status = ws_status(port, &format!("/v3/tasks/{id}/session"), true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    server.abort();
}

#[tokio::test]
async fn terminal_route_refuses_executor_calls_403() {
    let home = tempfile::tempdir().unwrap();
    let mut env = HashMap::new();
    env.insert("PACER_ROLE".to_string(), "executor".to_string());
    let (port, server) = listener(home.path(), env).await;
    let status = ws_status(port, &format!("/v3/terminals/{}/session", uuid()), true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    server.abort();
}

#[tokio::test]
async fn terminal_live_socket_relays_after_admission() {
    let home = tempfile::tempdir().unwrap();
    let tid = uuid();
    let term_dir = home.path().join("terminals").join(&tid);
    std::fs::create_dir_all(&term_dir).unwrap();
    std::fs::write(
        term_dir.join("record.json"),
        json!({"id": tid, "state": "running"}).to_string(),
    )
    .unwrap();
    // A bridged terminal: the host speaks the viewer admission protocol.
    std::fs::write(term_dir.join("session.bridge.pid"), "7").unwrap();
    let sock = short_socket(&term_dir, "term");
    let host = tokio::spawn({
        let sock = sock.clone();
        async move {
            let listener = UnixListener::bind(&sock).unwrap();
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"PACER-VIEWER"));
            stream.write_all(b"PACER-READY\n").await.unwrap();
            let snap = wire(
                SNAPSHOT,
                json!({"cols":80,"rows":24}).to_string().as_bytes(),
            )
            .unwrap();
            stream.write_all(&snap).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (_sink, mut source) = connect_ws(port, &format!("/v3/terminals/{tid}/session")).await;
    let msg = next_msg(&mut source).await;
    let Message::Text(text) = msg else {
        panic!("expected snapshot text")
    };
    assert!(text.contains("\"type\":\"snapshot\""));
    server.abort();
    host.abort();
}

#[tokio::test]
async fn agent_session_live_relay_after_admission() {
    let home = tempfile::tempdir().unwrap();
    let task = task_id();
    let agent = uuid();
    // The owning task must resolve, and the agent row must exist in the store.
    let task_dir = run_dir(home.path(), &task);
    install_task(home.path(), &task, &task_dir);
    let mut store = pacer_store::TaskStore::open(home.path()).unwrap();
    store
        .connection()
        .unwrap()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_sessions(id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL)",
        )
        .unwrap();
    store
        .connection()
        .unwrap()
        .execute(
            "INSERT INTO agent_sessions(id, task, request_id, payload, record) VALUES(?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                agent,
                task,
                "req-1",
                "{}",
                json!({"id": agent, "task": task, "state": "running", "attempt": 1}).to_string()
            ],
        )
        .unwrap();
    let agent_dir = home.path().join("agent-sessions").join(&agent).join("1");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::write(agent_dir.join("session.bridge.pid"), "9").unwrap();
    let sock = short_socket(&agent_dir, "agent");
    let host = tokio::spawn({
        let sock = sock.clone();
        async move {
            let listener = UnixListener::bind(&sock).unwrap();
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = stream.read(&mut buf).await.unwrap();
            assert!(buf[..n].starts_with(b"PACER-VIEWER"));
            stream.write_all(b"PACER-READY\n").await.unwrap();
            let snap = wire(
                SNAPSHOT,
                json!({"cols":80,"rows":24}).to_string().as_bytes(),
            )
            .unwrap();
            stream.write_all(&snap).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let path = format!("/v3/tasks/{task}/agent-sessions/{agent}/session");
    let (_sink, mut source) = connect_ws(port, &path).await;
    let msg = next_msg(&mut source).await;
    let Message::Text(text) = msg else {
        panic!("expected snapshot text")
    };
    assert!(text.contains("\"type\":\"snapshot\""));
    server.abort();
    host.abort();
}

#[tokio::test]
async fn large_input_queue_closes_1009() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    let _host = tokio::spawn({
        let dir = dir.clone();
        async move {
            let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    // A single INPUT frame whose payload alone exceeds the 1 MiB queue budget.
    let big = vec![0u8; 1024 * 1024 + 8];
    let frame = wire(INPUT, &big).unwrap();
    sink.send(Message::binary(frame)).await.unwrap();
    let reply = next_msg(&mut source).await;
    let Message::Close(close) = reply else {
        panic!("expected close, got {reply:?}")
    };
    let close = close.expect("close frame must carry a code");
    assert_eq!(close_number(close.code), 1009);
    assert_eq!(close.reason, "Session input queue exceeded");
    server.abort();
}
