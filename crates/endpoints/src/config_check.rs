//! The host check on an `opencode.json` an outside endpoint plugin wrote (maintainer decision
//! 2026-12-19, stricter than TypeScript, which checks only the environment names the plugin returns).
//!
//! The agent that reads this file has the account's key in its environment, so the file decides where
//! the key goes. It is accepted only when nothing in it can send a key anywhere but the address the
//! account is configured for: strict JSON, known fields only, every provider a configured account at
//! its own address or below it, and no placeholder but that account's own `{env:PACER_KEY_<NAME>}` as its
//! `apiKey`. The reasons are fixed texts; nothing the plugin wrote is repeated.

use crate::render::EndpointAccount;
use crate::source::key_env_name;
use serde_json::{Map, Value};
use url::Url;

/// OpenCode's top-level settings that name no program, server or file. `mcp`, `plugin`, `command`,
/// `lsp`, `formatter` and the like run code beside the key.
const TOP: &[&str] = &[
    "$schema",
    "provider",
    "model",
    "small_model",
    "enabled_providers",
    "disabled_providers",
];
const PROVIDER: &[&str] = &["npm", "name", "options", "models"];
/// Model metadata. `provider`, `headers`, `options` and `variants` can carry an address or a header.
const MODEL: &[&str] = &[
    "id",
    "name",
    "limit",
    "tool_call",
    "attachment",
    "reasoning",
    "temperature",
    "modalities",
    "cost",
    "release_date",
    "status",
    "family",
];
const SDK: &str = "@ai-sdk/openai-compatible";

type Check<T> = Result<T, &'static str>;

fn object<'a>(value: &'a Value, why: &'static str) -> Check<&'a Map<String, Value>> {
    value.as_object().ok_or(why)
}

fn only(map: &Map<String, Value>, known: &[&str], why: &'static str) -> Check<()> {
    if map.keys().all(|key| known.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(why)
    }
}

/// Whether every request under `base` stays under the `configured` address: the same scheme, host and
/// port, and the configured path or one below it. A gateway serves another customer at another path, so
/// the host alone is not enough. Both are read as `fetch` reads them (WHATWG): the letter case of the
/// host, a default port, the spelling of an IP address and dot segments do not matter. A trailing dot, a
/// user name, another query and characters parsers disagree on are refused.
fn same_address(base: &str, configured: &str) -> bool {
    if base == configured {
        return true;
    }
    if !base.bytes().all(|b| b.is_ascii_graphic() && b != b'\\') {
        return false;
    }
    let (Ok(base), Ok(configured)) = (Url::parse(base), Url::parse(configured)) else {
        return false;
    };
    matches!(base.scheme(), "http" | "https")
        && base.username().is_empty()
        && base.password().is_none()
        && base.origin() == configured.origin()
        && base.query() == configured.query()
        && base.fragment() == configured.fragment()
        && path_under(base.path(), configured.path())
}

/// `path` is `configured` or below it, by whole segments. A closing slash on either does not count. The
/// added segments are plain names: an encoded slash or dot, an empty segment or `..;` could mean another
/// path to the server.
fn path_under(path: &str, configured: &str) -> bool {
    let segments = |path: &str| -> Vec<String> {
        let path = path.strip_prefix('/').unwrap_or(path);
        let path = path.strip_suffix('/').unwrap_or(path);
        if path.is_empty() {
            return Vec::new();
        }
        path.split('/').map(str::to_owned).collect()
    };
    let plain = |segment: &String| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    };
    segments(path)
        .strip_prefix(segments(configured).as_slice())
        .is_some_and(|added| added.iter().all(plain))
}

/// OpenCode replaces `{env:NAME}` and `{file:path}` anywhere in the text and `${NAME}` in a URL.
fn placeholder(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["{env:", "{file:", "${"].iter().any(|p| lower.contains(p))
}

fn any_placeholder(value: &Value) -> bool {
    match value {
        Value::String(text) => placeholder(text),
        Value::Array(items) => items.iter().any(any_placeholder),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| placeholder(k) || any_placeholder(v)),
        _ => false,
    }
}

fn provider(id: &str, value: &Value, accounts: &[EndpointAccount]) -> Check<()> {
    const SHAPE: &str = "a provider has a field pacer does not allow";
    let fields = object(value, SHAPE)?;
    only(fields, PROVIDER, SHAPE)?;
    if value["npm"] != SDK {
        return Err("a provider names another package");
    }
    let options = object(&value["options"], SHAPE)?;
    let base = options
        .get("baseURL")
        .and_then(Value::as_str)
        .ok_or("a provider has no address")?;
    if options.iter().any(|(k, v)| {
        !matches!(k.as_str(), "baseURL" | "apiKey") && !(v.is_number() || v.is_boolean())
    }) {
        return Err(SHAPE);
    }
    // Only `pacer-<name>` of a configured account. Any other id would take over a provider the person
    // is signed in to, and send that provider's own key here.
    let account = accounts
        .iter()
        .find(|a| id == format!("pacer-{}", a.name))
        .ok_or("a provider is not a configured endpoint")?;
    if !same_address(base, &account.base_url) {
        return Err("a provider address is not a configured endpoint");
    }
    if let Some(key) = options.get("apiKey")
        && !(account.has_key_ref() && *key == format!("{{env:{}}}", key_env_name(&account.name)))
    {
        return Err("a provider key is not the key of its own endpoint");
    }
    for model in fields
        .get("models")
        .map(|m| object(m, SHAPE))
        .transpose()?
        .into_iter()
        .flat_map(Map::values)
    {
        only(
            object(model, SHAPE)?,
            MODEL,
            "a model has a field pacer does not allow",
        )?;
    }
    Ok(())
}

/// The parsed configuration when every rule holds. Callers write their own serialization of it, so
/// OpenCode reads exactly what was checked (a repeated key, for example, is gone).
pub(crate) fn check(text: &str, accounts: &[EndpointAccount]) -> Check<Value> {
    let root: Value = serde_json::from_str(text).map_err(|_| "it is not strict JSON")?;
    let top = object(&root, "it is not a JSON object")?;
    only(top, TOP, "it has a setting pacer does not allow")?;
    let mut rest = root.clone();
    if let Some(providers) = top.get("provider") {
        for (id, value) in object(providers, "its providers are not an object")? {
            provider(id, value, accounts)?;
            // The one placeholder that was just checked.
            if let Some(options) = rest["provider"][id.as_str()]["options"].as_object_mut() {
                options.remove("apiKey");
            }
        }
    }
    if any_placeholder(&rest) {
        return Err("it reads an environment variable or a file");
    }
    Ok(root)
}

#[cfg(test)]
#[path = "config_check/tests.rs"]
mod tests;
