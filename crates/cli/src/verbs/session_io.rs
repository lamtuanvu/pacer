//! JSON session I/O over the existing authenticated WebSocket route.
use super::valid_id;
use crate::{
    error::{CliError, code_name},
    router::Invocation,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use pacer_foundation::api::Code;
use pacer_sessions::framing::{WireDecoder, wire};
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

fn error(code: Code, message: &str) -> CliError {
    CliError::new(code, message)
}
fn number(inv: &Invocation<'_>, flag: &str, default: u64) -> Result<u64, CliError> {
    match inv.args.flag(flag) {
        None => Ok(default),
        Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => value
            .parse::<u64>()
            .ok()
            .filter(|n| *n <= 9_007_199_254_740_991)
            .ok_or_else(|| CliError::invalid("Offsets and timeout must be integers")),
        _ => Err(CliError::invalid("Offsets and timeout must be integers")),
    }
}
fn emit(mut value: Value, id: &str) -> Result<(), CliError> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| CliError::invalid("Invalid session frame"))?;
    object.insert("task_id".into(), json!(id));
    writeln!(std::io::stdout().lock(), "{value}")
        .map_err(|_| error(Code::Internal, "Session I/O failed"))
}
async fn line(
    input: &mut BufReader<tokio::io::Stdin>,
    bytes: &mut Vec<u8>,
) -> Result<Option<String>, CliError> {
    loop {
        let data = input
            .fill_buf()
            .await
            .map_err(|_| error(Code::Internal, "Session input failed"))?;
        if data.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Ok(Some(
                    String::from_utf8_lossy(&std::mem::take(bytes)).into_owned(),
                ))
            };
        }
        let end = data.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(data.len());
        if bytes.len() + n > 256 * 1024 {
            return Err(error(Code::TooLarge, "Session input line exceeds 256 KiB"));
        }
        bytes.extend_from_slice(&data[..n]);
        input.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(
                String::from_utf8_lossy(&std::mem::take(bytes)).into_owned(),
            ));
        }
    }
}
pub(super) fn run(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    let result = run_blocking(inv);
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            let mut body = json!({"code":code_name(error.code),"message":error.message});
            if let Some(hint) = error.hint {
                body["hint"] = json!(hint);
            }
            inv.io.error_line(&json!({"error":body}).to_string());
            Ok(
                if matches!(error.code, Code::InvalidInput | Code::TooLarge) {
                    2
                } else {
                    1
                },
            )
        }
    }
}
fn run_blocking(inv: &Invocation<'_>) -> Result<(), CliError> {
    let id = inv.args.pos(1).unwrap_or("");
    if !valid_id(id) {
        return Err(CliError::invalid("session io requires a task ID"));
    }
    if inv.args.positionals.len() != 2
        || inv
            .args
            .flags
            .iter()
            .any(|(name, _)| !["json", "control", "force", "from", "timeout"].contains(name))
    {
        return Err(CliError::invalid("Unknown or repeated session io argument"));
    }
    let timeout = number(inv, "timeout", 600)?;
    let from = inv
        .args
        .has("from")
        .then(|| number(inv, "from", 0))
        .transpose()?;
    if !(1..=3000).contains(&timeout) || (inv.args.has("force") && !inv.args.has("control")) {
        return Err(CliError::invalid(
            "Timeout must be 1–3000 seconds; --force requires --control",
        ));
    }
    let (base, token) = super::super::attachment::endpoint(inv.env)?;
    let url = format!(
        "{}/v3/tasks/{id}/session{}",
        base.replacen("http:", "ws:", 1),
        from.map(|n| format!("?from={n}")).unwrap_or_default()
    );
    let mut request = url
        .into_client_request()
        .map_err(|_| error(Code::Internal, "Session handshake failed"))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .map_err(|_| error(Code::Internal, "Session handshake failed"))?,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| error(Code::Internal, "Session I/O failed"))?;
    let result = runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(timeout), async {
            let (mut ws, _) = tokio_tungstenite::connect_async(request).await.map_err(|_| error(Code::Internal, "Session handshake failed"))?;
            let mut hello = json!({"type":"hello","v":1,"client":"cli","label":"agent","cols":120,"rows":40,"versions":pacer_sessions::version::SESSION_PROTOCOL,"pacer":env!("CARGO_PKG_VERSION")});
            if let Some(from) = from { hello["from"] = json!(from); }
            ws.send(Message::Text(hello.to_string().into())).await.map_err(|_| error(Code::Internal, "Session connection failed"))?;
            let mut waiting = inv.args.has("control");
            if waiting { ws.send(Message::Text(json!({"type":"take","force":inv.args.has("force")}).to_string().into())).await.map_err(|_| error(Code::Internal, "Session connection failed"))?; }
            let mut controlling = false;
            let mut decoder = WireDecoder::default();
            let mut input = BufReader::new(tokio::io::stdin());
            let mut input_open = true;
            let mut pending_line = Vec::new();
            loop {
                tokio::select! {
                    message = ws.next() => {
                        match message {
                            Some(Ok(Message::Text(text))) => {
                                let value: Value = serde_json::from_str(&text).map_err(|_| CliError::invalid("Invalid session frame"))?;
                                if value["type"] == "control" {
                                    controlling = value["you"] == true;
                                    if controlling { waiting = false; }
                                    else if matches!(value["reason"].as_str(), Some("refused" | "read-only")) && waiting { return Err(error(Code::Conflict, "Session control was refused").hint("Another viewer may hold control; use --force only when requested.")); }
                                }
                                let done = value["type"] == "exit";
                                emit(value, id)?;
                                if done { let _ = ws.close(None).await; return Ok(()); }
                            }
                            Some(Ok(Message::Binary(bytes))) => {
                                for frame in decoder.push(&bytes).map_err(|_| CliError::invalid("Invalid session frame"))? {
                                    if frame.kind != 3 { return Err(CliError::invalid("Unexpected binary session frame")); }
                                    emit(json!({"type":"output","base64":STANDARD.encode(frame.data)}), id)?;
                                }
                            }
                            Some(Ok(Message::Ping(bytes))) => { ws.send(Message::Pong(bytes)).await.map_err(|_| error(Code::Internal, "Session connection failed"))?; }
                            Some(Ok(Message::Close(_))) | None => return Err(error(Code::Internal, "Session connection closed before exit or detach")),
                            Some(Err(_)) => return Err(error(Code::Internal, "Session connection failed")),
                            _ => {}
                        }
                    }
                    value = line(&mut input, &mut pending_line), if input_open && !waiting => {
                        let Some(text) = value? else {input_open = false; continue;};
                        let value: Value = serde_json::from_str(&text).map_err(|_| CliError::invalid("Session input must be newline-delimited JSON"))?;
                        if !value.is_object() { return Err(CliError::invalid("Invalid session message")); }
                        let message = match value["type"].as_str() {
                            Some("detach") => {let _ = ws.close(None).await; return Ok(());}
                            Some("take") => {waiting = true; Message::Text(json!({"type":"take","force":value["force"] == true}).to_string().into())}
                            Some("release") => {controlling = false; Message::Text(json!({"type":"release"}).to_string().into())}
                            _ if !controlling => return Err(error(Code::Conflict, "Acquire session control before sending input or resizing")),
                            Some("input") => {
                                let bytes = match (value.get("text"), value.get("base64")) {
                                    (Some(Value::String(text)), None) => text.as_bytes().to_vec(),
                                    (None, Some(Value::String(bytes))) => STANDARD.decode(bytes).map_err(|_| CliError::invalid("Use input, size, take, release or detach messages"))?,
                                    _ => return Err(CliError::invalid("Use input, size, take, release or detach messages")),
                                };
                                Message::Binary(wire(10, &bytes).map_err(|_| CliError::invalid("Invalid session frame"))?.into())
                            }
                            Some("size") if value["cols"].as_u64().is_some_and(|n| (1..=1000).contains(&n)) && value["rows"].as_u64().is_some_and(|n| (1..=500).contains(&n)) => Message::Text(json!({"type":"size","cols":value["cols"],"rows":value["rows"]}).to_string().into()),
                            _ => return Err(CliError::invalid("Use input, size, take, release or detach messages")),
                        };
                        ws.send(message).await.map_err(|_| error(Code::Internal, "Session connection failed"))?;
                    }
                }
            }
        }).await.map_err(|_| error(Code::Conflict, "Session observation timed out; the session continues"))?
    });
    // Tokio's stdin helper may still be blocked in read after a socket exit/detach.
    runtime.shutdown_background();
    result
}
