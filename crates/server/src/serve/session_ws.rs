//! Native session WebSocket handler, ported from `src/serve/session-ws.ts`.
//!
//! The listener answers the session upstream itself for `/v2|/v3/tasks/{id}/session`,
//! `/v3/tasks/{task}/agent-sessions/{uuid}/session` and `/v3/terminals/{uuid}/session`
//! instead of bridging to the core, matching the TS `sessionWebSocket` handler:
//! status codes, offline replay, remote-viewer admission and the frame wire format.
#![allow(clippy::result_large_err)]
use super::auth::AuthKind;
use axum::{
    body::Body,
    extract::{
        FromRequestParts,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, Request, StatusCode},
    response::Response,
};
use futures_util::{sink::SinkExt, stream::StreamExt};
use pacer_foundation::Ctx;
use pacer_sessions::framing::{self, Frame, WireDecoder};
use pacer_sessions::{dirs, offset, recording, viewer_admission};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

// FrameType from `src/session/framing.ts`.
const HELLO: u8 = 1;
const SNAPSHOT: u8 = 2;
const OUTPUT: u8 = 3;
const CONTROL: u8 = 5;
const EXIT: u8 = 7;
const TAKE: u8 = 8;
const RELEASE: u8 = 9;
const INPUT: u8 = 10;
const SIZE: u8 = 11;
const DELIVER: u8 = 13;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const INPUT_QUEUE_LIMIT: usize = 1024 * 1024;

/// A session route, resolved from `src/serve/http.ts` route regexes.
pub(super) enum Route<'a> {
    Task { id: &'a str },
    Agent { task: &'a str, id: &'a str },
    Terminal { id: &'a str },
}

/// Match the TS session WebSocket route regexes (`src/serve/http.ts:162-164`).
pub(super) fn route(path: &str) -> Option<Route<'_>> {
    // Exact segments, no empty-segment collapsing, with the TS id classes:
    // `[A-Za-z0-9_-]+` for task ids and `[0-9a-f-]{36}` for agent and terminal ids.
    let segs: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    let task_id = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    let uuid_id = |s: &str| {
        s.len() == 36
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
    };
    match segs.as_slice() {
        ["v2" | "v3", "tasks", id, "session"] if task_id(id) => Some(Route::Task { id }),
        ["v3", "tasks", task, "agent-sessions", id, "session"] if task_id(task) && uuid_id(id) => {
            Some(Route::Agent { task, id })
        }
        ["v3", "terminals", id, "session"] if uuid_id(id) => Some(Route::Terminal { id }),
        _ => None,
    }
}

/// `Object.entries(FrameType)` mapped `[number, name]` for `socketFrameMessage`.
fn frame_name(kind: u8) -> Option<&'static str> {
    Some(match kind {
        HELLO => "hello",
        SNAPSHOT => "snapshot",
        OUTPUT => "output",
        4 => "resize",
        CONTROL => "control",
        6 => "resync",
        EXIT => "exit",
        TAKE => "take",
        RELEASE => "release",
        INPUT => "input",
        SIZE => "size",
        12 => "focus",
        DELIVER => "deliver",
        14 => "granted",
        15 => "delivered",
        _ => return None,
    })
}

fn frame_type_number(name: &str) -> Option<u8> {
    Some(match name {
        "hello" => HELLO,
        "snapshot" => SNAPSHOT,
        "output" => OUTPUT,
        "resize" => 4,
        "control" => CONTROL,
        "resync" => 6,
        "exit" => EXIT,
        "take" => TAKE,
        "release" => RELEASE,
        "input" => INPUT,
        "size" => SIZE,
        "focus" => 12,
        "deliver" => DELIVER,
        "granted" => 14,
        "delivered" => 15,
        _ => return None,
    })
}

/// Wire-frame types that cross the socket as binary instead of JSON text.
fn is_binary_frame(kind: u8) -> bool {
    kind == OUTPUT || kind == INPUT
}

fn text(status: StatusCode, body: &str) -> Response {
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    response
}

