//! Planner plugins at run time (A14): the lane from a plugin host to the planner engine
//! ([`lane::HostLane`]), the doctor's `Planner check` ([`planner_check`]) and the CLI's own
//! in-process host ([`cli`]), which TypeScript's CLI has too (`src/plugins/index.ts`).
#![allow(clippy::result_large_err)]
pub mod cli;
pub mod detect;
pub mod external;
pub mod lane;
pub mod lease;
pub mod registry;

pub use registry::registry_for;

pub use lane::HostLane;

use lease::ProviderLane;
use pacer_agent_connect::{ops::Registry, record::PlannerRecord};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};

/// `Planner check <target>`: the canonical bundle's own read of the record's files while it is
/// on, otherwise an installed planner plugin's report (`plannerCheck`).
pub fn planner_check(
    ctx: &Ctx,
    registry: &Registry,
    bundle: bool,
    lane: Option<&dyn ProviderLane>,
    target: &str,
    record: &PlannerRecord,
) -> Result<bool, CoreError> {
    if bundle {
        return external::check_bundle(ctx, registry, target, record);
    }
    let fs = pacer_agent_connect::ops::fs_for(ctx, registry.targets())?;
    let lane = lane.ok_or_else(|| {
        CoreError::new(Code::PluginUnavailable, "planner check plugin unavailable")
    })?;
    let reply = external::check_record(
        ctx,
        lane,
        registry.targets(),
        &fs,
        target,
        record,
        record.folder.as_deref(),
    )?;
    Ok(reply["intact"] == true)
}
