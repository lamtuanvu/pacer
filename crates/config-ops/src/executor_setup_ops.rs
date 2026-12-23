//! Native `executor.setup.connect` and `executor.setup.models`
//! (`src/core/opencode-setup.ts`). Connect only names the OpenCode sign-in
//! command. Models ranks the provider's models: the catalog (public model
//! catalog, cached 24 hours, stale when the host is down) narrowed to what
//! OpenCode serves, else the ids OpenCode or a local model server lists.
#![allow(clippy::result_large_err)]
use icu_collator::CollatorBorrowed;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

const GROUPS: &[&str] = &["signed_in", "local", "catalog"];

pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

pub(crate) fn type_name(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

pub(crate) fn enforcement(ctx: &Ctx) -> Result<(), CoreError> {
    if ctx
        .env
        .get("PACER_ENFORCEMENT_TOKEN")
        .is_some_and(|token| !token.is_empty())
    {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Enforcement identity only reports a native child denial",
        ));
    }
    Ok(())
}

pub(crate) fn params_map(params: &Value) -> Result<Map<String, Value>, CoreError> {
    match params {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(Some(other))
        ))),
    }
}

fn string<'a>(
    map: &'a Map<String, Value>,
    name: &str,
    issues: &mut Vec<String>,
) -> Option<&'a str> {
    let value = map.get(name);
    let text = value.and_then(Value::as_str);
    if text.is_none() {
        issues.push(format!(
            "{name}: Invalid input: expected string, received {}",
            type_name(value)
        ));
    }
    text
}

/// `/^[a-z0-9][a-z0-9._-]*$/`
fn provider_id(value: &str) -> bool {
    value
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn finish(issues: Vec<String>) -> Result<(), CoreError> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(invalid(issues.join("; ")))
    }
}

pub fn executor_setup_connect(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        enforcement(ctx)?;
        let map = params_map(&params)?;
        let mut issues = Vec::new();
        let provider = string(&map, "provider", &mut issues);
        if provider.is_some_and(|p| !provider_id(p)) {
            issues.push(
                "provider: Invalid string: must match pattern /^[a-z0-9][a-z0-9._-]*$/".into(),
            );
        }
        if map.contains_key("key") && string(&map, "key", &mut issues) == Some("") {
            issues.push("key: Too small: expected string to have >=1 characters".into());
        }
        finish(issues)?;
        Ok(json!({
            "connected": false,
            "command": format!("opencode auth login --standalone {}", provider.unwrap_or_default()),
        }))
    })
}

/// `executor.setup.models` params, in Zod issue order: provider, group, base_url.
fn models_params(params: &Value) -> Result<(String, String, Option<String>), CoreError> {
    let map = params_map(params)?;
    let mut issues = Vec::new();
    let provider = string(&map, "provider", &mut issues);
    if provider == Some("") {
        issues.push("provider: Too small: expected string to have >=1 characters".into());
    }
    let group = map.get("group").and_then(Value::as_str);
    if !group.is_some_and(|g| GROUPS.contains(&g)) {
        issues.push(
            "group: Invalid option: expected one of \"signed_in\"|\"local\"|\"catalog\"".into(),
        );
    }
    let base_url = match map.get("base_url") {
        None => None,
        Some(Value::String(url)) => Some(url.clone()),
        Some(other) => {
            issues.push(format!(
                "base_url: Invalid input: expected string, received {}",
                type_name(Some(other))
            ));
            None
        }
    };
    finish(issues)?;
    Ok((
        provider.unwrap_or_default().into(),
        group.unwrap_or_default().into(),
        base_url,
    ))
}

fn opencode_quota_source(provider: &str) -> bool {
    matches!(
        provider,
        "coding-plan" | "byteplus-coding-plan" | "volcengine-coding-plan"
    )
}

/// `classify` for a non-local provider with a catalog entry.
pub(crate) fn classify(provider: &str, models: &[Value]) -> Value {
    if opencode_quota_source(provider) {
        return json!({"usage":"quota","quota_source":"arkcli","known":true});
    }
    if provider.ends_with("-coding-plan") {
        return json!({"usage":"quota","known":true});
    }
    let priced: Vec<_> = models
        .iter()
        .filter(|m| !m["costIn"].is_null() || !m["costOut"].is_null())
        .collect();
    let free = |v: &Value| v.as_f64().is_none_or(|n| n == 0.0);
    if priced.is_empty() {
        json!({"usage":"metered","known":false})
    } else if priced
        .iter()
        .all(|m| free(&m["costIn"]) && free(&m["costOut"]))
    {
        json!({"usage":"quota","known":true})
    } else {
        json!({"usage":"metered","known":true})
    }
}

fn usable(model: &Value) -> bool {
    let texts = |key: &str| model[key].as_array().cloned().unwrap_or_default();
    let output = texts("output");
    model["toolCall"] == true
        && texts("input").iter().any(|v| v == "text")
        && !output.is_empty()
        && output.iter().all(|v| v == "text")
}

fn choice(model: &Value) -> Value {
    let or = |key: &str, default: u32| match &model[key] {
        Value::Null => json!(default),
        value => value.clone(),
    };
    json!({"id":model["id"],"name":model["name"],"context":or("context", 128_000),"output":or("outputLimit", 16_000),"tools":true,"costIn":model["costIn"],"costOut":model["costOut"]})
}

/// `/(coder|codestral|devstral|code)/i`: every alternative contains "code".
fn coding(text: &str) -> bool {
    text.to_ascii_lowercase().contains("code")
}

