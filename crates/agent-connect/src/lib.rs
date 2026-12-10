//! The agent-connect engine (S4.3): managed edits to other agents' configuration, one typed
//! transaction with a journal, per-file backups and a private snapshot store for undo.
//!
//! Compatibility: `install-manifest.json`, `install-transaction.json`, `install-locks/` and
//! `undo/<key>/` are the files the TypeScript installer wrote, and the editors produce the same
//! bytes, so either implementation can undo the other's edits. Every file path that is edited
//! must lie under a trusted root and no component may be a symbolic link.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

pub mod blocks;
pub mod engine;
pub mod fsio;
pub mod fsx;
pub mod hookjson;
pub mod journal;
pub mod jsonc;
pub mod lock;
pub mod managed;
pub mod ops;
pub mod plan;
pub mod record;
pub mod render;
pub mod snapshots;
pub mod undo;

#[cfg(any(test, feature = "test-seams"))]
pub mod reference;

#[cfg(test)]
mod tests;

use pacer_foundation::api::{Code, CoreError};

/// An installer failure with the code the operation reports.
pub fn err(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message)
}

/// The usual "something on disk is not as expected" refusal.
pub fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, message)
}
