//! Classifier adapters a plugin provides (`src/classify/registry.ts` `buildAdapters`): every
//! answer of an adapter a plugin contributes (`contributes.classifier.adapters`) comes from that
//! plugin's `classifier.ask`, under the grant, the declared capabilities and the resources
//! the host seals for the call (the adapter's HTTP origin and its key reference). The service
//! that hosts plugins registers a [`ClassifierPlugins`] for its home; with none registered, or
//! no enabled plugin for an adapter, the built-in adapter answers, as it stands in for the
//! bundled `pacer-classify` plugin.
use super::{KeyLookup, base_url_of, http, string_or};
use crate::classify::{Answer, Classifier, Decision};
use pacer_foundation::Ctx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

/// A key read when it is first used: its value, `None` when no key is set, or why it cannot be read.
pub type LazyKey = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

/// One `classifier.ask` call as the host seals it.
pub struct PluginAsk {
    pub adapter: String,
    /// The `classifier.ask` params: adapter, state (text), question, timeoutMs, config.
    pub params: Value,
    /// The HTTP hosts and origins the call may reach.
    pub hosts: Vec<String>,
    pub origins: Vec<String>,
    /// Credentials by reference (`secrets:NAME`), each read only when a request of the call
    /// names it; the plugin never reads the value.
    pub credentials: Vec<(String, LazyKey)>,
    pub deadline: Duration,
}

/// What a plugin host offers the classifier.
pub trait ClassifierPlugins: Send + Sync {
    /// The enabled plugin contributing `adapter` (`registry.find("classifier", ...)`).
    fn provider(&self, ctx: &Ctx, adapter: &str) -> Option<String>;
    /// `classifier.ask` of plugin `id`, blocking until it answers or the deadline ends; the
    /// text of the failure when it cannot answer.
    fn ask(&self, ctx: &Ctx, id: &str, ask: PluginAsk) -> Result<Value, String>;
}

type Providers = Mutex<HashMap<PathBuf, Arc<dyn ClassifierPlugins>>>;

fn lock() -> MutexGuard<'static, HashMap<PathBuf, Arc<dyn ClassifierPlugins>>> {
    static PROVIDERS: OnceLock<Providers> = OnceLock::new();
    PROVIDERS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Removes the provider of a home when the service that set it stops.
pub struct ClassifierGuard(PathBuf);

impl Drop for ClassifierGuard {
    fn drop(&mut self) {
        lock().remove(&self.0);
    }
}

/// Make `provider` answer for the classifier plugins of `pacer_home` until the guard drops.
pub fn set_provider(pacer_home: &Path, provider: Arc<dyn ClassifierPlugins>) -> ClassifierGuard {
    lock().insert(pacer_home.to_path_buf(), provider);
    ClassifierGuard(pacer_home.to_path_buf())
}

pub fn provider(pacer_home: &Path) -> Option<Arc<dyn ClassifierPlugins>> {
    lock().get(pacer_home).cloned()
}

/// The part of an adapter's configuration the plugin is given (`classifierSnapshot`).
struct Snapshot {
    config: Value,
    hosts: Vec<String>,
    origins: Vec<String>,
    external: bool,
    /// The key's name and the reference it is bound under.
    key: Option<(String, String)>,
    /// The configured URL is unusable: every ask fails, as the built-in adapter's does.
    invalid_url: bool,
}

