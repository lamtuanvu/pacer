//! The doctor's `Planner check` in the service; the lane to the serving host is `pacer-planner-host`.
use pacer_foundation::{Ctx, api::CoreError};
pub use pacer_planner_host::HostLane;

/// `Planner check <target>` of the doctor: the canonical bundle's own read of the record's files
/// when it is on, otherwise an installed planner plugin's report (`plannerCheck`).
pub struct DoctorPlannerCheck;

impl pacer_doctor::PlannerChecker for DoctorPlannerCheck {
    fn intact(
        &self,
        ctx: &Ctx,
        target: &str,
        record: &pacer_agent_connect::record::PlannerRecord,
    ) -> Result<bool, CoreError> {
        let registry = super::plugin_skills::registry(ctx)?;
        let bundle = super::plugin_skills::bundle_enabled(ctx)?;
        let lane = super::plugin_skills::lane(ctx);
        pacer_planner_host::planner_check(ctx, &registry, bundle, lane.as_deref(), target, record)
    }
}
