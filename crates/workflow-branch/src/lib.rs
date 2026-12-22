//! Run branch Git, merge serialization and review policy.
#![allow(clippy::result_large_err)]
pub mod branch;
pub mod branch_git;
pub mod merge_signoff;
pub mod model;
pub mod ports;
pub mod review;
pub mod seed;
pub use branch_git::helper as git_helper;
#[cfg(feature = "test-seams")]
pub use branch_git::set_helper_executable as set_git_helper_executable;

pub mod publish;
pub mod publish_hold;
mod publish_process;

mod publish_adopt;

pub mod cleanup;
