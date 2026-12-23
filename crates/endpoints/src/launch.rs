//! Writing `opencode/opencode.json` and building the launch environment
//! (`plugins/pacer-endpoints/launch-env.ts`, `src/plugins/endpoint-adapter.ts`).
//!
//! Rendering is single-writer: a cross-process lock around load, render and
//! atomic write, and the strategy is read inside the lock, so the file always
//! reflects the newest strategy and is never torn.

use crate::error::{EndpointError, Result};
use crate::keys::KeyStore;
use crate::render::{EndpointAccount, project_accounts, render_opencode_config};
use crate::secret::Secret;
use crate::source::key_env_name;
use pacer_foundation::Ctx;
use pacer_foundation::lock::{LockOptions, with_lock};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG";

pub fn config_path(ctx: &Ctx) -> PathBuf {
    ctx.pacer_home.join("opencode").join("opencode.json")
}

/// What a launch adds to the agent's environment. `env` is plain; `secrets`
/// (names `PACER_KEY_*`) go only on the secrets pipe (fd 3), never into argv,
/// `launch.json` or the plain environment record.
#[derive(Debug)]
pub struct LaunchEnv {
    pub env: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, Secret>,
}

impl LaunchEnv {
    /// Names only, safe to log.
    pub fn secret_names(&self) -> Vec<&str> {
        self.secrets.keys().map(String::as_str).collect()
    }
    /// The map the secrets frame encodes. Hand it straight to the frame writer.
    pub fn secrets_for_frame(&self) -> BTreeMap<String, String> {
        self.secrets
            .iter()
            .map(|(k, v)| (k.clone(), v.expose().to_owned()))
            .collect()
    }
}

/// The `opencode.json` pacer writes for `accounts`.
pub(crate) fn render_text(accounts: &[EndpointAccount]) -> Result<String> {
    let mut text = serde_json::to_string_pretty(&render_opencode_config(accounts))
        .map_err(|_| EndpointError::ConfigWrite)?;
    text.push('\n');
    Ok(text)
}

fn render_locked(ctx: &Ctx) -> Result<Vec<EndpointAccount>> {
    let strategy = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .map_err(|_| EndpointError::Strategy)?;
    let accounts = project_accounts(&strategy["accounts"]);
    let text = render_text(&accounts)?;
    pacer_foundation::fsutil::write_private(&config_path(ctx), text.as_bytes())
        .map_err(|_| EndpointError::ConfigWrite)?;
    Ok(accounts)
}

/// Re-render `opencode.json` from the current strategy. Called after account
/// and runner writes. Returns the managed connections that were rendered.
pub fn sync_config(ctx: &Ctx) -> Result<Vec<EndpointAccount>> {
    with_lock(ctx, "opencode-config", LockOptions::default(), || {
        render_locked(ctx)
    })
    .map_err(|_| EndpointError::Locked)?
}

/// Render, then return the launch settings for `account` (`None` for a launch
/// that uses no endpoint). The key is resolved here, at launch, and an absent
/// key fails the launch rather than starting an agent without it.
pub fn launch_env(ctx: &Ctx, keys: &KeyStore, account: Option<&str>) -> Result<LaunchEnv> {
    let accounts = sync_config(ctx)?;
    let mut env = BTreeMap::new();
    env.insert(
        OPENCODE_CONFIG_ENV.to_owned(),
        config_path(ctx).display().to_string(),
    );
    let mut secrets = BTreeMap::new();
    if let Some(name) = account {
        let found = accounts
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| EndpointError::NoConnection(name.to_owned()))?;
        if found.has_key_ref() {
            let key = keys
                .read(name, &found.key)?
                .ok_or_else(|| EndpointError::KeyMissing(name.to_owned()))?;
            secrets.insert(key_env_name(name), key);
        }
    }
    Ok(LaunchEnv { env, secrets })
}
