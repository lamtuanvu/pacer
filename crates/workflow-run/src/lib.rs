//! The workflow run store and engine for agent, human and end steps (S6.W2): runs and step
//! instances in `state/tasks.db`, one transaction per transition, the run operations, the
//! loop body and its start-up reconcile, and the drain and list-filter hooks.
//!
//! Fan-out joins and `choose_workflow` child runs (S6.W3) are in [`fanout`] and [`choose`].
//! Generated graphs, approvals and re-planning (S6.W4) use [`generate`] and [`replan`].
//! Seams for the later pieces:
//! orchestrator turns (W5), run branches, review and publish (W7), and `question.*` (W8) plug
//! into [`engine::start_step_tx`],
//! [`engine::advance_tx`] and [`engine::settle_task_tx`], which defer what they do not run
//! yet instead of failing it.
#![allow(clippy::result_large_err)]
pub mod choose;
pub mod db;
mod decide;
pub mod deps;
pub mod engine;
pub mod fanout;
pub mod generate;
pub mod grant;
pub mod hooks;
pub mod model;
pub mod ops;
pub mod params;
pub mod participant;
pub mod planner;
mod planner_prompt;
mod planner_prompt_data;
pub mod replan;
pub mod root;
pub mod service;
pub mod tick;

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
