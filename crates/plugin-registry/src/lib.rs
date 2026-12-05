//! Native plugin registry authority (ADR 0035): entries, state and refresh.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

mod answers;
mod bundled;
mod classifier;
mod refusal;
mod registry;
mod seal;
mod sibling;
mod spawn;
mod states;

pub use answers::{CallAnswers, ResultStaging, reply_provider, secrets_resolve};
pub use bundled::{BundledRow, BundledSpawn};
pub use registry::{PluginRegistry, RegistryEnv, RegistryOptions};
pub use seal::{CallIssue, OwnerCall};
pub use states::wire as plugin_state_wire;
