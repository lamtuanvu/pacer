//! The planner plugin's report on a record's files (`plannerCheck` of
//! `src/plugins/planner-check.ts`). The doctor sits below the crates that run plugins, so the
//! service registers the way to ask; a door with no way to ask reports no such row.
use pacer_agent_connect::record::PlannerRecord;
use pacer_foundation::{Ctx, api::CoreError};
use std::sync::{Arc, Mutex};

/// Whether the plugin reports the record's files intact.
pub trait PlannerChecker: Send + Sync {
    #[allow(clippy::result_large_err)]
    fn intact(&self, ctx: &Ctx, target: &str, record: &PlannerRecord) -> Result<bool, CoreError>;
}

static CHECKER: Mutex<Option<Arc<dyn PlannerChecker>>> = Mutex::new(None);

/// Registers (or with `None` clears) the checker this process runs.
pub fn set_planner_checker(checker: Option<Arc<dyn PlannerChecker>>) {
    *CHECKER.lock().unwrap_or_else(|e| e.into_inner()) = checker;
}

pub(crate) fn planner_checker() -> Option<Arc<dyn PlannerChecker>> {
    CHECKER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
