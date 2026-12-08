//! Core-off: which delivery slice owns an operation, and the typed `unavailable`
//! answer for an operation whose slice has not landed yet.
use pacer_foundation::api::{Code, CoreError};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::OnceLock};

fn slices() -> &'static HashMap<String, String> {
    static SLICES: OnceLock<HashMap<String, String>> = OnceLock::new();
    SLICES.get_or_init(|| {
        serde_json::from_str(include_str!("../op_slices.json")).unwrap_or_else(|error| {
            // A malformed checked-in table is a build defect, not a runtime condition.
            panic!("invalid op_slices.json: {error}")
        })
    })
}

/// The slice that owns `op` (`S1`..`S7`, `meta` or `unplaced`); `None` for a name outside the catalog.
pub(crate) fn slice_of(op: &str) -> Option<&'static str> {
    slices().get(op).map(String::as_str)
}

/// `<op> is not available in this build yet`, with `data.slice` when the slice is known.
pub(crate) fn unavailable(op: &str) -> CoreError {
    let mut error = CoreError::new(
        Code::Unavailable,
        format!("{op} is not available in this build yet"),
    );
    if let Some(slice) = slice_of(op) {
        let mut data = Map::new();
        data.insert("slice".into(), Value::String(slice.into()));
        error = error.data(data);
    }
    error
}

/// `unavailable` with its own text, for an operation that exists but waits on a later slice's
/// data. `data.slice` names the slice that owns the operation.
pub(crate) fn unavailable_until(op: &str, message: impl Into<String>) -> CoreError {
    let mut error = CoreError::new(Code::Unavailable, message);
    if let Some(slice) = slice_of(op) {
        let mut data = Map::new();
        data.insert("slice".into(), Value::String(slice.into()));
        error = error.data(data);
    }
    error
}

/// The JSON-RPC error object for [`unavailable`]. Unlike [`CoreError::rpc`] it carries `data.slice`.
pub(crate) fn unavailable_rpc(op: &str) -> Value {
    let error = unavailable(op);
    let mut data = json!({"code": error.code});
    if let Some(slice) = slice_of(op) {
        data["slice"] = json!(slice);
    }
    json!({"code": -32000, "message": error.message, "data": data})
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLICES: [&str; 7] = ["S1", "S2", "S3", "S4", "S5", "S6", "S7"];

    #[test]
    fn every_catalog_op_has_a_slice() {
        let catalog: serde_json::Map<String, Value> =
            serde_json::from_str(include_str!("../op_catalog.json")).unwrap_or_default();
        assert!(!catalog.is_empty());
        for name in catalog.keys() {
            let slice = slice_of(name);
            assert!(slice.is_some(), "{name} has no slice");
            assert!(
                slice.is_some_and(|s| s == "meta" || SLICES.contains(&s)),
                "{name} is in `{slice:?}`, which is not a delivery slice"
            );
        }
        assert_eq!(slices().len(), catalog.len());
    }

    #[test]
    fn unavailable_names_the_slice() {
        let error = unavailable("task.delegate");
        assert_eq!(error.code, Code::Unavailable);
        assert_eq!(
            error.message,
            "task.delegate is not available in this build yet"
        );
        assert_eq!(error.body()["error"]["data"]["slice"], "S1");
        assert_eq!(unavailable_rpc("host.list")["data"]["slice"], "S5");
        assert!(unavailable("nope.nope").data.is_none());
    }
}
