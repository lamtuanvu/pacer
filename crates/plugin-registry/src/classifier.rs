//! Canonical `pacer-classify` manifest scopes from strategy (`registry.ts` classifierGeneration).

use pacer_foundation::{Ctx, api::CoreError};
use pacer_js_json::quoted::from_utf8;
use serde_json::{Value, json};

pub fn manifest_for(ctx: &Ctx, table_manifest: &str) -> Result<Value, CoreError> {
    let mut manifest: Value = serde_json::from_str(table_manifest)
        .map_err(|e| CoreError::new(pacer_foundation::api::Code::Internal, e.to_string()))?;
    let hosts = classifier_hosts(ctx)?;
    if let Some(caps) = manifest
        .get_mut("capabilities")
        .and_then(Value::as_array_mut)
    {
        for cap in caps {
            if cap.get("name").and_then(Value::as_str) == Some("net.http") {
                cap["scopes"] = json!(hosts);
            }
        }
    }
    Ok(manifest)
}

fn classifier_hosts(ctx: &Ctx) -> Result<Vec<String>, CoreError> {
    let strategy = match pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        Ok(s) => s,
        Err(pacer_config::strategy::StrategyError::Missing(_)) => return Ok(default_hosts()),
        Err(e) => {
            return Err(CoreError::new(
                pacer_foundation::api::Code::Internal,
                e.to_string(),
            ));
        }
    };
    let classifier = from_utf8(strategy["classifier"].clone());
    let ollama_url = classifier["adapters"]["ollama"]["base_url"]
        .as_str()
        .unwrap_or("http://127.0.0.1:1234/v1");
    let jev_url = classifier["adapters"]["jev"]["base_url"]
        .as_str()
        .unwrap_or("https://api.typesafe.ai");
    let mut hosts = vec![host_of(ollama_url), host_of(jev_url)];
    hosts.sort();
    hosts.dedup();
    Ok(hosts)
}

fn default_hosts() -> Vec<String> {
    vec![
        host_of("http://127.0.0.1:1234/v1"),
        host_of("https://api.typesafe.ai"),
    ]
}

fn host_of(url: &str) -> String {
    let after_scheme = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url);
    after_scheme
        .split('@')
        .next_back()
        .unwrap_or(after_scheme)
        .split(':')
        .next()
        .unwrap_or(after_scheme)
        .to_owned()
}