/// `recommend(usable.map(toChoice), releases)`.
fn recommend(models: &[Value]) -> (Value, Vec<Value>) {
    let mut release = Map::new();
    for model in models.iter().filter(|m| usable(m)) {
        release.insert(
            model["id"].as_str().unwrap_or_default().into(),
            model["release"].clone(),
        );
    }
    rank(
        models.iter().filter(|m| usable(m)).map(choice).collect(),
        &release,
    )
}

/// `recommend(choices, release)`: coding models first, then the larger
/// context, the newer release and the id.
fn rank(mut sorted: Vec<Value>, release: &Map<String, Value>) -> (Value, Vec<Value>) {
    let collator = CollatorBorrowed::new_root(Default::default());
    let score = |m: &Value| {
        let id = m["id"].as_str().unwrap_or_default();
        let name = m["name"].as_str().unwrap_or_default();
        (
            u8::from(coding(id) || coding(name)),
            m["context"].as_f64().unwrap_or_default(),
            release
                .get(id)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        )
    };
    sorted.sort_by(|a, b| {
        let ((ca, xa, ra), (cb, xb, rb)) = (score(a), score(b));
        cb.cmp(&ca)
            .then(xb.partial_cmp(&xa).unwrap_or(Ordering::Equal))
            .then_with(|| collator.compare(&rb, &ra))
            .then_with(|| {
                collator.compare(
                    a["id"].as_str().unwrap_or_default(),
                    b["id"].as_str().unwrap_or_default(),
                )
            })
    });
    if sorted.is_empty() {
        return (Value::Null, vec![]);
    }
    let pick = sorted.remove(0);
    (pick, sorted)
}

/// `NOT_CHAT`: ids that name a model that does not chat.
fn not_chat(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    [
        "embed",
        "image",
        "tts",
        "whisper",
        "vision",
        "rerank",
        "moderation",
        "speech",
        "audio",
        "video",
    ]
    .iter()
    .any(|word| id.contains(word))
}

fn id_choice(id: &str) -> Value {
    json!({"id":id,"context":128_000,"output":16_000,"tools":true,"costIn":null,"costOut":null})
}

/// `opencodeModelIds`: `None` when OpenCode could not list models.
async fn opencode_model_ids(ctx: &Ctx, provider: &str) -> Option<Vec<String>> {
    let process = pacer_account_ops::net::process_for(ctx);
    let stdout = pacer_models::run_models(&process, pacer_models::TIMEOUT).await?;
    Some(pacer_models::model_ids(&stdout, provider))
}

/// The catalog (fresh, fetched, or stale), without blocking the async workers.
pub(crate) async fn load_catalog(ctx: &Ctx) -> Option<pacer_endpoints::catalog::Catalog> {
    let ctx = ctx.clone();
    tokio::task::spawn_blocking(move || pacer_endpoints::catalog::load(&ctx))
        .await
        .ok()
        .flatten()
}

pub fn executor_setup_models(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        enforcement(ctx)?;
        let (provider, group, base_url) = models_params(&params)?;
        let local = group == "local";
        let catalog = load_catalog(ctx).await;
        let entry = catalog
            .as_ref()
            .and_then(|c| c.providers.get(&provider))
            .and_then(|p| p["models"].as_array())
            .cloned()
            .unwrap_or_default();
        let usage = if local {
            json!({"usage":"unmetered","known":true})
        } else {
            classify(&provider, &entry)
        };
        if !local && !entry.is_empty() {
            // The catalog can list models OpenCode no longer serves; offering one gives an executor that cannot run.
            let served = opencode_model_ids(ctx, &provider).await.unwrap_or_default();
            let live: Vec<Value> = entry
                .iter()
                .filter(|m| served.iter().any(|id| m["id"].as_str() == Some(id)))
                .cloned()
                .collect();
            let pool = if served.is_empty() || live.is_empty() {
                &entry
            } else {
                &live
            };
            let (pick, rest) = recommend(pool);
            return Ok(json!({"pick":pick,"rest":rest,"filtered":"catalog","usage":usage}));
        }
        let ids: Vec<String> = if local {
            let url = base_url.unwrap_or_default();
            // `discoverEndpointModels` throws while no endpoint plugin is on.
            pacer_plugin_ops::bundled::require(
                ctx,
                "pacer-endpoints",
                pacer_plugin_ops::bundled::NO_ENDPOINTS,
            )?;
            let found = tokio::task::spawn_blocking(move || {
                pacer_endpoints::discover_models(&url, None, std::time::Duration::from_secs(3))
            })
            .await
            .map_err(|_| CoreError::new(Code::Internal, "model discovery failed"))?;
            match found {
                pacer_endpoints::Discovery::Listed(models) => {
                    models.into_iter().map(|m| m.id).collect()
                }
                pacer_endpoints::Discovery::Failed { .. } => vec![],
            }
        } else {
            let Some(listed) = opencode_model_ids(ctx, &provider).await else {
                return Ok(json!({
                    "pick": null, "rest": [], "filtered": "ids", "usage": usage,
                    "note": format!("OpenCode could not list models for {provider}; enter a model id."),
                }));
            };
            listed
        };
        let choices: Vec<Value> = ids
            .iter()
            .filter(|id| !not_chat(id))
            .map(|id| id_choice(id))
            .collect();
        let (pick, rest) = rank(choices, &Map::new());
        Ok(json!({"pick":pick,"rest":rest,"filtered":"ids","usage":usage}))
    })
}

#[cfg(test)]
mod tests;
