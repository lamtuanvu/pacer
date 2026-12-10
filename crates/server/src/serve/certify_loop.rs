//! The `certification` loop (S1.14): every 10 minutes, probe the planner's own runner when the
//! schedule allows it (`tick` in `src/dispatch/certification-schedule.ts`). The decision, the
//! daily ceiling and the backoff are `pacer_dispatch_ops::certify::tick`; this file supplies the
//! status read and the job the probe runs as.
use super::status_loops::StatusParts;
use pacer_dispatch_ops::certify::{self, TickHost};
use pacer_foundation::{Ctx, api::CoreError};
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// How long a tick waits for the probe job it started.
const PROBE_WAIT: Duration = Duration::from_secs(10 * 60);

pub(super) struct CertifyLoop(pub(super) StatusParts);

struct Host<'a>(&'a StatusParts);

/// `plannerAccountUsedPct`: the highest non-stale window reading of the planner's account.
fn used_pct(status: &Value, account: &str) -> Option<f64> {
    let named = status["accounts"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == account)?;
    let mut max = (named["stale"] != true)
        .then(|| named["usedPct"].as_f64())
        .flatten();
    for provider in status["providers"].as_array().into_iter().flatten() {
        if provider["account"] != account {
            continue;
        }
        for window in provider["windows"].as_array().into_iter().flatten() {
            if window["stale"] == true {
                continue;
            }
            if let Some(used) = window["usedPct"].as_f64()
                && max.is_none_or(|m| used > m)
            {
                max = Some(used);
            }
        }
    }
    max
}

impl TickHost for Host<'_> {
    fn planner_used_pct(&self, ctx: &Ctx, strategy: &Value, account: &str) -> Option<f64> {
        let parts = self.0;
        let status = parts.handle.block_on(pacer_status::compute::compute_status(
            ctx,
            strategy,
            &Default::default(),
            &parts.runtime,
        ));
        used_pct(&status.ok()?, account)
    }

    fn probe(&self, ctx: &Ctx, runner: &str, repo: &str) -> Result<Option<Value>, CoreError> {
        let parts = self.0;
        crate::native::enforcement_jobs::register(ctx);
        let engine = pacer_jobs::engine(ctx);
        let params = json!({"runner": runner, "repo": repo});
        let target = format!("{runner}:{repo}");
        let job = parts
            .handle
            .block_on(engine.start(ctx, "enforcement.probe", &target, params))?;
        // `start` hands back a running job of the same kind and target without running ours:
        // somebody else owns this probe, and the daily charge is not ours to keep.
        if job["startedAt"]
            .as_f64()
            .is_some_and(|at| at < ctx.now - 1.0)
        {
            return Ok(None);
        }
        let id = job["id"].as_str().unwrap_or_default().to_owned();
        let started = Instant::now();
        loop {
            let current = pacer_jobs::store::read(ctx, &id);
            match current.as_ref().and_then(|j| j["state"].as_str()) {
                Some("running") if started.elapsed() < PROBE_WAIT => {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Some("passed") => return Ok(Some(json!({"state": "certified"}))),
                Some("running") | None => return Ok(None),
                Some(_) => {
                    let reason = current
                        .as_ref()
                        .map_or(Value::Null, |j| j["error"]["message"].clone());
                    return Ok(Some(json!({"state": "uncertified", "reason": reason})));
                }
            }
        }
    }
}

impl Loop for CertifyLoop {
    fn name(&self) -> LoopName {
        LoopName::new("certification")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(Duration::from_secs(10 * 60))
            .first_delay(Duration::from_secs(2))
            .deadline(Duration::from_secs(15 * 60))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.0.ctx.at_now();
        certify::tick(&ctx, &Host(&self.0));
        Ok(TickReport::done())
    }
}
