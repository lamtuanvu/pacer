//! The `claude` argv (design §3.6). No prompt in argv: the turn is a `user`
//! message on stdin.

use crate::program::is_argv_token;
use pacer_exec::driver::{AdapterError, SessionSpec};

/// The autonomous profile's mode: the same as today's
/// `--dangerously-skip-permissions` (permission-modes doc). Since 2.1.302 `-p`
/// starts in a manual mode, so the driver always sets it.
pub const PERMISSION_MODE: &str = "bypassPermissions";

/// `claude -p --input-format stream-json --output-format stream-json --verbose
/// --permission-prompt-tool stdio --permission-mode bypassPermissions
/// (--session-id <uuid> | --resume <id>) [--model <m>]`.
///
/// Pacer adds no MCP servers, settings or hooks: the user's own harness
/// configuration still loads, as it does today.
pub fn launch_argv(
    program: &str,
    session: &SessionSpec,
    model: Option<&str>,
) -> Result<Vec<String>, AdapterError> {
    let mut argv: Vec<String> = [
        program,
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        PERMISSION_MODE,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    match session {
        SessionSpec::New { id: Some(id) } => {
            check("session id", id)?;
            argv.extend(["--session-id".into(), id.clone()]);
        }
        SessionSpec::New { id: None } => {}
        SessionSpec::Resume { id } => {
            check("session id", id)?;
            argv.extend(["--resume".into(), id.clone()]);
        }
    }
    if let Some(model) = model {
        check("model", model)?;
        argv.extend(["--model".into(), model.to_string()]);
    }
    Ok(argv)
}

fn check(what: &str, value: &str) -> Result<(), AdapterError> {
    if is_argv_token(value) {
        Ok(())
    } else {
        Err(AdapterError::Protocol(format!(
            "claude {what} {value:?} is not a plain token"
        )))
    }
}
