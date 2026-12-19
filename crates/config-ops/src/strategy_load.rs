//! Loading the active strategy for readers that still check it before answering natively.
//! The TypeScript-parity guards (Node `path.join` spelling, Bun YAML differences) went with
//! the forwards they served; a strategy either loads and validates here, or the caller reports why.
use pacer_config::strategy::{StrategyError, load_strategy};
use serde_json::Value;
use std::path::Path;

/// The active strategy, loaded and validated.
pub fn native_load(home: &Path) -> Option<Result<Value, StrategyError>> {
    Some(load_strategy(home))
}

/// Whether the active strategy does not load: callers whose reply needs it hand the request on.
/// With the core off there is nothing to hand it to; the native operation words the refusal.
pub fn active_strategy_needs_core(home: &Path) -> bool {
    !pacer_foundation::core_off::is_off() && load_strategy(home).is_err()
}
