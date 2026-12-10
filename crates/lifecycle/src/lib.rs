//! Task admission contracts, safe store-only lifecycle ops, and P6e decisions.
//! P6f adds prepared-delegate orchestration (`delegate_admission`) aligned with
//! `prepareDelegate` / `prepareCreationAdmission` without registering `task.delegate`.
//! Runner/_run-dependent task ops stay forwarded after P6c; P6b records the `_run`
//! spawn plan (`run_spawn`) while TypeScript remains the effectful owner; P6e-run
//! adds lease resolution, drain guards and a gated ProcessOwner spawn spec; P6c
//! adds store-only `record_review_verdict` for accept/reject fields; P6d adds
//! `record_task_stop` and `task_wait_settled` without registering `task.stop` /
//! `task.wait`.
pub mod admit;
mod brief;
mod capacity;
mod dependencies;
mod dismiss;
mod json;
mod lineage;
mod record_review;
mod record_stop;
mod request_review;
mod schema;
mod semantics;

pub use brief::{AdmissionError, ExecutorResolution, ValidationContext};
pub use capacity::{
    SlotLimits, holds_slot, queue_capacity, queue_capacity_for, slot_limit, slot_use,
};

pub use json::{AdmissionString, AdmissionValue};

/// Existing UTF-8 callers retain the serde_json API. JSON callers should use
/// `parse_delegate_brief_json` to preserve unpaired UTF-16 code units.
pub fn parse_delegate_brief(
    raw: &serde_json::Value,
    default_repo: &str,
) -> Result<serde_json::Value, AdmissionError> {
    let parsed = brief::parse_delegate_value(&raw.clone().into(), default_repo)?;
    serde_json::from_str(&parsed.to_json()).map_err(|e| AdmissionError(e.to_string()))
}

pub fn parse_delegate_brief_json(
    raw: &str,
    default_repo: &str,
) -> Result<AdmissionValue, AdmissionError> {
    brief::parse_delegate_value(&json::Value::parse(raw)?, default_repo).map(AdmissionValue)
}

pub fn validate_input(
    input: &serde_json::Value,
    repo_validated: bool,
    context: &ValidationContext<'_>,
) -> Vec<String> {
    brief::validate_value(&input.clone().into(), repo_validated, context)
        .into_iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn validate_input_json(
    input: &str,
    repo_validated: bool,
    context: &ValidationContext<'_>,
) -> Result<Vec<AdmissionString>, AdmissionError> {
    Ok(brief::validate_value(
        &json::Value::parse(input)?,
        repo_validated,
        context,
    ))
}

pub use dependencies::pending_dependencies;
pub use lineage::work_node;
mod delegate_admission;
mod drain;
mod prepared;
mod run_spawn;
mod state;
mod wait_settled;
pub use delegate_admission::{
    DelegateAdmissionSnapshot, PolicyAmendment, admission_context_same, map_policy_amendment,
    prepare_delegate_admission,
};
pub use drain::{DrainOptions, DrainRoute, RouteAdmission, queue_preflight};
pub use prepared::{AdmissionLifetime, PreparedAdmission};
pub use state::{AdmissionState, work_node_exists};
mod strategy;
pub use strategy::{project_selection, resolve_runner, validate_current, validate_strategy_input};

mod mutation;
pub mod policy;
pub use mutation::MutationError;
mod projects;
pub use dismiss::{DismissError, dismiss_task, dismiss_tasks};
pub use projects::{read_project_strategies, validate_project_strategies};
pub use record_review::{RecordReviewError, TASK_KINDS, record_review_verdict};
pub use record_stop::{RecordStopError, record_task_stop};
pub use request_review::{RequestReviewError, request_review};
pub use run_spawn::{
    RUN_SPAWN_OWNER, RunSpawnLaunchInput, RunSpawnOwner, RunSpawnPlan, RunSpawnStdio,
    SupervisorRunSpawnSpec, build_run_spawn_plan, build_run_spawn_plan_for_launch,
    drain_launch_run_spawn_plan, guard_run_spawn_plan, resolve_launch_admission_lease,
    runner_log_path, self_command, supervisor_run_spawn_spec, validate_run_spawn_plan,
};
pub use pacer_task_files::{
    CommandGit, DiffFile, DiffOptions, GitRun, GitRunResult, TaskDiff, TaskDiffError,
    files_search, progress_base, task_diff, task_diff_to_json,
};
pub use wait_settled::task_wait_settled;

// The P6e decision modules live in `pacer-decisions`; they are re-exported so
// callers keep their paths.
pub mod work_reads;
use pacer_decisions::js;
pub use pacer_decisions::{
    Error, JsText, attention, clients, hosts, jobs, notify, runner_check,
};
