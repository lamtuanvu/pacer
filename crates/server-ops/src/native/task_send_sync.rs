#![allow(clippy::result_large_err)]
//! Backend bridge for core-on `task.send`; core-off reuses the native session client.
use crate::native::task_send_ops::Bridge;
use pacer_foundation::api::{Code, CoreError, OpFuture};
use serde_json::{Value, json};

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
        .ok_or_else(|| unavailable("invalid task send bridge response"))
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
        let req_id = format!(
            "{}:{}",
            self.prefix,
            hex::encode(rand::random::<[u8; 16]>())
        );
        let line = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "_internal.task-send",
            "params": {"key": self.key, "request": request},
        });
        let mut bytes = serde_json::to_vec(&line)
            .map_err(|_| CoreError::new(Code::Internal, "task send bridge encoding failed"))?;
        bytes.push(b'\n');
        self.core
            .write_all(&bytes)
            .await
            .map_err(|_| unavailable("task send bridge channel closed"))?;
        self.core
            .flush()
            .await
            .map_err(|_| unavailable("task send bridge channel closed"))?;
        let receive = async {
            while let Some(value) = self.replies.recv().await {
                if value.get("id").and_then(Value::as_str) == Some(req_id.as_str()) {
                    return map_reply(&value);
                }
            }
            Err(unavailable("task send bridge channel closed"))
        };
        tokio::time::timeout(std::time::Duration::from_secs(120), receive)
            .await
            .map_err(|_| unavailable("task send bridge timed out"))?
    }
}

impl<W: tokio::io::AsyncWrite + Unpin + Send> Bridge for StdioBridge<'_, W> {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(self.send(request))
    }
}
