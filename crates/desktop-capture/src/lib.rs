//! The desktop capture broker (S4.14): an in-memory hand-off between a caller that asks for a
//! screenshot of an owned desktop window and the desktop worker that takes it.
//!
//! Nothing is persisted: a restart drops every pending request and worker credential, and a
//! request that no longer exists answers `not_found`. Ported from `src/desktop/capture-broker.ts`
//! and `src/desktop/png.ts`.
pub mod broker;
pub mod metadata;
pub mod params;
pub mod png;

pub use broker::{CAPTURE_MAX_BYTES, Handle, Upload, Window, reset, with_broker};
