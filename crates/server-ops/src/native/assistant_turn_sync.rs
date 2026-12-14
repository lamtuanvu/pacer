#![allow(clippy::result_large_err)]
//! Core bridge for native `assistant.ask`, `assistant.cancel` and `assistant.summarise`: the turn runs in the
//! TypeScript process (`src/api/assistant-turn-bridge.ts`). Only those operations cross this channel.
use pacer_assistant_ops::assistant_ops::turn::TurnBridge;
pub use pacer_assistant_ops::assistant_ops::turn::{
    busy_reply, call, check, needs_turn_bridge as needs_bridge,
};
use pacer_foundation::api::{Code, CoreError, OpFuture};
use serde_json::{Value, json};
use std::time::Duration;

/// The largest reply accepted; a turn reply is two ids or one flag.
pub const MAX_REPLY: usize = 1024 * 1024;
/// Admission reads the cached status before a turn starts, and a summary runs one turn of at most 120 s
/// after it. A repeat with the same `requestId` is safe.
pub const DEADLINE: Duration = Duration::from_secs(150);

pub fn unavailable(message: &str) -> CoreError {
    CoreError::new(Code::Unavailable, message)
}

pub fn map_reply(value: &Value) -> Result<Value, CoreError> {
    if let Some(error) = value.get("error") {
        return Err(crate::native::config_sync::error(error));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| unavailable("invalid assistant turn bridge response"))
}

pub struct StdioBridge<'a, W> {
    pub core: &'a mut W,
    pub prefix: &'a str,
    pub key: &'a str,
    pub replies: &'a mut tokio::sync::mpsc::UnboundedReceiver<Value>,
}

impl<W: tokio::io::AsyncWrite + Unpin + Send> StdioBridge<'_, W> {
    async fn send(&mut self, request: Value) -> Result<Value, CoreError> {
        use tokio::io::AsyncWriteExt;
        let id = format!(
            "{}:{}",
            self.prefix,
            hex::encode(rand::random::<[u8; 16]>())
        );
        let line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "_internal.assistant.turn",
            "params": {"key": self.key, "request": request},
        });
        let mut bytes = serde_json::to_vec(&line)
            .map_err(|_| CoreError::new(Code::Internal, "assistant turn bridge encoding failed"))?;
        bytes.push(b'\n');
        self.core
            .write_all(&bytes)
            .await
            .map_err(|_| unavailable("assistant turn bridge channel closed"))?;
        self.core
            .flush()
            .await
            .map_err(|_| unavailable("assistant turn bridge channel closed"))?;
        let receive = async {
            while let Some(value) = self.replies.recv().await {
                if value.get("id").and_then(Value::as_str) == Some(id.as_str()) {
                    return map_reply(&value);
                }
            }
            Err(unavailable("assistant turn bridge channel closed"))
        };
        tokio::time::timeout(DEADLINE, receive)
            .await
            .map_err(|_| unavailable("assistant turn bridge timed out"))?
    }
}

impl<W: tokio::io::AsyncWrite + Unpin + Send> TurnBridge for StdioBridge<'_, W> {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(self.send(request))
    }
}
