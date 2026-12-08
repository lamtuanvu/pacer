//! Fixture: after the split the predicate layer lives in native/forward/.
use pacer_config_ops::config_writes;

pub(crate) mod forward;
pub use config_writes::config_set_stays_forwarded;
