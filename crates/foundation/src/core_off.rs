//! Core-off bookkeeping (`PACER_CORE=off`): one process-wide flag and one fixed stderr line.
//!
//! Every attempt to reach the TypeScript core that cannot happen because it is off writes
//! [`SKIP_PREFIX`] followed by what was attempted. The acceptance harness greps for that
//! line, so a handler that swallows a skipped bridge call can no longer pass a scenario
//! unnoticed.
use std::sync::atomic::{AtomicBool, Ordering};

/// The fixed, greppable prefix of the line.
pub const SKIP_PREFIX: &str = "pacer: core-off: core not reached: ";

static OFF: AtomicBool = AtomicBool::new(false);

/// Called once by a door that runs without the core.
pub fn set_off(off: bool) {
    OFF.store(off, Ordering::Relaxed);
}

pub fn is_off() -> bool {
    OFF.load(Ordering::Relaxed)
}

/// Records one skipped Core attempt (an op, an effect kind or a route). Silent when the core is on.
pub fn note_skipped(what: &str) {
    if is_off() {
        eprintln!("{SKIP_PREFIX}{what}");
    }
}

/// What a bridge says when it finds no core to talk to.
pub const NO_TARGET_MESSAGE: &str = "pacer core is restarting";

/// A bridge found no core target: records the attempt (once, at the source, as `bridge <site>`)
/// and returns the message the bridge fails with. Put it where the `None` target is turned into
/// an error so a new bridge cannot forget the skip line.
pub fn no_target(site: &str) -> &'static str {
    note_skipped(&format!("bridge {site}"));
    NO_TARGET_MESSAGE
}
