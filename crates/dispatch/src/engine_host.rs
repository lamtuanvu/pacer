//! Where a service that hosts plugins registers them as decision engines
//! (`dispatch.engine: plugin:<id>`), so a preview can ask one without depending on the host.
//! The decision itself is `pacer_dispatch_ops::engine_plugin`.
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
};

/// What a plugin host offers a decision.
pub trait EnginePlugins: Send + Sync {
    /// The plugin is already running (`peek(id) === "ready"`); asking starts nothing.
    fn is_ready(&self, ctx: &Ctx, id: &str) -> bool;
    /// `decision.decide` of plugin `id`; the text of the failure when it cannot answer.
    fn decide<'a>(
        &'a self,
        ctx: &'a Ctx,
        id: &'a str,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>>;
}

type Providers = Mutex<HashMap<PathBuf, Arc<dyn EnginePlugins>>>;

fn providers() -> &'static Providers {
    static PROVIDERS: OnceLock<Providers> = OnceLock::new();
    PROVIDERS.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<PathBuf, Arc<dyn EnginePlugins>>> {
    providers()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Removes the provider of a home when the service that set it stops.
pub struct EngineGuard(PathBuf);

impl Drop for EngineGuard {
    fn drop(&mut self) {
        lock().remove(&self.0);
    }
}

/// Make `provider` answer for the engine plugins of `pacer_home` until the guard drops.
pub fn set_provider(pacer_home: &Path, provider: Arc<dyn EnginePlugins>) -> EngineGuard {
    lock().insert(pacer_home.to_path_buf(), provider.clone());
    EngineGuard(pacer_home.to_path_buf())
}

pub fn provider(pacer_home: &Path) -> Option<Arc<dyn EnginePlugins>> {
    lock().get(pacer_home).cloned()
}
