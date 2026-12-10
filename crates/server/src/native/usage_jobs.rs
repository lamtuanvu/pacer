//! Core-off `account.usage.check` and `limits.refresh` for accounts that read a usage source
//! (S1.J). `account.usage.check` is a job on the generic engine; `limits.refresh` answers after
//! the reads, as `src/api/ops.ts` does. Both read through the service's status runtime, so the
//! broker's memo and last-good merge stay in one place.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_jobs::{JobFuture, JobHandler, JobRun};
use pacer_status::{compute::StatusRuntime, usage::UsageReads};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

static STATUS: Mutex<Option<Arc<StatusRuntime>>> = Mutex::new(None);

/// The door's status runtime, built once per serving process; usage jobs read through it.
pub(crate) fn set_status(rt: &Arc<StatusRuntime>) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(rt));
}

fn status() -> Result<Arc<StatusRuntime>, CoreError> {
    STATUS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| CoreError::new(Code::Unavailable, "the usage reader is not running"))
}

const STEP: &str = "Check usage";
const NEW_OBSERVATION: &str = "New usage observation received.";
const UNCHANGED: &str = "No new usage observation. The previous reading is unchanged.";

/// `checkAccountUsage`'s job body (`src/core/account-usage-check.ts`).
pub(crate) struct UsageCheckJob(pub Arc<StatusRuntime>);

impl JobHandler for UsageCheckJob {
    fn kind(&self) -> &'static str {
        "account.usage.check"
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec![STEP.into()]
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            let probe = run.params["probe"] == true;
            run.steps.start(
                STEP,
                Some(if probe {
                    "Running a small task to collect new telemetry"
                } else {
                    "Reading provider usage"
                }),
            );
            let failed = |message: String| {
                run.steps.fail(STEP, &message);
                CoreError::new(Code::NotAllowed, message)
            };
            if probe {
                // The probe starts a Claude Code task on the account; that runner is S2.
                return Err(failed(
                    "The Claude usage probe arrives with the agent harness (S2).".into(),
                ));
            }
            let result = self
                .0
                .usage
                .refresh_account_usage(&run.ctx, &run.target, false)
                .await
                .map_err(|e| failed(e.message))?;
            let error = result["error"].as_str().filter(|e| !e.is_empty());
            match (result["outcome"].as_str(), error) {
                (Some("failed"), _) | (_, Some(_)) => Err(failed(error.map_or_else(
                    || "Usage check failed. Check provider sign-in and try again.".into(),
                    str::to_owned,
                ))),
                (Some("unsupported"), _) => Err(failed(
                    "Only limit hits are observable for this account. A current quota balance is unavailable."
                        .into(),
                )),
                (Some("updated"), _) => {
                    run.steps.pass(STEP, Some(NEW_OBSERVATION));
                    Ok(())
                }
                _ => {
                    run.steps.skip(STEP, Some(UNCHANGED));
                    Ok(())
                }
            }
        })
    }
}

pub(crate) fn account_usage_check(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let plan = pacer_account_ops::usage_check_plan(ctx, &params)?;
        let engine = pacer_jobs::engine(ctx);
        engine.register(Arc::new(UsageCheckJob(status()?)));
        engine
            .start(
                ctx,
                "account.usage.check",
                &plan.account,
                json!({"probe": plan.probe}),
            )
            .await
    })
}

pub(crate) fn limits_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let Some(targets) =
            pacer_config_ops::limits_refresh_ops::limits_refresh_targets(ctx, &params)?
        else {
            return Err(CoreError::new(
                Code::Unavailable,
                "limits.refresh cannot read this strategy natively",
            ));
        };
        let rt = status()?;
        let mut rows = Vec::with_capacity(targets.len());
        for (name, capability) in targets {
            if capability == "unavailable" {
                rows.push(
                    json!({"account": name, "capability": capability, "outcome": "unsupported",
                    "capturedAt": null, "source": null, "error": null}),
                );
            } else {
                rows.push(rt.usage.refresh_account_usage(ctx, &name, false).await?);
            }
        }
        Ok(json!({"accounts": rows}))
    })
}
