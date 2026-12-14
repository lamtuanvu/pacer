//! The installation: the real-install guard and gate, the service install and its manager, owner,
//! hand-back and uninstall, and the agent-op admission (`agent_ops`). Agent detection and the
//! agent files live in `pacer-planners` and `pacer-agent-connect`.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

pub mod agent_ops;
pub mod atomic;
pub mod cli;
pub mod devbin;
mod gate;
pub use gate::{engine_guard, installed_identity};
pub mod guard;
pub mod handback;
pub mod install_ops;
pub mod owner;
pub mod render;
pub mod retired;
pub mod roots;
pub mod service;
pub mod service_manager;
pub mod uninstall;
pub mod upgrade;
pub mod work;

use std::path::Path;

#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;

/// `AGENT_BINS`, in declaration order.
const AGENT_BINS: [&[&str]; 4] = [
    &["claude"],
    &["codex"],
    &["cursor-agent", "cursor"],
    &["opencode"],
];

/// `Bun.which`: the first executable regular file named `name` in a `PATH` directory.
fn which(name: &str, path: &str) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .find_map(|dir| {
            let candidate = Path::new(dir).join(name);
            let meta = std::fs::metadata(&candidate).ok()?;
            (meta.is_file() && meta.permissions().mode() & 0o111 != 0)
                .then(|| candidate.to_string_lossy().into_owned())
        })
}

pub mod setup_health_store;
