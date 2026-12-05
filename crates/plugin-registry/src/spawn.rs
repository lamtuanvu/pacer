//! Native spawn specs (`registry.ts` `nativeSpawnSpec` / `spec` / `bundledPluginSpawn`).

use crate::{
    bundled::{BundledRow, BundledSpawn},
    registry::{
        plugin_config, plugin_unavailable, package_version, InnerEntry, PluginRegistry,
    },
    sibling,
    states::{enabled, wire},
};
use pacer_foundation::{api::CoreError, Ctx};
use pacer_plugin_protocol::VERSION as PLUGIN_PROTOCOL_VERSION;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

fn ordered_env(env: &BTreeMap<String, String>) -> Map<String, Value> {
    const ORDER: &[&str] = &[
        "PATH",
        "HOME",
        "PACER_HOME",
        "PACER_PLUGIN_ID",
        "PACER_PLUGIN_PROTOCOL",
        "BUN_RUNTIME_TRANSPILER_CACHE_PATH",
        "PACER_CORE_ARGV",
    ];
    let mut out = Map::new();
    for key in ORDER {
        if let Some(value) = env.get(*key) {
            out.insert((*key).into(), Value::String(value.clone()));
        }
    }
    for (key, value) in env {
        if !ORDER.contains(&key.as_str()) {
            out.insert(key.clone(), Value::String(value.clone()));
        }
    }
    out
}

const HELLO_FEATURES: &[&str] = &[
    "chunkedResults",
    "httpBodyChunks",
    "fileWriteChunks",
    "plannerInstallTransactions",
    "policyObservations",
    "policyRedactionMetadata",
];

pub(crate) fn spawn_spec(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
) -> Result<Value, CoreError> {
    reg.with_entry(ctx, id, |entry, cfg, grant| {
        if !enabled(entry.state) {
            return Err(plugin_unavailable(
                id,
                entry.state,
                entry.error.as_deref(),
            ));
        }
        let manifest = entry
            .manifest
            .clone()
            .ok_or_else(|| plugin_unavailable(id, entry.state, entry.error.as_deref()))?;
        let config = if entry.bundled && id == "pacer-notify" {
            json!({ "platform": host_platform() })
        } else {
            plugin_config(cfg, id)
        };
        let grants: Vec<String> = if entry.bundled {
            manifest_caps(&manifest)
        } else {
            grant
                .map(|g| g.capabilities.clone())
                .unwrap_or_default()
        };
        let spec = spawn_argv_cwd_env(reg, ctx, id, entry)?;
        let env = ordered_env(&spec.env);
        Ok(json!({
            "argv": spec.argv,
            "cwd": spec.cwd,
            "env": env,
            "state": wire(entry.state),
            "nextStartAt": entry.next_start_at,
            "hello": {
                "protocol": PLUGIN_PROTOCOL_VERSION,
                "features": HELLO_FEATURES,
                "pacer": package_version(),
                "manifest": manifest,
                "config": config,
                "grants": grants,
            }
        }))
    })
}

struct SpawnShape {
    argv: Vec<String>,
    cwd: String,
    env: BTreeMap<String, String>,
}

fn spawn_argv_cwd_env(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
    entry: &InnerEntry,
) -> Result<SpawnShape, CoreError> {
    let mut env = BTreeMap::new();
    if let Some(path) = ctx.env.get("PATH") {
        env.insert("PATH".into(), path.clone());
    }
    env.insert("HOME".into(), ctx.home.to_string_lossy().into_owned());
    env.insert(
        "PACER_HOME".into(),
        ctx.pacer_home.to_string_lossy().into_owned(),
    );
    env.insert("PACER_PLUGIN_ID".into(), id.into());
    env.insert(
        "PACER_PLUGIN_PROTOCOL".into(),
        PLUGIN_PROTOCOL_VERSION.into(),
    );
    env.insert("BUN_RUNTIME_TRANSPILER_CACHE_PATH".into(), String::new());

    if entry.bundled {
        let row = reg.bundled_row(id);
        let mut bundled = bundled_spawn(reg, ctx, id, row)?;
        if let Some(raw) = bundled.env.remove("PACER_CORE_ARGV") {
            env.insert("PACER_CORE_ARGV".into(), raw);
        }
        return Ok(SpawnShape {
            argv: bundled.argv,
            cwd: bundled.cwd,
            env,
        });
    }
    let dir = entry
        .dir
        .as_ref()
        .ok_or_else(|| plugin_unavailable(id, entry.state, entry.error.as_deref()))?;
    let entry_name = entry
        .manifest
        .as_ref()
        .and_then(|m| m["entry"].as_str())
        .ok_or_else(|| plugin_unavailable(id, entry.state, entry.error.as_deref()))?;
    Ok(SpawnShape {
        argv: vec![dir.join(entry_name).to_string_lossy().into_owned()],
        cwd: dir.to_string_lossy().into_owned(),
        env,
    })
}

fn bundled_spawn(
    reg: &PluginRegistry,
    ctx: &Ctx,
    id: &str,
    row: Option<&BundledRow>,
) -> Result<SpawnShape, CoreError> {
    if let Some(row) = row
        && let BundledSpawn::Sibling(name) = row.spawn
    {
        if let Some(text) = sibling::refusal(name, reg.registry_env()) {
            return Err(CoreError::new(
                pacer_foundation::api::Code::PluginUnavailable,
                text,
            ));
        }
        let path = sibling::locate(name, reg.registry_env()).ok_or_else(|| {
            CoreError::new(
                pacer_foundation::api::Code::PluginUnavailable,
                format!("native executable {name} is not installed next to pacer-core"),
            )
        })?;
        return Ok(SpawnShape {
            argv: vec![path.to_string_lossy().into_owned()],
            cwd: ctx.home.to_string_lossy().into_owned(),
            env: BTreeMap::new(),
        });
    }
    let pacer_bin = ctx
        .env
        .get("PACER_BIN")
        .filter(|p| !p.is_empty())
        .cloned()
        .unwrap_or_else(|| reg.registry_env().pacer_exe.to_string_lossy().into_owned());
    Ok(SpawnShape {
        argv: vec![
            pacer_bin,
            "plugin".into(),
            "run".into(),
            id.into(),
        ],
        cwd: ctx.home.to_string_lossy().into_owned(),
        env: BTreeMap::new(),
    })
}

fn host_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        std::env::consts::OS
    }
}

fn manifest_caps(manifest: &Value) -> Vec<String> {
    manifest
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|caps| {
            caps.iter()
                .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