/// `workGrant || isExecutorSession(ctx)` (`src/serve/http.ts`): terminal and
/// agent-session routes refuse work grants and executor sessions with 403.
fn refused_by_auth(auth: AuthKind, ctx: &Ctx) -> bool {
    if auth == AuthKind::Task {
        return true;
    }
    // `isOrchestratorSession` is never an executor.
    if ctx.env.get("PACER_ROLE").map(String::as_str) == Some("orchestrator") {
        return false;
    }
    pacer_lifecycle::files_search::executor_session(
        ctx,
        &std::env::current_dir().unwrap_or_default(),
        || {
            pacer_config::strategy::load_strategy(&ctx.pacer_home)
                .ok()
                .and_then(|s| {
                    s.get("providers")?
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                })
                .unwrap_or_default()
        },
    )
}

fn query_param(query: &str, key: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

enum Service {
    Task,
    Agent,
    Terminal,
}

/// Resolve the session directory (`sessionDirectory` and friends). `Err(None)` is
/// the 409 "Live session unavailable" answer; every lookup failure is a 404 like
/// the TS `catch`.
fn resolve(
    ctx: &Ctx,
    service: &Service,
    id: &str,
    task: &str,
    attempt: Option<u64>,
    agent_attempt: Option<f64>,
) -> Result<PathBuf, Option<Response>> {
    let dir = match service {
        Service::Task => match attempt {
            Some(a) => dirs::session_attempt_directory(ctx, id, a),
            None => dirs::session_directory(ctx, id),
        },
        Service::Agent => dirs::agent_session_directory(ctx, task, id, agent_attempt).map(Some),
        Service::Terminal => dirs::terminal_directory(ctx, id).map(Some),
    };
    match dir {
        Ok(Some(dir)) => Ok(dir),
        Ok(None) => Err(None),
        Err(_) => Err(Some(text(
            StatusCode::NOT_FOUND,
            if matches!(service, Service::Terminal) {
                "Terminal not found"
            } else {
                "Session not found"
            },
        ))),
    }
}

/// Where a live session socket could be reached.
enum Live {
    /// Admitted; `surplus` holds any bytes read past the admission reply line that
    /// must precede the live relay's first frame (`socket.unshift`).
    Admitted {
        stream: UnixStream,
        surplus: Vec<u8>,
    },
    Refused {
        reason: String,
        capacity: bool,
    },
    /// An admission failure, answered 503 with `String(error)` as the body.
    Error(String),
}

/// Connect to the live session socket, running viewer admission for bridged
/// sessions. `None` when the socket is absent, exits already, or the connect
/// fails or times out (the caller then replays any recording).
async fn connect_live(dir: &Path) -> Option<Live> {
    let socket_path = dirs::session_socket(dir);
    if !socket_path.exists() || dir.join("exit").exists() {
        return None;
    }
    let mut stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&socket_path)).await {
            Ok(Ok(stream)) => stream,
            _ => return None,
        };
    if !is_bridged(dir) {
        return Some(Live::Admitted {
            stream,
            surplus: Vec::new(),
        });
    }
    // A bridged session must first earn admission (`src/remote/viewer-admission.ts`).
    let mut admission = viewer_admission::ViewerAdmission::new();
    let outcome = tokio::time::timeout(CONNECT_TIMEOUT, async {
        if stream.write_all(b"PACER-VIEWER/1\n").await.is_err() {
            return (
                Some(Err(viewer_admission::AdmissionError::Closed)),
                Vec::new(),
            );
        }
        let mut buf = [0u8; 1024];
        loop {
            let n = match stream.read(&mut buf).await {
                Ok(0) => return (admission.push(&[]), Vec::new()),
                Ok(n) => n,
                Err(_) => {
                    return (
                        Some(Err(viewer_admission::AdmissionError::Closed)),
                        Vec::new(),
                    );
                }
            };
            if let complete @ Some(_) = admission.push(&buf[..n]) {
                // Preserve bytes past the reply line for the live relay.
                let surplus = match buf[..n].iter().position(|&b| b == b'\n') {
                    Some(end) if end + 1 < n => buf[end + 1..n].to_vec(),
                    _ => Vec::new(),
                };
                return (complete, surplus);
            }
        }
    })
    .await;
    Some(match outcome {
        // `if (reason)`: an empty refusal reason admits, like the TS handler.
        Ok((Some(Ok(reason)), surplus)) => match reason.filter(|r| !r.is_empty()) {
            None => Live::Admitted { stream, surplus },
            Some(reason) => Live::Refused {
                capacity: reason.contains("capacity"),
                reason,
            },
        },
        Ok((Some(Err(error)), _)) => Live::Error(format!("Error: {error}")),
        Ok((None, _)) => Live::Error("Error: remote viewer socket closed".into()),
        Err(_) => Live::Error("Error: remote viewer admission timed out".into()),
    })
}

