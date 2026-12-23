use pacer_lifecycle::AdmissionError;

/// Why a drain tick stopped before it finished. Held and refused tasks are not errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DrainError {
    /// The store, a lock or a lease failed.
    #[error("{0}")]
    Store(String),
    /// The launcher failed; the task is queued again.
    #[error("launching {task} failed: {message}")]
    Launch { task: String, message: String },
}

impl From<AdmissionError> for DrainError {
    fn from(error: AdmissionError) -> Self {
        Self::Store(error.0)
    }
}

impl From<rusqlite::Error> for DrainError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<pacer_store::StoreError> for DrainError {
    fn from(error: pacer_store::StoreError) -> Self {
        Self::Store(error.to_string())
    }
}