fn reference(name: &str) -> String {
    let plain = name
        .chars()
        .enumerate()
        .all(|(i, c)| c.is_ascii_alphanumeric() || c == '_' || (i > 0 && (c == '.' || c == '-')));
    if plain && !name.is_empty() {
        format!("secrets:{name}")
    } else {
        let digest = Sha256::digest(name.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("secrets:pacer_ref_{hex}")
    }
}

fn snapshot(strategy: &Value, adapter: &str) -> Snapshot {
    let section = &strategy["classifier"]["adapters"];
    let (local, hosted) = (&section["ollama"], &section["jev"]);
    let (url, config, key, external_hosted) = match adapter {
        "ollama" => {
            let url = base_url_of(local, super::DEFAULT_OLLAMA_URL);
            let key = local["key_env"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|name| (name.to_owned(), reference(name)));
            let config = json!({"baseUrl": url.clone().unwrap_or_else(|| local["base_url"].as_str().unwrap_or_default().to_owned()),
                "model": string_or(local, "model", super::DEFAULT_OLLAMA_MODEL),
                "maxTokens": local["max_tokens"].as_u64().filter(|n| *n > 0).unwrap_or(512),
                "keyRef": key.as_ref().map(|(_, r)| r)});
            (url, config, key, false)
        }
        "jev" => {
            let url = base_url_of(hosted, super::DEFAULT_HOSTED_URL);
            let name = string_or(hosted, "key_env", super::DEFAULT_HOSTED_KEY);
            let key = Some((name.clone(), reference(&name)));
            let config = json!({"baseUrl": url.clone().unwrap_or_else(|| hosted["base_url"].as_str().unwrap_or_default().to_owned()),
                "model": string_or(hosted, "model", super::DEFAULT_HOSTED_MODEL),
                "keyRef": reference(&name),
                "usdPerMtokIn": hosted["usd_per_mtok_in"].as_f64().filter(|n| *n >= 0.0),
                "usdPerMtokOut": hosted["usd_per_mtok_out"].as_f64().filter(|n| *n >= 0.0)});
            (url, config, key, true)
        }
        _ => {
            return Snapshot {
                config: json!({}),
                hosts: Vec::new(),
                origins: Vec::new(),
                external: false,
                key: None,
                invalid_url: false,
            };
        }
    };
    let parsed = url.as_deref().and_then(http::parse_base_url);
    Snapshot {
        config,
        hosts: parsed
            .iter()
            .filter_map(|u| u.host_str().map(str::to_owned))
            .collect(),
        origins: parsed
            .iter()
            .map(|u| u.origin().ascii_serialization())
            .collect(),
        external: external_hosted || url.as_deref().is_none_or(|u| !http::is_local_url(u)),
        key,
        invalid_url: parsed.is_none(),
    }
}

/// The `net.http` scopes the canonical classifier plugin lists: the hosts of the `ollama` and `jev`
/// adapters, once each, in that order (TypeScript `classifierGeneration`). `None` when the strategy
/// cannot be read, so the listing keeps the manifest's own scopes.
pub fn net_scopes(pacer_home: &Path) -> Option<Vec<String>> {
    let strategy = match pacer_config::strategy::load_strategy(pacer_home) {
        Ok(strategy) => strategy,
        Err(pacer_config::strategy::StrategyError::Missing(_)) => Value::Null,
        Err(_) => return None,
    };
    let mut scopes: Vec<String> = Vec::new();
    for adapter in ["ollama", "jev"] {
        for host in snapshot(&strategy, adapter).hosts {
            if !scopes.contains(&host) {
                scopes.push(host);
            }
        }
    }
    Some(scopes)
}

/// An adapter a plugin answers for.
struct PluginAdapter {
    id: &'static str,
    plugin: String,
    ctx: Ctx,
    host: Arc<dyn ClassifierPlugins>,
    snapshot: Snapshot,
    keys: Arc<dyn KeyLookup>,
}

fn invalid(message: &str) -> String {
    format!("classifier returned an invalid answer ({message})")
}

/// `answerSchema`: a value (text, number or boolean), a confidence in [0, 1] and a latency.
fn answer_of(raw: &Value) -> Result<Answer, String> {
    let object = raw.as_object().ok_or_else(|| invalid("not an object"))?;
    let value = object.get("value").cloned().unwrap_or(Value::Null);
    if !(value.is_string() || value.is_number() || value.is_boolean()) {
        return Err(invalid("value"));
    }
    let confidence = object
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| (0.0..=1.0).contains(c))
        .ok_or_else(|| invalid("confidence"))?;
    let latency_ms = object
        .get("latencyMs")
        .and_then(Value::as_f64)
        .filter(|l| *l >= 0.0)
        .ok_or_else(|| invalid("latencyMs"))?;
    // `z.number().optional()`: absent is fine, `null` is not a number.
    let cost_usd = match object.get("costUsd") {
        None => 0.0,
        Some(cost) => cost.as_f64().ok_or_else(|| invalid("costUsd"))?,
    };
    // `z.record(z.string(), z.number()).optional()`: an object of numbers, never `null`.
    let probabilities = match object.get("probabilities") {
        None => None,
        Some(Value::Object(map)) if map.values().all(Value::is_number) => {
            Some(Value::Object(map.clone()))
        }
        Some(_) => return Err(invalid("probabilities")),
    };
    Ok(Answer {
        value,
        confidence,
        probabilities,
        latency_ms,
        cost_usd,
    })
}

