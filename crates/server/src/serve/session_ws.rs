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
        ws::{CloseFrame, Message, WebSocketUpgrade},
    },
    http::{HeaderMap, Method, Request, StatusCode},
    response::Response,
};
use futures_util::{sink::SinkExt, stream::StreamExt};
use pacer_foundation::Ctx;
use pacer_sessions::framing::{self, Frame, WireDecoder};
use pacer_sessions::{dirs, offset, recording, viewer_admission};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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

/// `ws.isSessionUpgrade` (`crates/server/src/serve/ws.rs`, B5-0): the request must
/// carry a WebSocket `Upgrade` header before any session route matches.
fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    let upgrade = headers
        .get("upgrade")
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let connection = headers
        .get("connection")
        .and_then(|v| v.to_str().ok())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    upgrade.contains("websocket") && connection.split(',').any(|c| c.trim() == "upgrade")
}

/// Match the TS session WebSocket route regexes (`src/serve/http.ts:162-164`).
pub(super) fn route<'a>(path: &'a str, headers: &HeaderMap) -> Option<Route<'a>> {
    if !is_websocket_upgrade(headers) {
        return None;
    }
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

/// `isExecutorSession` (`src/serve/http.ts:772`) plus the grant gate: terminal and
/// agent-session routes refuse `AuthKind::Task` and executor calls with 403.
fn refused_by_auth(auth: AuthKind, ctx: &Ctx) -> bool {
    if auth == AuthKind::Task {
        return true;
    }
    pacer_lifecycle::files_search::executor_session(
        ctx,
        &std::env::current_dir().unwrap_or_default(),
        Vec::<String>::new,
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

/// Resolve the session directory, applying the auth and status rules.
fn resolve(
    ctx: &Ctx,
    service: &Service,
    id: &str,
    task: &str,
    attempt: Option<u64>,
    auth: AuthKind,
) -> Result<PathBuf, Option<Response>> {
    if (matches!(service, Service::Terminal | Service::Agent)) && refused_by_auth(auth, ctx) {
        return Err(Some(text(StatusCode::FORBIDDEN, "forbidden\n")));
    }
    let dir = match service {
        Service::Task => match attempt {
            Some(a) => dirs::session_attempt_directory(ctx, id, a),
            None => dirs::session_directory(ctx, id),
        },
        Service::Agent => {
            dirs::agent_session_directory(ctx, task, id, attempt.map(|a| a as f64)).map(Some)
        }
        Service::Terminal => dirs::terminal_directory(ctx, id).map(Some),
    };
    match dir {
        Ok(Some(dir)) => Ok(dir),
        // "Live session unavailable" answers are applied by the caller so the
        // `?attempt` route keeps its exact 409, independent of task errors.
        Ok(None) => Err(None),
        // The TS handlers wrap directory resolution in `catch { 404 }`, whatever the
        // error: a missing or closed terminal and any task or agent lookup failure
        // answer a plain 404.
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
    /// Admitted; the reader is wired to the client and `surplus` holds any bytes
    /// read past the admission reply line that must precede the live relay's
    /// first frame (`src/serve/viewer-admission.ts` `socket.unshift`).
    Admitted {
        reader: BufReader<UnixStream>,
        surplus: Vec<u8>,
    },
    Refused {
        reason: String,
        capacity: bool,
    },
    Error(&'static str),
}

/// Connect to the live session socket, running viewer admission for bridged
/// sessions. `None` when the socket is absent, exits already, or the connect
/// fails or times out (the caller then replays any recording).
async fn connect_live(dir: &Path) -> Option<Live> {
    let socket_path = dirs::session_socket(dir);
    if !socket_path.exists() || dir.join("exit").exists() {
        return None;
    }
    let stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&socket_path)).await {
            Ok(Ok(stream)) => stream,
            _ => return None,
        };
    let mut reader = BufReader::new(stream);
    if !is_bridged(dir) {
        return Some(Live::Admitted {
            reader,
            surplus: Vec::new(),
        });
    }
    // A bridged session must first earn admission (`src/remote/viewer-admission.ts`).
    let mut admission = viewer_admission::ViewerAdmission::new();
    let outcome = tokio::time::timeout(CONNECT_TIMEOUT, async {
        if reader
            .get_mut()
            .write_all(b"PACER-VIEWER/1\n")
            .await
            .is_err()
        {
            return Some((
                Some(Err(viewer_admission::AdmissionError::Closed)),
                Vec::new(),
            ));
        }
        let mut buf = [0u8; 1024];
        loop {
            let n = match reader.read(&mut buf).await {
                Ok(0) => return Some((admission.push(&[]), Vec::new())),
                Ok(n) => n,
                Err(_) => {
                    return Some((
                        Some(Err(viewer_admission::AdmissionError::Closed)),
                        Vec::new(),
                    ));
                }
            };
            if let complete @ Some(_) = admission.push(&buf[..n]) {
                // Preserve bytes past the reply line for the live relay.
                let surplus = match buf[..n].iter().position(|&b| b == b'\n') {
                    Some(end) if end + 1 < n => buf[end + 1..n].to_vec(),
                    _ => Vec::new(),
                };
                return Some((complete, surplus));
            }
        }
    })
    .await;
    match outcome {
        // A readiness answers with the live relay, a refusal preserves its reason.
        Ok(Some((Some(Ok(reason)), surplus))) => match reason {
            None => Some(Live::Admitted { reader, surplus }),
            Some(reason) => Some(Live::Refused {
                capacity: reason.contains("capacity"),
                reason,
            }),
        },
        // Malformed, oversized, closed or timed-out introductions answer 503.
        _ => Some(Live::Error("remote viewer admission")),
    }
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
    body.insert(
        "code".into(),
        code.and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .unwrap_or(Value::Null),
    );
    if let Some(at) = at {
        body.insert(
            "at".into(),
            serde_json::Number::from_f64(at)
                .map(Value::Number)
                .unwrap_or(Value::Null),
        );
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
    let name = frame_name(frame.kind).ok_or("unknown session frame")?;
    let body: Value = serde_json::from_slice(&frame.data).map_err(|_| "invalid session frame")?;
    let mut obj = Map::new();
    obj.insert("type".into(), Value::String(name.to_string()));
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

/// Serve the session upstream for `req`. The caller routes matches of
/// [`route`] here before consulting the core target.
pub(super) async fn upgrade(
    ctx: Ctx,
    req: Request<Body>,
    auth: AuthKind,
    route: Route<'_>,
) -> Response {
    if req.method() != Method::GET {
        return text(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let query = req.uri().query().map(|q| q.to_string());

    let raw_from = query.as_deref().and_then(|q| query_param(q, "from"));
    let from = match offset::parse_from(raw_from.as_deref()) {
        Ok(value) => value,
        Err(_) => return text(StatusCode::BAD_REQUEST, "invalid from offset"),
    };

    let mut attempt: Option<u64> = None;
    if matches!(route, Route::Task { .. }) {
        let raw = query.as_deref().and_then(|q| query_param(q, "attempt"));
        attempt = match raw {
            None => None,
            Some(_) => match offset::parse_attempt(raw.as_deref()) {
                Ok(value) => value,
                Err(_) => return text(StatusCode::BAD_REQUEST, "invalid session attempt"),
            },
        };
    }

    let (service, id, task): (Service, String, String) = match route {
        Route::Task { id } => (Service::Task, id.to_string(), String::new()),
        Route::Agent { task, id } => (Service::Agent, id.to_string(), task.to_string()),
        Route::Terminal { id } => (Service::Terminal, id.to_string(), String::new()),
    };
    let dir = match resolve(&ctx, &service, &id, &task, attempt, auth) {
        Ok(dir) => dir,
        Err(Some(response)) => return response,
        Err(None) => return text(StatusCode::CONFLICT, "Live session unavailable"),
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

    match live {
        Some(Live::Refused { reason, capacity }) => {
            if capacity {
                return text(StatusCode::SERVICE_UNAVAILABLE, &reason);
            }
            return text(StatusCode::CONFLICT, &reason);
        }
        Some(Live::Error(message)) => return text(StatusCode::SERVICE_UNAVAILABLE, message),
        Some(Live::Admitted { reader, surplus }) => {
            let (mut parts, _) = req.into_parts();
            return match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
                Ok(upgrade) => {
                    let bridged = is_bridged(&dir);
                    upgrade.on_upgrade(move |socket| relay(socket, reader, surplus, from, bridged))
                }
                Err(_) => text(StatusCode::UPGRADE_REQUIRED, "WebSocket upgrade required"),
            };
        }
        None => {}
    }

    match offline(&dir, from) {
        Offline::Ready(frames) => {
            let (mut parts, _) = req.into_parts();
            match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
                Ok(upgrade) => {
                    upgrade.on_upgrade(move |socket| replay_socket(socket, frames, from))
                }
                Err(_) => text(StatusCode::UPGRADE_REQUIRED, "WebSocket upgrade required"),
            }
        }
        Offline::NoRecording => text(StatusCode::CONFLICT, "Live session unavailable"),
        Offline::Error => text(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session replay unavailable",
        ),
    }
}

/// Replay a recording to the client, honoring the TS hello/read-only protocol.
async fn replay_socket(
    socket: axum::extract::ws::WebSocket,
    frames: Vec<Frame>,
    from: Option<u64>,
) {
    let (mut sink, mut source) = socket.split();
    let mut started = false;
    while let Some(Ok(message)) = source.next().await {
        let (bytes, is_text) = match message {
            Message::Text(v) => (v.as_bytes().to_vec(), true),
            Message::Binary(v) => (v.to_vec(), false),
            Message::Close(_) => break,
            Message::Ping(payload) => {
                let _ = sink.send(Message::Pong(payload)).await;
                continue;
            }
            Message::Pong(_) => continue,
        };
        let parsed = match viewer_message_frames(&bytes, is_text, from, false) {
            Ok(frames) => frames,
            Err(_) => {
                let _ = sink.send(close_with(1002, "Invalid session frame")).await;
                break;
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
                HELLO => {
                    if !started {
                        started = true;
                        for frame in &frames {
                            match socket_frame_message(frame) {
                                Ok(Outgoing::Text(bytes)) => {
                                    if sink.send(text_message(&bytes)).await.is_err() {
                                        return;
                                    }
                                }
                                Ok(Outgoing::Binary(bytes)) => {
                                    if sink.send(binary_message(bytes)).await.is_err() {
                                        return;
                                    }
                                }
                                Err(_) => {}
                            }
                        }
                        let _ = sink.send(Message::Close(None)).await;
                    }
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

/// Relay a live session socket to the WebSocket client in both directions.
async fn relay(
    socket: axum::extract::ws::WebSocket,
    mut reader: BufReader<UnixStream>,
    surplus: Vec<u8>,
    from: Option<u64>,
    bridged: bool,
) {
    let (mut sink, mut source) = socket.split();
    let mut decoder = WireDecoder::default();
    let mut pending = 0usize;
    if !surplus.is_empty()
        && let Ok(frames) = decoder.push(&surplus)
    {
        for frame in frames {
            match socket_frame_message(&frame) {
                Ok(Outgoing::Text(bytes)) => {
                    if sink.send(text_message(&bytes)).await.is_err() {
                        return;
                    }
                }
                Ok(Outgoing::Binary(bytes)) => {
                    if sink.send(binary_message(bytes)).await.is_err() {
                        return;
                    }
                }
                Err(_) => {}
            }
        }
    }
    loop {
        tokio::select! {
            filled = reader.fill_buf() => {
                let buf = match filled {
                    Ok(buf) if !buf.is_empty() => buf,
                    _ => break,
                };
                let len = buf.len();
                let frames = match decoder.push(buf) {
                    Ok(frames) => frames,
                    Err(_) => break,
                };
                reader.consume(len);
                for frame in frames {
                    match socket_frame_message(&frame) {
                        Ok(Outgoing::Text(bytes)) => {
                            if sink.send(text_message(&bytes)).await.is_err() {
                                return;
                            }
                        }
                        Ok(Outgoing::Binary(bytes)) => {
                            if sink.send(binary_message(bytes)).await.is_err() {
                                return;
                            }
                        }
                        Err(_) => {}
                    }
                }
            }
            message = source.next() => {
                let Some(Ok(message)) = message else { break };
                let (bytes, is_text) = match message {
                    Message::Text(v) => (v.as_bytes().to_vec(), true),
                    Message::Binary(v) => (v.to_vec(), false),
                    Message::Ping(payload) => {
                        let _ = sink.send(Message::Pong(payload)).await;
                        continue;
                    }
                    Message::Pong(_) => continue,
                    Message::Close(_) => break,
                };
                let frames = match viewer_message_frames(&bytes, is_text, from, bridged) {
                    Ok(frames) => frames,
                    Err(_) => {
                        let _ = sink.send(close_with(1002, "Invalid session frame")).await;
                        break;
                    }
                };
                for frame in frames {
                    // A bridged session only lets the hello reach the remote;
                    // every other frame is answered read-only (session-ws.ts:74-78).
                    if bridged {
                        let mut probe = WireDecoder::default();
                        let kind = probe
                            .push(&frame)
                            .ok()
                            .and_then(|mut f| {
                                if f.is_empty() {
                                    None
                                } else {
                                    Some(f.remove(0).kind)
                                }
                            })
                            .unwrap_or(0);
                        if kind != HELLO {
                            let _ = sink
                                .send(Message::Text(read_only_control().to_string().into()))
                                .await;
                            continue;
                        }
                    }
                    // Input queue guard (session-ws.ts:79): the write limit is the
                    // pending socket bytes plus this frame.
                    pending += frame.len();
                    if pending > INPUT_QUEUE_LIMIT {
                        let _ = sink
                            .send(close_with(1009, "Session input queue exceeded"))
                            .await;
                        break;
                    }
                    if reader.get_mut().write_all(&frame).await.is_err() {
                        break;
                    }
                    pending = pending.saturating_sub(frame.len());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    fn ws_header() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("upgrade", HeaderValue::from_static("WebSocket"));
        h.insert("connection", HeaderValue::from_static("upgrade"));
        h
    }

    #[test]
    fn session_paths_match_the_ts_routes() {
        let uuid = "12345678-1234-1234-1234-123456789abc";
        let headers = ws_header();
        assert!(matches!(
            route("/v2/tasks/t1/session", &headers),
            Some(Route::Task { .. })
        ));
        assert!(matches!(
            route("/v3/tasks/t1/session", &headers),
            Some(Route::Task { .. })
        ));
        assert!(matches!(
            route(
                &format!("/v3/tasks/p1/agent-sessions/{uuid}/session"),
                &headers
            ),
            Some(Route::Agent { .. })
        ));
        assert!(matches!(
            route(&format!("/v3/terminals/{uuid}/session"), &headers),
            Some(Route::Terminal { .. })
        ));
        for path in [
            &format!("/v3/terminals/{uuid}"),
            "/v2/terminals/t1/session",
            "/v3/ops/task.session",
            "/v3/tasks/a/b/session",
        ] {
            assert!(route(path, &headers).is_none(), "{path}");
        }
    }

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
