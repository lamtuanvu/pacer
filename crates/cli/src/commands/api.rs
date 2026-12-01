//! `pacer api` (`src/commands/api.ts:43-105`).

use super::{Env, connect};
use crate::{
    client::{ApiError, ConnectOpts},
    output::CmdResult,
};
use pacer_cli_render::api as render;
use serde_json::{Value, json};

const API_USAGE: &str = "api list|describe <op>|call <op> [--json] [--params-file <path|->]";
const MAX_PARAMS_BYTES: usize = 256 * 1024;

fn invalid(message: impl Into<String>, hint: Option<&str>) -> ApiError {
    let error = ApiError::new("invalid_input", message);
    match hint {
        Some(hint) => error.with_hint(hint),
        None => error,
    }
}

fn secrets(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (name, item) in map {
                let lower = name.to_ascii_lowercase();
                let sensitive = ["key", "token", "secret", "password", "credential"]
                    .iter()
                    .any(|word| lower == *word || lower.ends_with(&format!("_{word}")));
                if sensitive {
                    if let Some(secret) = item.as_str().filter(|text| !text.is_empty()) {
                        found.push(secret.to_owned());
                    }
                } else {
                    secrets(item, found);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                secrets(item, found);
            }
        }
        _ => {}
    }
}

fn redact(text: &str, sensitive: &[String]) -> String {
    sensitive.iter().fold(text.to_owned(), |value, secret| {
        value.replace(secret, "[redacted]")
    })
}

