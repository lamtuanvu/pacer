//! Native host answers for Core-sealed plugin calls (B0c-4).

mod secrets;
mod staging;

pub use secrets::{reply_provider, secrets_resolve};
pub use staging::ResultStaging;

use crate::PluginRegistry;
use base64::Engine;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_machine_ops::machine_identity::{Env, audit_refused_signature, sign_for};
use pacer_plugin_runtime::{AnswerFuture, HostAnswers, SealedFailure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(test)]
mod tests;

fn capability_denied(message: impl Into<String>) -> SealedFailure {
    json!({
        "code": -32000,
        "message": message.into(),
        "data": {"code": "capability_denied"}
    })
}

fn invalid_input(message: impl Into<String>) -> SealedFailure {
    json!({
        "code": -32000,
        "message": message.into(),
        "data": {"code": "invalid_input"}
    })
}

fn core_error(error: CoreError) -> SealedFailure {
    let code = match error.code {
        Code::InvalidInput => "invalid_input",
        Code::CapabilityDenied => "capability_denied",
        _ => "capability_denied",
    };
    json!({
        "code": -32000,
        "message": error.message,
        "data": {"code": code}
    })
}

pub struct CallAnswers {
    ctx: Ctx,
    plugin_id: String,
    manifest: Value,
    registry: Arc<PluginRegistry>,
    sealed_methods: HashSet<String>,
    staging: Mutex<Option<ResultStaging>>,
}

impl CallAnswers {
    pub fn new(
        ctx: Ctx,
        plugin_id: impl Into<String>,
        manifest: Value,
        registry: Arc<PluginRegistry>,
        sealed_methods: HashSet<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            plugin_id: plugin_id.into(),
            manifest,
            registry,
            sealed_methods,
            staging: Mutex::new(None),
        })
    }

    fn declared_scopes(&self, capability: &str) -> Vec<String> {
        self.manifest
            .get("capabilities")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("name").and_then(Value::as_str) == Some(capability))
            .flat_map(|entry| {
                entry
                    .get("scopes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
            })
            .collect()
    }

    fn answer_identity_sign(&self, params: &Value) -> Result<Value, SealedFailure> {
        let purpose = params
            .get("purpose")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let payload_b64 = params
            .get("payload")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let scopes = self.declared_scopes("identity.sign");
        if !self.manifest["capabilities"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["name"] == "identity.sign"))
        {
            let _ = audit_refused_signature(
                &self.ctx,
                &self.plugin_id,
                purpose,
                "capability not declared",
            );
            return Err(capability_denied(format!(
                "plugin {} did not declare identity.sign",
                self.plugin_id
            )));
        }
        if !scopes.iter().any(|scope| scope == purpose) {
            let _ = audit_refused_signature(
                &self.ctx,
                &self.plugin_id,
                purpose,
                "purpose not declared",
            );
            return Err(capability_denied(format!(
                "identity.sign purpose {purpose} is not declared in the manifest"
            )));
        }
        let payload = base64::engine::general_purpose::STANDARD
            .decode(payload_b64)
            .map_err(|_| invalid_input("invalid request"))?;
        let env = Env::system();
        let signed =
            sign_for(&self.ctx, &env, &self.plugin_id, purpose, &payload).map_err(core_error)?;
        Ok(json!({
            "signature": base64::engine::general_purpose::STANDARD.encode(&signed.signature),
            "machineId": signed.machine_id,
        }))
    }

    fn answer_secrets(&self, params: &Value) -> Result<Value, SealedFailure> {
        let secret_ref = params
            .get("ref")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_input("invalid request"))?;
        let value = secrets_resolve(&self.ctx, &self.registry, &self.plugin_id, secret_ref)
            .map_err(core_error)?;
        Ok(json!({"value": value}))
    }

    fn answer_chunk(&self, params: &Value) -> Result<Value, SealedFailure> {
        let offset = params
            .get("offset")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid_input("malformed result chunk"))?;
        let base64 = params
            .get("base64")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_input("malformed result chunk"))?;
        let mut guard = self
            .staging
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if guard.is_none() {
            *guard = Some(ResultStaging::new().map_err(core_error)?);
        }
        if let Some(staging) = guard.as_mut() {
            staging.stage(offset, base64).map_err(core_error)
        } else {
            Err(invalid_input("result staging is unavailable"))
        }
    }
}

impl HostAnswers for CallAnswers {
    fn answer<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        _deadline: Instant,
    ) -> AnswerFuture<'a> {
        let not_served = !self.sealed_methods.contains(method);
        Box::pin(async move {
            if method == "capability.identity.sign" {
                return self.answer_identity_sign(&params);
            }
            if method == "capability.secrets.resolve" {
                if not_served && !self.sealed_methods.contains("capability.secrets.resolve") {
                    return Err(capability_denied(format!(
                        "{method} is not served by Core for this call"
                    )));
                }
                return self.answer_secrets(&params);
            }
            if method == "$/resultChunk" {
                if not_served {
                    return Err(capability_denied(format!(
                        "{method} is not served by Core for this call"
                    )));
                }
                return self.answer_chunk(&params);
            }
            if not_served {
                return Err(capability_denied(format!(
                    "{method} is not served by Core for this call"
                )));
            }
            Err(capability_denied(format!(
                "{method} is not served by Core for this call"
            )))
        })
    }
}
