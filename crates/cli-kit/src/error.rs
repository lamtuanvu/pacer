//! Errors a command reports. A `CliError` carries the protocol code so the row's exit map can
//! turn it into the exit code that verb returns today.
use pacer_foundation::api::{Code, CoreError};

#[derive(Debug, Clone)]
pub struct CliError {
    pub code: Code,
    pub message: String,
    pub hint: Option<String>,
    /// An exit code that overrides the verb's map, for errors the client itself raises.
    pub exit: Option<i32>,
    /// Not an error: the command is for the core, which answers it. Set before any output.
    pub pass_to_core: bool,
}

impl CliError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            hint: None,
            exit: None,
            pass_to_core: false,
        }
    }
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    pub fn pass_to_core() -> Self {
        let mut error = Self::new(Code::Internal, "handed to the core");
        error.pass_to_core = true;
        error
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidInput, message)
    }
}

impl From<CoreError> for CliError {
    fn from(error: CoreError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            hint: error.hint,
            exit: None,
            pass_to_core: false,
        }
    }
}

pub fn code_name(code: Code) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "internal".into())
}

pub fn code_from_name(name: &str) -> Code {
    const ALL: [Code; 16] = [
        Code::UnknownOp,
        Code::UnknownTask,
        Code::InvalidInput,
        Code::UnknownExecutor,
        Code::Conflict,
        Code::NotAllowed,
        Code::NotFound,
        Code::TooLarge,
        Code::Internal,
        Code::Unavailable,
        Code::RateLimited,
        Code::PluginTimeout,
        Code::PluginUnavailable,
        Code::PluginRefused,
        Code::CapabilityDenied,
        Code::UnknownPlugin,
    ];
    ALL.into_iter()
        .find(|code| code_name(*code) == name)
        .unwrap_or(Code::Internal)
}
