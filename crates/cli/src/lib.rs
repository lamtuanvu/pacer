//! Native CLI entry and compatibility handoff to the core.
pub mod args;
pub mod client;
pub mod core_exec;
mod dispatch;
pub mod output;
pub mod self_repair;
pub mod status_line;
pub use dispatch::main;
