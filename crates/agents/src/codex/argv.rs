//! The `codex` argv (design §3.6): `codex [-c model="<m>"] app-server`.
//!
//! No prompt and no permission flags in argv: the thread's settings travel in
//! `thread/start` (or `thread/resume`) and are asserted from its response.
//! Pacer adds no MCP servers, features or hooks: the user's own Codex
//! configuration still loads, as it does today.

use crate::program::is_argv_token;
use pacer_exec::driver::AdapterError;

/// The root config override that carries the model. The value is a TOML
/// basic string, so a model id is never read as another TOML type.
const MODEL_KEY: &str = "model=";

fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn from_toml_string(value: &str) -> Option<String> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?),
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// `program [-c model="<m>"] app-server`. A model that could read as a flag,
/// or carries whitespace or control characters, is refused.
pub fn launch_argv(program: &str, model: Option<&str>) -> Result<Vec<String>, AdapterError> {
    let mut argv = vec![program.to_string()];
    if let Some(model) = model {
        if !is_argv_token(model) {
            return Err(AdapterError::Protocol(format!(
                "codex model {model:?} is not a plain token"
            )));
        }
        argv.extend(["-c".into(), format!("{MODEL_KEY}{}", toml_string(model))]);
    }
    argv.push("app-server".into());
    Ok(argv)
}

/// The model [`launch_argv`] put in `argv`, so `open` can name it in
/// `thread/start` as well.
pub fn model_of(argv: &[String]) -> Option<String> {
    argv.windows(2)
        .find(|w| w[0] == "-c" && w[1].starts_with(MODEL_KEY))
        .and_then(|w| from_toml_string(&w[1][MODEL_KEY.len()..]))
}
