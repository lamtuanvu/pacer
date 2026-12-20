//! Native dispatch work-graph operation handlers that `pacer-server` assembles into its registry.
pub mod certify;
pub mod child_progress;
pub mod dependency_writes;
pub mod dispatch_ops;
pub mod enforcement_ops;
pub mod engine_plugin;
pub mod guards;
pub mod insights_ops;
pub mod learning_ops;
pub mod lifecycle_ops;
pub mod planning_ops;
pub mod policy;
mod preview_input;
pub mod preview_ops;
pub mod strict_skip;
pub mod tier_targets_ops;
