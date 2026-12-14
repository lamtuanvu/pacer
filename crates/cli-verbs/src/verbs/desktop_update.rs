//! CLI client for the S4.11 desktop update state machine. S4.13 adoption still forwards.
use crate::{
    client::{self, Kind},
    env::CliEnv,
};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const USAGE: &str = "desktop-update status|check|download|restart|cancel|configure|adopt|adopt-cancel --installation <id> [--json] [--revision <n>] [--request-id <id>] [--version <v>] [--auto-download on|off] [--from-service <path> --to-service <path>]";
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
fn parse(args: &[String]) -> Result<(&str, Map<String, Value>), String> {
    let action = args.first().map_or("", String::as_str);
    if ![
        "status",
        "check",
        "download",
        "restart",
        "cancel",
        "configure",
    ]
    .contains(&action)
    {
        return Err(format!("usage: pacer {USAGE}"));
    }
    let mut flags = Map::new();
    let mut rest = args.iter().skip(1);
    while let Some(flag) = rest.next() {
        if ![
            "--installation",
            "--json",
            "--revision",
            "--request-id",
            "--version",
            "--auto-download",
            "--from-service",
            "--to-service",
        ]
        .contains(&flag.as_str())
            || flags.contains_key(flag)
        {
            return Err(format!("unknown or repeated argument {flag}"));
        }
        let value = if flag == "--json" {
            Value::Bool(true)
        } else {
            Value::String(
                rest.next()
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| format!("{flag} needs a value"))?
                    .clone(),
            )
        };
        flags.insert(flag.clone(), value);
    }
    if !flags
        .get("--installation")
        .and_then(Value::as_str)
        .is_some_and(identifier)
    {
        return Err("--installation requires a registered installation ID".into());
    }
    if let Some(raw) = flags.get("--revision") {
        let s = raw.as_str().unwrap_or("");
        if s.is_empty()
            || !s.bytes().all(|b| b.is_ascii_digit())
            || !s.parse::<u64>().is_ok_and(|n| n <= 9_007_199_254_740_991)
        {
            return Err("--revision requires a non-negative integer".into());
        }
    }
    if flags
        .get("--request-id")
        .is_some_and(|v| !v.as_str().is_some_and(identifier))
    {
        return Err("--request-id is invalid".into());
    }
    if action == "status"
        && ["--revision", "--request-id", "--version", "--auto-download"]
            .iter()
            .any(|key| flags.contains_key(*key))
    {
        return Err("status accepts only --installation and --json".into());
    }
    if action == "restart"
        && (!flags.contains_key("--revision")
            || !flags
                .get("--version")
                .and_then(Value::as_str)
                .is_some_and(pacer_update::is_version))
    {
        return Err("restart requires the displayed --version and --revision".into());
    }
    if action != "restart" && flags.contains_key("--version") {
        return Err("--version is only for restart".into());
    }
    let auto = flags.get("--auto-download").and_then(Value::as_str);
    if action == "configure" && !matches!(auto, Some("on" | "off")) {
        return Err("configure requires --auto-download on|off".into());
    }
    if action != "configure" && auto.is_some() {
        return Err("--auto-download is only for configure".into());
    }
    if flags.contains_key("--from-service") || flags.contains_key("--to-service") {
        return Err("service confirmation paths are only for adopt".into());
    }
    Ok((action, flags))
}
fn apply(args: &[String], env: &CliEnv) -> Result<Option<String>, String> {
    let (action, flags) = parse(args)?;
    let op = format!("desktop.update.{action}");
    let client = client::connect(env, &op, Default::default()).map_err(|e| {
        if e.message == "This operation requires a running service" {
            "a running service with a verified desktop connection is required".into()
        } else {
            e.message
        }
    })?;
    if client.kind() != Kind::Http {
        return Err("a running service with a verified desktop connection is required".into());
    }
    let hello = client.hello().map_err(|e| e.message)?;
    if !hello.protocol.starts_with("3.") || !hello.ops.contains(&op) {
        return Err("the service does not support desktop updates; upgrade the supported desktop/service baseline".into());
    }
    let mut params = json!({"installationId": flags["--installation"]});
    if action != "status" {
        // Inspect adoption before any mutation, so handing back to TS cannot repeat an effect.
        let observed = client
            .call("desktop.update.status", params.clone())
            .map_err(|e| e.message)?;
        if observed["adoption"].is_object() {
            return Ok(None);
        }
        params["expectRevision"] = if let Some(raw) = flags.get("--revision") {
            json!(
                raw.as_str()
                    .unwrap_or("")
                    .parse::<u64>()
                    .map_err(|e| e.to_string())?
            )
        } else {
            observed["revision"].clone()
        };
        params["requestId"] = flags
            .get("--request-id")
            .cloned()
            .unwrap_or_else(|| json!(uuid::Uuid::new_v4().to_string()));
        if action == "restart" {
            params["version"] = flags["--version"].clone();
        }
        if action == "configure" {
            params["autoDownload"] = json!(flags["--auto-download"] == "on");
        }
    }
    let status = client.call(&op, params).map_err(|e| e.message)?;
    // A paired TS service can expose S4.13 state that this base cannot render yet.
    if action == "status" && status["adoption"].is_object() {
        return Ok(None);
    }
    if flags.contains_key("--json") {
        return Ok(Some(status.to_string()));
    }
    let text = |key: &str| status[key].as_str().unwrap_or("");
    Ok(Some(format!(
        "Desktop {}: {}{}\nInstallation: {} · revision {}{}",
        text("current"),
        text("phase"),
        status["target"]
            .as_str()
            .map_or(String::new(), |v| format!(" → {v}")),
        text("installationId"),
        status["revision"],
        status["error"]["message"]
            .as_str()
            .map_or(String::new(), |v| format!("\n{v}"))
    )))
}

/// `None` keeps adoption on the reference TypeScript command until S4.13 lands.
pub fn run(args: &[String], vars: &HashMap<String, String>) -> Option<i32> {
    if args
        .first()
        .is_some_and(|s| matches!(s.as_str(), "adopt" | "adopt-cancel" | "adoptCancel"))
    {
        return None;
    }
    Some(match apply(args, &CliEnv::from_vars(vars.clone())) {
        Ok(None) => return None,
        Ok(Some(out)) => {
            println!("{out}");
            0
        }
        Err(err) => {
            eprintln!("pacer desktop-update: {err}");
            2
        }
    })
}
