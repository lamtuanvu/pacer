//! The serve door's view of the plugin registry as a native op needs it, before
//! B0c moves the registry into Rust. [`DoorCalls`] talks to Core's private
//! `/_internal/plugins` channel with the two kinds host-originated extension
//! calls need: `snapshot` (the registry entries) and `extension` (one
//! extension-point call with the options the TS call site passes).
//! [`DoorPlugins`] supplies a fresh `DoorCalls` per request for both the HTTP
//! serve door and the stdio door. B12-6 is the first runtime caller; until then
//! the door is exercised by tests only.
#![allow(dead_code)]

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_plugin_ops::extension::{EntriesFuture, ExtensionCalls};
use pacer_plugin_ops::public::Entry;
use serde_json::{Value, json};
use std::sync::Arc;

use super::plugins::PluginChannel;
use crate::core_link::CoreLink;

/// The per-request carrier: an already-open HTTP link, a Core child to resolve
/// for one request, or a stdio link to the attached Core.
enum LinkSource {
    Ready(PluginChannel),
    Link(Arc<dyn CoreLink>),
}

/// The registry as [`ExtensionCalls`] sees it, carried over Core's private
/// plugin channel.
pub struct DoorCalls {
    link: LinkSource,
}

impl DoorCalls {
    pub fn new(link: PluginChannel) -> Self {
        Self {
            link: LinkSource::Ready(link),
        }
    }

    pub fn from_link(link: Arc<dyn CoreLink>) -> Self {
        Self {
            link: LinkSource::Link(link),
        }
    }

    async fn core_link(&self) -> Option<PluginChannel> {
        match &self.link {
            LinkSource::Ready(link) => Some(link.clone()),
            LinkSource::Link(link) => link.plugin_channel().await,
        }
    }
}

/// A missing link is transient (B1): status memoizes and saves nothing for it.
fn not_ready() -> CoreError {
    CoreError::new(Code::Unavailable, "core plugin channel is not ready")
}

fn internal(e: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, e.to_string())
}

impl ExtensionCalls for DoorCalls {
    fn entries<'a>(&'a mut self, _: &'a Ctx) -> EntriesFuture<'a> {
        Box::pin(async move {
            let link = self.core_link().await.ok_or_else(not_ready)?;
            let mut entries = vec![];
            let _value = pacer_plugin_ops::ipc::request(
                &*link.0,
                &json!({"kind": "snapshot"}),
                &mut entries,
            )
            .await?;
            entries
                .iter()
                .cloned()
                .map(serde_json::from_value)
                .collect::<Result<Vec<Entry>, _>>()
                .map_err(internal)
        })
    }

    fn call<'a>(
        &'a mut self,
        _: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        Box::pin(async move {
            let link = self.core_link().await.ok_or_else(not_ready)?;
            let mut entries = vec![];
            let value = pacer_plugin_ops::ipc::request(
                &*link.0,
                &json!({"kind": "extension", "id": id, "method": method, "params": params}),
                &mut entries,
            )
            .await?;
            Ok(value)
        })
    }
}

/// A `PluginDoor` for `pacer_status::usage`: each request gets a fresh
/// `DoorCalls`, so concurrent reads never share a response queue.
pub struct DoorPlugins {
    link: LinkSource,
}

impl DoorPlugins {
    pub fn from_link(link: Arc<dyn CoreLink>) -> Self {
        Self {
            link: LinkSource::Link(link),
        }
    }
}

impl pacer_status::usage::PluginDoor for DoorPlugins {
    fn calls(&self) -> Box<dyn ExtensionCalls + '_> {
        let link = match &self.link {
            LinkSource::Ready(link) => LinkSource::Ready(link.clone()),
            LinkSource::Link(link) => LinkSource::Link(link.clone()),
        };
        Box::new(DoorCalls { link })
    }

    /// With the core on, its ledger holds Claude Code's readings (ADR 0035). With the core off the
    /// Rust capture still writes the former cache files, which the usage plugin reads.
    fn claude_in_ledger(&self) -> bool {
        !pacer_foundation::core_off::is_off()
    }
}
