//! Native `attachment` (`src/commands/attachments.ts:10-70`).
//!
//! Raw authenticated HTTP against `/v3/attachments*`; the owner token and
//! port come from `service_endpoint` (no in-process fallback).

use super::Env;
use crate::{client::service_endpoint, output::CmdResult};
use pacer_cli_render::api::{compact, pretty_indent};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX_FILE: u64 = 25 * 1024 * 1024;
pub const USAGE: &str = "attachment list|upload|remove|download --draft <id> [--file <path>] [--id <id>] [--out <path>] [--json]";

struct AttachError {
    code: String,
    message: String,
    hint: Option<String>,
}

impl AttachError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            hint: None,
        }
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub(crate) fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build(),
    )
}

fn service_error(_status: u16, body: &[u8]) -> AttachError {
    let text = String::from_utf8_lossy(body);
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let error = value.get("error").unwrap_or(&Value::Null);
    AttachError {
        code: error
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| !code.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "internal".into()),
        message: error
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "Attachment request failed".into()),
        hint: error
            .get("hint")
            .and_then(Value::as_str)
            .filter(|hint| !hint.is_empty())
            .map(str::to_owned),
    }
}

fn finish(result: Result<Value, AttachError>, json: bool) -> CmdResult {
    match result {
        Ok(value) => CmdResult::ok(if json {
            compact(&json!({"result": value}))
        } else {
            pretty_indent(&value, 2)
        }),
        Err(error) => {
            let code = if matches!(error.code.as_str(), "invalid_input" | "too_large") {
                2
            } else {
                1
            };
            let mut body = serde_json::Map::new();
            body.insert("code".into(), json!(error.code));
            body.insert("message".into(), json!(error.message));
            if let Some(hint) = error.hint {
                body.insert("hint".into(), json!(hint));
            }
            CmdResult {
                code,
                out: String::new(),
                err: if json {
                    compact(&json!({"error": Value::Object(body)}))
                } else {
                    error.message
                },
                ..CmdResult::default()
            }
        }
    }
}

