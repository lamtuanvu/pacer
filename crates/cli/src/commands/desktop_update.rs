//! Native `desktop-update` (`src/commands/desktop-update.ts:11-59`).
//!
//! This command never uses the in-process transport: a verified desktop
//! connection is required.

use super::{Env, connect};
use crate::{client::ConnectOpts, output::CmdResult};
use pacer_cli_render::{
    api::compact,
    desktop_update::{adoption_confirmation, view},
};
use serde_json::{Map, Value, json};
use std::fs;

const USAGE: &str = "desktop-update status|check|download|restart|cancel|configure|adopt|adopt-cancel --installation <id> [--json] [--revision <n>] [--request-id <id>] [--version <v>] [--auto-download on|off] [--from-service <path> --to-service <path>]";
const FLAGS: &[&str] = &[
    "--installation",
    "--json",
    "--revision",
    "--request-id",
    "--version",
    "--auto-download",
    "--from-service",
    "--to-service",
];

fn fail(message: impl AsRef<str>) -> CmdResult {
    CmdResult::fail(2, format!("pacer desktop-update: {}", message.as_ref()))
}

fn identifier(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphanumeric())
        && value.len() <= 128
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn is_version(value: &str) -> bool {
    let core = value.split(['+', '-']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (*part == "0" || !part.starts_with('0'))
        })
}

