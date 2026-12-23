//! `pacer-runtime`: the service's one supervised scheduler (design §3.2).
//!
//! Only `pacer serve` builds a [`Runtime`]; `api --stdio` and CLI processes never run loops.
//! The serving process takes `run/runtime.lock` ([`RuntimeLease`]) before any loop runs, so a
//! second `serve` on the same `PACER_HOME` waits in standby instead of running loops twice.
//!
//! Loops implement [`Loop`]. Each tick is blocking and runs on Tokio's blocking pool, one at a
//! time per loop, with a deadline. Errors and panics are caught and the loop retries with
//! backoff; health per loop is kept in memory and mirrored to a file on change. Sub-slices
//! register their loops with the runtime the server builds; this crate knows none of them.
mod contract;
mod health;
mod keepalive;
mod lease;
mod may_block;
mod scheduler;
#[cfg(feature = "test-seams")]
pub mod seams;

pub use contract::{Loop, LoopError, LoopName, Schedule, StopPhase, TickCx, TickReport, WakeKey};
pub use health::{Health, LoopHealth, LoopState, RuntimeState, health_path, read_health};
pub use keepalive::{KeepAlive, KeepAlives};
pub use lease::{RuntimeLease, lease_path};
pub use may_block::may_block;
pub use scheduler::{Backoff, RegisterError, Runtime, RuntimeOpts, ShutdownReport, StartError};
