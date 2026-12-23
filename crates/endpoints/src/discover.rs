//! Model discovery: `GET {base}/models` with the key as a bearer token
//! (`plugins/pacer-endpoints/models.ts`, spec 4.6, B15).
//!
//! Failures are a fixed `error` code and a fixed `detail`; neither ever holds a
//! key, a URL, a response body or transport text.

use crate::net::{MAX_BODY, NetFailure, Response, Transport, UreqTransport, plain_http_allowed};
use crate::secret::Secret;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// The default discovery deadline.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub id: String,
    pub name: Option<String>,
    pub context: Option<u64>,
    pub output: Option<u64>,
    pub tools: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    Listed(Vec<DiscoveredModel>),
    Failed { error: &'static str, detail: String },
}

impl Discovery {
    fn fail(error: &'static str, detail: impl Into<String>) -> Self {
        Self::Failed {
            error,
            detail: detail.into(),
        }
    }

    /// The reply shape: `{listed: true, models}` or `{listed: false, error, detail}`.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Listed(models) => json!({
                "listed": true,
                "models": models.iter().map(model_json).collect::<Vec<_>>(),
            }),
            Self::Failed { error, detail } => {
                json!({"listed": false, "error": error, "detail": detail})
            }
        }
    }
}

fn model_json(model: &DiscoveredModel) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), json!(model.id));
    if let Some(name) = &model.name {
        out.insert("name".into(), json!(name));
    }
    if let Some(context) = model.context {
        out.insert("context".into(), json!(context));
    }
    if let Some(output) = model.output {
        out.insert("output".into(), json!(output));
    }
    if let Some(tools) = model.tools {
        out.insert("tools".into(), json!(tools));
    }
    Value::Object(out)
}

const INVALID_URL: &str = "Check the URL and try again.";

/// The checked base URL, or the failure that refuses it before any request.
pub(crate) fn check_base(base: &str) -> Result<url::Url, Discovery> {
    let invalid = || Discovery::fail("invalid_url", INVALID_URL);
    let url = url::Url::parse(base).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    let host = url.host().ok_or_else(invalid)?;
    if url.scheme() == "http" && !plain_http_allowed(&host) {
        return Err(Discovery::fail(
            "invalid_url",
            "Plain http is allowed only for this machine and private networks. Use https.",
        ));
    }
    Ok(url)
}

fn models_url(base: &str) -> Result<String, Discovery> {
    let mut url = check_base(base)?;
    let path = format!("{}/models", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.set_fragment(None);
    Ok(url.to_string())
}

fn positive(values: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    values.into_iter().flatten().find(|n| *n > 0)
}

/// A JS safe positive integer: `Number.isSafeInteger(v) && v > 0`.
pub(crate) fn safe_positive(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    (n.fract() == 0.0 && n > 0.0 && n <= 9_007_199_254_740_991.0).then_some(n as u64)
}

fn string_or_missing(item: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .filter_map(|k| item.get(*k))
        .find(|v| !v.is_null())
        .cloned()
}

fn parse_model(item: &Value) -> Option<DiscoveredModel> {
    if !item.is_object() {
        return None;
    }
    let id = string_or_missing(item, &["id", "model", "name"])?;
    let id = id.as_str().filter(|s| !s.trim().is_empty())?.to_owned();
    let name = string_or_missing(item, &["display_name", "name"])
        .and_then(|v| v.as_str().map(str::to_owned));
    let direct = [
        "context_length",
        "max_model_len",
        "max_context_length",
        "context_window",
    ]
    .iter()
    .map(|k| item.get(*k).and_then(safe_positive));
    let info = item
        .get("model_info")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.ends_with(".context_length"))
        .map(|(_, v)| safe_positive(v));
    let context = positive(direct.chain(info));
    let output = positive(
        [
            "max_output_tokens",
            "max_completion_tokens",
            "output_length",
        ]
        .iter()
        .map(|k| item.get(*k).and_then(safe_positive)),
    );
    Some(DiscoveredModel {
        id,
        name,
        context,
        output,
        tools: item.get("tools").and_then(Value::as_bool),
    })
}

fn parse(response: &Response, key: Option<&Secret>) -> Discovery {
    let status = response.status;
    if status == 401 || status == 403 {
        return Discovery::fail("refused", "The key was refused.");
    }
    if status == 404 {
        return Discovery::fail(
            "not_listed",
            "This endpoint doesn't list models. Enter model ids.",
        );
    }
    if !(200..300).contains(&status) {
        return Discovery::fail(
            "http_error",
            format!("Model discovery failed (HTTP {status})."),
        );
    }
    let invalid = || {
        Discovery::fail(
            "invalid_response",
            "The endpoint returned an invalid model list.",
        )
    };
    // An endpoint that echoes the key back is not trusted with the answer.
    if let Some(key) = key.filter(|k| !k.is_empty())
        && find(&response.body, key.expose().as_bytes())
    {
        return invalid();
    }
    let body = response
        .body
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&response.body);
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return invalid();
    };
    let entries = ["data", "models"]
        .iter()
        .find_map(|k| body.get(*k).and_then(Value::as_array));
    let Some(entries) = entries else {
        return Discovery::fail(
            "not_listed",
            "This endpoint doesn't list models. Enter model ids.",
        );
    };
    let mut models: Vec<DiscoveredModel> = Vec::new();
    for model in entries.iter().filter_map(parse_model) {
        if !models.iter().any(|m| m.id == model.id) {
            models.push(model);
        }
    }
    Discovery::Listed(models)
}

fn find(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Discover through `transport`. The refusal of a base URL happens before the
/// transport is touched.
pub fn discover_with(
    transport: &dyn Transport,
    base_url: &str,
    key: Option<&Secret>,
    timeout: Duration,
) -> Discovery {
    let url = match models_url(base_url) {
        Ok(url) => url,
        Err(refused) => return refused,
    };
    match transport.get(&url, key, timeout, MAX_BODY) {
        Ok(response) => parse(&response, key),
        Err(NetFailure::Timeout) => Discovery::fail("timeout", "Model discovery timed out."),
        Err(NetFailure::TooLarge) => Discovery::fail(
            "invalid_response",
            "The endpoint returned an invalid model list.",
        ),
        Err(NetFailure::Unreachable) => Discovery::fail(
            "unreachable",
            "Endpoint unreachable. Check the URL and try again.",
        ),
    }
}

/// Discover over the network. Blocking: call from `spawn_blocking`.
#[must_use]
pub fn discover_models(base_url: &str, key: Option<&Secret>, timeout: Duration) -> Discovery {
    discover_with(&UreqTransport, base_url, key, timeout)
}
