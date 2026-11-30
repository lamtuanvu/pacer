//! Native `session io` (`src/commands/session-io.ts:23-124`).
//!
//! A blocking authenticated WebSocket client: newline-delimited JSON in on
//! stdin, newline-delimited event JSON out on stdout, wire frames for live
//! input/output. The 256 KiB line cap and frame shapes match the TypeScript.

use super::Env;
use crate::{client::service_endpoint, output::CmdResult};
use pacer_cli_render::api::compact;
use serde_json::{Map, Value, json};
use std::{
    io::{BufRead, BufReader},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tungstenite::{Message, client::ClientRequestBuilder, protocol::WebSocketConfig};

const FRAME_OUTPUT: u8 = 3;
const FRAME_INPUT: u8 = 10;
const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_LINE: usize = 256 * 1024;

struct IoError {
    code: String,
    message: String,
    hint: Option<String>,
}

impl IoError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }
    fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

fn invalid(message: impl Into<String>) -> IoError {
    IoError::new("invalid_input", message)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn base64_decode(value: &str) -> Option<Vec<u8>> {
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/' || byte == b'=')
    {
        return None;
    }
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for byte in value.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn wire(frame_type: u8, data: &[u8]) -> Vec<u8> {
    let length = data.len() as u32;
    let mut out = Vec::with_capacity(5 + data.len());
    out.push(frame_type);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(data);
    out
}

struct WireDecoder {
    pending: Vec<u8>,
}

impl WireDecoder {
    fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    fn push(&mut self, data: &[u8]) -> Result<Vec<(u8, Vec<u8>)>, IoError> {
        self.pending.extend_from_slice(data);
        let mut frames = Vec::new();
        while self.pending.len() >= 5 {
            let length = u32::from_be_bytes([
                self.pending[1],
                self.pending[2],
                self.pending[3],
                self.pending[4],
            ]) as usize;
            if length > MAX_FRAME {
                return Err(invalid("session frame too large"));
            }
            if self.pending.len() < 5 + length {
                break;
            }
            let rest = self.pending.split_off(5 + length);
            let data = std::mem::replace(&mut self.pending, rest);
            frames.push((data[0], data[5..].to_vec()));
        }
        Ok(frames)
    }
}

fn emit(out: &mut String, mut event: Map<String, Value>, task_id: &str) {
    event.insert("task_id".into(), json!(task_id));
    out.push_str(&compact(&Value::Object(event)));
    out.push('\n');
}

/// Binary output frames put `task_id` before `base64` (`session-io.ts:70`).
fn emit_output(out: &mut String, task_id: &str, base64: String) {
    let mut event = Map::new();
    event.insert("type".into(), json!("output"));
    event.insert("task_id".into(), json!(task_id));
    event.insert("base64".into(), json!(base64));
    out.push_str(&compact(&Value::Object(event)));
    out.push('\n');
}

fn hello(id: &str, from: Option<u64>) -> String {
    let mut event = Map::new();
    event.insert("type".into(), json!("hello"));
    event.insert("v".into(), json!(1));
    event.insert("client".into(), json!("cli"));
    event.insert("label".into(), json!("agent"));
    event.insert("cols".into(), json!(120));
    event.insert("rows".into(), json!(40));
    event.insert("versions".into(), json!([1, 2]));
    event.insert(
        "pacer".into(),
        json!(option_env!("PACER_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))),
    );
    if let Some(from) = from {
        event.insert("from".into(), json!(from));
    }
    let _ = id;
    compact(&Value::Object(event))
}

pub fn session_io(args: &[String], env: &Env) -> CmdResult {
    let result = run(args, env);
    match result {
        Ok(out) => CmdResult::ok(out),
        Err(error) => {
            let code = if matches!(error.code.as_str(), "invalid_input" | "too_large") {
                2
            } else {
                1
            };
            let mut body = Map::new();
            body.insert("code".into(), json!(error.code));
            body.insert("message".into(), json!(error.message));
            if let Some(hint) = error.hint {
                body.insert("hint".into(), json!(hint));
            }
            CmdResult {
                code,
                out: String::new(),
                err: compact(&json!({"error": Value::Object(body)})),
                ..CmdResult::default()
            }
        }
    }
}

fn run(args: &[String], env: &Env) -> Result<String, IoError> {
    let id = args.first().map(String::as_str).unwrap_or_default();
    if !valid_id(id) {
        return Err(invalid("session io requires a task ID"));
    }
    let mut timeout = 600u64;
    let mut from: Option<u64> = None;
    let mut control = false;
    let mut force = false;
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        if !matches!(
            flag,
            "--json" | "--control" | "--force" | "--from" | "--timeout"
        ) || !seen.insert(flag)
        {
            return Err(invalid("Unknown or repeated session io argument"));
        }
        match flag {
            "--control" => control = true,
            "--force" => force = true,
            "--json" => {}
            _ => {
                let Some(value) = args.get(index + 1) else {
                    return Err(invalid("Offsets and timeout must be integers"));
                };
                if value.is_empty()
                    || !value.bytes().all(|byte| byte.is_ascii_digit())
                    || value.parse::<u64>().is_err()
                {
                    return Err(invalid("Offsets and timeout must be integers"));
                }
                let number = value.parse::<u64>().unwrap_or(0);
                if flag == "--from" {
                    from = Some(number);
                } else {
                    timeout = number;
                }
                index += 1;
            }
        }
        index += 1;
    }
    if !(1..=3000).contains(&timeout) || (force && !control) {
        return Err(invalid(
            "Timeout must be 1–3000 seconds; --force requires --control",
        ));
    }
    let (base, token) = service_endpoint(env)
        .map_err(|error| IoError::new(error.code.clone(), error.message.clone()))?;
    let ws_base = base.replacen("http://", "ws://", 1);
    let mut url = format!("{ws_base}/v3/tasks/{id}/session");
    if let Some(from) = from {
        url.push_str(&format!("?from={from}"));
    }
    let uri: http::Uri = url
        .parse::<http::Uri>()
        .map_err(|error: http::uri::InvalidUri| IoError::new("internal", error.to_string()))?;
    let request =
        ClientRequestBuilder::new(uri).with_header("Authorization", format!("Bearer {token}"));
    let config = WebSocketConfig::default().max_frame_size(Some(MAX_FRAME));
    let (mut socket, _) = tungstenite::client::connect_with_config(request, Some(config), 4)
        .map_err(|error| IoError::new("internal", format!("Session connection failed: {error}")))?;
    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_mut() {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    }
    let mut out = String::new();
    let mut decoder = WireDecoder::new();
    let mut controlling = false;
    let mut waiting = control;
    let mut pending: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(std::io::stdin())
            .lines()
            .map_while(Result::ok)
        {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let _ = socket.write(Message::Text(hello(id, from).into()));
    let _ = socket.flush();
    if control {
        let take = if force {
            json!({"type": "take", "force": true}).to_string()
        } else {
            json!({"type": "take"}).to_string()
        };
        let _ = socket.write(Message::Text(take.into()));
        let _ = socket.flush();
    }
    loop {
        if Instant::now() >= deadline {
            return Err(IoError::new(
                "conflict",
                "Session observation timed out; the session continues",
            ));
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                let value: Value = serde_json::from_str(&text)
                    .map_err(|_| IoError::new("invalid_input", "Invalid session frame"))?;
                if let Some(frame) = value.as_object() {
                    if frame.get("type").and_then(Value::as_str) == Some("control") {
                        controlling = frame.get("you").and_then(Value::as_bool) == Some(true);
                        if controlling {
                            waiting = false;
                        }
                        if !controlling
                            && matches!(
                                frame.get("reason").and_then(Value::as_str),
                                Some("refused" | "read-only")
                            )
                        {
                            return Err(IoError::new("conflict", "Session control was refused")
                                .with_hint(
                                    "Another viewer may hold control; use --force only when requested.",
                                ));
                        }
                    }
                }
                let event = value
                    .as_object()
                    .cloned()
                    .unwrap_or_else(|| serde_json::Map::new());
                if event.get("type").and_then(Value::as_str) == Some("exit") {
                    emit(&mut out, event.clone(), id);
                    return Ok(out);
                }
                emit(&mut out, event, id);
            }
            Ok(Message::Binary(bytes)) => {
                for (frame_type, data) in decoder.push(&bytes)? {
                    if frame_type != FRAME_OUTPUT {
                        return Err(invalid("Unexpected binary session frame"));
                    }
                    emit_output(&mut out, id, base64(&data));
                }
            }
            Ok(Message::Close(_)) => {
                return Err(IoError::new(
                    "internal",
                    "Session connection closed before exit or detach",
                ));
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => {
                return Err(IoError::new(
                    "internal",
                    format!("Session connection failed: {error}"),
                ));
            }
        }
        while let Ok(line) = rx.recv_timeout(Duration::from_millis(0)) {
            pending.push_back(line);
        }
        while !waiting && let Some(line) = pending.pop_front() {
            if line.len() > MAX_LINE {
                return Err(IoError::new(
                    "too_large",
                    "Session input line exceeds 256 KiB",
                ));
            }
            let value: Value = serde_json::from_str(&line)
                .map_err(|_| invalid("Session input must be newline-delimited JSON"))?;
            let Some(message) = value.as_object() else {
                return Err(invalid("Invalid session message"));
            };
            match message.get("type").and_then(Value::as_str) {
                Some("detach") => return Ok(out),
                Some("take") => {
                    let force = message.get("force").and_then(Value::as_bool) == Some(true);
                    let take = if force {
                        json!({"type": "take", "force": true}).to_string()
                    } else {
                        json!({"type": "take"}).to_string()
                    };
                    let _ = socket.write(Message::Text(take.into()));
                    let _ = socket.flush();
                    waiting = true;
                    continue;
                }
                Some("release") => {
                    let _ =
                        socket.write(Message::Text(json!({"type": "release"}).to_string().into()));
                    let _ = socket.flush();
                    controlling = false;
                    continue;
                }
                Some("input") => {
                    if !controlling {
                        return Err(IoError::new(
                            "conflict",
                            "Acquire session control before sending input or resizing",
                        ));
                    }
                    let data = match (
                        message.get("text").and_then(Value::as_str),
                        message.get("base64").and_then(Value::as_str),
                    ) {
                        (Some(text), None) => text.as_bytes().to_vec(),
                        (None, Some(encoded)) => base64_decode(encoded).ok_or_else(|| {
                            invalid("Use input, size, take, release or detach messages")
                        })?,
                        _ => {
                            return Err(invalid(
                                "Use input, size, take, release or detach messages",
                            ));
                        }
                    };
                    let _ = socket.write(Message::Binary(wire(FRAME_INPUT, &data).into()));
                    let _ = socket.flush();
                }
                Some("size") => {
                    if !controlling {
                        return Err(IoError::new(
                            "conflict",
                            "Acquire session control before sending input or resizing",
                        ));
                    }
                    let cols = message.get("cols").and_then(Value::as_u64).unwrap_or(0);
                    let rows = message.get("rows").and_then(Value::as_u64).unwrap_or(0);
                    if !(1..=1000).contains(&cols) || !(1..=500).contains(&rows) {
                        return Err(invalid("Use input, size, take, release or detach messages"));
                    }
                    let size = json!({"type": "size", "cols": cols, "rows": rows}).to_string();
                    let _ = socket.write(Message::Text(size.into()));
                    let _ = socket.flush();
                }
                _ => return Err(invalid("Use input, size, take, release or detach messages")),
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
}
