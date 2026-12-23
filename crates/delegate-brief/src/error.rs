use crate::AdmissionError;
use pacer_store::StoreError;

impl From<StoreError> for AdmissionError {
    fn from(value: StoreError) -> Self {
        match value {
            StoreError::Conflict => Self::conflict("task changed"),
            other => Self(other.to_string()),
        }
    }
}
impl From<rusqlite::Error> for AdmissionError {
    fn from(value: rusqlite::Error) -> Self {
        Self(value.to_string())
    }
}
impl From<std::io::Error> for AdmissionError {
    fn from(value: std::io::Error) -> Self {
        Self(value.to_string())
    }
}
impl From<serde_json::Error> for AdmissionError {
    fn from(value: serde_json::Error) -> Self {
        Self(value.to_string())
    }
}

impl From<pacer_foundation::lock::LockError> for AdmissionError {
    fn from(value: pacer_foundation::lock::LockError) -> Self {
        Self(value.to_string())
    }
}
