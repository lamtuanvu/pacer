//! Native session and terminal operations.
pub mod agent_checks;
pub mod agent_sessions;
pub mod agents_ops;
pub mod conversation;
mod conversation_launch;
mod conversation_prepare;
mod conversation_reporting;
pub mod files;
pub mod info;
pub mod lifecycle;
pub mod liveness;
pub mod open_session;
pub mod opener;
pub mod planner;
mod session_policy;
pub mod takeover;
pub mod terminal_ops;
pub mod terminals;

mod conversation_liveness;
