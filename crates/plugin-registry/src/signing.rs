//! `capability.identity.sign` for outside plugins, as the TypeScript host serves it
//! (`answerCapability` in `src/plugins/host.ts`): a declared and granted capability, a purpose
//! the manifest lists in its scopes, the machine key, and the host-owned identity audit log.
//!
//! The plugin chooses the purpose (from its declared scopes) and the payload; the host fixes the
//! plugin id inside the signed message, so a signature never verifies for another plugin, and
//! the key never leaves the host. Every refusal here is audited by the caller (`session.rs`).

use base64::{Engine, engine::general_purpose::STANDARD};
use pacer_foundation::Ctx;
use pacer_machine_ops::machine_identity::{self, Env};
use serde_json::{Value, json};

const MAX_PAYLOAD_TEXT: usize = 87_384;
const COPIED_HOME: &str = "This home looks copied from another machine, so pacer will not sign with its key. Run pacer machine rotate --yes to give it its own identity.";

/// A well-formed request: the purpose and the decoded payload.
pub(crate) struct Request {
    pub purpose: String,
    pub payload: Vec<u8>,
}

/// `^[a-z0-9][a-z0-9-]{1,63}$`
pub(crate) fn valid_purpose(text: &str) -> bool {
    let bytes = text.as_bytes();
    (2..=64).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn kind(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// The schema's issues (`<path>: <message>` joined by "; ", as TypeScript words them) or the
/// request. Unknown keys are ignored, as the schema strips them.
pub(crate) fn parse(params: &Value) -> Result<Request, String> {
    let empty = serde_json::Map::new();
    let object = match params {
        Value::Object(object) => object,
        Value::Null => &empty,
        other => {
            return Err(format!(
                "params: Invalid input: expected object, received {}",
                kind(Some(other))
            ));
        }
    };
    let mut issues = Vec::new();
    let purpose = match object.get("purpose") {
        Some(Value::String(text)) if valid_purpose(text) => Some(text.clone()),
        Some(Value::String(_)) => {
            issues.push(
                "purpose: Invalid string: must match pattern /^[a-z0-9][a-z0-9-]{1,63}$/"
                    .to_owned(),
            );
            None
        }
        other => {
            issues.push(format!(
                "purpose: Invalid input: expected string, received {}",
                kind(other)
            ));
            None
        }
    };
    let payload = match object.get("payload") {
        Some(Value::String(text)) => {
            let shape = text
                .trim_end_matches('=')
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
                && text.len() - text.trim_end_matches('=').len() <= 2;
            let decoded = STANDARD.decode(text).ok();
            let canonical = decoded
                .as_ref()
                .is_some_and(|b| &STANDARD.encode(b) == text);
            if text.len() > MAX_PAYLOAD_TEXT {
                issues.push(format!(
                    "payload: Too big: expected string to have <={MAX_PAYLOAD_TEXT} characters"
                ));
            }
            if !shape {
                issues.push("payload: payload is base64".to_owned());
            }
            if !canonical {
                issues.push("payload: payload is canonical base64".to_owned());
            }
            decoded.filter(|_| issues.is_empty())
        }
        other => {
            issues.push(format!(
                "payload: Invalid input: expected string, received {}",
                kind(other)
            ));
            None
        }
    };
    match (purpose, payload) {
        (Some(purpose), Some(payload)) if issues.is_empty() => Ok(Request { purpose, payload }),
        _ => Err(issues.join("; ")),
    }
}

/// The purpose as the audit log records a request that failed validation: at most 64 characters
/// when the plugin sent a string, else none.
pub(crate) fn audited_purpose(params: &Value) -> String {
    params
        .get("purpose")
        .and_then(Value::as_str)
        .map(|text| text.chars().take(64).collect())
        .unwrap_or_default()
}

/// Sign under the machine key. `Err` is `(code, message)`; `true` marks a refusal the activity
/// log records (the machine-key audit has already recorded it).
pub(crate) fn sign(
    ctx: &Ctx,
    plugin: &str,
    request: &Request,
) -> Result<Value, (&'static str, String, bool)> {
    match machine_identity::sign(
        ctx,
        &Env::system(),
        plugin,
        &request.purpose,
        &request.payload,
    ) {
        Ok(signed) => Ok(json!({
            "signature": STANDARD.encode(&signed.signature),
            "machineId": signed.machine_id,
        })),
        // Maintainer decision 2026-10-29 (SEC-15): a copied home signs nothing until rotated.
        Err(error) if error.message.starts_with("This home looks copied") => {
            Err(("capability_denied", COPIED_HOME.to_owned(), true))
        }
        Err(error) => Err(("invalid_input", error.message, false)),
    }
}