fn run(args: &[String], env: &Env) -> Result<Value, AttachError> {
    let action = args.first().map(String::as_str).unwrap_or_default();
    if !matches!(action, "list" | "upload" | "remove" | "download") {
        return Err(AttachError::new("invalid_input", USAGE));
    }
    let mut flags: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let allowed: &[&str] = match action {
        "upload" => &["--draft", "--json", "--file"],
        "list" => &["--draft", "--json"],
        "download" => &["--draft", "--json", "--id", "--out"],
        _ => &["--draft", "--json", "--id"],
    };
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        if !allowed.contains(&flag) || (flag == "--json" && flags.contains_key("--json")) {
            return Err(AttachError::new(
                "invalid_input",
                "Unknown or repeated argument",
            ));
        }
        if flag == "--json" {
            flags.insert("--json", "true".into());
            index += 1;
            continue;
        }
        let Some(value) = args.get(index + 1) else {
            return Err(AttachError::new(
                "invalid_input",
                "Argument requires a value",
            ));
        };
        if value.is_empty() || value.starts_with("--") {
            return Err(AttachError::new(
                "invalid_input",
                "Argument requires a value",
            ));
        }
        flags.insert(flag, value.clone());
        index += 2;
    }
    let draft = flags.get("--draft").map(String::as_str).unwrap_or_default();
    let id = flags.get("--id").map(String::as_str);
    if !valid_id(draft)
        || (matches!(action, "remove" | "download") && id.is_none_or(|id| !valid_id(id)))
    {
        return Err(AttachError::new(
            "invalid_input",
            "A valid --draft and attachment --id are required",
        ));
    }
    if action == "upload" && !flags.contains_key("--file") {
        return Err(AttachError::new("invalid_input", "upload requires --file"));
    }
    if action == "download" && !flags.contains_key("--out") {
        return Err(AttachError::new(
            "invalid_input",
            "download requires --out; existing files are never replaced",
        ));
    }
    let (base, token) =
        service_endpoint(env).map_err(|error| AttachError::new("internal", error.message))?;
    let mut url = url::Url::parse(&format!(
        "{base}/v3/attachments{}",
        id.map(|id| format!("/{id}")).unwrap_or_default()
    ))
    .map_err(|error| AttachError::new("internal", error.to_string()))?;
    url.query_pairs_mut().append_pair("draft", draft);
    if action == "upload" {
        let file = flags.get("--file").map(String::as_str).unwrap_or_default();
        let path = PathBuf::from(file);
        let path = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        };
        let bytes = fs::read(&path)
            .map_err(|_| AttachError::new("invalid_input", "Attachment file does not exist"))?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(AttachError::new("too_large", "Attachment exceeds 25 MiB"));
        }
        let basename = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let authorization = format!("Bearer {token}");
        let filename = percent_encode(&basename);
        url.query_pairs_mut().append_pair("batch", &super::uuid());
        let request = agent()
            .post(url.as_str())
            .header("Authorization", &authorization)
            .header("X-Pacer-Filename", &filename)
            .header("Content-Type", "application/octet-stream");
        let mut response = request
            .send(bytes)
            .map_err(|error| AttachError::new("internal", error.to_string()))?;
        let bytes = response
            .body_mut()
            .read_to_vec()
            .map_err(|error| AttachError::new("internal", error.to_string()))?;
        if !response.status().is_success() {
            return Err(service_error(response.status().as_u16(), &bytes));
        }
        return serde_json::from_slice(&bytes)
            .map_err(|error| AttachError::new("internal", error.to_string()));
    }
    let authorization = format!("Bearer {token}");
    let response = match action {
        "list" => agent()
            .get(url.as_str())
            .header("Authorization", &authorization)
            .call(),
        "remove" => agent()
            .delete(url.as_str())
            .header("Authorization", &authorization)
            .call(),
        _ => agent()
            .get(url.as_str())
            .header("Authorization", &authorization)
            .call(),
    }
    .map_err(|error| AttachError::new("internal", error.to_string()))?;
    let (status, mut response) = (response.status().as_u16(), response);
    if !(200..300).contains(&status) {
        let bytes = response
            .body_mut()
            .read_to_vec()
            .map_err(|error| AttachError::new("internal", error.to_string()))?;
        return Err(service_error(status, &bytes));
    }
    if action == "remove" {
        return Ok(json!({"removed": true}));
    }
    if action == "download" {
        let out = flags.get("--out").map(String::as_str).unwrap_or_default();
        let path = PathBuf::from(out);
        let path = if path.is_absolute() {
            path
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        };
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| {
                AttachError::new(
                    "invalid_input",
                    "Cannot create output file; it may already exist",
                )
            })?;
        // Stream with a running cap, as `attachments.ts:55-59` does: never
        // buffer an unbounded response before enforcing the 25 MiB limit.
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let read = reader.read(&mut buffer).map_err(|error| {
                let _ = fs::remove_file(&path);
                AttachError::new("internal", error.to_string())
            })?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if size > MAX_FILE {
                let _ = fs::remove_file(&path);
                return Err(AttachError::new("too_large", "Attachment exceeds 25 MiB"));
            }
            if let Err(error) = file.write_all(&buffer[..read]).and_then(|()| file.flush()) {
                let _ = fs::remove_file(&path);
                return Err(AttachError::new("internal", error.to_string()));
            }
        }
        return Ok(json!({"path": path.display().to_string(), "size": size}));
    }
    let bytes = response
        .body_mut()
        .read_to_vec()
        .map_err(|error| AttachError::new("internal", error.to_string()))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| AttachError::new("internal", error.to_string()))?;
    Ok(value)
}

pub fn attachment(args: &[String], env: &Env) -> CmdResult {
    let json = args.iter().any(|arg| arg == "--json");
    finish(run(args, env), json)
}

/// A stable path helper shared with golden fixtures.
pub fn resolved_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}
