//! Native auto-clean for `msg.close`: local worktree reclamation stays in Rust,
//! only the remote worktree leg is forwarded to Core's message-effects bridge.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_messaging_ops::msg_writes::Bridge;
use pacer_service::CoreEffects;
use serde_json::{Value, json};

fn clean_id(request: &Value) -> Option<String> {
    (request["kind"] == "clean")
        .then(|| request["id"].as_str().map(str::to_owned))
        .flatten()
}

/// Records the effect requests `auto_clean_task` makes (its remote worktree legs,
/// already filtered to remote tasks) so the caller can send them through its own
/// transport. Local cleanup needs no Core step.
#[derive(Default)]
struct CollectedEffects(std::sync::Mutex<Vec<Value>>);

impl CoreEffects for CollectedEffects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, CoreError>> + Send + 'a>>
    {
        if let Ok(mut requests) = self.0.lock() {
            requests.push(request);
        }
        Box::pin(async { Ok(json!({"ok":true})) })
    }
}

/// Auto-clean for each id as `autoCleanTask` does it: `execution.auto_clean` and
/// the clean-worktree rules are applied by `auto_clean_task`, and only the
/// `clean.remote` requests it decides on are returned for Core. The HTTP and stdio
/// paths of `task.dismiss` and `msg.close` all go through here.
#[allow(clippy::result_large_err)] // CoreError is the shared operation ABI.
pub async fn auto_clean_requests(ctx: &Ctx, ids: &[String]) -> Result<Vec<Value>, CoreError> {
    let effects = CollectedEffects::default();
    for id in ids {
        pacer_service::auto_clean_task(ctx, id, &effects)
            .await
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    }
    Ok(effects.0.into_inner().unwrap_or_default())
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
                    let requests = auto_clean_requests(&self.ctx, &[id])
                        .await
                        .unwrap_or_default();
                    for request in requests {
                        self.inner.post(request).await?;
                    }
                    Ok(json!({"ok":true}))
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
                    let requests = auto_clean_requests(&self.ctx, &[id])
                        .await
                        .unwrap_or_default();
                    for request in requests {
                        self.inner.send(request).await?;
                    }
                    Ok(json!({"ok":true}))
                }
                None => self.inner.call(request).await,
            }
        })
    }
}
