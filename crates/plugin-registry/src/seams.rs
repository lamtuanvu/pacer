//! The seams of the pieces that build on this registry. Each is a trait with a safe
//! default so the registry runs, and is testable, before they land.
//!
//! - [`LifecycleObserver`] is for S2.13 (policy plugins: a granted policy plugin that is
//!   gone vetoes in closed mode) and S2.14 (tool and UI epochs): it hears starts, stops and
//!   crashes. The default hears nothing.
//!
//! The capability brokers (S2.12) are not a seam: they live in [`crate::session`], and the
//! caller of a call decides what the call may reach through its [`crate::CallSeal`].

pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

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
