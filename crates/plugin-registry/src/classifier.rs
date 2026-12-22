//! Classifier adapters a plugin provides: the plugin side of
//! `pacer_routing::classifier::plugin` (`buildAdapters`). An enabled, granted plugin that
//! contributes `classifier` with the adapter answers `classifier.ask` within the call's
//! deadline, sealed to the adapter's HTTP origin and key reference.

use crate::{
    Host,
    seal::{CallSeal, Caller},
};
use pacer_foundation::Ctx;
use pacer_plugin_host::{CallResources, HttpResource};
use pacer_routing::classifier::{ClassifierPlugins, PluginAsk};
use serde_json::Value;
use std::sync::Arc;

pub(crate) struct PluginClassifiers {
    pub(crate) host: Arc<Host>,
    pub(crate) runtime: tokio::runtime::Handle,
}

impl ClassifierPlugins for PluginClassifiers {
    fn provider(&self, ctx: &Ctx, adapter: &str) -> Option<String> {
        if !self.host.is_serving() {
            return None;
        }
        // Bundled first, as `find` does: `pacer-classify` answers through the built-in adapters.
        let entries = self.host.snapshot(ctx).ok()?;
        pacer_plugin_ops::extension::find(&entries, "classifier", |contribution| {
            contribution["adapters"]
                .as_array()
                .is_some_and(|list| list.iter().any(|a| a == adapter))
        })
    }

    fn ask(&self, ctx: &Ctx, id: &str, ask: PluginAsk) -> Result<Value, String> {
        let serves = crate::builtin::find_folder(&self.host.config().pacer_home, id)
            .and_then(|found| found.outcome.ok())
            .is_some_and(|loaded| loaded.manifest.declared_points.contains("classifier"));
        if !serves {
            return Err(format!("plugin {id} does not serve classifier"));
        }
        let mut seal = CallSeal {
            caller: Caller::System,
            lazy_credentials: ask.credentials.into_iter().collect(),
            ..CallSeal::default()
        };
        if !ask.hosts.is_empty() {
            seal.resources = CallResources {
                http: Some(HttpResource {
                    hosts: ask.hosts,
                    origins: Some(ask.origins),
                }),
                ..CallResources::default()
            };
        }
        self.runtime
            .block_on(self.host.call_sealed(
                ctx,
                id,
                "classifier.ask",
                ask.params,
                ask.deadline,
                seal,
            ))
            .map_err(|e| e.to_string())
    }
}
