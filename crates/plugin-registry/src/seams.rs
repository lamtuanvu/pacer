//! The seams of the pieces that build on this registry. Each is a trait with a safe
//! default so the registry runs, and is testable, before they land.
//!
//! - [`CapabilityBroker`] is S2.12: it answers a plugin's `capability.*` requests during a
//!   call (scopes, secrets, spawn, HTTP). The default denies every request.
//! - [`LifecycleObserver`] is for S2.13 (policy plugins: a granted policy plugin that is
//!   gone vetoes in closed mode) and S2.14 (tool and UI epochs): it hears starts, stops and
//!   crashes. The default hears nothing.
//!
//! Neither is implemented here. A plugin receives no secret and no file access except
//! through a broker (SEC-2, SEC-7), so the denying default is the safe one.

use serde_json::{Value, json};
use std::{future::Future, pin::Pin};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Answers one `capability.*` request a plugin makes while a call is pending. `Err` is the
/// JSON-RPC error object sent back to the plugin.
pub trait CapabilityBroker: Send + Sync {
    fn answer<'a>(
        &'a self,
        plugin: &'a str,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, Value>>;
}

/// Denies everything: no capability is brokered until S2.12.
pub struct DenyAll;

impl CapabilityBroker for DenyAll {
    fn answer<'a>(
        &'a self,
        _plugin: &'a str,
        method: &'a str,
        _params: Value,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        let message = format!("capability is not granted: {method}");
        Box::pin(async move {
            Err(json!({"code": -32000, "message": message, "data": {"code": "capability_denied"}}))
        })
    }
}

/// What happened to a plugin process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifecycle {
    Started { pid: Option<u32> },
    Ready,
    Stopped,
    Crashed { reason: String },
    HandshakeRefused { reason: String },
}

pub trait LifecycleObserver: Send + Sync {
    fn event(&self, plugin: &str, event: &Lifecycle);
}

/// Hears nothing.
pub struct Silent;

impl LifecycleObserver for Silent {
    fn event(&self, _plugin: &str, _event: &Lifecycle) {}
}
