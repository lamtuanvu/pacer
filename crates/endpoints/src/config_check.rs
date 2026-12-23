//! The host check on an `opencode.json` an outside endpoint plugin wrote (maintainer decision
//! 2026-12-19, stricter than TypeScript, which checks only the environment names the plugin returns).
//!
//! The agent that reads this file has the account's key in its environment, so the file decides where
//! the key goes. It is accepted only when nothing in it can send a key anywhere but the address the
//! account is configured for: strict JSON, known fields only, every provider a configured account at
//! its own address or below it, and no placeholder but that account's own `{env:PACER_KEY_<NAME>}` as its
//! `apiKey`. The reasons are fixed texts that repeat nothing the plugin
//! wrote but the plain name of a key that is refused.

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
    "permission",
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
    "interleaved",
];
const SDK: &str = "@ai-sdk/openai-compatible";

type Check<T> = Result<T, String>;

fn object<'a>(value: &'a Value, what: &str) -> Check<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))
}

/// A key the plugin wrote, safe to show: letters, `_` and `$`, as every OpenCode setting is named, or no
/// name at all. A key or a token has digits or hyphens.
fn shown(key: &str) -> String {
    let plain = (1..=40).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b"_$".contains(&b));
    if plain {
        format!("`{key}`")
    } else {
        "with an unusual name".into()
    }
}

fn only(map: &Map<String, Value>, known: &[&str], what: &str) -> Check<()> {
    match map.keys().find(|key| !known.contains(&key.as_str())) {
        None => Ok(()),
        Some(key) => Err(format!("{what} {} is not allowed", shown(key))),
    }
}

/// OpenCode's `permission`: `allow`, `ask` or `deny`, also by tool and pattern.
fn is_permission(value: &Value) -> bool {
    match value {
        Value::String(answer) => matches!(answer.as_str(), "allow" | "ask" | "deny"),
        Value::Object(rules) => rules.values().all(is_permission),
        _ => false,
    }
}

/// A model's `interleaved`: a switch, or the name of the reply field that holds the reasoning.
fn is_interleaved(value: &Value) -> bool {
    value.is_boolean()
        || value
            .as_object()
            .is_some_and(|map| map.len() == 1 && map.get("field").is_some_and(Value::is_string))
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
    let fields = object(value, "a provider")?;
    only(fields, PROVIDER, "the provider field")?;
    if value["npm"] != SDK {
        return Err("a provider names another package".into());
    }
    let options = object(&value["options"], "a provider's `options`")?;
    let base = options
        .get("baseURL")
        .and_then(Value::as_str)
        .ok_or("a provider has no address")?;
    if let Some((key, _)) = options.iter().find(|(k, v)| {
        !matches!(k.as_str(), "baseURL" | "apiKey") && !(v.is_number() || v.is_boolean())
    }) {
        return Err(format!("the provider option {} is not allowed", shown(key)));
    }
    // Only `pacer-<name>` of a configured account. Any other id would take over a provider the person
    // is signed in to, and send that provider's own key here.
    let account = accounts
        .iter()
        .find(|a| id == format!("pacer-{}", a.name))
        .ok_or("a provider is not a configured endpoint")?;
    if !same_address(base, &account.base_url) {
        return Err("a provider address is not a configured endpoint".into());
    }
    if let Some(key) = options.get("apiKey")
        && !(account.has_key_ref() && *key == format!("{{env:{}}}", key_env_name(&account.name)))
    {
        return Err("a provider key is not the key of its own endpoint".into());
    }
    if let Some(models) = fields.get("models") {
        for model in object(models, "a provider's `models`")?.values() {
            let model = object(model, "a model")?;
            only(model, MODEL, "the model field")?;
            if !model.get("interleaved").is_none_or(is_interleaved) {
                return Err("the model field `interleaved` has a value pacer does not know".into());
            }
        }
    }
    Ok(())
}

/// The parsed configuration when every rule holds. Callers write their own serialization of it, so
/// OpenCode reads exactly what was checked (a repeated key, for example, is gone).
pub(crate) fn check(text: &str, accounts: &[EndpointAccount]) -> Check<Value> {
    let root: Value = serde_json::from_str(text).map_err(|_| "it is not strict JSON")?;
    let top = object(&root, "it")?;
    only(top, TOP, "the setting")?;
    if !top.get("permission").is_none_or(is_permission) {
        return Err("the setting `permission` has a value pacer does not know".into());
    }
    let mut rest = root.clone();
    if let Some(providers) = top.get("provider") {
        for (id, value) in object(providers, "`provider`")? {
            provider(id, value, accounts)?;
            // The one placeholder that was just checked.
            if let Some(options) = rest["provider"][id.as_str()]["options"].as_object_mut() {
                options.remove("apiKey");
            }
        }
    }
    if any_placeholder(&rest) {
        return Err("it reads an environment variable or a file".into());
    }
    Ok(root)
}

#[cfg(test)]
#[path = "config_check/tests.rs"]
mod tests;
