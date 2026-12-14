//! First-party job kinds use in-process capability snapshots, never plugin grants.
use crate::{effects, invalid};
use pacer_foundation::{Ctx, api::OpFuture};
use pacer_jobs::{JobFuture, JobHandler, JobRun};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) type Progress = tokio::sync::mpsc::UnboundedSender<(String, String, Option<String>)>;
pub(crate) fn step(progress: Option<&Progress>, action: &str, name: &str, detail: Option<&str>) {
    if let Some(progress) = progress {
        let _ = progress.send((action.into(), name.into(), detail.map(str::to_owned)));
    }
}
struct HostJob(&'static str);
impl JobHandler for HostJob {
    fn kind(&self) -> &'static str {
        self.0
    }
    fn steps(&self, _: &str, params: &Value) -> Vec<String> {
        params["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async move {
            let kind = self.0;
            let ctx = run.ctx.clone();
            let params = run.params.clone();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let work = tokio::task::spawn_blocking(move || {
                let alias = params["alias"].as_str().unwrap_or("");
                match kind {
                    "host.check" => {
                        effects::check_progress(&ctx, alias, params["repo"].as_str(), Some(&tx))?;
                    }
                    "host.repo.setup" => {
                        effects::setup_progress(&ctx, &params["plan"], Some(&tx))?;
                    }
                    "host.clean" => {
                        step(Some(&tx), "start", "Clean", None);
                        let result = effects::clean(&ctx, alias, false)?;
                        if let Some(kept) = result["kept"].as_array().filter(|a| !a.is_empty()) {
                            let detail = kept
                                .iter()
                                .map(|k| {
                                    format!(
                                        "{}: {}",
                                        k["id"].as_str().unwrap_or(""),
                                        k["reason"].as_str().unwrap_or("")
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("; ");
                            step(Some(&tx), "fail", "Clean", Some(&detail));
                        } else {
                            step(Some(&tx), "pass", "Clean", None);
                        }
                    }
                    _ => return Err(invalid("unknown host job")),
                }
                Ok(())
            });
            while let Some((action, name, detail)) = rx.recv().await {
                match action.as_str() {
                    "start" => run.steps.start(&name, detail.as_deref()),
                    "pass" => run.steps.pass(&name, detail.as_deref()),
                    "fail" => run.steps.fail(&name, detail.as_deref().unwrap_or("")),
                    "skip" => run.steps.skip(&name, detail.as_deref()),
                    _ => {}
                }
            }
            work.await
                .map_err(|_| invalid("host job stopped unexpectedly"))?
        })
    }
}
pub fn call<'a>(ctx: &'a Ctx, kind: &'static str, params: Value) -> OpFuture<'a> {
    Box::pin(async move {
        pacer_config_ops::host_check_clean_setup_ops::admit(ctx, kind, &params)?;
        let ctx_copy = ctx.clone();
        let input = params.clone();
        // Preflight errors (especially consent and missing identity) precede any job or SSH.
        let mut prepared = tokio::task::spawn_blocking(move || {
            let alias = input["alias"].as_str().unwrap_or("");
            let mut prepared = input.clone();
            match kind {
                "host.check" => {
                    let c = effects::prepare_check(&ctx_copy, alias, input["repo"].as_str())?;
                    prepared["names"] = json!(pacer_lifecycle::hosts::names(&c));
                }
                "host.repo.setup" => {
                    prepared["plan"] = effects::setup_plan(&ctx_copy, &input)?;
                    prepared["names"] = json!(["Clone", "Set identity", "Check"]);
                }
                "host.clean" => {
                    prepared["names"] = json!(["Clean"]);
                }
                _ => return Err(invalid("unknown host operation")),
            }
            Ok(prepared)
        })
        .await
        .map_err(|_| invalid("host preflight stopped unexpectedly"))??;
        let alias = params["alias"].as_str().unwrap_or("");
        if kind == "host.clean" && params["dry_run"] == true {
            let ctx = ctx.clone();
            let alias = alias.to_owned();
            return tokio::task::spawn_blocking(move || effects::clean(&ctx, &alias, true))
                .await
                .map_err(|_| invalid("host cleanup preview stopped unexpectedly"))?;
        }
        let target = if kind == "host.repo.setup" {
            format!("{alias}:{}", prepared["plan"]["key"].as_str().unwrap_or(""))
        } else {
            alias.to_owned()
        };
        // Only the handler owns the captured capability; no token or RPC grants escape.
        let engine = pacer_jobs::engine(ctx);
        engine.register(Arc::new(HostJob(kind)));
        prepared["alias"] = alias.into();
        Ok(json!({"job":engine.start(ctx,kind,&target,prepared).await?}))
    })
}
