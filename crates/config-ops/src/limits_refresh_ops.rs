//! `limits.refresh` for accounts without a refresh source (`refreshAccountUsage` and
//! `refreshAllUsage` in `src/usage/refresh.ts`). Such accounts answer `unsupported` before any
//! usage read; an account whose usage a provider command or passive log must read forwards,
//! because the read runs the usage plugin and the per-process refresh coordinator.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use pacer_config::strategy::load_strategy;
use pacer_config::usage_refresh::refresh_capability;
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Map, Value};

/// Names `strategy.accounts[name]` resolves through `Object.prototype` in TypeScript.
pub(crate) const PROTOTYPE_KEYS: [&str; 12] = [
    "__proto__",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "constructor",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
];

/// The accounts `limits.refresh` covers, in `Object.keys` order, with their refresh
/// capability. A strategy that does not load answers with `loadStrategy`'s error; a name that
/// only `Object.prototype` resolves is an unknown account, as is any name the strategy lacks.
///
/// # Errors
/// The refusals before any read: authorization, params, the strategy, an unknown account.
pub fn limits_refresh_targets(
    ctx: &Ctx,
    params: &Value,
) -> Result<Vec<(String, &'static str)>, CoreError> {
    crate::runner_ops::authorize(ctx)?;
    let account = account_param(&crate::runner_ops::params_object(params)?)?;
    let strategy = load_strategy(&ctx.pacer_home)?;
    let empty = Map::new();
    let accounts = strategy["accounts"].as_object().unwrap_or(&empty);
    let names: Vec<&String> = match &account {
        Some(name) => match accounts.get_key_value(name) {
            Some((key, _)) if !PROTOTYPE_KEYS.contains(&name.as_str()) => vec![key],
            _ => {
                return Err(
                    crate::runner_ops::invalid(format!("Unknown account {name}"))
                        .hint("Run pacer account list to see configured accounts."),
                );
            }
        },
        None => object_keys(accounts),
    };
    Ok(names
        .into_iter()
        .map(|n| (n.clone(), refresh_capability(&accounts[n.as_str()])))
        .collect())
}

/// `account: id.optional()`, where `id` is a string of 1 to 128 UTF-16 units.
fn account_param(map: &Map<String, Value>) -> Result<Option<String>, CoreError> {
    match map.get("account") {
        None => Ok(None),
        Some(Value::String(name)) => match name.encode_utf16().count() {
            0 => Err(crate::runner_ops::invalid(
                "account: Too small: expected string to have >=1 characters",
            )),
            n if n > 128 => Err(crate::runner_ops::invalid(
                "account: Too big: expected string to have <=128 characters",
            )),
            _ => Ok(Some(name.clone())),
        },
        Some(other) => Err(crate::runner_ops::invalid(format!(
            "account: Invalid input: expected string, received {}",
            crate::runner_ops::type_name(other)
        ))),
    }
}

/// `Object.keys`: array-index keys in ascending order, then the rest in insertion order.
fn object_keys(map: &Map<String, Value>) -> Vec<&String> {
    let index = |key: &str| {
        key.parse::<u32>()
            .ok()
            .filter(|n| *n < u32::MAX && n.to_string() == key)
    };
    let mut keys: Vec<&String> = map.keys().filter(|k| index(k).is_some()).collect();
    keys.sort_by_key(|k| index(k));
    keys.extend(map.keys().filter(|k| index(k).is_none()));
    keys
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn ctx(strategy: &str) -> (tempfile::TempDir, Ctx) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("strategy.yaml"), strategy).unwrap();
        let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 1.0);
        (dir, ctx)
    }

    fn call(ctx: &Ctx, params: Value) -> Result<Vec<(String, &'static str)>, CoreError> {
        limits_refresh_targets(ctx, &params)
    }

    const CURSOR_ONLY: &str =
        "planner: cursor\naccounts:\n  cursor: {kind: cursor}\nrunners:\n  cursor: {}\n";

    #[test]
    fn accounts_without_a_refresh_source_are_unavailable() {
        let (_dir, ctx) = ctx(CURSOR_ONLY);
        let rows = call(&ctx, json!({})).unwrap();
        assert_eq!(rows, vec![("cursor".to_owned(), "unavailable")]);
        assert_eq!(call(&ctx, json!({"account": "cursor"})).unwrap(), rows);
        let unknown = call(&ctx, json!({"account": "nope"})).unwrap_err();
        assert_eq!(unknown.message, "Unknown account nope");
        let prototype = call(&ctx, json!({"account": "constructor"})).unwrap_err();
        assert_eq!(prototype.message, "Unknown account constructor");
    }

    #[test]
    fn invalid_params_use_the_published_schema() {
        let (_dir, ctx) = ctx(CURSOR_ONLY);
        let message = |params| call(&ctx, params).unwrap_err().message;
        assert_eq!(
            message(json!({"account": 1})),
            "account: Invalid input: expected string, received number"
        );
        assert_eq!(
            message(json!({"account": ""})),
            "account: Too small: expected string to have >=1 characters"
        );
        assert_eq!(
            message(json!("x")),
            "params: Invalid input: expected object, received string"
        );
    }

    #[test]
    fn a_broken_strategy_answers_with_the_load_error() {
        let (_dir, ctx) = ctx("planner: [\n");
        assert!(call(&ctx, json!({})).is_err());
    }
}
