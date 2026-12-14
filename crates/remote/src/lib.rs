//! Remote host management. The service owns edits and jobs; SSH stays in pacer-ssh.
#![allow(clippy::result_large_err)]
mod reads;
use pacer_foundation::api::{Code, CoreError};
pub use reads::{get, list, parts, set};
fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::InvalidInput, message)
}

mod effects;
pub use effects::{check, check_with, clean, configured, confirm_setup};

mod jobs;
pub use jobs::call;

/// Terminal commands come from the same validated in-process SSH capability.
pub fn terminal_argv(
    ctx: &pacer_foundation::Ctx,
    alias: &str,
    builtin: bool,
) -> Result<Vec<String>, CoreError> {
    use pacer_ssh::management::HostRunner;
    let host = configured(ctx, alias)?;
    let target = pacer_ssh::HostTarget::new(alias, host["ssh"].as_str().unwrap_or(alias))
        .map_err(|_| invalid("invalid SSH target"))?;
    Ok(pacer_ssh::management::ManagementHost::new(ctx).terminal_argv(&target, builtin))
}

mod usage;
