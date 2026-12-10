//! The ACP argv table (design §3.6).
//!
//! | runner   | argv                                              |
//! |----------|---------------------------------------------------|
//! | opencode | `opencode acp --cwd <dir>`                        |
//! | grok     | `grok --cwd <dir> [--model <m>] agent stdio`      |
//! | cursor   | none: not verified, the runner stays excluded     |
//!
//! `--cwd` carries the working directory because the wrapper hands `open`
//! only argv, session and profile: `open` reads it back to fill
//! `session/new`. The agent also runs with that directory as its own cwd.
//! UNVERIFIED against the installed agents (S1.21 report).

use crate::program::{ARGV_TOKEN_MAX, is_argv_token};
use pacer_exec::driver::AdapterError;
use std::collections::BTreeMap;

pub const OPENCODE: &str = "opencode";
pub const GROK: &str = "grok";
pub const CURSOR: &str = "cursor";
/// Why a cursor runner is excluded (R11).
pub const CURSOR_EXCLUDED: &str = "cursor ACP not verified in this build";

/// The env var opencode reads its inline config from. Today's launch sets
/// `default_agent: build` and the model here (`src/exec/launch.ts:31-33`).
pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";

fn bad(what: &str, value: &str) -> AdapterError {
    AdapterError::Protocol(format!("acp {what} {value:?} is not acceptable"))
}

/// A working directory in argv: absolute, no control characters (NUL
/// included). Spaces are legal in a path, so whitespace is allowed here.
fn check_cwd(cwd: &str) -> Result<(), AdapterError> {
    if cwd.starts_with('/') && cwd.len() <= 4096 && !cwd.chars().any(char::is_control) {
        Ok(())
    } else {
        Err(bad("working directory", cwd))
    }
}

/// A model id in argv or config: the same plain-token rule as the other
/// drivers.
fn check_model(model: &str) -> Result<(), AdapterError> {
    if is_argv_token(model) {
        Ok(())
    } else {
        Err(bad("model", model))
    }
}

/// The argv for `executor` (`opencode` or `grok`), or `None` for any other
/// runner, cursor included.
pub fn launch_argv(
    executor: &str,
    cwd: &str,
    model: Option<&str>,
) -> Result<Option<Vec<String>>, AdapterError> {
    check_cwd(cwd)?;
    if let Some(m) = model {
        check_model(m)?;
    }
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    Ok(match executor {
        OPENCODE => Some(s(&[OPENCODE, "acp", "--cwd", cwd])),
        GROK => {
            let mut argv = s(&[GROK, "--cwd", cwd]);
            if let Some(m) = model {
                argv.extend(s(&["--model", m]));
            }
            argv.extend(s(&["agent", "stdio"]));
            Some(argv)
        }
        _ => None,
    })
}

/// Extra env for the launch. Only opencode needs any: `default_agent: build`
/// and the model, as today's launch sets them. No grant, token or key.
pub fn launch_env(executor: &str, model: Option<&str>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if executor == OPENCODE {
        let mut config = serde_json::json!({"default_agent": "build"});
        if let Some(m) = model {
            config["model"] = m.into();
        }
        env.insert(OPENCODE_CONFIG_ENV.into(), config.to_string());
    }
    env
}

/// The working directory in an ACP argv (the value after `--cwd`).
pub fn cwd_of(argv: &[String]) -> Option<&str> {
    let i = argv.iter().position(|a| a == "--cwd")?;
    argv.get(i + 1)
        .map(String::as_str)
        .filter(|c| check_cwd(c).is_ok())
}

/// The model opencode was configured with: `model` in the inline config.
pub fn configured_model(config: Option<&str>) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(config?).ok()?;
    let model = value.get("model")?.as_str()?;
    (model.len() <= ARGV_TOKEN_MAX).then(|| model.to_string())
}
