//! `pacer-delegate-brief` (layer 3): the contract of a delegated brief. It parses and validates what a
//! caller asks for as TypeScript does (`src/tasks/create.ts`, JavaScript strings and numbers included)
//! and builds the work node a brief asks for. No store access; [`AdmissionError`] is the refusal every
//! admission step answers with.
mod brief;
mod error;
mod json;
mod lineage;
mod schema;
pub mod semantics;

pub use brief::{AdmissionError, ExecutorResolution, ValidationContext, valid_base};
pub use json::{AdmissionString, AdmissionValue};
pub use lineage::work_node;

/// Existing UTF-8 callers retain the serde_json API. JSON callers should use
/// `parse_delegate_brief_json` to preserve unpaired UTF-16 code units.
pub fn parse_delegate_brief(
    raw: &serde_json::Value,
    default_repo: &str,
) -> Result<serde_json::Value, AdmissionError> {
    let parsed = brief::parse_delegate_value(&raw.clone().into(), default_repo)?;
    serde_json::from_str(&parsed.to_json()).map_err(|e| AdmissionError(e.to_string()))
}

pub fn parse_delegate_brief_json(
    raw: &str,
    default_repo: &str,
) -> Result<AdmissionValue, AdmissionError> {
    brief::parse_delegate_value(&json::Value::parse(raw)?, default_repo).map(AdmissionValue)
}

pub fn validate_input(
    input: &serde_json::Value,
    repo_validated: bool,
    context: &ValidationContext<'_>,
) -> Vec<String> {
    brief::validate_value(&input.clone().into(), repo_validated, context)
        .into_iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn validate_input_json(
    input: &str,
    repo_validated: bool,
    context: &ValidationContext<'_>,
) -> Result<Vec<AdmissionString>, AdmissionError> {
    Ok(brief::validate_value(
        &json::Value::parse(input)?,
        repo_validated,
        context,
    ))
}
