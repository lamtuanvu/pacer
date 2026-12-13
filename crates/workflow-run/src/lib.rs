//! The workflow run store and engine for agent, human and end steps (S6.W2): runs and step
//! instances in `state/tasks.db`, one transaction per transition, the run operations, the
//! loop body and its start-up reconcile, durable orchestrator turns (S6.W5), and the drain
//! and list-filter hooks.
//!
//! Seams for the later pieces: fan-out joins and `choose_workflow` (W3), the run grant and
//! planner launch (W6), `generate` (W4), run branches, review and
//! publish (W7), and `question.*` (W8) plug into [`engine::start_step_tx`],
//! [`engine::advance_tx`] and [`engine::settle_task_tx`], which defer what they do not run
//! yet instead of failing it.
#![allow(clippy::result_large_err)]
pub mod budget;
pub mod budget_attention;
pub mod controls;
pub mod db;
pub mod deps;
pub mod engine;
pub mod grant;
pub mod hooks;
pub mod model;
pub mod needs_orchestrator;
pub mod ops;
pub mod pacing;
pub mod params;
pub mod participant;
pub mod planner;
mod planner_guard;
pub mod planner_hold;
mod planner_prompt;
mod planner_prompt_data;
pub mod priority;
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
