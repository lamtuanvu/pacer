//! One error type for the process layer.

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("{0}")]
    Invalid(String),
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Os(#[from] nix::errno::Errno),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, ExecError>;

pub(crate) fn invalid(text: impl Into<String>) -> ExecError {
    ExecError::Invalid(text.into())
}
