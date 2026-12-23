//! The features that ask installed plugins for something without depending on the plugin host: usage
//! readers (`pacer-status`), notifiers (`pacer-events`) and observations (`pacer-dispatch-ops`). The
//! service that hosts the plugins sets a [`ConsumerPlugins`] for its home; `pacer-plugin-registry`
//! implements it. A process with no such host has no provider and asks only what is compiled in.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.

use crate::public::Entry;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

/// Why a plugin gave no answer.
#[derive(Debug)]
pub enum AskError {
    /// pacer refused the call or gave up on it; the error keeps its code (`raisedByPacer`).
    Pacer(CoreError),
    /// The plugin's own error reply. Whatever code it chose is dropped.
    Plugin(String),
}

/// One `usage.read`: the params, and the resources and account folder the host issues for it.
pub struct UsageAsk {
    pub params: Value,
    pub resources: Value,
    pub account_home: Option<String>,
}

pub type UsageAnswer<'a> = Pin<Box<dyn Future<Output = Result<Value, AskError>> + Send + 'a>>;

/// What a plugin host offers these features. Only an installed (folder) plugin is asked through it:
/// a bundled one is code of the feature itself.
pub trait ConsumerPlugins: Send + Sync {
    /// The registry's rows, bundled and installed. Starts nothing. An installed plugins folder that
    /// cannot be listed holds none; an error means the plugin configuration cannot be read.
    fn entries(&self, ctx: &Ctx) -> Result<Vec<Entry>, CoreError>;
    /// `usage.read` of plugin `id`, within the method's 10 s; the reading is checked.
    fn usage<'a>(&'a self, ctx: &'a Ctx, id: &'a str, ask: UsageAsk) -> UsageAnswer<'a>;
    /// `notifier.deliver` of plugin `id`, within [`NOTIFY_DEADLINE`]. Blocks the caller's thread.
    fn notify(&self, ctx: &Ctx, id: &str, message: Value) -> Result<bool, AskError>;
    /// `observation.observe` for every `(plugin, params)`, all asked at once in this order. One
    /// answer each, `None` for a failure or no answer within `wait`. Blocks the caller's thread.
    fn observe(&self, ctx: &Ctx, asks: Vec<(String, Value)>, wait: Duration) -> Vec<Option<Value>>;
    /// A `warn` line in plugin `id`'s log. Best effort.
    fn warn(&self, id: &str, line: &str);
}

/// How long one notifier has for one notification.
pub const NOTIFY_DEADLINE: Duration = Duration::from_secs(5);

/// The installed plugins' rows; none in a process that hosts no plugin.
pub fn installed(ctx: &Ctx) -> Result<Vec<Entry>, CoreError> {
    let mut entries = match provider(&ctx.pacer_home) {
        Some(plugins) => plugins.entries(ctx)?,
        None => Vec::new(),
    };
    entries.retain(|e| !e.bundled);
    Ok(entries)
}

/// `usage.read` of installed plugin `id` with the call spec `{params, resources, accountHome}`, as the
/// usage broker takes it: `{reading}`, or `{thrown}` for the plugin's own error reply, which TypeScript
/// shows without a code. An error pacer raised is returned and keeps its code.
pub async fn usage_reply(ctx: &Ctx, id: &str, spec: &Value) -> Result<Value, CoreError> {
    let gone = || CoreError::new(Code::UnknownPlugin, format!("unknown plugin {id}"));
    let plugins = provider(&ctx.pacer_home).ok_or_else(gone)?;
    let ask = UsageAsk {
        params: spec["params"].clone(),
        resources: spec["resources"].clone(),
        account_home: spec["accountHome"].as_str().map(str::to_owned),
    };
    match plugins.usage(ctx, id, ask).await {
        Ok(reading) => Ok(json!({"reading": reading})),
        Err(AskError::Plugin(message)) => Ok(json!({"thrown": format!("CoreError: {message}")})),
        Err(AskError::Pacer(error)) => Err(error),
    }
}

/// The plugins `refreshObservations` asks: `list()` rows that are enabled, a failing one included, and
/// contribute `observation`, in `localeCompare` order of their ids.
pub fn observers(entries: &[Entry]) -> Vec<String> {
    let mut ids: Vec<String> = entries
        .iter()
        .filter(|e| e.available() || e.state == "failing")
        .filter(|e| e.contributes().iter().any(|point| point == "observation"))
        .map(|e| e.id.clone())
        .collect();
    ids.sort_by(|a, b| pacer_js_json::js_semantics::locale_compare(a, b));
    ids
}

type Providers = HashMap<PathBuf, Arc<dyn ConsumerPlugins>>;

fn providers() -> std::sync::MutexGuard<'static, Providers> {
    static PROVIDERS: OnceLock<Mutex<Providers>> = OnceLock::new();
    PROVIDERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Removes the provider of a home when the service that set it stops.
pub struct ConsumerGuard(PathBuf);

impl Drop for ConsumerGuard {
    fn drop(&mut self) {
        providers().remove(&self.0);
    }
}

/// Make `provider` answer for the installed plugins of `pacer_home` until the guard drops.
pub fn set_provider(pacer_home: &Path, provider: Arc<dyn ConsumerPlugins>) -> ConsumerGuard {
    providers().insert(pacer_home.to_path_buf(), provider);
    ConsumerGuard(pacer_home.to_path_buf())
}

pub fn provider(pacer_home: &Path) -> Option<Arc<dyn ConsumerPlugins>> {
    providers().get(pacer_home).cloned()
}

#[cfg(test)]
mod tests;
