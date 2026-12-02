//! Native CLI entry and compatibility handoff to the core.
pub mod args;
pub mod client;
pub mod commands;
pub mod core_exec;
pub mod dashboard;
mod dispatch;
pub mod output;
pub mod router;
pub mod self_repair;
pub mod status_line;
pub use dispatch::main;
