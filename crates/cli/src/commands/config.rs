//! Native `config get|set|migrate` (`src/commands/config.ts`).
//!
//! `get` and `set` are op-backed (`config.get`, `config.set`); `migrate` stays
//! local, replacing the legacy `providers:` heading with accounts and runners.

use super::{Env, connect};
use crate::{
    client::ConnectOpts,
    output::CmdResult,
};
use pacer_cli_render::api::compact;
use serde_json::{Value, json};

const CONFIG_KEYS: &[&str] = &[
    "execution.auto_clean",
    "task_retention_days",
    "execution.local_max_tasks",
    "execution.local_memory_pressure_limit",
    "execution.local_load_limit",
    "execution.launch_mode",
    "execution.backend",
    "planner",
    "pacing.order",
    "pacing.policy",
    "pacing.planner_reserve",
    "pacing.planner_reserve_headroom",
    "pacing.planner_probe",
    "pacing.accounts",
    "pacing.fill_threshold",
    "pacing.balance",
    "pacing.planner_tier_fallback",
    "update_check",
    "update_channel",
    "terminal.app",
    "terminal.open",
];

/// `commandArgs` (`src/commands/accounts.ts:58-81`): `--json` becomes a flag.
fn command_args(args: &[String], booleans: &[&str]) -> (Vec<String>, Vec<(String, bool)>) {
    let mut pos = Vec::new();
    let mut flags = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with("--") {
            pos.push(arg.clone());
            i += 1;
            continue;
        }
        let key = &arg[2..];
        if booleans.contains(&key) {
            flags.push((key.to_string(), true));
            i += 1;
            continue;
        }
        let value = args.get(i + 1).map(String::as_str).unwrap_or("true");
        flags.push((key.to_string(), value == "true"));
        i += 2;
    }
    (pos, flags)
}

/// Format an entry as `key: <json> (<source>)` (`config.ts:19-21`).
fn entry_line(key: &str, value: &Value) -> String {
    let src = match value.get("source") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    format!(
        "{}: {} ({})",
        key,
        compact(value.get("value").unwrap_or(&Value::Null)),
        src
    )
}

pub fn config(args: &[String], env: &Env) -> CmdResult {
    let verb = args.first().map(String::as_str).unwrap_or_default();
    let rest = &args[1..];
    let (pos, flags) = if verb == "get" {
        command_args(rest, &["json"])
    } else {
        command_args(rest, &[])
    };
    let json_flag = flags.iter().any(|(k, v)| k == "json" && *v);
    let client = match connect(env, ConnectOpts::default()) {
        Ok(c) => c,
        Err(e) => return CmdResult::fail(2, format!("pacer: {}", e.message)),
    };
    match verb {
        "get" if pos.len() <= 1 => {
            if let Some(key) = pos.first()
                && !CONFIG_KEYS.contains(&key.as_str())
            {
                return CmdResult::fail(2, format!("pacer: unknown config key: {key}"));
            }
            match client.call("config.get", json!({})) {
                Ok(result) => {
                    let keys = result.get("keys").cloned().unwrap_or(Value::Object(Default::default()));
                    let out = if let Some(key) = pos.first() {
                        if json_flag {
                            compact(&keys.get(key).cloned().unwrap_or(Value::Null))
                        } else {
                            entry_line(key, keys.get(key).unwrap_or(&Value::Null))
                        }
                    } else if json_flag {
                        compact(&keys)
                    } else {
                        let mut lines = Vec::new();
                        if let Some(obj) = keys.as_object() {
                            for key in CONFIG_KEYS {
                                if let Some(v) = obj.get(*key) {
                                    lines.push(entry_line(key, v));
                                }
                            }
                        }
                        lines.join("\n")
                    };
                    CmdResult::ok(out)
                }
                Err(e) => CmdResult::fail(2, format!("pacer: {}", e.message)),
            }
        }
        "set" if pos.len() == 2 => {
            let params = json!({
                "key": pos[0],
                "value": parse_set_value(&pos[1]),
            });
            match client.call("config.set", params) {
                Ok(result) => {
                    let key = result.get("key").and_then(Value::as_str).unwrap_or("");
                    let previous = result.get("previous").unwrap_or(&Value::Null);
                    let value = result.get("value").unwrap_or(&Value::Null);
                    let mut lines = vec![format!(
                        "{}: {} → {}",
                        key,
                        compact(previous),
                        compact(value)
                    )];
                    if let Some(diff) = result.get("diff").and_then(Value::as_str) {
                        if !diff.is_empty() {
                            lines.push(diff.to_string());
                        }
                    }
                    if let Some(notes) = result.get("notes").and_then(Value::as_array) {
                        for note in notes {
                            if let Some(s) = note.as_str() {
                                lines.push(s.to_string());
                            }
                        }
                    }
                    if let Some(undo) = result.get("undo").and_then(Value::as_str) {
                        lines.push(format!("Undo: {undo}"));
                    }
                    CmdResult::ok(lines.join("\n"))
                }
                Err(e) => CmdResult::fail(2, format!("pacer: {}", e.message)),
            }
        }
        _ => CmdResult::fail(
            2,
            "pacer: usage: pacer config get [key] [--json] | set <key> <value> | migrate",
        ),
    }
}

fn parse_set_value(value: &str) -> Value {
    // config.set accepts scalars and string lists; pass through as a string.
    Value::String(value.to_string())
}