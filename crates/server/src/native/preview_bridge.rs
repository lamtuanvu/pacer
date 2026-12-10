//! Bridges for native `dispatch.preview` and `dispatch.explain`: the cache-only usage-broker
//! parts (native `pacer-status` parts) and the dispatch parts (executor guards and enforcement
//! exclusions), both answered in this process.
use crate::native::{preview_ops::Bridge, status_runtime};
use pacer_config_ops::strategy_load::native_load;
use pacer_dispatch_ops::guards::native_parts;
use pacer_foundation::{Ctx, api::OpFuture};
use pacer_status::compute::StatusRuntime;
use serde_json::Value;
use std::sync::Arc;

/// Inputs only TypeScript answers: a strategy `strategy_load` leaves to TypeScript, a
/// `strategyDraft` whose YAML Bun may read differently, then [`preview_ops::stays_forwarded`].
///
/// [`preview_ops::stays_forwarded`]: crate::native::preview_ops::stays_forwarded
pub fn dispatch_preview_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if !crate::native::preview_ops::needs_dispatch_parts(op) {
        return false;
    }
    !matches!(native_load(&ctx.pacer_home), Some(Ok(_)))
        || crate::native::preview_ops::stays_forwarded(ctx, op, params)
}

#[allow(clippy::result_large_err)]
/// The dispatch parts, read on a blocking thread: the enforcement probe runs `--version`.
fn parts(ctx: Ctx, params: Value) -> OpFuture<'static> {
    Box::pin(async move {
        tokio::task::spawn_blocking(move || native_parts(&ctx, &params))
            .await
            .map_err(|error| {
                pacer_foundation::api::CoreError::new(
                    pacer_foundation::api::Code::Internal,
                    error.to_string(),
                )
            })?
    })
}

pub(crate) struct HttpBridge {
    pub(crate) ctx: Ctx,
    pub(crate) status: Arc<StatusRuntime>,
}

impl Bridge for HttpBridge {
    fn status(&mut self, params: Value) -> OpFuture<'_> {
        status_runtime::broker_parts(&self.status, self.ctx.clone(), params)
    }
    fn parts(&mut self, params: Value) -> OpFuture<'_> {
        parts(self.ctx.clone(), params)
    }
}

pub(crate) struct StdioBridge<'a, W> {
    pub(crate) core: &'a mut W,
    pub(crate) frames: &'a mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    pub(crate) ctx: Ctx,
    pub(crate) status: Arc<StatusRuntime>,
}

impl<W: tokio::io::AsyncWrite + Unpin + Send> Bridge for StdioBridge<'_, W> {
    fn status(&mut self, params: Value) -> OpFuture<'_> {
        let parts = status_runtime::broker_parts(&self.status, self.ctx.clone(), params);
        let core = &mut *self.core;
        let frames = &mut *self.frames;
        Box::pin(async move {
            match status_runtime::pump_frames(parts, frames, core).await {
                Ok(reply) => reply,
                Err(error) => Err(pacer_foundation::api::CoreError::new(
                    pacer_foundation::api::Code::Internal,
                    error.to_string(),
                )),
            }
        })
    }
    fn parts(&mut self, params: Value) -> OpFuture<'_> {
        parts(self.ctx.clone(), params)
    }
}
