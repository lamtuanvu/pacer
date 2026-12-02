//! Native `session start|end|resume` (`src/commands/session.ts:9-160`).

use super::{Env, caller_refusal, connect, uuid};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::api::pretty_indent;
use serde_json::{Map, Value, json};
use std::{fs, path::PathBuf, time::Duration};

#[derive(Debug, Default)]
struct Parsed {
    command: String,
    values: std::collections::HashMap<String, String>,
    attachments: Vec<String>,
    request: String,
    id: Option<String>,
    json: bool,
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    let command = args.first().map(String::as_str).unwrap_or_default();
    if !matches!(command, "start" | "end" | "resume") {
        return Err("usage: pacer session start|end|resume".into());
    }
    let mut parsed = Parsed {
        command: command.to_owned(),
        ..Parsed::default()
    };
    let mut index = 1;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            parsed.request = args[index + 1..].join(" ");
            break;
        }
        if arg == "--json" {
            parsed.json = true;
            index += 1;
            continue;
        }
        if matches!(
            arg.as_str(),
            "--repo" | "--executor" | "--base" | "--checkout" | "--attach"
        ) {
            let Some(value) = args.get(index + 1) else {
                return Err(format!("{arg} requires a value"));
            };
            if arg == "--attach" {
                parsed.attachments.push(value.clone());
            } else {
                parsed.values.insert(arg[2..].to_owned(), value.clone());
            }
            index += 2;
            continue;
        }
        if command != "start" && parsed.id.is_none() && !arg.starts_with('-') {
            parsed.id = Some(arg.clone());
        } else {
            return Err(format!(
                "Unknown session argument: {arg}. Put the initial prompt after --."
            ));
        }
        index += 1;
    }
    if parsed.values.contains_key("base") && parsed.values.contains_key("checkout") {
        return Err("--base and --checkout are mutually exclusive".into());
    }
    if command == "start" && parsed.request.trim().is_empty() {
        return Err("Put your request after --".into());
    }
    if command != "start" && parsed.id.is_none() {
        return Err("A session ID is required".into());
    }
    Ok(parsed)
}

fn fail(message: impl AsRef<str>) -> CmdResult {
    CmdResult::fail(2, format!("pacer session: {}", message.as_ref()))
}

fn mime_for(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "txt" | "md" | "json" | "log" | "csv" => "text/plain",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "jsonl" => "application/json",
        _ => "application/octet-stream",
    }
}

fn upload_attachment(
    endpoint: &(String, String),
    draft: &str,
    batch: &str,
    name: &str,
) -> Result<String, String> {
    let (base, token) = endpoint;
    let path = PathBuf::from(name);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let bytes = fs::read(&path).map_err(|_| "Attachment file does not exist".to_owned())?;
    let mut url =
        url::Url::parse(&format!("{base}/v3/attachments")).map_err(|error| error.to_string())?;
    url.query_pairs_mut()
        .append_pair("draft", draft)
        .append_pair("batch", batch);
    let basename = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut response = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build(),
    )
    .post(url.as_str())
    .header("Authorization", &format!("Bearer {token}"))
    .header(
        "X-Pacer-Filename",
        &super::attachment::percent_encode(&basename),
    )
    .header("Content-Type", mime_for(&basename))
    .send(bytes)
    .map_err(|error| error.to_string())?;
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|error| error.to_string())?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if let Some(message) = value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
    {
        return Err(message.to_owned());
    }
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Upload failed".to_owned())
}

