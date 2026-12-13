//! Native setup checklist, bounded health gate and first delegation.
#![allow(clippy::result_large_err)]
pub mod diagnostic_summary;
pub mod doctor_ops;
pub mod facts;
pub mod policy;
pub mod setup_checklist;
pub mod setup_gate;
pub mod setup_ops;

use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value};
pub(crate) fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}
pub(crate) fn type_name(value: Option<&Value>) -> &'static str {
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
pub(crate) fn params_object(value: &Value) -> Result<Map<String, Value>, CoreError> {
    match value {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map.clone()),
        other => Err(invalid(format!(
            "params: Invalid input: expected object, received {}",
            type_name(Some(other))
        ))),
    }
}

pub mod onboarding;
