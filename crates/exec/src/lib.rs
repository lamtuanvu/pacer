//! The process layer (design §3.5, §3.6): the gated attempt wrapper, protocol
//! journal, control socket, environment, kill and orphan primitives, the limit
//! and broken text rules, and the `AgentDriver` trait.
//!
//! No async runtime: the wrapper is its own process and the service calls the
//! blocking client through `spawn_blocking`.

pub mod broken;
pub mod build_cache;
pub mod client;
pub mod driver;
pub mod env;
pub mod error;
#[cfg(feature = "test-seams")]
pub mod fake;
pub mod frames;
pub mod journal;
pub mod launch;
pub mod limits;
pub mod login_env;
pub mod orphan;
pub mod procs;
pub mod runtime;
pub mod secrets;
pub mod socket;
pub mod spawn;
pub mod start;
pub mod verify;
pub mod wrapper;

pub use error::{ExecError, Result};
