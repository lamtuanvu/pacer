//! `pacer-jobs`: the generic job engine (S1.J). A job is a file in `state/jobs` that one
//! process owns while it runs; any process may read it or cancel it by writing the file.
//! Kinds plug in through [`JobHandler`]; the [`JobsLoop`] fails jobs a dead process left
//! running and drops finished ones after a day.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
mod engine;
mod handler;
mod jobs_loop;
pub mod store;

pub use engine::{JobEngine, engine};
pub use handler::{JobFuture, JobHandler, JobRun, NotYet, StepApi, not_yet_kinds};
pub use jobs_loop::JobsLoop;

#[cfg(test)]
mod tests;
