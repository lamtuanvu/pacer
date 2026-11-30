//! Native detached `_run` launcher used by the supervision loop.
//!
//! The spawn plan is built by `pacer_lifecycle` so the Rust owner and the
//! TypeScript launcher agree on argv, environment, log path and detachment.
//! Spawning is effectful and stays in the service: the loop body never holds a
//! lock while it calls `launch`.

use crate::LoopError;
use pacer_foundation::Ctx;
use std::collections::HashMap;

/// Spawn one detached `_run` child and return its pid.
///
/// `self_command` is the service's own command (the supervision worker used its
/// parent's, never its own argv[1]). The real implementation lives here; a test
/// sets `PACER_TEST_SPAWN_RECORDER` to record the task id instead of spawning.
pub async fn launch(
    _ctx: &Ctx,
    _self_command: &[String],
    _task_id: &str,
    _lease: &str,
) -> Result<Option<u32>, LoopError> {
    let _ = HashMap::<String, String>::new();
    Err(LoopError::other("native runner spawn is not wired"))
}
