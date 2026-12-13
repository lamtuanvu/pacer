//! Cheap setup policy discovery, using the native registry's grant and state filters.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_host::{PluginsConfig, Registry, parse_manifest};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path},
};

/// `policySummary`: discover installed manifests without starting plugin processes.
/// The compiled-in reference plugins do not contribute policy.
pub fn summary(ctx: &Ctx) -> Result<Value, CoreError> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let config: PluginsConfig = serde_json::from_value(strategy["plugins"].clone())
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let mut registry = Registry::shadow();
    let folders = match fs::read_dir(ctx.pacer_home.join("plugins")) {
        Ok(folders) => Some(folders),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(CoreError::new(Code::Internal, e.to_string())),
    };
    // Installed folders cannot shadow these compiled-in reference plugins (plugins/bundled.ts).
    const BUNDLED: &[&str] = &[
        "pacer-planners",
        "pacer-endpoints",
        "pacer-notify",
        "pacer-classify",
        "pacer-usage",
        "pacer-agent-session",
        "assistant-pacer",
        "assistant-executor",
        "pacer-ssh",
        "pacer-remote-caller",
        "pacer-exec-direct",
        "pacer-exec-orca",
        "pacer-dev",
    ];
    for folder in folders.into_iter().flatten() {
        let folder = folder.map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
        if BUNDLED.contains(&folder.file_name().to_string_lossy().as_ref())
            || !folder.path().is_dir()
        {
            continue;
        }
        let Some(manifest) = fs::read(folder.path().join("pacer-plugin.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .and_then(|raw| parse_manifest(raw).ok())
        else {
            continue;
        };
        // Match refresh's installed-plugin refusals before asking the registry for policies.
        let entry = manifest.entry.as_deref().map_or("", |v| v.as_str());
        let path = Path::new(entry);
        if manifest.id.as_str() != folder.file_name().to_string_lossy()
            || entry.is_empty()
            || path.is_absolute()
            || !relative_entry(path)
            || ["assistant", "hostRunner", "remoteCaller"]
                .iter()
                .any(|point| manifest.declared_points.contains(*point))
        {
            continue;
        }
        let disabled = config.is_disabled(manifest.id.as_str());
        let covered = config.grant_covers(&manifest);
        registry.insert(manifest, disabled, covered);
    }
    let (snapshot, _) = registry
        .policy_context(&config, "setup summary")
        .map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    Ok(json!({"mode": config.policy.mode, "plugins": snapshot.policies.len()}))
}

// Node's normalize(entry).startsWith("..") refusal, without touching the filesystem.
fn relative_entry(path: &Path) -> bool {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            Component::CurDir => {}
            _ => return false,
        }
    }
    !parts
        .first()
        .is_some_and(|part| part.to_string_lossy().starts_with(".."))
}
