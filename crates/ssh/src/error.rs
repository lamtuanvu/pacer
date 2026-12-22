use std::fmt;

/// Why a remote call did not produce a result. `Display` is the text a caller may show.
#[derive(Debug)]
pub enum SshError {
    /// A value failed its shape check; no process was started.
    Invalid(String),
    /// `ssh` itself failed (exit 255): the host could not be reached or authenticated.
    ConnectionFailed,
    /// The remote program did not print the payload frame (login-shell output only).
    NoPayload,
    /// Output or a download went past its bound.
    TooLarge(String),
    /// A mutating script did not reach its completion marker.
    Incomplete,
    /// A fetched bundle failed local verification.
    Bundle(String),
    /// The deadline passed.
    Timeout,
    /// A local process or file operation failed.
    Io(String),
    /// A bundled plugin that serves the operation is off, or the strategy file cannot be read.
    Unavailable(String),
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SshError::Invalid(why) => write!(f, "invalid input: {why}"),
            SshError::ConnectionFailed => f.write_str("connection failed"),
            SshError::NoPayload => f.write_str("remote output had no payload frame"),
            SshError::TooLarge(what) => write!(f, "too large: {what}"),
            SshError::Incomplete => f.write_str("remote script did not complete"),
            SshError::Bundle(why) => write!(f, "bundle refused: {why}"),
            SshError::Timeout => f.write_str("timed out"),
            SshError::Io(why) => write!(f, "io: {why}"),
            SshError::Unavailable(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SshError {}

impl From<std::io::Error> for SshError {
    fn from(e: std::io::Error) -> Self {
        SshError::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, SshError>;

pub(crate) fn invalid<T>(why: &str) -> Result<T> {
    Err(SshError::Invalid(why.to_owned()))
}