/// Whether the session is bridged to a remote (`src/serve/session-ws.ts:143`):
/// the presence of `session.bridge.pid` marks it so, regardless of contents.
fn is_bridged(dir: &Path) -> bool {
    dir.join("session.bridge.pid").exists()
}

/// A close frame carrying the protocol close code (`src/serve/session-ws.ts`).
fn close_with(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

/// Result of the recording gate.
enum Offline {
    Ready(Vec<Frame>),
    NoRecording,
    Error,
}

/// `sessionWebSocket` `offline()` gate: replay when a recording artifact exists.
fn offline(dir: &Path, from: Option<u64>) -> Offline {
    let has = ["session.ckpt", "session.log", "session.log.1"]
        .iter()
        .any(|name| dir.join(name).exists());
    if !has {
        return Offline::NoRecording;
    }
    match read_replay(dir, from) {
        Ok(frames) => Offline::Ready(frames),
        Err(_) => Offline::Error,
    }
}

/// Build the offline replay frame stream (`session-ws.ts` `offline()`): a snapshot,
/// output frames and a trailing `exit`.
fn read_replay(dir: &Path, from: Option<u64>) -> Result<Vec<Frame>, recording::RecordingError> {
    let read = recording::read_recording(dir, from)?;
    let mut replay = Vec::new();
    if let Some(checkpoint) = &read.checkpoint {
        let mut snapshot = checkpoint.clone();
        if let Some(obj) = snapshot.as_object_mut() {
            obj.insert("controller".into(), Value::Null);
            obj.insert("viewers".into(), Value::from(1));
        }
        replay.push(Frame {
            kind: SNAPSHOT,
            ms: None,
            data: serde_json::to_vec(&snapshot)?,
        });
    }
    for frame in read.frames.iter().filter(|f| f.kind == 1) {
        replay.push(Frame {
            kind: OUTPUT,
            ms: None,
            data: frame.data.clone(),
        });
    }
    replay.push(Frame {
        kind: EXIT,
        ms: None,
        data: read_exit(dir),
    });
    Ok(replay)
}

/// `exit` file `code` (mtime retrofitted) and `session.ended` timestamp.
fn read_exit(dir: &Path) -> Vec<u8> {
    let mut code: Option<f64> = None;
    let mut at: Option<f64> = None;
    if let Ok(text) = std::fs::read_to_string(dir.join("exit")) {
        let trimmed = text.trim();
        let n = trimmed.parse::<f64>().unwrap_or(f64::NAN);
        if !trimmed.is_empty()
            && n.is_finite()
            && n.fract() == 0.0
            && n.abs() <= 9_007_199_254_740_991.0
        {
            code = Some(n);
        }
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("session.ended"))
        && let Ok(n) = text.trim().parse::<f64>()
        && n.is_finite()
        && n > 0.0
    {
        at = Some(n);
    }
    if at.is_none()
        && code.is_some()
        && let Ok(metadata) = std::fs::metadata(dir.join("exit"))
        && let Ok(modified) = metadata.modified()
    {
        let secs = modified
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        at = Some(secs.round());
    }
    let mut body = Map::new();
    // The code is a safe integer, so it prints as `0` like `JSON.stringify`.
    body.insert(
        "code".into(),
        code.map(|n| Value::from(n as i64)).unwrap_or(Value::Null),
    );
    if let Some(at) = at {
        // `Math.round`: the host writes a fractional `Date.now() / 1000`.
        body.insert("at".into(), Value::from(at.round() as i64));
    }
    serde_json::to_vec(&Value::Object(body)).unwrap_or_default()
}

/// `socketFrameMessage(frame)` (`session-ws.ts:120`): output/input ride the wire as
/// binary; everything else is JSON with a named `type`.
enum Outgoing {
    Text(Vec<u8>),
    Binary(Vec<u8>),
}

fn socket_frame_message(frame: &Frame) -> Result<Outgoing, &'static str> {
    if is_binary_frame(frame.kind) {
        return framing::wire(frame.kind, &frame.data)
            .map(Outgoing::Binary)
            .map_err(|_| "session frame too large");
    }
    let body: Value = serde_json::from_slice(&frame.data).map_err(|_| "invalid session frame")?;
    let mut obj = Map::new();
    // `names.get` is undefined for an unknown frame type, which JSON drops.
    if let Some(name) = frame_name(frame.kind) {
        obj.insert("type".into(), Value::String(name.to_string()));
    }
    if let Some(fields) = body.as_object() {
        for (key, value) in fields {
            obj.insert(key.clone(), value.clone());
        }
    }
    Ok(Outgoing::Text(
        serde_json::to_vec(&Value::Object(obj)).map_err(|_| "invalid session frame")?,
    ))
}

