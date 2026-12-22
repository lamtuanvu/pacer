//! The workflow run store and engine for agent, human and end steps (S6.W2): runs and step
//! instances in `state/tasks.db`, one transaction per transition, the run operations, the
//! loop body and its start-up reconcile, durable orchestrator turns (S6.W5), and the drain
//! and list-filter hooks.
//!
//! Fan-out joins and `choose_workflow` child runs (S6.W3) are in [`fanout`] and [`choose`].
//! Generated graphs, approvals and re-planning (S6.W4) use [`generate`] and [`replan`].
//! Seams for the later pieces:
//! orchestrator turns (W5), run branches, review and publish (W7), and `question.*` (W8) plug
//! into [`engine::start_step_tx`],
//! [`engine::advance_tx`] and [`engine::settle_task_tx`], which defer what they do not run
//! yet instead of failing it.
#![allow(clippy::result_large_err)]
#[macro_use]
mod row_views;
pub mod artifacts;
pub mod branch;
pub mod budget;
pub mod budget_attention;
pub mod choose;
pub mod controls;
pub mod evidence;
pub fn git_helper(args: &[String]) -> i32 {
    pacer_workflow_branch::git_helper::<branch_ports::Owner>(args)
}
#[cfg(feature = "test-seams")]
pub use pacer_workflow_branch::set_git_helper_executable;
pub mod db;
mod decide;
pub mod deps;
pub mod engine;
pub mod fanout;
pub mod generate;
pub mod grant;
pub mod hooks;
pub mod model;
pub mod needs_orchestrator;
pub mod ops;
pub mod pacing;
pub mod params;
pub mod participant;
pub mod planner;
pub mod planner_hold;
pub mod priority;
pub mod replan;
pub mod review;
pub mod root;
pub mod service;
pub mod summary;
pub mod tick;
pub mod turns;
pub mod wakeups;

pub use deps::{
    StepDelegation, StepTasks, install_plugin_host, install_step_tasks, mark_service_process,
};
pub use ops::{RUN_OPS, run_ops_stay_forwarded};

#[cfg(test)]
#[path = "tests/w3.rs"]
mod w3_tests;

#[cfg(test)]
#[path = "tests/w4.rs"]
mod w4_tests;

#[cfg(test)]
#[path = "tests/n6b.rs"]
mod n6b_tests;

mod branch_ports;
mod credentials;
mod orchestration_ports;

#[cfg(test)]
#[path = "tests/publish_hold.rs"]
mod publish_hold_tests;

/// The server's ordinary task.answer bridge for a linked structured question.
pub fn answer_linked_question(
    ctx: &pacer_foundation::Ctx,
    p: &serde_json::Value,
) -> Result<bool, pacer_foundation::api::CoreError> {
    pacer_workflow_orchestration::questions::answer_linked::<orchestration_ports::Owner>(
        ctx,
        deps::step_tasks()?.as_ref(),
        p,
    )
}

/// Native workflow read-model providers, composed above the run store.
pub mod attention {
    pub fn derive(
        ctx: &pacer_foundation::Ctx,
    ) -> Result<Vec<serde_json::Value>, pacer_foundation::api::CoreError> {
        pacer_workflow_orchestration::attention::derive::<crate::orchestration_ports::Owner>(ctx)
    }
}
