//! Fixture: predicates the doors call; one is re-exported, one is defined here.
use pacer_config_ops::config_writes;
use pacer_config_ops::{a_ops, b_ops};

pub use config_writes::config_set_stays_forwarded;

/// Two areas folded into one function: both leaves count.
pub fn area_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    match op {
        "a.run" => a_ops::a_stays_forwarded(ctx, params),
        _ => b_ops::b_check(ctx, op),
    }
}
