//! Decision engines (`dispatch.engine: plugin:<id>`): the plugin side of
//! `pacer_dispatch_ops::engine_plugin`. A preview asks `decision.decide` of a plugin that
//! contributes `decision`; the call has the method's own deadline (5 s, `EXTENSION_METHODS`),
//! within which the plugin is started and handshaken if need be.

use crate::Host;
use pacer_dispatch::engine_host::EnginePlugins;
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration, time::Instant};

/// `decision.decide` deadline.
const DECIDE: Duration = Duration::from_secs(5);

pub(crate) struct PluginEngines(pub(crate) Arc<Host>);

impl EnginePlugins for PluginEngines {
    fn is_ready(&self, ctx: &Ctx, id: &str) -> bool {
        self.0.is_serving() && self.0.state(ctx, id) == Some("ready")
    }

    fn decide<'a>(
        &'a self,
        ctx: &'a Ctx,
        id: &'a str,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        Box::pin(async move {
            let until = Instant::now() + DECIDE;
            self.0
                .ready_features(ctx, id, DECIDE)
                .await
                .map_err(|e| e.to_string())?;
            // The plugin must serve the point (`plugin_unavailable: does not serve decision`).
            let serves = crate::builtin::find_folder(&self.0.config().pacer_home, id)
                .and_then(|found| found.outcome.ok())
                .is_some_and(|loaded| loaded.manifest.declared_points.contains("decision"));
            if !serves {
                return Err(format!("plugin {id} does not serve decision"));
            }
            let left = until.saturating_duration_since(Instant::now());
            self.0
                .call(ctx, id, "decision.decide", request, left)
                .await
                .map_err(|e| e.to_string())
        })
    }
}
