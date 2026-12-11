//! The read operations an assistant turn's tools call inside the service (S6.A2): the service's own native
//! handlers, never a forward and never a write. A read that would need a live usage read uses the cached status
//! instead, so no tool call ever starts a usage refresh.
//!
//! `snapshot.get` and `dispatch.explain` take their non-status parts from the core while it runs; with the core
//! off they are unavailable to the tools, which then say so.
use crate::serve::core_child::CoreChild;
use pacer_assistant_ops::assistant_ops::{
    budget_view, cached_status, tools::READ_OPS, tools::ReadOps,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_status::compute::StatusRuntime;
use serde_json::{Value, json};
use std::sync::Arc;

// The turn engine (S6.A3) opens turns with these reads; until then only the `test-seams` stand-in does.
#[cfg_attr(not(feature = "test-seams"), allow(dead_code))]
pub(crate) struct ServeReads {
    pub(crate) core: Arc<CoreChild>,
    pub(crate) status: Arc<StatusRuntime>,
}

#[cfg_attr(not(feature = "test-seams"), allow(dead_code))]
fn unavailable(op: &str) -> CoreError {
    CoreError::new(Code::Unavailable, format!("{op} is not readable here"))
}

#[cfg_attr(not(feature = "test-seams"), allow(dead_code))]
impl ServeReads {
    /// The snapshot from the core's probe parts and the cached status: the read model's own when fresh, else the
    /// usage the service already cached (`cacheOnly`), never a live reading.
    #[allow(clippy::result_large_err)]
    async fn snapshot(&self, ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
        let target = self
            .core
            .target()
            .await
            .ok_or_else(|| unavailable("snapshot.get"))?;
        let mut parts = crate::native::snapshot_sync::http(Some(target)).await?;
        let fresh = pacer_task_ops::snapshot_get_ops::model()
            .lock()
            .map_err(|_| CoreError::new(Code::Internal, "read model lock poisoned"))?
            .status_cache_fresh(ctx, pacer_read_model::STATUS_CACHE_MAX_AGE_S);
        if fresh {
            parts["statusCached"] = json!(true);
        } else {
            match cached_status(ctx).await {
                Ok(status) => parts["status"] = status,
                Err(error) => parts["statusError"] = json!(error.message),
            }
        }
        pacer_task_ops::snapshot_get_ops::snapshot_get(ctx, params, parts).await
    }
}

impl ReadOps for ServeReads {
    fn read<'a>(&'a self, ctx: &'a Ctx, op: &'a str, params: Value) -> OpFuture<'a> {
        Box::pin(async move {
            if !READ_OPS.contains(&op) {
                return Err(CoreError::new(
                    Code::NotAllowed,
                    format!("The assistant cannot read through {op}."),
                ));
            }
            match op {
                "assistant.budget" => budget_view(ctx).await,
                // A read the core still owns is not forwarded on the tools' behalf.
                _ if crate::native::forward::stays_forwarded(ctx, op, &params) => {
                    Err(unavailable(op))
                }
                "snapshot.get" => self.snapshot(ctx, params).await,
                "dispatch.explain" => {
                    let mut bridge = crate::native::dispatch_preview_sync::HttpBridge {
                        target: self.core.target().await,
                        ctx: ctx.clone(),
                        status: Arc::clone(&self.status),
                    };
                    crate::native::preview_ops::dispatch_preview(ctx, op, params, &mut bridge).await
                }
                _ => {
                    let registry = crate::native::service_registry("");
                    let native = registry.get(op).ok_or_else(|| unavailable(op))?;
                    crate::native::call_native(
                        ctx, native, params, None, None, None, None, None, None, None, None, None,
                        None, None, None, None, None,
                    )
                    .await
                }
            }
        })
    }
}
