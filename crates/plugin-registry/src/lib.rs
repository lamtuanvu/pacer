//! Native plugin registry authority (ADR 0035): entries, state and refresh.

mod bundled;
mod classifier;
mod refusal;
mod registry;
mod sibling;
mod states;

pub use bundled::{BundledRow, BundledSpawn};
pub use registry::{PluginRegistry, RegistryEnv, RegistryOptions};
pub use states::wire as plugin_state_wire;