//! Errors carry fixed text only. No variant holds a key, a key's bytes, a
//! subprocess message or argv (SEC-2).

use std::path::PathBuf;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EndpointError {
    #[error("invalid endpoint name")]
    InvalidName,
    #[error("invalid endpoint key source")]
    InvalidSource,
    #[error("endpoint key must not be empty")]
    EmptyKey,
    #[error("environment keys must be managed in the environment")]
    EnvKeyNotWritable,
    #[error("endpoint keychain operation failed")]
    Keychain,
    #[error("the macOS keychain tool is not available on this machine")]
    KeychainUnavailable,
    #[error("endpoint key file write failed")]
    KeyFileWrite,
    #[error("endpoint key file read failed")]
    KeyFileRead,
    #[error("endpoint key file deletion failed")]
    KeyFileDelete,
    #[error("endpoint key file {} has mode {mode:04o}; run `chmod 600 {}`", .path.display(), .path.display())]
    KeyFileMode { path: PathBuf, mode: u32 },
    #[error("endpoint key file {} must be a regular file owned by you, not a link", .path.display())]
    KeyFileKind { path: PathBuf },
    #[error("endpoint key file {} is larger than 64 KiB", .path.display())]
    KeyFileTooLarge { path: PathBuf },
    #[error("directory {} must not be writable by others; run `chmod 700 {}`", .path.display(), .path.display())]
    KeyDirMode { path: PathBuf },
    #[error("the key for endpoint {0} is missing")]
    KeyMissing(String),
    #[error("endpoint state read failed")]
    StateRead,
    #[error("endpoint state write failed")]
    StateWrite,
    #[error("the strategy could not be read")]
    Strategy,
    #[error("endpoint {0} has no managed connection")]
    NoConnection(String),
    #[error("the opencode config could not be written")]
    ConfigWrite,
    #[error("another writer holds the endpoint lock")]
    Locked,
}

pub type Result<T> = std::result::Result<T, EndpointError>;
