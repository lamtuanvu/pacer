//! `capability.secrets.resolve` for the assistant account key.

use crate::PluginRegistry;
use pacer_config::strategy::load_strategy;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_store::{StoreError, TaskStore, assistant};
use serde_json::Value;
use std::{fs, process::Command};

const ASSISTANT_LEGACY: &str = "pacer-assistant";

fn denied(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::CapabilityDenied, message.into())
}

fn assistant_backend(manifest: &Value) -> &str {
    manifest
        .pointer("/contributes/assistant/backend")
        .and_then(Value::as_str)
        .filter(|backend| *backend == "executor")
        .unwrap_or("pacer")
}

fn reply_serves(manifest: &Value) -> bool {
    manifest
        .pointer("/contributes/assistant/reply")
        .is_some_and(|reply| reply == true || reply.as_str() == Some("true"))
}

pub fn reply_provider(reg: &PluginRegistry, ctx: &Ctx, backend: &str) -> Option<String> {
    reg.find(ctx, "assistant", |manifest| {
        reply_serves(manifest) && assistant_backend(manifest) == backend
    })
    .ok()
    .flatten()
}

fn with_db<T>(
    ctx: &Ctx,
    read: impl FnOnce(&mut TaskStore) -> Result<T, StoreError>,
) -> Result<T, CoreError> {
    let mut store = TaskStore::open(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    read(&mut store).map_err(|error| CoreError::new(Code::Internal, error.to_string()))
}

fn read_key(ctx: &Ctx, name: &str, source: &str) -> Result<Option<String>, CoreError> {
    if source == "none" {
        return Ok(None);
    }
    if let Some(var) = source.strip_prefix("env:") {
        return Ok(ctx.env.get(var).cloned().filter(|value| !value.is_empty()));
    }
    if source == "keychain" {
        let mut command = Command::new("security");
        command.args([
            "find-generic-password",
            "-s",
            "pacer",
            "-a",
            &format!("endpoint/{name}"),
            "-w",
        ]);
        if let Some(path) = ctx.env.get("PATH") {
            command.env("PATH", path);
        }
        let output = command
            .output()
            .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
        if output.status.code() == Some(44) {
            return Ok(None);
        }
        if !output.status.success() {
            return Err(CoreError::new(
                Code::Internal,
                "endpoint keychain operation failed",
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned();
        return Ok((!text.is_empty()).then_some(text));
    }
    if source == "file" {
        let path = ctx.pacer_home.join("secrets").join(format!("{name}.key"));
        return match fs::read_to_string(&path) {
            Ok(text) => Ok((!text.is_empty()).then_some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(CoreError::new(
                Code::Internal,
                "endpoint key file read failed",
            )),
        };
    }
    Err(CoreError::new(
        Code::Internal,
        "invalid endpoint key source",
    ))
}

/// Resolve one secret ref for an assistant-class plugin.
pub fn secrets_resolve(
    ctx: &Ctx,
    reg: &PluginRegistry,
    plugin_id: &str,
    secret_ref: &str,
) -> Result<Option<String>, CoreError> {
    let pacer_reply = reply_provider(reg, ctx, "pacer");
    if plugin_id != ASSISTANT_LEGACY && plugin_id != pacer_reply.as_deref().unwrap_or("") {
        return Err(denied(format!(
            "plugin {plugin_id} may not resolve assistant secrets"
        )));
    }
    let settings = with_db(ctx, |store| {
        assistant::read_settings(assistant::database(store)?)
    })?
    .ok_or_else(|| denied("stored assistant settings require the TypeScript schema"))?;
    let Some(account) = settings.account else {
        return Err(denied("That secret is not the assistant's account key."));
    };
    let allowed = [
        &format!("endpoint:{account}"),
        &format!("endpoint/{account}"),
    ];
    if !allowed.iter().any(|item| *item == secret_ref) {
        return Err(denied("That secret is not the assistant's account key."));
    }
    let strategy = load_strategy(&ctx.pacer_home)
        .map_err(|error| CoreError::new(Code::Internal, error.to_string()))?;
    let connection = strategy
        .pointer(&format!("/accounts/{account}/connection"))
        .ok_or_else(|| denied("The assistant's account is not an endpoint."))?;
    let key_source = connection
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| denied("The assistant's account is not an endpoint."))?;
    read_key(ctx, &account, key_source)
}
