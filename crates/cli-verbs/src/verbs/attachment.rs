//! Bounded attachment HTTP transfer (`commands/attachments.ts`).
use crate::{
    client,
    env::CliEnv,
    error::{CliError, code_from_name, code_name},
    invocation::Invocation,
    table::{Arg, Flag},
};
use pacer_foundation::api::Code;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const MAX: u64 = 25 * 1024 * 1024;
pub const ARGS: &[Arg] = &[Arg::required("action", "list, upload, remove or download")];
pub const FLAGS: &[Flag] = &[
    Flag::valued("draft", "<id>", "draft id"),
    Flag::valued("id", "<id>", "attachment id"),
    Flag::path("file", "<path>", "upload file"),
    Flag::path("out", "<path>", "new output file"),
    Flag::boolean("json", "print JSON"),
];

pub(super) fn endpoint(env: &CliEnv) -> Result<(String, String), CliError> {
    let client = client::connect(env, "session.prepare", client::Options::default())?;
    if client.kind() != client::Kind::Http || !client.hello()?.protocol.starts_with("3.") {
        return Err(CliError::new(
            Code::NotAllowed,
            "A running protocol v3 service is required",
        ));
    }
    // Never replace a scoped credential with the owner token.
    let bearer = env
        .assistant_grant
        .as_ref()
        .or(env.work_grant.as_ref())
        .or(env.run_grant.as_ref())
        .cloned();
    let bearer = match bearer {
        Some(token) => token,
        None => match client::token::read(&env.pacer_home.join("token"))? {
            client::token::Token::Usable { token, .. } => token,
            _ => {
                return Err(CliError::new(
                    Code::NotAllowed,
                    "A running protocol v3 service is required",
                ));
            }
        },
    };
    let port = match env.port {
        crate::env::Port::Explicit(port) => port,
        _ => crate::env::DEFAULT_PORT,
    };
    Ok((format!("http://127.0.0.1:{port}"), bearer))
}
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}
fn failed() -> CliError {
    CliError::new(Code::Internal, "Attachment request failed")
}
fn checked(
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<ureq::http::Response<ureq::Body>, CliError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let value: Value = read_json(&mut response, 256 * 1024).unwrap_or(Value::Null);
    let mut error = CliError::new(
        code_from_name(value["error"]["code"].as_str().unwrap_or("internal")),
        value["error"]["message"]
            .as_str()
            .unwrap_or("Attachment request failed"),
    );
    error.hint = value["error"]["hint"].as_str().map(str::to_owned);
    Err(error)
}
fn url(base: &str, draft: &str, id: Option<&str>) -> Result<url::Url, CliError> {
    let mut url = url::Url::parse(&format!(
        "{base}/v3/attachments{}",
        id.map(|s| format!("/{s}")).unwrap_or_default()
    ))
    .map_err(|_| failed())?;
    url.query_pairs_mut().append_pair("draft", draft);
    Ok(url)
}
pub(super) fn upload(
    env: &CliEnv,
    draft: &str,
    file: &str,
    batch: &str,
) -> Result<Value, CliError> {
    let (base, token) = endpoint(env)?;
    let file_path = Path::new(file);
    let input = std::fs::File::open(file_path)
        .map_err(|_| CliError::invalid("Attachment file does not exist"))?;
    if input.metadata().map_err(|_| failed())?.len() > MAX {
        return Err(CliError::new(Code::TooLarge, "Attachment exceeds 25 MiB"));
    }
    let mut body = Vec::new();
    input
        .take(MAX + 1)
        .read_to_end(&mut body)
        .map_err(|_| failed())?;
    if body.len() as u64 > MAX {
        return Err(CliError::new(Code::TooLarge, "Attachment exceeds 25 MiB"));
    }
    let mut url = url(&base, draft, None)?;
    url.query_pairs_mut().append_pair("batch", batch);
    let name = file_path.file_name().unwrap_or_default().to_string_lossy();
    let name: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let mut mime = mime_guess::from_path(file_path)
        .first_or_octet_stream()
        .to_string();
    if matches!(
        file_path.extension().and_then(|s| s.to_str()),
        Some("txt" | "html" | "htm" | "json" | "css" | "js" | "mjs")
    ) {
        mime.push_str(";charset=utf-8");
    }
    let response = agent()
        .post(url.as_str())
        .header("authorization", format!("Bearer {token}"))
        .header("X-Pacer-Filename", name)
        .content_type(mime)
        .send(body.as_slice())
        .map_err(|_| failed())?;
    read_json(&mut checked(response)?, 256 * 1024)
}
fn transfer(inv: &mut Invocation<'_>) -> Result<Value, CliError> {
    let action = inv.args.pos(0).unwrap_or("");
    if !["list", "upload", "remove", "download"].contains(&action) {
        return Err(CliError::invalid(
            "attachment list|upload|remove|download --draft <id> [--file <path>] [--id <id>] [--out <path>] [--json]",
        ));
    }
    let draft = inv.args.flag("draft").unwrap_or("");
    let id = inv.args.flag("id");
    if !super::session::valid_id(draft)
        || (["remove", "download"].contains(&action) && !id.is_some_and(super::session::valid_id))
    {
        return Err(CliError::invalid(
            "A valid --draft and attachment --id are required",
        ));
    }
    for flag in ["file", "out", "id"] {
        if inv.args.has(flag)
            && !matches!(
                (action, flag),
                ("upload", "file") | ("download", "out" | "id") | ("remove", "id")
            )
        {
            return Err(CliError::invalid("Unknown or repeated argument"));
        }
    }
    if action == "upload" {
        return upload(
            inv.env,
            draft,
            inv.args
                .flag("file")
                .ok_or_else(|| CliError::invalid("upload requires --file"))?,
            &uuid::Uuid::new_v4().to_string(),
        );
    }
    if action == "download" && !inv.args.has("out") {
        return Err(CliError::invalid(
            "download requires --out; existing files are never replaced",
        ));
    }
    let (base, token) = endpoint(inv.env)?;
    let url = url(&base, draft, id)?;
    let agent = agent();
    let response = if action == "remove" {
        agent
            .delete(url.as_str())
            .header("authorization", format!("Bearer {token}"))
            .call()
    } else {
        agent
            .get(url.as_str())
            .header("authorization", format!("Bearer {token}"))
            .call()
    }
    .map_err(|_| failed())?;
    let mut response = checked(response)?;
    if action == "remove" {
        return Ok(json!({"removed":true}));
    }
    if action == "list" {
        return read_json(&mut response, MAX);
    }
    let path = PathBuf::from(inv.args.flag("out").unwrap_or(""));
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().map_err(|_| failed())?.join(path)
    };
    // Node's resolve() is lexical, including when the output does not exist.
    let path = path.components().fold(PathBuf::new(), |mut out, part| {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            _ => out.push(part.as_os_str()),
        }
        out
    });
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| CliError::invalid("Cannot create output file; it may already exist"))?;
    let result = (|| {
        let mut bytes = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| failed())?;
        if bytes.len() as u64 > MAX {
            return Err(CliError::new(Code::TooLarge, "Attachment exceeds 25 MiB"));
        }
        file.write_all(&bytes).map_err(|_| failed())?;
        Ok(json!({"path":path,"size":bytes.len()}))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    result
}
pub fn attachment(inv: &mut Invocation<'_>) -> Result<i32, CliError> {
    match transfer(inv) {
        Ok(result) => {
            inv.io.line(&if inv.args.has("json") {
                json!({"result":result}).to_string()
            } else {
                serde_json::to_string_pretty(&result).map_err(|_| failed())?
            });
            Ok(0)
        }
        Err(error) => {
            if inv.args.has("json") {
                let mut body = json!({"code":code_name(error.code),"message":error.message});
                if let Some(hint) = error.hint {
                    body["hint"] = json!(hint);
                }
                inv.io.error_line(&json!({"error":body}).to_string());
            } else {
                inv.io.error_line(&error.message);
            }
            Ok(
                if matches!(error.code, Code::InvalidInput | Code::TooLarge) {
                    2
                } else {
                    1
                },
            )
        }
    }
}

fn read_json(
    response: &mut ureq::http::Response<ureq::Body>,
    limit: u64,
) -> Result<Value, CliError> {
    let text = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(|_| failed())?;
    serde_json::from_str(&text).map_err(|_| failed())
}
