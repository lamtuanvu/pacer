//! The agents added to a task's checkout, once they exist: their rows, how they are stopped, and the
//! checks of the task after they end (`src/session/agents.ts`, `agents-checks.ts`).
//!
//! Starting one is `pacer-session-ops`, which needs accounts, policy and launch plans. Everything
//! that ends or waits for a task (stop, review, wait, a conversation's end, a workflow step) needs
//! only this crate.
#![allow(clippy::result_large_err)]
pub mod checks;
pub mod liveness;
pub mod registry;
mod stop;

use pacer_admission::{Blocker, BlockerKind, WorkLease, begin_work};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock_async},
};
use std::time::Duration;

pub use stop::{after_stop, after_stop_blocking, end_added, finish, held, read_over};

pub(crate) fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

pub fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, message)
}

pub(crate) fn store_error(error: pacer_store::StoreError) -> CoreError {
    match error {
        pacer_store::StoreError::Conflict => conflict("Session changed; refresh and try again"),
        pacer_store::StoreError::Admission(message) => conflict(message),
        other => internal(other),
    }
}

pub fn locks() -> LockOptions {
    LockOptions {
        stale: Duration::from_secs(600),
        ..LockOptions::default()
    }
}

/// Holds one named lock around `f`, as `withLock(.., {staleMs: 600000})`.
pub async fn locked<T, F: Future<Output = Result<T, CoreError>>>(
    ctx: &Ctx,
    name: &str,
    f: impl FnOnce() -> F,
) -> Result<T, CoreError> {
    with_lock_async(ctx, name, locks(), f)
        .await
        .map_err(internal)?
}

/// One operation's hold on the installed version (`withWork`): an update waits for it, and it is
/// refused while an update is reserved. Nothing may be written before it is held.
pub struct Work(WorkLease);

impl Work {
    pub fn begin(ctx: &Ctx, id: &str, label: &str) -> Result<Self, CoreError> {
        let lease = begin_work(
            &ctx.pacer_home,
            Blocker {
                kind: BlockerKind::Operation,
                id: id.into(),
                label: label.into(),
            },
        )
        .map_err(|e| conflict(e.to_string()))?;
        lease.claim().map_err(|e| conflict(e.to_string()))?;
        Ok(Self(lease))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = self.0.finish();
    }
}
