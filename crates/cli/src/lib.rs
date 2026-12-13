//! Native CLI entry and compatibility handoff to the core.
pub mod args;
pub mod caller_policy;
pub mod client;
pub mod core_exec;
mod dispatch;
pub mod env;
pub mod error;
pub mod exit;
pub mod help;
mod hooks;
pub mod output;
pub mod roles;
pub mod router;
pub mod self_repair;
pub mod status_line;
pub mod table;
pub mod verbs;
pub use dispatch::main;