impl Classifier for PluginAdapter {
    fn id(&self) -> &str {
        self.id
    }
    fn external(&self) -> bool {
        self.snapshot.external
    }
    fn ask(&self, state: &Value, decision: Decision, timeout: Duration) -> Result<Answer, String> {
        if self.snapshot.invalid_url {
            return Err(super::INVALID_BASE_URL.to_owned());
        }
        let mut credentials: Vec<(String, LazyKey)> = Vec::new();
        if let Some((name, reference)) = &self.snapshot.key {
            let (keys, name) = (Arc::clone(&self.keys), name.clone());
            credentials.push((reference.clone(), Arc::new(move || keys.key(&name))));
        }
        let reply = self.host.ask(
            &self.ctx,
            &self.plugin,
            PluginAsk {
                adapter: self.id.to_owned(),
                params: json!({"adapter": self.id,
                    "state": super::bounded_state(state),
                    "question": decision.question(),
                    "timeoutMs": timeout.as_millis() as u64,
                    "config": self.snapshot.config}),
                hosts: self.snapshot.hosts.clone(),
                origins: self.snapshot.origins.clone(),
                credentials,
                deadline: timeout,
            },
        )?;
        answer_of(&reply)
    }
}

/// An adapter nothing provides: the compiled-in `pacer-classify` is off and no installed plugin
/// contributes it. Every ask fails, as TypeScript's `classifier.ask` through `find` does with no
/// provider; `decide` then falls back to the rules, and a rules failure reaches the caller.
struct Unavailable {
    id: &'static str,
}

impl Classifier for Unavailable {
    fn id(&self) -> &str {
        self.id
    }
    fn external(&self) -> bool {
        false
    }
    fn ask(&self, _: &Value, _: Decision, _: Duration) -> Result<Answer, String> {
        Err(format!(
            "plugin_unavailable: no enabled plugin provides classifier {}",
            self.id
        ))
    }
}

/// Decides, for every adapter, who answers it, as `registry.find("classifier", ...)` does (bundled
/// first): the compiled-in `pacer-classify` while it is on, else an enabled installed plugin that
/// contributes the adapter (a proxy to its `classifier.ask`), else nothing. The built-in adapter
/// already in `adapters` stands for `pacer-classify`, so it is replaced only when it is off or a
/// plugin is the provider. With no host the bundled row's own state decides.
pub(super) fn register_providers(
    ctx: &Ctx,
    strategy: &Value,
    keys: &Arc<dyn KeyLookup>,
    adapters: &mut crate::classify::Adapters,
) {
    let host = provider(&ctx.pacer_home);
    let bundled_on = pacer_plugin_ops::bundled::is_on(ctx, "pacer-classify");
    for id in ["rules", "ollama", "jev"] {
        let found = host.as_ref().and_then(|host| host.provider(ctx, id));
        match (found, &host) {
            (Some(plugin), Some(host)) if !pacer_plugin_ops::bundled::is_bundled(&plugin) => {
                adapters.register(Box::new(PluginAdapter {
                    id,
                    plugin,
                    ctx: ctx.clone(),
                    host: Arc::clone(host),
                    snapshot: snapshot(strategy, id),
                    keys: Arc::clone(keys),
                }));
            }
            (Some(_), _) => {}
            (None, _) if bundled_on => {}
            (None, _) => adapters.register(Box::new(Unavailable { id })),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn answer(extra: Value) -> Value {
        let mut base = json!({"value": "tests", "confidence": 0.5, "latencyMs": 3});
        base.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        base
    }

    #[test]
    fn the_answer_schema_is_the_zod_one() {
        let ok = answer_of(&answer(
            json!({"probabilities": {"tests": 0.8}, "costUsd": 0.25}),
        ))
        .unwrap();
        assert_eq!(ok.probabilities.unwrap()["tests"], 0.8);
        assert_eq!(ok.cost_usd, 0.25);
        assert_eq!(answer_of(&answer(json!({}))).unwrap().cost_usd, 0.0);
        // `z.number().optional()` and `z.record(z.string(), z.number()).optional()` take no null.
        for bad in [
            json!({"costUsd": null}),
            json!({"costUsd": "1"}),
            json!({"probabilities": null}),
            json!({"probabilities": {"tests": "high"}}),
            json!({"probabilities": [0.5]}),
        ] {
            let error = answer_of(&answer(bad.clone())).unwrap_err();
            assert!(error.contains("invalid answer"), "{bad}: {error}");
        }
    }
}
