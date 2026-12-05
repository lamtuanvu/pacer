//! Host snapshot and attach contexts (`nativeHostSnapshots`, Orca, worktree, executor).

use crate::registry::{
    InnerEntry, PluginRegistry, invalid_input, not_found, plugin_config, plugin_unavailable,
};
use pacer_config::strategy::load_strategy;
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(crate) fn attach_contexts(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
    entry: &InnerEntry,
    grants: &[String],
    sealed: &mut Value,
    worktree_base: Option<&str>,
) -> Result<(), CoreError> {
    let resources = sealed["resources"].clone();
    if resources["hosts"].as_array().is_some_and(|h| !h.is_empty())
        && grants.iter().any(|g| g == "hosts")
    {
        sealed["hostSnapshots"] = Value::Array(host_snapshots(reg, ctx, id, entry, &resources)?);
    }
    if (resources.get("orcaAttempt").is_some() || resources.get("orcaLive").is_some())
        && grants.iter().any(|g| g == "orca")
    {
        sealed["orcaContext"] = orca_context(ctx);
    }
    if resources.get("worktree").is_some() && grants.iter().any(|g| g == "worktree") {
        sealed["worktreeContext"] = worktree_context(ctx, id, worktree_base)?;
    }
    if resources.get("executorClaim").is_some() && grants.iter().any(|g| g == "process.spawn") {
        sealed["executorContext"] = json!({ "home": ctx.pacer_home });
    }
    Ok(())
}

fn host_snapshots(
    reg: &PluginRegistry,
    ctx: &Ctx,
    caller_id: &str,
    caller: &InnerEntry,
    resources: &Value,
) -> Result<Vec<Value>, CoreError> {
    let caller_generation = host_generation(ctx, caller_id, caller);
    let providers = reg.find_all(ctx, "hostRunner", |contrib| {
        contrib
            .get("kinds")
            .and_then(Value::as_array)
            .is_some_and(|kinds| kinds.len() == 1 && kinds[0] == "ssh")
    })?;
    if providers.len() != 1 || providers[0] == caller_id {
        return Err(plugin_unavailable(
            caller_id,
            caller.state,
            Some("one distinct SSH host runner provider is required"),
        ));
    }
    let provider_id = providers[0].clone();
    let (provider_generation, provider_process) =
        reg.with_entry(ctx, &provider_id, |entry, _, _| {
            Ok((
                host_generation(ctx, &provider_id, entry),
                entry.native_pid.unwrap_or(0),
            ))
        })?;
    let hosts = resources["hosts"].as_array().cloned().unwrap_or_default();
    let strategy = load_strategy(&ctx.pacer_home).unwrap_or(Value::Null);
    let hosts_cfg = strategy.get("hosts").and_then(Value::as_object);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for op in hosts {
        let alias = op["alias"].as_str().unwrap_or_default().to_owned();
        if !seen.insert(alias.clone()) {
            continue;
        }
        let host = hosts_cfg.and_then(|m| m.get(&alias));
        if host.is_none()
            || host.and_then(|h| h.get("paused")).and_then(Value::as_bool) == Some(true)
        {
            return Err(not_found("configured host alias is unavailable"));
        }
        let fingerprint = op["hostFingerprint"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid_input("host fingerprint required"))?;
        out.push(json!({
            "alias": alias.as_str(),
            "hostFingerprint": fingerprint,
            "callerGeneration": caller_generation,
            "providerGeneration": provider_generation,
            "providerProcess": provider_process,
            "providerId": provider_id,
        }));
    }
    Ok(out)
}

fn host_generation(ctx: &Ctx, id: &str, entry: &InnerEntry) -> String {
    let cfg = crate::registry::plugins_config(ctx).unwrap_or_default();
    let config = plugin_config(&cfg, id);
    let grant = if entry.bundled {
        Value::Null
    } else {
        cfg.installed
            .get(id)
            .map(|g| serde_json::to_value(g).unwrap_or(Value::Null))
            .unwrap_or(Value::Null)
    };
    serde_json::to_string(&json!({
        "manifest": entry.manifest,
        "config": config,
        "grant": grant,
    }))
    .unwrap_or_default()
}

fn orca_context(ctx: &Ctx) -> Value {
    let mut out = json!({ "home": ctx.home });
    if let Some(exe) = which(ctx, "orca") {
        out["statusExecutable"] = Value::String(exe.to_string_lossy().into_owned());
        out["env"] = json!({ "PATH": ctx.env.get("PATH").cloned().unwrap_or_default() });
    }
    out
}

fn worktree_context(ctx: &Ctx, id: &str, base: Option<&str>) -> Result<Value, CoreError> {
    let git = which(ctx, "git").ok_or_else(|| {
        CoreError::new(
            pacer_foundation::api::Code::PluginUnavailable,
            "git is unavailable for worktree attach",
        )
    })?;
    let base = base
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.starts_with('-'))
        .ok_or_else(|| invalid_input("worktree base ref is required for native attach"))?;
    Ok(json!({
        "home": ctx.pacer_home,
        "providerId": id,
        "git": git.to_string_lossy(),
        "base": base,
        "env": {
            "PATH": ctx.env.get("PATH").cloned().unwrap_or_default(),
            "HOME": ctx.env.get("HOME").cloned().unwrap_or_else(|| ctx.home.to_string_lossy().into_owned()),
            "GIT_CONFIG_GLOBAL": ctx.env.get("GIT_CONFIG_GLOBAL").cloned().unwrap_or_else(|| "/dev/null".into()),
            "GIT_CONFIG_SYSTEM": ctx.env.get("GIT_CONFIG_SYSTEM").cloned().unwrap_or_else(|| "/dev/null".into()),
        }
    }))
}

fn which(ctx: &Ctx, bin: &str) -> Option<PathBuf> {
    let path = ctx.env.get("PATH")?;
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        let candidate = Path::new(dir).join(bin);
        if std::fs::metadata(&candidate)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        {
            return Some(candidate);
        }
    }
    None
}