fn read_params(path: &str) -> Result<String, ApiError> {
    let bytes = if path == "-" {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_PARAMS_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ApiError::new("invalid_input", "Cannot read parameter file"))?;
        bytes
    } else {
        std::fs::read(path)
            .map_err(|_| ApiError::new("invalid_input", "Cannot read parameter file"))?
    };
    if bytes.len() > MAX_PARAMS_BYTES {
        return Err(ApiError::new("too_large", "Parameters exceed 256 KiB"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn failure(error: &ApiError, json: bool, sensitive: &[String]) -> CmdResult {
    let code = match error.code.as_str() {
        "invalid_input" | "too_large" | "unknown_op" => 2,
        _ => 1,
    };
    let message = redact(&error.message, sensitive);
    let hint = error.hint.as_deref().map(|hint| redact(hint, sensitive));
    let err = if json {
        let mut body = json!({"code": error.code, "message": message});
        if let Some(hint) = hint {
            body["hint"] = json!(hint);
        }
        render::compact(&json!({"error": body}))
    } else {
        match hint {
            Some(hint) => format!("pacer api: {message}\n{hint}"),
            None => format!("pacer api: {message}"),
        }
    };
    CmdResult {
        code,
        out: String::new(),
        err,
        keep_alive: false,
    }
}

pub fn api(args: &[String], env: &Env) -> CmdResult {
    let json = args.iter().any(|arg| arg == "--json");
    let run = || -> Result<CmdResult, (ApiError, Vec<String>)> {
        let Some(action) = args.first() else {
            return Err((
                invalid(format!("usage: pacer {API_USAGE}"), None),
                Vec::new(),
            ));
        };
        if !matches!(action.as_str(), "list" | "describe" | "call") {
            return Err((
                invalid(format!("usage: pacer {API_USAGE}"), None),
                Vec::new(),
            ));
        }
        let mut name: Option<String> = None;
        let mut flags: Vec<(String, Option<String>)> = Vec::new();
        let mut i = 1;
        while i < args.len() {
            let flag = &args[i];
            if !flag.starts_with('-') && name.is_none() && action != "list" {
                name = Some(flag.clone());
            } else {
                let allowed = match action.as_str() {
                    "list" => matches!(flag.as_str(), "--json" | "--prefix" | "--search"),
                    "call" => matches!(flag.as_str(), "--json" | "--params" | "--params-file"),
                    _ => flag == "--json",
                };
                if !allowed || flags.iter().any(|(seen, _)| seen == flag) {
                    return Err((
                        invalid("Unknown or repeated argument", Some(API_USAGE)),
                        Vec::new(),
                    ));
                }
                if flag == "--json" {
                    flags.push((flag.clone(), None));
                } else {
                    let Some(value) = args.get(i + 1).filter(|value| !value.starts_with("--"))
                    else {
                        return Err((
                            invalid("Argument requires a value", Some(API_USAGE)),
                            Vec::new(),
                        ));
                    };
                    flags.push((flag.clone(), Some(value.clone())));
                    i += 1;
                }
            }
            i += 1;
        }
        let flag = |key: &str| -> Option<&str> {
            flags
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.as_deref())
        };
        if action != "list"
            && !name.as_deref().is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 128
                    && name.starts_with(|c: char| c.is_ascii_lowercase())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
            })
        {
            return Err((
                invalid(
                    "An operation name is required",
                    Some("Use pacer api list --json"),
                ),
                Vec::new(),
            ));
        }
        if flag("--params").is_some() && flag("--params-file").is_some() {
            return Err((invalid("Use only one parameter source", None), Vec::new()));
        }
        let mut params = json!({});
        let mut sensitive = Vec::new();
        if action == "call" {
            if let Some(text) = flag("--params") {
                params = serde_json::from_str(text)
                    .map_err(|_| (invalid("Parameters must be valid JSON", None), Vec::new()))?;
            } else if let Some(path) = flag("--params-file") {
                let text = read_params(path).map_err(|error| (error, Vec::new()))?;
                params = serde_json::from_str(&text)
                    .map_err(|_| (invalid("Parameters must be valid JSON", None), Vec::new()))?;
            }
            if !params.is_object() {
                return Err((
                    invalid("Parameters must be a JSON object", None),
                    Vec::new(),
                ));
            }
            secrets(&params, &mut sensitive);
            if flag("--params")
                .map(|text| text.len())
                .is_some_and(|len| len > MAX_PARAMS_BYTES)
            {
                return Err((
                    ApiError::new("too_large", "Parameters exceed 256 KiB"),
                    sensitive,
                ));
            }
        }
        let op = match action.as_str() {
            "call" => name.clone().unwrap_or_default(),
            other => format!("api.{other}"),
        };
        let long =
            action == "call" && matches!(op.as_str(), "assistant.selftest" | "assistant.ask");
        let client = connect(
            env,
            ConnectOpts {
                allow_fallback: !env.contains_key("PACER_PORT"),
                timeout_ms: long.then_some(360_000),
            },
        )
        .map_err(|error| (error, sensitive.clone()))?;
        let hello = client.hello().map_err(|error| (error, sensitive.clone()))?;
        let supported = hello
            .get("ops")
            .and_then(Value::as_array)
            .is_some_and(|ops| ops.iter().any(|value| value.as_str() == Some(op.as_str())));
        if !hello
            .get("protocol")
            .and_then(Value::as_str)
            .is_some_and(|protocol| protocol.starts_with("3."))
            || !supported
        {
            return Err((
                ApiError::new(
                    "unknown_op",
                    "The selected service does not support this operation",
                )
                .with_hint(
                    "Use pacer api list --json; upgrade the service if discovery is unavailable.",
                ),
                sensitive,
            ));
        }
        let call_params = match action.as_str() {
            "describe" => json!({"name": name}),
            "list" => {
                let mut object = serde_json::Map::new();
                if let Some(prefix) = flag("--prefix") {
                    object.insert("prefix".into(), json!(prefix));
                }
                if let Some(search) = flag("--search") {
                    object.insert("search".into(), json!(search));
                }
                Value::Object(object)
            }
            _ => params,
        };
        let result = client
            .call(&op, call_params)
            .map_err(|error| (error, sensitive.clone()))?;
        let out = if !json && action == "list" {
            render::list_tsv(&result)
        } else if !json {
            render::pretty(&result)
        } else {
            render::compact(&json!({"result": result}))
        };
        Ok(CmdResult::ok(out))
    };
    match run() {
        Ok(result) => result,
        Err((error, sensitive)) => failure(&error, json, &sensitive),
    }
}
