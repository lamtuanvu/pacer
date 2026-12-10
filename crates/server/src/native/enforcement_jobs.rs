//! Core-off `dispatch.enforcement.probe` and the `enforcement.probe` job (S1.14): the canary
//! that certifies native child blocking for a runner in a repository. The probe spends real
//! account quota, so it runs only when asked for (this op) or by the certification loop.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_dispatch_ops::{certify, enforcement_ops};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_jobs::{JobFuture, JobHandler, JobRun};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

const STEP: &str = "Probe native child control";

/// `enforcement.probe`'s job body: certify, or fail with the reason nothing was certified.
pub(crate) struct EnforcementProbeJob;

impl JobHandler for EnforcementProbeJob {
    fn kind(&self) -> &'static str {
        "enforcement.probe"
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec![STEP.into()]
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            run.steps.start(STEP, None);
            let runner = run.params["runner"].as_str().unwrap_or_default().to_owned();
            let repo = run.params["repo"].as_str().unwrap_or_default().to_owned();
            let ctx = run.ctx.at_now();
            let outcome = tokio::task::spawn_blocking(move || {
                let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
                    .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
                certify::probe_native_control(&ctx, &strategy, &runner, &PathBuf::from(repo))
            })
            .await
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))
            .and_then(|r| r);
            match outcome {
                Ok(status) if status["state"] == "certified" => {
                    run.steps.pass(STEP, Some("Native child blocking verified"));
                    Ok(())
                }
                Ok(status) => {
                    let reason = status["reason"]
                        .as_str()
                        .unwrap_or("Native child blocking was not observed")
                        .to_owned();
                    run.steps.fail(STEP, &reason);
                    Err(CoreError::new(Code::NotAllowed, reason))
                }
                Err(error) => {
                    run.steps.fail(STEP, &error.message);
                    Err(error)
                }
            }
        })
    }
}

/// Plugs the probe kind into this process's engine.
pub(crate) fn register(ctx: &Ctx) {
    pacer_jobs::engine(ctx).register(Arc::new(EnforcementProbeJob));
}

/// `dispatch.enforcement.probe`: validate, then start (or join) the job.
pub(crate) fn dispatch_enforcement_probe(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let (runner, repo) = enforcement_ops::probe_plan(ctx, &params)?;
        register(ctx);
        let job = pacer_jobs::engine(ctx)
            .start(
                ctx,
                "enforcement.probe",
                &format!("{runner}:{repo}"),
                json!({"runner": runner, "repo": repo}),
            )
            .await?;
        Ok(json!({"job": job}))
    })
}
