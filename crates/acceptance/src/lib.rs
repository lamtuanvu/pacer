//! Black-box acceptance harness for the clean Rust build.
//!
//! A [`Sandbox`] owns a temporary `HOME` and `PACER_HOME`, a git repository with
//! a bare origin, and every process it starts (the `pacer` service, `api --stdio`
//! sessions, CLI runs and scripted agent stubs). It never touches the real
//! install: nothing here reads `~/.pacer`, `~/.local/bin` or launchd, and every
//! child runs with a cleared environment.
//!
//! Core-off scenarios set `PACER_CORE=off` and plant a tripwire in
//! `PACER_CORE_ARGV`; dropping the sandbox fails the test if the tripwire ran.
//! No Bun is involved, so the harness outlives the TypeScript core.
mod guard;
mod http;
mod lifecycle;
mod rpc;
mod sandbox;
mod stub;
pub mod stubs;

pub use http::{HttpReply, SseEvent, SseReader};
pub use rpc::Rpc;
pub use sandbox::{CliProcess, Mode, Opts, Output, Sandbox, Service};
#[cfg(feature = "test-seams")]
pub use sandbox::{Seam, Step as SeamStep, Who};
pub use stub::{Recipe, Step};
