//! `executor.models.available` (`src/api/ops.ts`): the models an executor can
//! use, from the listing cache, the account's connection, `opencode models`, or
//! a local Codex, Cursor or Antigravity runner's own model list.
#![allow(clippy::result_large_err)]
use crate::config_params::parse;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use pacer_models::{PROTOTYPE_KEYS, available_needs_core, available_reply};
use serde_json::Value;

const OP: &str = "executor.models.available";

pub fn executor_models_available(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        crate::runner_ops::authorize(ctx)?;
        let p = parse(OP, params)?;
        let runner = p["runner"].as_str().unwrap_or("");
        let strategy = load_strategy(&ctx.pacer_home)
            .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        if strategy["runners"].get(runner).is_none() {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!("unknown runner {runner}"),
            ));
        }
        let refresh = p["refresh"] == true;
        // Core off, the folder TypeScript resolves for a Codex account (`accountFolder`) is
        // resolved here; with the core on that input forwards.
        let strategy = if pacer_foundation::core_off::is_off() {
            with_resolved_codex_folder(ctx, strategy, runner)
        } else {
            strategy
        };
        available_reply(
            &ctx.pacer_home,
            &ctx.home,
            ctx.now,
            &strategy,
            runner,
            refresh,
        )
        .await
        .ok_or_else(|| crate::config_writes::models_unavailable(OP))
    })
}

/// `accountFolder` (`src/install/role.ts`) for the Codex account of `runner`: an Orca-linked
/// account takes the Orca folder (none: no folder, so the "folder not found" note), and any other
/// `home` is `~`-expanded and resolved lexically against the working directory, as `path.resolve`
/// does. The models crate then reads the absolute folder.
fn with_resolved_codex_folder(ctx: &Ctx, mut strategy: Value, runner: &str) -> Value {
    let Some(name) = strategy["runners"][runner]["account"]
        .as_str()
        .map(str::to_owned)
    else {
        return strategy;
    };
    let account = &strategy["accounts"][name.as_str()];
    if account["kind"] != "codex" || account["source"] == "default" {
        return strategy;
    }
    let resolved = if account["source"] == "orca" {
        pacer_usage_ledger::folders::orca_account_home(
            ctx,
            "codex",
            account["orcaAccount"].as_str().unwrap_or(""),
        )
    } else {
        account["home"]
            .as_str()
            .filter(|h| !h.is_empty())
            .map(|home| {
                let expanded = match home.strip_prefix('~') {
                    Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                        format!("{}{rest}", ctx.home.display())
                    }
                    _ => home.to_owned(),
                };
                let cwd = pacer_models::core_process()
                    .map(|p| p.cwd.clone())
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| ctx.home.clone());
                normalize(&cwd.join(expanded))
            })
    };
    strategy["accounts"][name.as_str()]["home"] = match resolved {
        Some(path) => Value::String(path.to_string_lossy().into_owned()),
        None => Value::Null,
    };
    strategy["accounts"][name.as_str()]["source"] = Value::Null;
    strategy
}

/// `path.resolve`'s lexical normalization of an absolute path.
fn normalize(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Forwards a runner only TypeScript resolves (an inherited object key), a
/// listing the front door cannot reproduce or run as Core does, and a
/// strategy only TypeScript loads. Invalid params and unknown runners stay
/// native.
pub fn executor_models_available_stays_forwarded(ctx: &Ctx, op: &str, params: &Value) -> bool {
    if op != OP || pacer_foundation::core_off::is_off() {
        return false;
    }
    let Ok(p) = parse(OP, params.clone()) else {
        return false;
    };
    let Ok(strategy) = load_strategy(&ctx.pacer_home) else {
        return false;
    };
    let runner = p["runner"].as_str().unwrap_or("");
    if strategy["runners"].get(runner).is_none() {
        return PROTOTYPE_KEYS.contains(&runner);
    }
    available_needs_core(
        &ctx.pacer_home,
        &ctx.home,
        ctx.now,
        &strategy,
        runner,
        p["refresh"] == true,
    )
}
