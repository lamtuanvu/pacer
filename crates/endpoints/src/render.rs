//! The OpenCode config render (`plugins/pacer-endpoints/opencode-config.ts`).
//! Placeholders only: a key appears as `{env:PACER_KEY_<NAME>}`, never as a value.

use crate::source::key_env_name;
use serde_json::{Map, Value, json};

/// A managed connection projected from the strategy (`projectEndpointAccounts`).
#[derive(Debug, Clone, PartialEq)]
pub struct EndpointAccount {
    pub name: String,
    pub base_url: String,
    /// The key source text (`keychain`, `file`, `env:VAR`, `none`).
    pub key: String,
    pub models: Vec<Value>,
}

impl EndpointAccount {
    pub fn has_key_ref(&self) -> bool {
        self.key != "none"
    }
}

/// Every account with a connection, in strategy order.
pub fn project_accounts(accounts: &Value) -> Vec<EndpointAccount> {
    let Some(map) = accounts.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, account)| {
            let connection = account.get("connection").filter(|c| c.is_object())?;
            Some(EndpointAccount {
                name: name.clone(),
                base_url: connection["base_url"].as_str()?.to_owned(),
                key: connection["key"].as_str()?.to_owned(),
                models: connection["models"].as_array().cloned().unwrap_or_default(),
            })
        })
        .collect()
}

fn provider(account: &EndpointAccount) -> Value {
    let mut options = Map::new();
    options.insert("baseURL".into(), json!(account.base_url));
    if account.has_key_ref() {
        options.insert(
            "apiKey".into(),
            json!(format!("{{env:{}}}", key_env_name(&account.name))),
        );
    }
    let models: Map<String, Value> = account
        .models
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            Some((
                id.to_owned(),
                json!({
                    "name": m.get("name").and_then(Value::as_str).unwrap_or(id),
                    "limit": {"context": m["context"], "output": m["output"]},
                    "tool_call": m["tools"],
                }),
            ))
        })
        .collect();
    json!({
        "npm": "@ai-sdk/openai-compatible",
        "name": format!("{} (pacer)", account.name),
        "options": options,
        "models": models,
    })
}

/// Render every managed connection (an empty provider set after the last removal).
pub fn render_opencode_config(accounts: &[EndpointAccount]) -> Value {
    let providers: Map<String, Value> = accounts
        .iter()
        .map(|a| (format!("pacer-{}", a.name), provider(a)))
        .collect();
    json!({"$schema": "https://opencode.ai/config.json", "provider": providers})
}
