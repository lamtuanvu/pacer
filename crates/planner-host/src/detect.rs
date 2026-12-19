//! `planner.detect` through an installed planner plugin: one call per agent, bundle first
//! (`detectAgents` asks the first plugin serving all four agents).
use crate::{external, lease::ProviderLane};
use pacer_agent_connect::plan::{CmdResult, CommandRunner};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_planners::detect::Binary;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

/// The version probe the host admits a provider's `planner.detect` to run.
struct ProbeRunner<'a>(&'a Ctx);

impl CommandRunner for ProbeRunner<'_> {
    fn run(&self, argv: &[String], _: &BTreeMap<String, String>) -> Result<CmdResult, String> {
        let (path, args) = argv.split_first().ok_or("no command")?;
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        pacer_planners::detect::probe(path, &args, self.0)
            .map(|stdout| CmdResult {
                code: 0,
                stdout,
                stderr: String::new(),
            })
            .ok_or_else(|| "the probe failed".to_owned())
    }
}

/// The rows a provider answers, one `planner.detect` call per agent.
pub fn provider_rows(
    ctx: &Ctx,
    lane: Option<&dyn ProviderLane>,
    binaries: &[Binary],
) -> Result<Vec<Value>, CoreError> {
    let lane = lane.ok_or_else(|| {
        CoreError::new(
            Code::PluginUnavailable,
            "planner detection plugin unavailable",
        )
    })?;
    let provider = external::detection_provider(lane)?;
    let runner = ProbeRunner(ctx);
    std::thread::scope(|scope| {
        let handles: Vec<_> = pacer_planners::detect::AGENTS
            .iter()
            .zip(binaries)
            .map(|((agent, _), binary)| {
                let (provider, runner) = (&provider, &runner);
                scope.spawn(move || {
                    let found = binary.as_ref().map(|(n, p)| (*n, p.as_str()));
                    external::detect_row(ctx, lane, provider, agent, found, runner)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(CoreError::new(Code::Internal, "detection panicked")))
            })
            .collect()
    })
}

/// The native `agent.detect`: the bundle's rows when it is on, otherwise an installed planner
/// plugin's (`lane`), and `plugin_unavailable` when there is none.
pub fn agent_detect(
    ctx: &Ctx,
    params: Value,
    bundle: bool,
    lane: Option<Arc<dyn ProviderLane>>,
) -> OpFuture<'_> {
    if bundle {
        return pacer_planners::detect::agent_detect(ctx, params);
    }
    pacer_planners::detect::agent_detect_with(
        ctx,
        params,
        Arc::new(move |ctx, found| provider_rows(ctx, lane.as_deref(), found)),
    )
}
