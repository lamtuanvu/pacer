//! Native `config.set`. A planner change with `integrations: "install"` runs the front door's
//! installer (`planner_install`). `execution.backend orca` is written without probing whether
//! Orca is running: there is no native probe yet, so the readiness note is not produced.
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use pacer_config::{
    settings::{self, SetOptions},
    strategy::{load_strategy, strategy_path},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::files_search::executor_session;
use serde_json::Value;

/// What a user sees after choosing the Orca backend in a build with no Orca support: the setting
/// is saved, and Orca-backed runners are excluded (never silently run directly).
const ORCA_CORE_OFF: &str = "orca backend not available in this build; the setting is saved, but Orca-backed runners are excluded";

/// Per-process edits in flight, keyed like TypeScript `pendingEdits`.
static PENDING_EDITS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Holds one `pendingEdits` key and releases it on every exit, including unwinding.
struct PendingEdit(String);

impl PendingEdit {
    fn claim(key: String) -> Option<Self> {
        let mut edits = PENDING_EDITS.lock().unwrap_or_else(PoisonError::into_inner);
        // A refused claim must not construct a guard: dropping it would release the holder's key.
        if !edits.insert(key.clone()) {
            return None;
        }
        Some(Self(key))
    }
}

impl Drop for PendingEdit {
    fn drop(&mut self) {
        PENDING_EDITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

fn backend_env(ctx: &Ctx) -> Option<&str> {
    ctx.env
        .get("PACER_BACKEND")
        .map(String::as_str)
        .filter(|env| !env.is_empty())
}

fn write(
    ctx: &Ctx,
    path: &std::path::Path,
    name: &str,
    p: &Value,
) -> Result<Value, settings::SettingsError> {
    let key = p["key"].as_str().unwrap_or_default();
    let executor = key == "planner"
        && executor_session(ctx, &std::env::current_dir().unwrap_or_default(), || {
            load_strategy(&ctx.pacer_home)
                .ok()
                .and_then(|s| Some(s.get("providers")?.as_object()?.keys().cloned().collect()))
                .unwrap_or_default()
        });
    let options = SetOptions {
        terminal_presets_only: ctx
            .env
            .get("PACER_TERMINAL_PRESETS_ONLY")
            .is_some_and(|v| v == "1"),
        integrations: p["integrations"].as_str(),
        executor_session: executor,
        backend_env: backend_env(ctx),
    };
    settings::set_setting(path, name, key, &p["value"], options)
}

/// Validated params in; publishes the `config` change before releasing the edit key.
#[allow(clippy::result_large_err)]
pub(crate) fn config_set(ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
    let key = p["key"].as_str().unwrap_or_default();
    let (path, name) = strategy_path(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let Some(_edit) = PendingEdit::claim(format!("{}:{key}", path.display())) else {
        return Err(
            CoreError::new(Code::Conflict, "This setting is already being changed")
                .hint("Refresh and retry."),
        );
    };
    let installing = key == "planner" && p["integrations"] == "install";
    let before = installing
        .then(|| planner_install::Before::read(ctx, &path))
        .flatten();
    let mut result = write(ctx, &path, &name, p).map_err(super::config_writes::settings_error)?;
    if let Some(before) = before {
        planner_install::run(ctx, &path, &before)?;
    }
    // Match the TypeScript op handler: notes stay internal.
    if let Some(obj) = result.as_object_mut() {
        obj.remove("notes");
    }
    // Orca-backed runners are excluded in this build (decision 5): say so instead of leaving the
    // user to find out at launch. `warning` is a string, as the TypeScript result carried it.
    if p["key"] == "execution.backend"
        && p["value"] == "orca"
        && backend_env(ctx).is_none()
        && pacer_foundation::core_off::is_off()
    {
        result["warning"] = serde_json::json!(ORCA_CORE_OFF);
    }
    super::config_writes::publish(ctx, "config")?;
    Ok(result)
}

mod planner_install;
pub use planner_install::{PlannerInstall, with_planner_install};
#[cfg(test)]
mod tests;
