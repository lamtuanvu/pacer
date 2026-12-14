//! How a call to a plugin fails, and the public error each failure becomes.

use pacer_foundation::api::{Code, CoreError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// No such plugin folder.
    Unknown(String),
    /// The plugin is refused (manifest, handshake) and is not run.
    Refused(String),
    /// Not running and cannot answer now: disabled, no grant, failing, crashed, no service.
    Unavailable(String),
    /// The call passed its deadline; the plugin was sent `$/cancel`.
    Timeout(String),
}

impl CallError {
    pub fn message(&self) -> &str {
        match self {
            Self::Unknown(m) | Self::Refused(m) | Self::Unavailable(m) | Self::Timeout(m) => m,
        }
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CallError {}

impl From<CallError> for CoreError {
    fn from(error: CallError) -> Self {
        let code = match &error {
            CallError::Unknown(_) => Code::UnknownPlugin,
            CallError::Refused(_) => Code::PluginRefused,
            CallError::Unavailable(_) => Code::PluginUnavailable,
            CallError::Timeout(_) => Code::PluginTimeout,
        };
        CoreError::new(code, error.message().to_owned())
    }
}
