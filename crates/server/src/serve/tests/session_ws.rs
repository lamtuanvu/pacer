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
use std::path::{Path, PathBuf};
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
    let core = Arc::new(core_child::CoreChild::unavailable());
    let state = Arc::new(Listener {
        core: core.clone(),
        status: crate::native::status_runtime::serve_runtime(core.clone()),
        status_cache: pacer_status::cache::StatusCache::new(
            crate::native::status_runtime::serve_runtime(core.clone()),
        ),
        heartbeat: Arc::new(heartbeat::Heartbeat::new()),
        ctx,
        port,
        token: "test-token".into(),
        registry: service_registry("*"),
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
    let u = "12345678-1234-1234-1234-123456789abc";
    assert!(matches!(
        route("/v3/tasks/a_b-9/session"),
        Some(Route::Task { .. })
    ));
    assert!(matches!(
        route("/v2/tasks/a_b-9/session"),
        Some(Route::Task { .. })
    ));
    assert!(matches!(
        route(&format!("/v3/terminals/{u}/session")),
        Some(Route::Terminal { .. })
    ));
    assert!(matches!(
        route(&format!("/v3/tasks/t/agent-sessions/{u}/session")),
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
        assert!(route(bad).is_none(), "{bad}");
    }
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

/// Start a host that accepts the session socket and never reads from it.
async fn stalled_host_listener(
    home: &Path,
) -> (
    String,
    u16,
    tokio::task::JoinHandle<()>,
    tokio::task::JoinHandle<()>,
) {
    let id = task_id();
    let dir = run_dir(home, &id);
    install_task(home, &id, &dir);
    let host = tokio::spawn({
        let dir = dir.clone();
        async move {
            let listener = UnixListener::bind(dir.join("session.sock")).unwrap();
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
    });
    let (port, server) = listener(home, HashMap::new()).await;
    (id, port, server, host)
}

#[tokio::test]
async fn queued_input_over_one_mib_closes_1009() {
    let home = tempfile::tempdir().unwrap();
    let (id, port, server, host) = stalled_host_listener(home.path()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    // Many frames under the limit that the session never reads: the queue grows
    // past 1 MiB (`socket.writableLength + bytes.length > 1 MiB`).
    let frame = wire(INPUT, &vec![0u8; 64 * 1024]).unwrap();
    for _ in 0..64 {
        if sink.send(Message::binary(frame.clone())).await.is_err() {
            break;
        }
    }
    let close = loop {
        match next_msg(&mut source).await {
            Message::Close(Some(close)) => break close,
            Message::Close(None) => panic!("close must carry a code"),
            _ => continue,
        }
    };
    assert_eq!(close_number(close.code), 1009);
    assert_eq!(close.reason, "Session input queue exceeded");
    server.abort();
    host.abort();
}

#[tokio::test]
async fn message_over_max_payload_closes_1009() {
    let home = tempfile::tempdir().unwrap();
    let (id, port, server, host) = stalled_host_listener(home.path()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    let big = wire(INPUT, &vec![0u8; 1024 * 1024 + 8]).unwrap();
    let _ = sink.send(Message::binary(big)).await;
    let close = loop {
        match next_msg(&mut source).await {
            Message::Close(Some(close)) => break close,
            Message::Close(None) => panic!("close must carry a code"),
            _ => continue,
        }
    };
    assert_eq!(close_number(close.code), 1009);
    server.abort();
    host.abort();
}

// ---------------------------------------------------------------------------
// Non-upgrade requests, agent attempts, exit times and host failures
// ---------------------------------------------------------------------------

/// Plain HTTP round trip with no WebSocket headers.
async fn http_status(port: u16, method: Method, path: &str) -> StatusCode {
    let client = hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http();
    let request = hyper::Request::builder()
        .method(method)
        .uri(format!("http://127.0.0.1:{port}{path}"))
        .header("host", format!("127.0.0.1:{port}"))
        .header("authorization", "Bearer test-token")
        .body(String::new())
        .unwrap();
    client.request(request).await.unwrap().status()
}

#[tokio::test]
async fn requests_without_upgrade_headers_keep_the_ts_statuses() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let path = format!("/v3/tasks/{id}/session");
    assert_eq!(
        http_status(port, Method::GET, &path).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http_status(port, Method::POST, &path).await,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        http_status(port, Method::GET, &format!("{path}?attempt=0")).await,
        StatusCode::BAD_REQUEST
    );
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    assert_eq!(
        http_status(port, Method::GET, &path).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        http_status(port, Method::GET, &format!("{path}?from=-1")).await,
        StatusCode::BAD_REQUEST
    );
    let sock = short_socket(&dir, "plain");
    let _host = tokio::spawn(async move {
        let listener = UnixListener::bind(&sock).unwrap();
        let _held = listener.accept().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        http_status(port, Method::GET, &path).await,
        StatusCode::UPGRADE_REQUIRED
    );
    server.abort();
}

#[tokio::test]
async fn executor_is_refused_on_terminal_routes_before_the_method_check() {
    let home = tempfile::tempdir().unwrap();
    let mut env = HashMap::new();
    env.insert("PACER_ROLE".to_string(), "executor".to_string());
    let (port, server) = listener(home.path(), env).await;
    let path = format!("/v3/terminals/{}/session", uuid());
    for method in [Method::GET, Method::POST] {
        assert_eq!(
            http_status(port, method, &path).await,
            StatusCode::FORBIDDEN
        );
    }
    server.abort();
}

/// Register an agent session row and return its attempt directory.
fn install_agent(home: &std::path::Path, task: &str, agent: &str, attempt: u32) -> PathBuf {
    let task_dir = run_dir(home, task);
    install_task(home, task, &task_dir);
    let mut store = pacer_store::TaskStore::open(home).unwrap();
    let conn = store.connection().unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS agent_sessions(id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL)",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO agent_sessions(id, task, request_id, payload, record) VALUES(?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            agent,
            task,
            "req-attempt",
            "{}",
            json!({"id": agent, "task": task, "state": "running", "attempt": attempt}).to_string()
        ],
    )
    .unwrap();
    let dir = home
        .join("agent-sessions")
        .join(agent)
        .join(attempt.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn agent_attempt_selects_that_attempt_or_answers_404() {
    let home = tempfile::tempdir().unwrap();
    let (task, agent) = (task_id(), uuid());
    let current = install_agent(home.path(), &task, &agent, 2);
    // Attempt 1 is a recorded earlier run; the current attempt has a live socket.
    let earlier = home.path().join("agent-sessions").join(&agent).join("1");
    std::fs::create_dir_all(&earlier).unwrap();
    write_recording(&earlier, &[b"first"]);
    let sock = short_socket(&current, "agent-attempt");
    let _host = tokio::spawn(async move {
        let listener = UnixListener::bind(&sock).unwrap();
        loop {
            let Ok((_s, _)) = listener.accept().await else {
                return;
            };
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let base = format!("/v3/tasks/{task}/agent-sessions/{agent}/session");
    for bad in ["nope", "0", "3", "1.5", ""] {
        let status = ws_status(port, &format!("{base}?attempt={bad}"), true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "attempt={bad:?}");
    }
    // `?attempt=1` replays the recording instead of opening the live socket.
    let (mut sink, mut source) = connect_ws(port, &format!("{base}?attempt=1")).await;
    sink.send(Message::binary(wire(HELLO, b"{}").unwrap()))
        .await
        .unwrap();
    let (mut saw_snapshot, mut saw_exit) = (false, false);
    loop {
        match next_msg(&mut source).await {
            Message::Binary(b) => {
                let _ = b;
            }
            Message::Close(_) => break,
            Message::Text(t) => {
                // The recorded attempt, not the live run, answers.
                saw_snapshot |= t.contains("\"outputOffset\":5");
                saw_exit |= t.contains("\"code\":0,");
            }
            _ => {}
        }
    }
    assert!(saw_snapshot, "attempt 1 must replay its recording");
    assert!(saw_exit, "the exit code prints as an integer");
    server.abort();
}

#[tokio::test]
async fn replay_exit_time_is_rounded_and_the_socket_closes_1000() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    write_recording(&dir, &[b"x"]);
    std::fs::write(dir.join("session.ended"), "1796204261.6\n").unwrap();
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    sink.send(Message::binary(wire(HELLO, b"{}").unwrap()))
        .await
        .unwrap();
    let mut at = None;
    let close = loop {
        match next_msg(&mut source).await {
            Message::Text(t) if t.contains("\"type\":\"exit\"") => {
                at = serde_json::from_str::<serde_json::Value>(&t).unwrap()["at"].as_i64();
            }
            Message::Close(close) => break close,
            _ => {}
        }
    };
    assert_eq!(at, Some(1796204262), "exit `at` must be Math.round'ed");
    assert_eq!(close_number(close.expect("close code").code), 1000);
    server.abort();
}

/// Serve `reply` as raw bytes from a host that then closes or errors.
async fn host_close_code(reply: Vec<u8>) -> u16 {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    let sock = short_socket(&dir, "host-close");
    let host = tokio::spawn(async move {
        let listener = UnixListener::bind(&sock).unwrap();
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&reply).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (_sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    let code = loop {
        if let Message::Close(close) = next_msg(&mut source).await {
            break close_number(close.expect("close code").code);
        }
    };
    server.abort();
    host.abort();
    code
}

#[tokio::test]
async fn host_failures_close_with_the_ts_codes() {
    // A clean host close is 1000.
    assert_eq!(host_close_code(Vec::new()).await, 1000);
    // A frame whose JSON body is invalid closes 1002.
    assert_eq!(
        host_close_code(wire(SNAPSHOT, b"not json").unwrap()).await,
        1002
    );
    // A frame header announcing an oversize payload closes 1002.
    assert_eq!(
        host_close_code(vec![SNAPSHOT, 0xff, 0xff, 0xff, 0xff]).await,
        1002
    );
}

#[tokio::test]
async fn host_that_closes_mid_input_still_gets_a_close_frame() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    let sock = short_socket(&dir, "host-gone");
    let host = tokio::spawn(async move {
        let listener = UnixListener::bind(&sock).unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (mut sink, mut source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    let _ = sink.send(Message::binary(wire(INPUT, b"x").unwrap())).await;
    // Either the host EOF (1000) or the failed write (1011) closes the socket,
    // never an abrupt drop (1006).
    let code = loop {
        match tokio::time::timeout(Duration::from_secs(3), source.next())
            .await
            .unwrap()
        {
            Some(Ok(Message::Close(Some(close)))) => break close_number(close.code),
            Some(Ok(_)) => continue,
            other => panic!("expected a close frame, got {other:?}"),
        }
    };
    assert!(code == 1000 || code == 1011, "{code}");
    server.abort();
    host.abort();
}

#[tokio::test]
async fn client_close_releases_the_session_socket_even_with_a_stalled_outbox() {
    let home = tempfile::tempdir().unwrap();
    let id = task_id();
    let dir = run_dir(home.path(), &id);
    install_task(home.path(), &id, &dir);
    let sock = short_socket(&dir, "stalled-outbox");
    let (released_tx, released_rx) = tokio::sync::oneshot::channel::<()>();
    let host = tokio::spawn(async move {
        let listener = UnixListener::bind(&sock).unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let (mut read, mut write) = stream.into_split();
        // Flood output the client never reads, so the relay's outbox fills.
        let flood = tokio::spawn(async move {
            let frame = wire(OUTPUT, &vec![b'x'; 16 * 1024]).unwrap();
            loop {
                if write.write_all(&frame).await.is_err() {
                    return;
                }
            }
        });
        let mut buf = [0u8; 64];
        while !matches!(read.read(&mut buf).await, Ok(0) | Err(_)) {}
        let _ = released_tx.send(());
        flood.abort();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (port, server) = listener(home.path(), HashMap::new()).await;
    let (sink, source) = connect_ws(port, &format!("/v3/tasks/{id}/session")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // A ping answered with a pong used to wait on the full outbox and hide the close.
    let mut sink = sink;
    sink.send(Message::Ping(vec![1].into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(sink);
    drop(source);
    tokio::time::timeout(Duration::from_secs(5), released_rx)
        .await
        .expect("the relay must close the session socket when the client goes away")
        .unwrap();
    server.abort();
    host.abort();
}
