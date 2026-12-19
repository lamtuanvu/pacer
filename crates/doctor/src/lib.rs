//! Doctor (S4.9): a registry of read-only checks any crate contributes to, a bounded runner,
//! the report store, `doctor.run` and `pacer doctor [--json]`.
//!
//! A run changes nothing but `diagnostics/doctor-latest.json`: every finding carries at most
//! one remedy, an operation the person starts (consent-gated ones keep their own consent
//! step). The checks reach the service manager, the agent CLIs and the network only through
//! the seams in [`env`], and the service manager through the install gate.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

pub mod checks;
pub mod cli;
pub mod env;
pub mod manifest;
pub mod model;
pub mod ops;
pub mod planner_check;
pub mod registry;
pub mod store;

pub use env::{DoctorEnv, Probes, ServiceFacts, ServiceProbe};
pub use model::{Check, Evidence, Kind, Level, Remedy};
pub use planner_check::{PlannerChecker, set_planner_checker};
pub use registry::{DoctorCheck, Registry};

#[cfg(test)]
mod tests;