pub fn session(args: &[String], env: &Env) -> CmdResult {
    if args.first().map(String::as_str) == Some("io") {
        return super::session_io::session_io(&args[1..], env);
    }
    let parsed = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) => return fail(error),
    };
    if parsed.command != "end" {
        let op = if parsed.command == "start" {
            "session.create"
        } else {
            "session.resume"
        };
        if let Some(refusal) = caller_refusal(env, op) {
            return fail(refusal);
        }
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return fail(error.message),
    };
    if client.kind() != "http" {
        return fail("Start pacer serve before using interactive sessions.");
    }
    let result = if parsed.command != "start" {
        let id = parsed.id.clone().unwrap_or_default();
        let task = match client.call("task.get", json!({"id": id})) {
            Ok(task) => task,
            Err(error) => return fail(error.message),
        };
        let rev = task.get("rev").cloned().unwrap_or(Value::Null);
        client.call(
            &format!("session.{}", parsed.command),
            json!({"id": id, "expect_rev": rev}),
        )
    } else {
        let repo = parsed.values.get("repo").cloned().unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .display()
                .to_string()
        });
        let preparation = match client.call("session.prepare", json!({"repo": repo})) {
            Ok(preparation) => preparation,
            Err(error) => return fail(error.message),
        };
        let executors = preparation
            .get("executors")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let chosen = parsed.values.get("executor").and_then(|id| {
            executors
                .iter()
                .find(|executor| executor.get("id").and_then(Value::as_str) == Some(id))
        });
        let chosen = chosen.or_else(|| {
            if parsed.values.contains_key("executor") {
                None
            } else {
                executors.iter().find(|executor| {
                    executor.get("available").and_then(Value::as_bool) == Some(true)
                })
            }
        });
        let Some(chosen) = chosen else {
            let reason = parsed.values.get("executor").and_then(|id| {
                executors
                    .iter()
                    .find(|executor| executor.get("id").and_then(Value::as_str) == Some(id))
                    .and_then(|executor| executor.get("reason"))
                    .and_then(Value::as_str)
            });
            return fail(reason.unwrap_or("No interactive executor is ready"));
        };
        let available = chosen.get("available").and_then(Value::as_bool) == Some(true);
        if !available {
            let reason = chosen
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("No interactive executor is ready");
            return fail(reason);
        }
        let executor_id = chosen.get("id").and_then(Value::as_str).unwrap_or_default();
        let draft = match client.call("session.draft.create", json!({})) {
            Ok(draft) => draft,
            Err(error) => return fail(error.message),
        };
        let draft_id = draft
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut ids = Vec::new();
        if !parsed.attachments.is_empty() {
            let endpoint = match crate::client::service_endpoint(env) {
                Ok(endpoint) => endpoint,
                Err(error) => return fail(error.message),
            };
            let batch = uuid();
            for name in &parsed.attachments {
                match upload_attachment(&endpoint, &draft_id, &batch, name) {
                    Ok(id) => ids.push(id),
                    Err(error) => return fail(error),
                }
            }
        }
        let mut workspace = Map::new();
        if let Some(checkout) = parsed.values.get("checkout") {
            workspace.insert("mode".into(), json!("current"));
            workspace.insert("path".into(), json!(checkout));
        } else {
            workspace.insert("mode".into(), json!("new"));
            let base = parsed.values.get("base").cloned().unwrap_or_else(|| {
                preparation
                    .get("base")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            });
            workspace.insert("base".into(), json!(base));
        }
        let mut params = Map::new();
        params.insert("request_id".into(), json!(uuid()));
        params.insert("draftId".into(), json!(draft_id));
        params.insert("request".into(), json!(parsed.request));
        params.insert("repo".into(), json!(repo));
        params.insert("executor".into(), json!(executor_id));
        params.insert("workspace".into(), Value::Object(workspace));
        params.insert("attachments".into(), json!(ids));
        client.call("session.create", Value::Object(params))
    };
    match result {
        Ok(result) => {
            let task_id = result
                .get("task_id")
                .and_then(Value::as_str)
                .or_else(|| result.get("id").and_then(Value::as_str));
            if parsed.json {
                CmdResult::ok(pretty_indent(&result, 2))
            } else if parsed.command == "end" {
                CmdResult::ok(format!(
                    "Session {} ended.",
                    task_id.unwrap_or(parsed.id.as_deref().unwrap_or_default())
                ))
            } else {
                CmdResult::ok(format!(
                    "Session {} started.\nRun: pacer attach {} --control",
                    task_id.unwrap_or_default(),
                    task_id.unwrap_or_default()
                ))
            }
        }
        Err(error) => fail(error.message),
    }
}
