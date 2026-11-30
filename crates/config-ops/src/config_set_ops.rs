//! Native `config.set`: TypeScript `config.ts` `set` with native Orca readiness.
//!
//! The only residual is a *named exception*, not a generic forwarding predicate:
//! a changed planner with `integrations: "install"` still runs the TypeScript
//! planner-install subsystem (~2,400 LOC of plugin install SDK plus the bundled
//! `pacer-planners` plugin), tracked for the B6-11/S2 port. See
//! [`planner_install_exception`].
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use pacer_config::{
    settings::{self, PLANNER_INSTALL_FORWARDED, SetOptions},
    strategy::{load_strategy, strategy_path},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_lifecycle::files_search::executor_session;
use serde_json::{Value, json};

/// `ORCA_NOT_RUNNING` in TypeScript `src/core/config.ts`.
const ORCA_NOT_RUNNING: &str = "Orca isn't running; tasks run directly until it is.";
/// TypeScript races `backendReady` against 3 s and drops the timer on settle.
const ORCA_PROBE_DEADLINE: Duration = Duration::from_secs(3);
/// Session-scoped Orca variables the host capability strips before probing.
const ORCA_SESSION_KEYS: &[&str] = &[
    "ORCA_AGENT_SESSION_ID",
    "ORCA_AGENT_SESSION_ID_ENV",
    "ORCA_TERMINAL_HANDLE",
    "ORCA_PANE_KEY",
    "ORCA_TAB_ID",
    "ORCA_WORKTREE_ID",
    "ORCA_AGENT_LAUNCH_TOKEN",
];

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

/// Named exception: a *changed* planner with `integrations: "install"` needs the
/// TypeScript planner-install subsystem (journal, manifest, hook/AGENTS/SKILL
/// file transaction and rollback). It is not a general forwarding predicate:
/// refusals, `skip`, an unchanged planner and every other key stay native.
///
/// Tracked for B6-11 (install transaction) and S2 (extension calls); do not
/// widen this exception to other `config.set` inputs.
pub fn planner_install_exception(ctx: &Ctx, params: &Value) -> bool {
    let Ok(p) = super::config_params::parse("config.set", params.clone()) else {
        return false;
    };
    if p["key"].as_str() != Some("planner") || p["integrations"] != "install" {
        return false;
    }
    let Ok((path, name)) = strategy_path(&ctx.pacer_home) else {
        return false;
    };
    matches!(write(ctx, &path, &name, &p), Err(e) if e.message == PLANNER_INSTALL_FORWARDED)
}

/// Rust port of the underlying Orca probe behind TypeScript `executor.available`
/// (`plugins/pacer-exec-orca/index.ts` → `capability.orca.status`): `orca status
/// --json`, argv-only, with the same ready fields. Errors and timeouts mean not
/// ready; the caller races this against [`ORCA_PROBE_DEADLINE`].
async fn orca_available(ctx: &Ctx) -> bool {
    let probe = async {
        let mut command = tokio::process::Command::new("orca");
        command.args(["status", "--json"]).kill_on_drop(true);
        for (key, value) in &ctx.env {
            if !ORCA_SESSION_KEYS.contains(&key.as_str())
                && !key.starts_with("ORCA_AGENT_HOOK_")
                && !key.starts_with("ORCA_SESSION_")
            {
                command.env(key, value);
            }
        }
        let output = command.output().await.map_err(|_| ())?;
        let text = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim_start().starts_with("{\"_keepalive\""))
            .collect::<Vec<_>>()
            .join("\n");
        let reply: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        Ok::<bool, ()>(
            reply["ok"] == true
                && reply["result"]["runtime"]["state"] == "ready"
                && reply["result"]["runtime"]["reachable"] == true,
        )
    };
    tokio::time::timeout(ORCA_PROBE_DEADLINE, probe)
        .await
        .unwrap_or(Ok(false))
        .unwrap_or(false)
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
/// Orca readiness is probed after the write and after the key is released, as in
/// TypeScript `set`: a slow probe never holds the `pendingEdits` guard.
#[allow(clippy::result_large_err)]
pub(crate) async fn config_set(ctx: &Ctx, p: &Value) -> Result<Value, CoreError> {
    let key = p["key"].as_str().unwrap_or_default();
    let (path, name) = strategy_path(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let Some(edit) = PendingEdit::claim(format!("{}:{key}", path.display())) else {
        return Err(
            CoreError::new(Code::Conflict, "This setting is already being changed")
                .hint("Refresh and retry."),
        );
    };
    let mut result = write(ctx, &path, &name, p).map_err(|e| {
        // The exception saw an unchanged planner; the strategy changed since.
        if e.message == PLANNER_INSTALL_FORWARDED {
            CoreError::new(Code::Conflict, "Strategy changed during edit")
                .hint("Refresh and retry.")
        } else {
            super::config_writes::settings_error(e)
        }
    })?;
    // Match the TypeScript op handler: notes stay internal.
    if let Some(obj) = result.as_object_mut() {
        obj.remove("notes");
    }
    super::config_writes::publish(ctx, "config")?;
    drop(edit);
    // `PACER_BACKEND` overrides the saved setting: TypeScript skips the probe
    // and returns only its override hint (added by `settings::set_setting`).
    if key == "execution.backend" && p["value"] == "orca" && backend_env(ctx).is_none() {
        if !orca_available(ctx).await {
            if let Some(obj) = result.as_object_mut() {
                obj.insert("warning".into(), json!(ORCA_NOT_RUNNING));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests;