fn text_message(bytes: &[u8]) -> Message {
    Message::Text(String::from_utf8_lossy(bytes).into_owned().into())
}

fn binary_message(bytes: Vec<u8>) -> Message {
    Message::Binary(bytes.into())
}

fn read_only_control() -> Value {
    serde_json::json!({
        "type": "control",
        "controller": Value::Null,
        "you": false,
        "reason": "read-only"
    })
}

/// `viewerMessageFrames(message, from, bridged)` (`session-ws.ts:47`), returning
/// complete wire frames.
fn viewer_message_frames(
    message: &[u8],
    is_text: bool,
    from: Option<u64>,
    bridged: bool,
) -> Result<Vec<Vec<u8>>, &'static str> {
    if is_text {
        let value: Value = serde_json::from_slice(message).map_err(|_| "Invalid session frame")?;
        let type_name = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or("unknown session frame")?;
        let kind = frame_type_number(type_name).ok_or("unknown session frame")?;
        let mut body = value;
        if let Some(obj) = body.as_object_mut() {
            obj.remove("type");
        }
        if kind == HELLO {
            let obj = body.as_object_mut().ok_or("unknown session frame")?;
            obj.insert("client".into(), Value::String("app".into()));
            if bridged {
                obj.insert("readOnly".into(), Value::Bool(true));
            }
            if let Some(from) = from {
                obj.insert("from".into(), Value::from(from));
            }
        }
        if kind == DELIVER {
            return Err("deliver is not accepted from WebSocket clients");
        }
        let data = serde_json::to_vec(&body).map_err(|_| "Invalid session frame")?;
        return framing::wire(kind, &data)
            .map(|frame| vec![frame])
            .map_err(|_| "Invalid session frame");
    }
    // Binary must be complete wire frames.
    let mut decoder = WireDecoder::default();
    let bytes = decoder.push(message).map_err(|_| "Invalid session frame")?;
    let framed: usize = bytes.iter().map(|f| 5 + f.data.len()).sum();
    if framed != message.len() {
        return Err("incomplete session frame");
    }
    let mut out = Vec::with_capacity(bytes.len());
    for frame in &bytes {
        if frame.kind == DELIVER {
            return Err("deliver is not accepted from WebSocket clients");
        }
        if frame.kind == HELLO {
            let mut body: Value =
                serde_json::from_slice(&frame.data).map_err(|_| "Invalid session frame")?;
            let obj = body.as_object_mut().ok_or("Invalid session frame")?;
            obj.insert("client".into(), Value::String("app".into()));
            if bridged {
                obj.insert("readOnly".into(), Value::Bool(true));
            }
            if let Some(from) = from {
                obj.insert("from".into(), Value::from(from));
            }
            let data = serde_json::to_vec(&body).map_err(|_| "Invalid session frame")?;
            out.push(framing::wire(HELLO, &data).map_err(|_| "Invalid session frame")?);
        } else {
            out.push(framing::wire(frame.kind, &frame.data).map_err(|_| "Invalid session frame")?);
        }
    }
    Ok(out)
}

