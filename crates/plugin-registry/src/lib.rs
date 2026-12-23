//! Registry and lifecycle of plugins from outside this repository (S2.11).
//!
//! `$PACER_HOME/plugins/<id>/` holds a `pacer-plugin.json` and an executable entry. This
//! crate finds those folders, validates them strictly ([`discover`], [`guard`]), reads
//! the person's grants from the strategy `plugins:` section, starts the entry lazily
//! behind the S1.4 start gate, runs the `plugin.hello` handshake, sends calls with
//! deadlines and `$/cancel`, applies the crash window and backoff, and answers the plugin
//! operations that need no TypeScript core ([`NativeRuntime`]).
//!
//! Plugins are untrusted programs run as the user. Containment is the sealed environment
//! (`PATH`, `HOME`, `PACER_HOME`, `PACER_PLUGIN_ID`, `PACER_PLUGIN_PROTOCOL` and nothing
//! else), the grants, and the brokers of S2.12 ([`session`]): a plugin reaches files, programs
//! and the network only through a call's [`CallSeal`], and every other `capability.*`
//! request is denied and recorded.
//!
//! Not here: policy plugins (S2.13), tools, commands and UI surfaces (S2.14). Their seams are in [`seams`].

#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

mod builtin;
pub mod caller;
mod classifier;
mod consumers;
pub mod discover;
pub mod endpoint;
mod engine;
mod error;
pub mod guard;
mod host;
mod observe;
pub mod policy;
mod runtime;
pub mod seal;
pub mod seams;
mod session;
mod signing;
pub mod staging;
pub mod sweep;
pub mod tools;
pub mod tree;
pub mod usage_state;

pub use caller::{BEARER_ENV, PluginCaller};
pub use error::CallError;
pub use host::{DEFAULT_CALL, HELLO_DEADLINE, Host, HostConfig, serving_host, serving_runtime};
pub use runtime::NativeRuntime;
#[cfg(feature = "test-seams")]
pub use seal::FileSealer;
pub use seal::{
    CallDelegate, CallSeal, Caller, CanvasScope, DELEGATED, FeatureCall, NoSeal, Refusal, Sealer,
    denied_env,
};
pub use seams::{
    Lifecycle, LifecycleObserver, Observations, Silent, SkillFollow, set_skill_follow,
};
pub use session::BROKERED;
pub use tools::{CanvasCall, CanvasGrant, CanvasGrants, Tools};
