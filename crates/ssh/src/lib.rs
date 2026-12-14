//! The SSH host runner and remote caller (S2.10).
//!
//! One compiled-in adapter for every `ssh` call pacer makes. Everything that reaches a remote
//! shell is a fixed script from `scripts/`, run as `bash -lc <program> pacer <args>` with each
//! user value quoted by [`target::shq`]; the user values are only ever paths, hashes, a git
//! URL, a branch and an identity, each checked against the shape its script expects before an
//! argv exists. No secret travels in argv: bytes for the remote (a binary) go on stdin.
//!
//! Ports `plugins/pacer-ssh`, `plugins/pacer-remote-caller`, `src/remote/{ssh,eligibility}.ts`
//! and the bundle checks of `src/plugins/claimed-bundle.ts`. The remote-attempt scripts
//! (prepare, start, stop, report, session files, read-from, preflight) are not carried: remote
//! attempts are dropped (decision A3).

pub mod bundle;
pub mod control;
pub mod error;
pub mod host;
pub mod ops;
pub mod proc;
pub mod reach;
pub mod scripts;
pub mod stream;
pub mod target;

pub use error::SshError;
pub use host::{CheckReport, HostCheckItem, RunResult, SshHost};
pub use ops::Op;
pub use target::HostTarget;

pub mod management;
