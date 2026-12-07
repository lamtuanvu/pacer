//! Native terminal screen engine (layer 2 of the B5 replay-gate milestone).
//!
//! A faithful Rust port of xterm.js 6.0.0's terminal internals so the replay
//! gate's `GateState` matches byte-for-byte. Public API in [`crate`] (the
//! `Screen` handle); the engine modules here mirror xterm's input handler and
//! buffer.

// Faithful xterm.js port: keep structure close to the source even where Clippy
// prefers more idiomatic Rust (casts mirroring JS Number, nested mode checks).
#![allow(
    clippy::collapsible_if,
    clippy::collapsible_match,
    clippy::manual_range_contains,
    clippy::manual_range_patterns,
    clippy::unnecessary_cast,
    dead_code
)]

pub mod attrs;
pub mod input;
pub mod model;
pub mod reflow;