//! Core-off `runner.add` (with its check) and `runner.check` (S2.7). The strategy edit and the
//! refusals are `pacer-config-ops`; the check is a job on the generic engine
//! (`pacer-runner-check`) that reads through the service's status runtime. While the core
//! runs, the TypeScript service owns the job files and these inputs stay forwarded.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_config_ops::{runner_check_ops, runner_ops};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_runner_check::RunnerCheckJob;
use serde_json::{Value, json};
use std::sync::Arc;

fn core_owns_jobs(op: &str) -> CoreError {
    CoreError::new(
        Code::Unavailable,
        format!("{op} starts its check job in the TypeScript service while the core runs"),
    )
}

/// Starts (or joins the running) check job of one runner and returns the job record.
async fn start_check(ctx: &Ctx, runner: &str) -> Result<Value, CoreError> {
    let engine = pacer_jobs::engine(ctx);
    engine.register(Arc::new(RunnerCheckJob(
        super::usage_jobs::status()?,
        |ctx| {
            Box::pin(async move {
                let lane = super::plugin_skills::lane(&ctx);
                pacer_planner_host::detect::agent_detect(&ctx, json!({}), false, lane).await
            })
        },
    )));
    engine.start(ctx, "runner.check", runner, json!({})).await
}

/// `runner.add`: the edit, then the check job unless `test: false`.
pub(crate) fn runner_add(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        runner_ops::add_refusal(ctx, &params)?;
        let check = runner_ops::add_starts_check(&params);
        if check && !pacer_foundation::core_off::is_off() {
            return Err(core_owns_jobs("runner.add"));
        }
        // A runner on a host is checked by the host runner (S2.10); refuse before the edit,
        // so nothing is added that the request cannot finish.
        if check && params["host"].is_string() {
            return Err(CoreError::new(
                Code::Unavailable,
                "checking a runner on a host arrives with the host runner (S2.10)",
            )
            .hint("Add the runner with test: false."));
        }
        let mut reply = runner_ops::runner_add(ctx, params).await?;
        if check && let Some(id) = reply["id"].as_str().map(str::to_owned) {
            reply["job"] = start_check(ctx, &id).await?;
        }
        Ok(reply)
    })
}

/// `runner.check`: the refusals, then the job.
pub(crate) fn runner_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let id = runner_check_ops::check_target(ctx, &params)?;
        if !pacer_foundation::core_off::is_off() {
            return Err(core_owns_jobs("runner.check"));
        }
        start_check(ctx, &id).await
    })
}