/// Bun's `maxPayloadLength` for session sockets.
const MAX_PAYLOAD: usize = 1024 * 1024;
/// Outgoing messages buffered per socket before the producer waits (the pause
/// that stands in for Bun's `backpressureLimit`).
const OUTBOX: usize = 32;

/// Serve the session upstream for `req`. The caller routes matches of
/// [`route`] here before consulting the core target. The order of checks
/// follows `src/serve/http.ts` and `upgradeSession|AgentSession|Terminal`.
pub(super) async fn upgrade(
    ctx: Ctx,
    req: Request<Body>,
    auth: AuthKind,
    route: Route<'_>,
) -> Response {
    // Terminal and agent routes refuse work grants and executors before the method check.
    if !matches!(route, Route::Task { .. }) && refused_by_auth(auth, &ctx) {
        return text(StatusCode::FORBIDDEN, "forbidden\n");
    }
    if req.method() != Method::GET {
        return text(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let query = req.uri().query().map(|q| q.to_string());
    let param = |key: &str| query.as_deref().and_then(|q| query_param(q, key));

    // `?attempt` on a task route is validated up front (400); on an agent route
    // it is only handed to the directory lookup (404 when unusable).
    let mut attempt: Option<u64> = None;
    let mut agent_attempt: Option<f64> = None;
    match route {
        Route::Task { .. } => {
            let raw = param("attempt");
            attempt = match offset::parse_attempt(raw.as_deref()) {
                Ok(value) => value,
                Err(_) => return text(StatusCode::BAD_REQUEST, "invalid session attempt"),
            };
        }
        Route::Agent { .. } => agent_attempt = offset::agent_attempt(param("attempt").as_deref()),
        Route::Terminal { .. } => {}
    }

    let (service, id, task): (Service, String, String) = match route {
        Route::Task { id } => (Service::Task, id.to_string(), String::new()),
        Route::Agent { task, id } => (Service::Agent, id.to_string(), task.to_string()),
        Route::Terminal { id } => (Service::Terminal, id.to_string(), String::new()),
    };
    let dir = match resolve(&ctx, &service, &id, &task, attempt, agent_attempt) {
        Ok(dir) => dir,
        Err(Some(response)) => return response,
        Err(None) => return text(StatusCode::CONFLICT, "Live session unavailable"),
    };

    // `?from` is checked once the directory resolves (`upgradeDirectory`).
    let from = match offset::parse_from(param("from").as_deref()) {
        Ok(value) => value,
        Err(_) => return text(StatusCode::BAD_REQUEST, "invalid from offset"),
    };

    // A requested attempt always replays read-only even while it is the live run.
    let recorded_only = attempt.is_some();
    let fresh_dir =
        recorded_only || dir.join("exit").exists() || !dirs::session_socket(&dir).exists();
    let live = if fresh_dir {
        None
    } else {
        connect_live(&dir).await
    };

    let (mut parts, _) = req.into_parts();
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .map(|upgrade| {
            upgrade
                .max_message_size(MAX_PAYLOAD)
                .max_frame_size(MAX_PAYLOAD)
        });
    let upgrade_required = || text(StatusCode::UPGRADE_REQUIRED, "WebSocket upgrade required");

    match live {
        Some(Live::Refused { reason, capacity }) => {
            return text(
                if capacity {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::CONFLICT
                },
                &reason,
            );
        }
        Some(Live::Error(message)) => return text(StatusCode::SERVICE_UNAVAILABLE, &message),
        Some(Live::Admitted { stream, surplus }) => {
            return match upgrade {
                Ok(upgrade) => {
                    let bridged = is_bridged(&dir);
                    upgrade.on_upgrade(move |socket| relay(socket, stream, surplus, from, bridged))
                }
                Err(_) => upgrade_required(),
            };
        }
        None => {}
    }

    match offline(&dir, from) {
        Offline::Ready(frames) => match upgrade {
            Ok(upgrade) => upgrade.on_upgrade(move |socket| replay_socket(socket, frames, from)),
            Err(_) => upgrade_required(),
        },
        Offline::NoRecording => text(StatusCode::CONFLICT, "Live session unavailable"),
        // A corrupt recording throws inside the TS `try`, which answers 404.
        Offline::Error => text(StatusCode::NOT_FOUND, "Session not found"),
    }
}

type Sink = futures_util::stream::SplitSink<WebSocket, Message>;

/// Encode one session frame as a WebSocket message.
fn outgoing_message(frame: &Frame) -> Result<Message, &'static str> {
    Ok(match socket_frame_message(frame)? {
        Outgoing::Text(bytes) => text_message(&bytes),
        Outgoing::Binary(bytes) => binary_message(bytes),
    })
}

/// Classify a client message into bytes and whether it was text; `None` for
/// control messages the caller handles itself.
fn client_bytes(message: &Message) -> Option<(Vec<u8>, bool)> {
    match message {
        Message::Text(v) => Some((v.as_bytes().to_vec(), true)),
        Message::Binary(v) => Some((v.to_vec(), false)),
        _ => None,
    }
}

/// A receive error from the client side: a message over `maxPayloadLength`
/// closes 1009 in Bun; anything else just ends the socket.
fn receive_error_close(error: &axum::Error) -> Option<Message> {
    let text = error.to_string();
    (text.contains("too long") || text.contains("limit exceeded") || text.contains("Space limit"))
        .then(|| close_with(1009, "Message too big"))
}

/// Replay a recording to the client, honoring the TS hello/read-only protocol.
async fn replay_socket(socket: WebSocket, frames: Vec<Frame>, from: Option<u64>) {
    let (mut sink, mut source) = socket.split();
    while let Some(received) = source.next().await {
        let message = match received {
            Ok(message) => message,
            Err(error) => {
                if let Some(close) = receive_error_close(&error) {
                    let _ = sink.send(close).await;
                }
                return;
            }
        };
        match &message {
            Message::Close(_) => return,
            Message::Ping(payload) => {
                let _ = sink.send(Message::Pong(payload.clone())).await;
                continue;
            }
            Message::Pong(_) => continue,
            _ => {}
        }
        let Some((bytes, is_text)) = client_bytes(&message) else {
            continue;
        };
        let parsed = match viewer_message_frames(&bytes, is_text, from, false) {
            Ok(frames) => frames,
            Err(_) => {
                let _ = sink.send(close_with(1002, "Invalid session frame")).await;
                return;
            }
        };
        for wire in parsed {
            let mut decoder = WireDecoder::default();
            let Some(frame) = decoder.push(&wire).ok().and_then(|mut f| {
                if f.is_empty() {
                    None
                } else {
                    Some(f.remove(0))
                }
            }) else {
                continue;
            };
            match frame.kind {
                // Replay starts on the first hello and ends the socket.
                HELLO => {
                    send_replay(&mut sink, &frames).await;
                    return;
                }
                TAKE | INPUT | SIZE | RELEASE => {
                    let _ = sink
                        .send(Message::Text(read_only_control().to_string().into()))
                        .await;
                }
                _ => {}
            }
        }
    }
}

/// Send the replay frames, then close 1000. A frame that cannot be encoded
/// closes 1002 (it throws inside the TS `message` handler).
async fn send_replay(sink: &mut Sink, frames: &[Frame]) {
    for frame in frames {
        match outgoing_message(frame) {
            Ok(message) => {
                if sink.send(message).await.is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = sink.send(close_with(1002, "Invalid session frame")).await;
                return;
            }
        }
    }
    let _ = sink.send(close_with(1000, "")).await;
}

/// Read frames from the session socket and queue them for the client. Ends by
/// queueing the close the TS handler would send: 1002 for a bad frame, 1011 for
/// a socket error and 1000 for a clean close.
async fn pump_session_output(
    mut reader: tokio::net::unix::OwnedReadHalf,
    surplus: Vec<u8>,
    outbox: tokio::sync::mpsc::Sender<Message>,
) {
    let mut decoder = WireDecoder::default();
    let mut chunk = surplus;
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        if !chunk.is_empty() {
            let frames = match decoder.push(&chunk) {
                Ok(frames) => frames,
                Err(_) => {
                    let _ = outbox.send(close_with(1002, "Invalid session frame")).await;
                    return;
                }
            };
            for frame in &frames {
                match outgoing_message(frame) {
                    // A full outbox waits here, which stops reading the session
                    // socket (the TS `socket.pause()` on backpressure).
                    Ok(message) => {
                        if outbox.send(message).await.is_err() {
                            return;
                        }
                    }
                    Err(_) => {
                        let _ = outbox.send(close_with(1002, "Invalid session frame")).await;
                        return;
                    }
                }
            }
        }
        match reader.read(&mut buf).await {
            Ok(0) => {
                let _ = outbox.send(close_with(1000, "")).await;
                return;
            }
            Ok(n) => chunk = buf[..n].to_vec(),
            Err(_) => {
                let _ = outbox.send(close_with(1011, "Session socket closed")).await;
                return;
            }
        }
    }
}

