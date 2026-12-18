//! `Planner check <target>` of `pacer doctor` in the CLI process (`plannerCheck` of
//! `src/plugins/planner-check.ts`). The CLI runs no plugin host: the canonical bundle checks the
//! record's files while it is on; with it off a provider would be needed, and the row says what
//! TypeScript says when no plugin can answer.
use pacer_agent_connect::record::PlannerRecord;
use pacer_doctor::PlannerChecker;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use std::sync::Arc;

struct CliPlannerCheck;

impl PlannerChecker for CliPlannerCheck {
    fn intact(&self, ctx: &Ctx, target: &str, record: &PlannerRecord) -> Result<bool, CoreError> {
        if !pacer_planners::bundle_enabled(ctx)? {
            return Err(CoreError::new(
                Code::PluginUnavailable,
                "planner check plugin unavailable",
            ));
        }
        let registry = pacer_planners::registry_for_process(ctx)?;
        pacer_planners::external::check_bundle(ctx, &registry, target, record)
    }
}

/// Registers the checker `pacer doctor` asks in this process.
pub fn register() {
    pacer_doctor::set_planner_checker(Some(Arc::new(CliPlannerCheck)));
}