fn uuid() -> String {
    let mut bytes = [0u8; 16];
    if fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_err()
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        bytes.copy_from_slice(&nanos.to_le_bytes()[..16.min(std::mem::size_of_val(&nanos))]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

pub fn desktop_update(args: &[String], env: &Env) -> CmdResult {
    let subcommand = args.first().map(String::as_str).unwrap_or_default();
    let action = if subcommand == "adopt-cancel" {
        "adoptCancel"
    } else {
        subcommand
    };
    if !matches!(
        action,
        "status"
            | "check"
            | "download"
            | "restart"
            | "cancel"
            | "configure"
            | "adopt"
            | "adoptCancel"
    ) {
        return fail(format!("usage: pacer {USAGE}"));
    }
    let mut flags: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut json = false;
    let mut index = 1;
    while index < args.len() {
        let flag = args[index].as_str();
        if !FLAGS.contains(&flag)
            || (flag == "--json" && json)
            || (flag != "--json" && flags.contains_key(flag))
        {
            return fail(format!("unknown or repeated argument {flag}"));
        }
        if flag == "--json" {
            json = true;
            index += 1;
            continue;
        }
        let Some(value) = args.get(index + 1) else {
            return fail(format!("{flag} needs a value"));
        };
        if value.is_empty() || value.starts_with("--") {
            return fail(format!("{flag} needs a value"));
        }
        flags.insert(flag, value.clone());
        index += 2;
    }
    let id = flags
        .get("--installation")
        .map(String::as_str)
        .unwrap_or_default();
    if !identifier(id) {
        return fail("--installation requires a registered installation ID");
    }
    let revision = flags.get("--revision");
    if let Some(raw) = revision {
        if raw.is_empty()
            || !raw.bytes().all(|byte| byte.is_ascii_digit())
            || raw
                .parse::<u64>()
                .map_or(true, |value| value > 9_007_199_254_740_991)
        {
            return fail("--revision requires a non-negative integer");
        }
    }
    let request = flags.get("--request-id").map(String::as_str);
    if request.is_some_and(|request| !identifier(request)) {
        return fail("--request-id is invalid");
    }
    let status_extras: Vec<Option<&str>> = vec![
        revision.map(String::as_str),
        request,
        flags.get("--version").map(String::as_str),
        flags.get("--auto-download").map(String::as_str),
    ];
    if action == "status" && status_extras.iter().any(Option::is_some) {
        return fail("status accepts only --installation and --json");
    }
    let version = flags.get("--version").map(String::as_str);
    if action == "restart" && (revision.is_none() || version.is_none_or(|v| !is_version(v))) {
        return fail("restart requires the displayed --version and --revision");
    }
    if action != "restart" && version.is_some() {
        return fail("--version is only for restart");
    }
    let auto = flags.get("--auto-download").map(String::as_str);
    if action == "configure" && !matches!(auto, Some("on" | "off")) {
        return fail("configure requires --auto-download on|off");
    }
    if action != "configure" && auto.is_some() {
        return fail("--auto-download is only for configure");
    }
    if action != "adopt"
        && (flags.contains_key("--from-service") || flags.contains_key("--to-service"))
    {
        return fail("service confirmation paths are only for adopt");
    }
    if action != "status" {
        if let Some(refusal) = super::caller_refusal(env, &format!("desktop.update.{action}")) {
            return fail(refusal);
        }
    }
    let client = match connect(env, ConnectOpts::default()) {
        Ok(client) => client,
        Err(error) => return fail(error.message),
    };
    if client.kind() == "inprocess" {
        return fail("a running service with a verified desktop connection is required");
    }
    let op = format!("desktop.update.{action}");
    let hello = match client.hello() {
        Ok(hello) => hello,
        Err(error) => return fail(error.message),
    };
    let supported = hello
        .get("ops")
        .and_then(Value::as_array)
        .is_some_and(|ops| ops.iter().any(|name| name.as_str() == Some(&op)));
    if !hello
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .starts_with("3.")
        || !supported
    {
        return fail(
            "the service does not support desktop updates; upgrade the supported desktop/service baseline",
        );
    }
    let mut params = Map::new();
    params.insert("installationId".into(), json!(id));
    if action != "status" {
        let observed = if revision.is_none() || action == "adopt" || action == "adoptCancel" {
            match client.call("desktop.update.status", json!({"installationId": id})) {
                Ok(status) => Some(status),
                Err(error) => return fail(error.message),
            }
        } else {
            None
        };
        if action == "adopt" {
            let confirmation = match adoption_confirmation(observed.as_ref().unwrap()) {
                Ok(confirmation) => confirmation,
                Err(error) => return fail(error),
            };
            let from = flags.get("--from-service").map(String::as_str);
            let to = flags.get("--to-service").map(String::as_str);
            let adoption = observed.as_ref().and_then(|status| status.get("adoption"));
            let expected_from = adoption
                .and_then(|adoption| adoption.get("currentServiceExecutable"))
                .and_then(Value::as_str);
            let expected_to = adoption
                .and_then(|adoption| adoption.get("replacementServiceExecutable"))
                .and_then(Value::as_str);
            if from != expected_from || to != expected_to {
                return fail(format!(
                    "{confirmation} Confirm by repeating adopt with --from-service and --to-service set to these exact paths."
                ));
            }
        }
        if action == "adoptCancel" {
            let allowed = observed.as_ref().is_some_and(|status| {
                status.get("adoption").is_some()
                    && status
                        .get("actions")
                        .and_then(Value::as_array)
                        .is_some_and(|actions| {
                            actions.iter().any(|a| a.as_str() == Some("adoptCancel"))
                        })
            });
            if !allowed {
                return fail("there is no waiting service change to cancel");
            }
        }
        let value = match revision {
            Some(revision) => revision
                .parse::<u64>()
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
            None if action == "adoptCancel" => observed
                .as_ref()
                .and_then(|status| status.get("adoption"))
                .and_then(|adoption| adoption.get("revision"))
                .cloned()
                .unwrap_or(Value::Null),
            None => observed
                .as_ref()
                .and_then(|status| status.get("revision"))
                .cloned()
                .unwrap_or(Value::Null),
        };
        params.insert("expectRevision".into(), value);
        params.insert(
            "requestId".into(),
            json!(request.map(str::to_owned).unwrap_or_else(uuid)),
        );
        if action == "restart" {
            params.insert("version".into(), json!(version));
        }
        if action == "configure" {
            params.insert("autoDownload".into(), json!(auto == Some("on")));
        }
    }
    let status = match client.call(&op, Value::Object(params)) {
        Ok(status) => status,
        Err(error) => return fail(error.message),
    };
    if json {
        return CmdResult::ok(compact(&status));
    }
    let current = status
        .get("current")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let phase = status
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let target = status
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let installation = status
        .get("installationId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let revision = status
        .get("revision")
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string())
        })
        .unwrap_or_default();
    let mut out = format!(
        "Desktop {current}: {phase}{}\nInstallation: {installation} · revision {revision}",
        if target.is_empty() {
            String::new()
        } else {
            format!(" → {target}")
        }
    );
    if let Some(error) = status.get("error") {
        out.push_str(&format!(
            "\n{}",
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
        ));
    }
    if let Some(adoption) = status
        .get("adoption")
        .filter(|adoption| !adoption.is_null())
    {
        let label = view(&status).label;
        let service_revision = adoption
            .get("revision")
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            })
            .unwrap_or_default();
        out.push_str(&format!(
            "\n{label} · service revision {service_revision}\n{} → {}\n{} · port {}",
            adoption
                .get("currentServiceExecutable")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            adoption
                .get("replacementServiceExecutable")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            adoption
                .get("serviceLabel")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            adoption
                .get("port")
                .map(|value| value.to_string())
                .unwrap_or_default(),
        ));
        if let Some(resulting) = adoption
            .get("resultingInstallationId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            out.push_str(&format!(
                "\nInstallation: {} → {resulting}",
                adoption
                    .get("previousInstallationId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            ));
        }
    }
    CmdResult::ok(out)
}
