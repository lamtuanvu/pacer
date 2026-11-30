//! Native host effect operation handlers, moved from `pacer-config-ops` in M3 B8-1.
pub mod check;
pub mod host_check_clean_setup_ops;
pub mod jobs;
pub mod repo_setup;

pub use host_check_clean_setup_ops::*;
