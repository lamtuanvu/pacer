//! Native auto-clean for `msg.close`: local worktree reclamation stays in Rust,
//! only the remote worktree leg is forwarded to Core's message-effects bridge.
use pacer_foundation::{
    Ctx,
    api::{CoreError, OpFuture},
};
use pacer_messaging_ops::msg_writes::Bridge;
use pacer_service::CoreEffects;
use serde_json::{Value, json};

fn clean_id(request: &Value) -> Option<String> {
    (request["kind"] == "clean")
        .then(|| request["id"].as_str().map(str::to_owned))
        .flatten()
}

struct LocalEffects;

impl CoreEffects for LocalEffects {
    fn call<'a>(
        &'a self,
        _request: Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, CoreError>> + Send + 'a>>
    {
        Box::pin(async { Ok(json!({"ok":true})) })
    }
}

pub struct HttpBridge {
    inner: pacer_core_bridge::msg_write_sync::HttpBridge,
    ctx: Ctx,
}

impl HttpBridge {
    pub fn new(inner: pacer_core_bridge::msg_write_sync::HttpBridge, ctx: Ctx) -> Self {
        Self { inner, ctx }
    }
}

impl Bridge for HttpBridge {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            match clean_id(&request) {
                Some(id) => {
                    let _ = pacer_service::auto_clean_task(&self.ctx, &id, &LocalEffects).await;
                    self.inner
                        .post(json!({"kind":"clean.remote","ids":[id]}))
                        .await
                }
                None => self.inner.call(request).await,
            }
        })
    }
}

pub struct StdioBridge<'a, W> {
    inner: pacer_core_bridge::msg_write_sync::StdioBridge<'a, W>,
    ctx: Ctx,
}

impl<'a, W> StdioBridge<'a, W> {
    pub fn new(inner: pacer_core_bridge::msg_write_sync::StdioBridge<'a, W>, ctx: Ctx) -> Self {
        Self { inner, ctx }
    }
}

impl<W: tokio::io::AsyncWrite + Unpin + Send> Bridge for StdioBridge<'_, W> {
    fn call(&mut self, request: Value) -> OpFuture<'_> {
        Box::pin(async move {
            match clean_id(&request) {
                Some(id) => {
                    let _ = pacer_service::auto_clean_task(&self.ctx, &id, &LocalEffects).await;
                    self.inner
                        .send(json!({"kind":"clean.remote","ids":[id]}))
                        .await
                }
                None => self.inner.call(request).await,
            }
        })
    }
}
