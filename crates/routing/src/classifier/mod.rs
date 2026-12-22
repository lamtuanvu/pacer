//! The `ollama` and hosted classifier adapters (S2.3), in process behind the `Classifier` seam.
//!
//! Both are blocking HTTP calls; `decide` runs on a blocking thread. A failure, a timeout or a
//! missing key returns an error, and `decide` falls back to the rules. Keys come from a
//! [`KeyLookup`]; they never reach a log, an error or a URL.
mod hosted;
mod http;
mod keys;
mod ollama;
mod plugin;

pub use hosted::Hosted;
pub use keys::{EnvSecretsKeys, KeyLookup};
pub use ollama::Ollama;
pub use plugin::{
    ClassifierGuard, ClassifierPlugins, PluginAsk, net_scopes,
    set_provider as set_classifier_provider,
};

use crate::classify::Adapters;
use pacer_foundation::Ctx;
use serde_json::Value;
use std::sync::Arc;

/// The most task text one request carries (serialized state, bytes). Longer state is cut at a
/// character boundary before it is sent.
pub const MAX_STATE_BYTES: usize = 64 * 1024;

/// A response body larger than this is refused.
pub(crate) const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

pub(crate) const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:1234/v1";
const DEFAULT_OLLAMA_MODEL: &str = "qwen3.6-35b-a3b";
const DEFAULT_HOSTED_URL: &str = "https://api.typesafe.ai";
const DEFAULT_HOSTED_MODEL: &str = "jev-latest";
const DEFAULT_HOSTED_KEY: &str = "TYPESAFE_API_KEY";

/// The state as the question is asked over it, bounded by [`MAX_STATE_BYTES`].
pub(crate) fn bounded_state(state: &Value) -> String {
    let mut text = serde_json::to_string(state).unwrap_or_default();
    if text.len() > MAX_STATE_BYTES {
        let mut end = MAX_STATE_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn string_or(section: &Value, key: &str, default: &str) -> String {
    section[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default)
        .to_owned()
}

/// The configured base URL. Absent means the default; present but invalid (not http(s), no
/// host, or user info) is `None`, and the adapter then fails closed: it never sends a key or
/// task text to an origin the person did not configure.
fn base_url_of(section: &Value, default: &str) -> Option<String> {
    match section.get("base_url") {
        None | Some(Value::Null) => Some(default.to_owned()),
        Some(Value::String(url)) => http::parse_base_url(url).map(|_| url.clone()),
        Some(_) => None,
    }
}

/// The fixed reason an adapter with an unusable `base_url` gives.
pub(crate) const INVALID_BASE_URL: &str = "invalid base_url";

fn price(section: &Value, key: &str) -> Option<f64> {
    section[key].as_f64().filter(|n| *n >= 0.0)
}

/// Builds every adapter from the strategy's `classifier.adapters` section (defaults as in
/// TypeScript) and registers them next to the always-present rules. An adapter is built even
/// when unused; it does nothing until a decision asks for it.
pub fn build_adapters(strategy: &Value, keys: Arc<dyn KeyLookup>) -> Adapters {
    let section = &strategy["classifier"]["adapters"];
    let local = &section["ollama"];
    let hosted = &section["jev"];
    let mut adapters = Adapters::new();
    adapters.register(Box::new(Ollama {
        base_url: base_url_of(local, DEFAULT_OLLAMA_URL),
        model: string_or(local, "model", DEFAULT_OLLAMA_MODEL),
        max_tokens: local["max_tokens"]
            .as_u64()
            .filter(|n| *n > 0)
            .unwrap_or(512),
        key_name: local["key_env"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        keys: Arc::clone(&keys),
    }));
    adapters.register(Box::new(Hosted {
        base_url: base_url_of(hosted, DEFAULT_HOSTED_URL),
        model: string_or(hosted, "model", DEFAULT_HOSTED_MODEL),
        key_name: string_or(hosted, "key_env", DEFAULT_HOSTED_KEY),
        usd_per_mtok_in: price(hosted, "usd_per_mtok_in"),
        usd_per_mtok_out: price(hosted, "usd_per_mtok_out"),
        keys,
    }));
    adapters
}

/// The adapters with the default key lookup: the process environment, then
/// `$PACER_HOME/secrets` (mode 0600).
pub fn default_adapters(ctx: &Ctx, strategy: &Value) -> Adapters {
    let keys: Arc<dyn KeyLookup> = Arc::new(EnvSecretsKeys::from_ctx(ctx));
    let mut adapters = build_adapters(strategy, Arc::clone(&keys));
    plugin::register_providers(ctx, strategy, &keys, &mut adapters);
    adapters
}

#[cfg(test)]
mod tests;