/// Write queued client input to the session socket. `queued` tracks the bytes
/// not yet written, like Node's `socket.writableLength`. Returns false when a
/// write failed (the TS socket `error` event).
async fn pump_session_input(
    mut writer: tokio::net::unix::OwnedWriteHalf,
    mut input: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    queued: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> bool {
    use std::sync::atomic::Ordering;
    while let Some(frame) = input.recv().await {
        let len = frame.len();
        let written = writer.write_all(&frame).await;
        queued.fetch_sub(len, Ordering::SeqCst);
        if written.is_err() {
            return false;
        }
    }
    true
}

/// Aborts the relay's tasks when dropped, so no path leaves the session socket
/// (or a bridged viewer slot) open (`socket.destroy()` in the TS `close`).
struct AbortOnDrop(Vec<tokio::task::AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

/// How long a queued close frame may take to reach a client that stopped reading.
const CLOSE_FLUSH: Duration = Duration::from_secs(5);

/// Relay a live session socket to the WebSocket client in both directions.
///
/// Three tasks do the blocking work so this one only reads the client: the
/// output pump (session socket to a bounded outbox), the input pump (queued client
/// input to the session socket) and the sender (outbox and control messages to
/// the client). Control messages (pongs, read-only answers, closes) use an
/// unbounded channel so reading the client never waits on a stalled outbox.
async fn relay(
    socket: WebSocket,
    stream: UnixStream,
    surplus: Vec<u8>,
    from: Option<u64>,
    bridged: bool,
) {
    use std::sync::{Arc, atomic::AtomicUsize, atomic::Ordering};
    use tokio::sync::mpsc;
    let (mut sink, mut source) = socket.split();
    let (reader, writer) = stream.into_split();
    let (outbox, mut outbox_rx) = mpsc::channel::<Message>(OUTBOX);
    let (control, mut control_rx) = mpsc::unbounded_channel::<Message>();
    let (input_tx, input_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let queued = Arc::new(AtomicUsize::new(0));

    let mut sender = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                biased;
                Some(message) = control_rx.recv() => message,
                Some(message) = outbox_rx.recv() => message,
                else => break,
            };
            let last = matches!(message, Message::Close(_));
            if sink.send(message).await.is_err() || last {
                break;
            }
        }
    });
    let mut output = tokio::spawn(pump_session_output(reader, surplus, outbox.clone()));
    let mut input = tokio::spawn(pump_session_input(writer, input_rx, queued.clone()));
    let _guard = AbortOnDrop(vec![
        sender.abort_handle(),
        output.abort_handle(),
        input.abort_handle(),
    ]);
    let mut sender_done = false;

    'relay: loop {
        // Biased: a finished pump or sender is handled before the next client frame,
        // so a failed session socket cannot be mistaken for a client error.
        let received = tokio::select! {
            biased;
            _ = &mut sender => { sender_done = true; break }
            // The output pump queues its own terminal close (1000, 1002 or 1011).
            _ = &mut output => break,
            wrote = &mut input => {
                if !matches!(wrote, Ok(true)) {
                    let _ = control.send(close_with(1011, "Session socket closed"));
                }
                break;
            }
            received = source.next() => received,
        };
        let message = match received {
            Some(Ok(message)) => message,
            Some(Err(error)) => {
                if let Some(close) = receive_error_close(&error) {
                    let _ = control.send(close);
                }
                break;
            }
            None => break,
        };
        match &message {
            Message::Close(_) => break,
            Message::Ping(payload) => {
                let _ = control.send(Message::Pong(payload.clone()));
                continue;
            }
            Message::Pong(_) => continue,
            _ => {}
        }
        let Some((bytes, is_text)) = client_bytes(&message) else {
            continue;
        };
        let frames = match viewer_message_frames(&bytes, is_text, from, bridged) {
            Ok(frames) => frames,
            Err(_) => {
                let _ = control.send(close_with(1002, "Invalid session frame"));
                break;
            }
        };
        for frame in frames {
            // A bridged viewer is read-only: only its hello reaches the remote
            // session; everything else is answered read-only (ADR 0023).
            if bridged {
                let kind = WireDecoder::default()
                    .push(&frame)
                    .ok()
                    .and_then(|f| f.first().map(|f| f.kind))
                    .unwrap_or(0);
                if kind != HELLO {
                    let _ = control.send(Message::Text(read_only_control().to_string().into()));
                    continue;
                }
            }
            // `socket.writableLength + bytes.length > 1 MiB`.
            if queued.load(Ordering::SeqCst) + frame.len() > INPUT_QUEUE_LIMIT {
                let _ = control.send(close_with(1009, "Session input queue exceeded"));
                break 'relay;
            }
            queued.fetch_add(frame.len(), Ordering::SeqCst);
            if input_tx.send(frame).is_err() {
                // The input pump already ended: its write failed (`socket` error).
                let _ = control.send(close_with(1011, "Session socket closed"));
                break 'relay;
            }
        }
    }

    // Destroy the session socket first (`socket.destroy()`): the input pump goes
    // at once, the output pump too unless it already queued its own close, which
    // the sender must still flush.
    input.abort();
    if !output.is_finished() {
        output.abort();
    }
    drop(control);
    drop(outbox);
    if !sender_done {
        let _ = tokio::time::timeout(CLOSE_FLUSH, &mut sender).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn binary_output_is_wire_and_snapshot_is_json() {
        let output = Frame {
            kind: OUTPUT,
            ms: None,
            data: b"hello".to_vec(),
        };
        let snapshot = Frame {
            kind: SNAPSHOT,
            ms: None,
            data: serde_json::json!({"cols":80,"rows":24})
                .to_string()
                .into_bytes(),
        };
        match socket_frame_message(&output).unwrap() {
            Outgoing::Binary(bytes) => assert!(bytes.starts_with(&[OUTPUT])),
            _ => panic!("output must be binary"),
        }
        match socket_frame_message(&snapshot).unwrap() {
            Outgoing::Text(bytes) => {
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(value["type"], "snapshot");
                assert_eq!(value["cols"], 80);
            }
            _ => panic!("snapshot must be text"),
        }
    }

    #[test]
    fn hello_gets_client_app_and_from() {
        let wire = framing::wire(HELLO, b"{\"geometry\":{}}").unwrap();
        let frames = viewer_message_frames(&wire, false, Some(4), false).unwrap();
        let decoded = WireDecoder::default().push(&frames[0]).unwrap();
        let body: Value = serde_json::from_slice(&decoded[0].data).unwrap();
        assert_eq!(body["client"], "app");
        assert_eq!(body["from"], 4);
    }

    #[test]
    fn deliver_is_rejected_from_clients() {
        let wire = framing::wire(DELIVER, b"{}").unwrap();
        let err = viewer_message_frames(&wire, false, None, false).unwrap_err();
        assert!(err.contains("deliver"));
    }
}
