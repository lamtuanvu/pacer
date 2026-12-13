//! OpenCode sign-ins and configured providers (`signedInProviders` and
//! `configProviders` in `src/endpoints/detect.ts`). Only provider ids and
//! display names are read; connection ids, methods and options (which may hold
//! keys) never are.
use crate::discover::{CoreProcess, run_program};
use serde_json::Value;
use std::{path::Path, time::Duration};

/// `(id, name)` of a provider.
pub type Provider = (String, String);

const AUTH_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const AUTH_LIST_CAP: usize = 1 << 20;

/// `opencode auth list`: `None` when OpenCode could not list sign-ins (not
/// installed, failed, timed out or answered something else), never "no sign-ins".
pub async fn signed_in_providers(process: &CoreProcess) -> Option<Vec<Provider>> {
    let stdout = run_program(
        process,
        &[
            "opencode",
            "auth",
            "list",
            "--standalone",
            "--format",
            "json",
        ],
        AUTH_LIST_TIMEOUT,
        AUTH_LIST_CAP,
    )
    .await?;
    let list: Value = serde_json::from_slice(&stdout).ok()?;
    Some(
        list.as_array()?
            .iter()
            .filter_map(|p| {
                let id = p.get("id")?.as_str()?;
                Some((id.into(), p["name"].as_str().unwrap_or(id).into()))
            })
            .collect(),
    )
}

/// The providers of the user's OpenCode config (`opencode.jsonc`, else
/// `opencode.json`, under `$XDG_CONFIG_HOME` or `~/.config`).
#[must_use]
pub fn config_providers(home: &Path, xdg_config_home: Option<&str>) -> Vec<Provider> {
    let dir = xdg_config_home
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".config"), Into::into)
        .join("opencode");
    let jsonc = dir.join("opencode.jsonc");
    let path = if jsonc.exists() {
        jsonc
    } else {
        dir.join("opencode.json")
    };
    let Some(config) = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return vec![];
    };
    config["provider"]
        .as_object()
        .map(|providers| {
            providers
                .iter()
                .map(|(id, p)| (id.clone(), p["name"].as_str().unwrap_or(id).into()))
                .collect()
        })
        .unwrap_or_default()
}
