//! The endpoint store: keys in one Keychain door (behind a trait), file and
//! env stores, endpoint state, the OpenCode config render and the launch
//! environment. Also the planner adapter trait (implementations are S4.4).
//!
//! Keys never appear in errors, logs, events, argv or any file but
//! `secrets/<name>.key` (SEC-2); every file is atomic with mode 0600 in a 0700
//! directory (SEC-7).

pub mod catalog;
mod config_check;
mod discover;
mod error;
mod keychain;
mod keys;
mod launch;
pub mod local;
pub mod net;
pub mod planner;
pub mod plugin;
mod redact;
mod render;
mod secret;
mod source;
mod state;

pub use discover::{DEFAULT_TIMEOUT, DiscoveredModel, Discovery, discover_models, discover_with};
pub use error::{EndpointError, Result};
#[cfg(any(test, feature = "test-seams"))]
pub use keychain::MemoryKeychain;
pub use keychain::{Keychain, SERVICE, SYSTEM_SECURITY, SecurityKeychain};
pub use keys::KeyStore;
pub use launch::{LaunchEnv, OPENCODE_CONFIG_ENV, config_path, launch_env, sync_config};
pub use redact::{configured_secrets, redact_endpoint_error, redact_endpoint_message};
pub use render::{EndpointAccount, project_accounts, render_opencode_config};
pub use secret::Secret;
pub use source::{KeySource, key_env_name, valid_name};
pub use state::{
    EndpointState, StateKind, iso_ms, read_endpoint_state, remove_endpoint_state,
    reset_endpoint_state, state_path, write_endpoint_state,
};
