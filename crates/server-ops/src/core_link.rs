//! What native operation code needs from a door's Core link: the private plugin
//! channel, the current Core HTTP target, and pairing over that channel.
use pacer_plugin_ops::ipc::CoreIpc;
use std::{future::Future, pin::Pin, sync::Arc};

/// Core's private plugin channel for one operation, and the Core generation
/// it reaches (a new generation resets epoch tracking).
pub type PluginChannel = (Arc<dyn CoreIpc>, String);

type ChannelFuture<'a> = Pin<Box<dyn Future<Output = Option<PluginChannel>> + Send + 'a>>;
type TargetFuture<'a> = Pin<Box<dyn Future<Output = Option<(u16, String)>> + Send + 'a>>;

/// A door's link to the TypeScript core. HTTP serve implements this on
/// [`crate`] callers through the Core child; stdio implements it on the
/// plugin line. Native code depends only on this trait.
pub trait CoreLink: Send + Sync {
    /// The private plugin channel, if Core is reachable.
    fn plugin_channel(&self) -> ChannelFuture<'_>;
    /// The current Core HTTP target, if a generation is announced.
    fn core_target(&self) -> TargetFuture<'_>;
}
