//! `limits.refresh` (`refreshAccountUsage` and `refreshAllUsage` in
//! `src/usage/refresh.ts`). Every account is answered natively: refreshable
//! accounts delegate to B12's `UsageReads::refresh_account_usage`, which owns
//! the per-process pending and automatic-throttle maps and the plugin reads.
#![allow(clippy::result_large_err)] // CoreError is the shared public operation ABI.
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_status::usage::UsageReads;
use serde_json::{Map, Value, json};
use std::sync::{Arc, RwLock};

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

/// The front door installs B12's process-wide `NativeUsage`; the parity driver
/// installs a fake that returns recorded `refresh_account_usage` rows. A later
/// install replaces an earlier one so a driver can reuse one process.
static USAGE: RwLock<Option<Arc<dyn UsageReads>>> = RwLock::new(None);

/// Install the usage broker used by native `limits.refresh`.
pub fn install_usage(usage: Arc<dyn UsageReads>) {
    *USAGE.write().unwrap_or_else(|e| e.into_inner()) = Some(usage);
}

pub fn limits_refresh(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let usage = USAGE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| CoreError::new(Code::Unavailable, "usage broker unavailable"))?;
        limits_refresh_with(ctx, &params, usage.as_ref()).await
    })
}

/// Compose the reply with an injected broker. The parity driver and the golden
/// replay use this directly; the registered op uses the installed broker.
pub async fn limits_refresh_with(
    ctx: &Ctx,
    params: &Value,
    usage: &dyn UsageReads,
) -> Result<Value, CoreError> {
    crate::runner_ops::authorize(ctx)?;
    let account = account_param(&crate::runner_ops::params_object(params)?)?;
    let strategy = load_strategy(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::Internal, format!("load strategy: {e}")))?;
    let empty = Map::new();
    let accounts = strategy["accounts"].as_object().unwrap_or(&empty);
    let names: Vec<String> = match &account {
        Some(name) => match accounts.get_key_value(name) {
            Some((key, _)) => vec![key.clone()],
            // TypeScript reads through Object.prototype here. The inherited
            // value has no usage fields, so the refresh is `unsupported`.
            None if PROTOTYPE_KEYS.contains(&name.as_str()) => {
                return Ok(json!({"accounts": [unsupported_row(name)]}));
            }
            None => {
                return Err(
                    crate::runner_ops::invalid(format!("Unknown account {name}"))
                        .hint("Run pacer account list to see configured accounts."),
                );
            }
        },
        None => object_keys(accounts).into_iter().cloned().collect(),
    };
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        rows.push(usage.refresh_account_usage(ctx, &name, false).await?);
    }
    Ok(json!({"accounts": rows}))
}

/// The row TypeScript returns for an account with no refresh source.
fn unsupported_row(name: &str) -> Value {
    json!({"account": name, "capability": "unavailable", "outcome": "unsupported",
        "capturedAt": null, "source": null, "error": null})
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
    use pacer_status::usage::UsageFuture;
    use std::collections::HashMap;

    struct FakeUsage {
        rows: HashMap<String, Value>,
    }

    impl UsageReads for FakeUsage {
        fn read_account_usage<'a>(
            &'a self,
            _ctx: &'a Ctx,
            _account: &'a Value,
            _runners: &'a [Value],
            _hosts: &'a Value,
            _mode: pacer_status::usage::ReadMode,
        ) -> UsageFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }

        fn refresh_account_usage<'a>(
            &'a self,
            _ctx: &'a Ctx,
            name: &'a str,
            _automatic: bool,
        ) -> UsageFuture<'a> {
            let row = self
                .rows
                .get(name)
                .cloned()
                .unwrap_or_else(|| unsupported_row(name));
            Box::pin(async move { Ok(row) })
        }
    }

    fn ctx(strategy: &str) -> (tempfile::TempDir, Ctx, Arc<FakeUsage>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("strategy.yaml"), strategy).unwrap();
        let usage = Arc::new(FakeUsage { rows: HashMap::new() });
        let ctx = Ctx::with(dir.path().into(), dir.path().into(), HashMap::new(), 1.0);
        (dir, ctx, usage)
    }

    fn call(usage: &FakeUsage, ctx: &Ctx, params: Value) -> Result<Value, CoreError> {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(limits_refresh_with(ctx, &params, usage))
    }

    const UNSUPPORTED: &str = "planner: cursor\naccounts:\n  cursor: {kind: cursor}\n  \"7\": {kind: endpoint, url: https://example.test/v1, usage: reactive}\n  free: {kind: endpoint, url: https://example.test, usage: unmetered}\nrunners:\n  cursor: {}\n";

    #[test]
    fn all_accounts_are_answered_natively_in_object_keys_order() {
        let (_dir, ctx, usage) = ctx(UNSUPPORTED);
        let rows = call(&usage, &ctx, json!({})).unwrap()["accounts"].clone();
        assert_eq!(rows[0]["account"], "7");
        assert_eq!(rows[1]["account"], "cursor");
        assert_eq!(rows[2]["account"], "free");
        assert_eq!(rows[0]["outcome"], "unsupported");
        // An explicit account names just that row.
        assert_eq!(call(&usage, &ctx, json!({"account": "cursor"})).unwrap()["accounts"], json!([rows[1]]));
        // Object.prototype names read through the prototype, not a configured account.
        assert_eq!(
            call(&usage, &ctx, json!({"account": "constructor"})).unwrap()["accounts"],
            json!([unsupported_row("constructor")])
        );
        let unknown = call(&usage, &ctx, json!({"account": "nope"})).unwrap_err();
        assert_eq!(unknown.message, "Unknown account nope");
    }

    #[test]
    fn refreshable_accounts_delegate_to_usage_reads() {
        let (_dir, codex_ctx, _base_usage) = ctx("planner: codex\naccounts:\n  codex: {kind: codex, usage: quota}\nrunners:\n  codex: {}\n");
        let row = json!({"account": "codex", "capability": "provider-command", "outcome": "updated",
            "capturedAt": 1_700_000_100.0, "source": "session-log", "error": null});
        let usage = Arc::new(FakeUsage { rows: HashMap::from([("codex".to_string(), row.clone())]) });
        assert_eq!(call(&usage, &codex_ctx, json!({})).unwrap()["accounts"], json!([row]));
    }

    #[test]
    fn invalid_params_and_unloadable_strategy_are_native() {
        let (_dir, valid, usage) = ctx(UNSUPPORTED);
        let message = |params| call(&usage, &valid, params).unwrap_err().message;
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
        let (_dir, broken_ctx, broken_usage) = ctx("planner: [\n");
        assert_eq!(call(&broken_usage, &broken_ctx, json!({})).unwrap_err().code, Code::Internal);
    }
}
