//! Parity driver: one JSON line on stdin, snapshot JSON on stdout.

use pacer_foundation::Ctx;
use pacer_plugin_registry::{BundledRow, CallIssue, PluginRegistry, RegistryEnv};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let line = io::stdin().lock().lines().next().transpose()?;
    let Some(line) = line else {
        return Ok(());
    };
    let input: Value = serde_json::from_str(&line)?;
    match input["op"].as_str() {
        Some("snapshot") => snapshot(input),
        Some("spawn_spec") => spawn_spec_op(input),
        Some("call_authority") => call_authority_op(input),
        Some("owner_call") => owner_call_op(input),
        other => {
            writeln!(
                io::stdout(),
                "{}",
                json!({"error":{"code":"invalid_input","message":format!("unknown op {other:?}")}})
            )?;
            Ok(())
        }
    }
}

fn build_registry(input: &Value) -> Result<PluginRegistry, Box<dyn std::error::Error>> {
    let home = path_field(input, "home")?;
    let pacer_home = path_field(input, "pacerHome")?;
    let mut env_map: HashMap<String, String> = HashMap::new();
    if let Some(env) = input.get("env").and_then(Value::as_object) {
        for (k, v) in env {
            if let Some(s) = v.as_str() {
                env_map.insert(k.clone(), s.into());
            }
        }
    }
    let ctx = Ctx::with(home, pacer_home, env_map, 1.0);
    let bundled = pacer_bundled::ordered()
        .into_iter()
        .map(|(id, manifest, exe)| BundledRow::from_ordered(id, manifest, exe))
        .collect();
    let reg = PluginRegistry::new(bundled, RegistryEnv::from_ctx(&ctx));
    Ok(reg)
}

fn ctx_from(input: &Value) -> Result<Ctx, Box<dyn std::error::Error>> {
    let home = path_field(input, "home")?;
    let pacer_home = path_field(input, "pacerHome")?;
    let mut env_map: HashMap<String, String> = HashMap::new();
    if let Some(env) = input.get("env").and_then(Value::as_object) {
        for (k, v) in env {
            if let Some(s) = v.as_str() {
                env_map.insert(k.clone(), s.into());
            }
        }
    }
    Ok(Ctx::with(home, pacer_home, env_map, 1.0))
}

fn snapshot(input: Value) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = ctx_from(&input)?;
    let reg = build_registry(&input)?;
    if let Some(crashes) = input.get("crashes").and_then(Value::as_array) {
        for row in crashes {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let reason = row["reason"].as_str().unwrap_or("exited");
            let at = row["at"].as_u64().unwrap_or(0);
            let _ = reg.record_crash_at(&ctx, id, reason, at);
        }
    }
    if let Some(ready) = input.get("readyIds").and_then(Value::as_array) {
        for row in ready {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let protocol = row["protocol"].as_str().unwrap_or("1.0");
            let served: Vec<String> = row["served"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let _ = reg.mark_ready(&ctx, id, protocol, &served);
        }
    }
    match reg.snapshot(&ctx) {
        Ok(result) => writeln!(io::stdout(), "{}", json!({"result": result}))?,
        Err(error) => writeln!(
            io::stdout(),
            "{}",
            json!({"error":{"code": format!("{:?}", error.code), "message": error.message}})
        )?,
    }
    Ok(())
}

fn spawn_spec_op(input: Value) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = ctx_from(&input)?;
    let reg = build_registry(&input)?;
    let Some(id) = input["id"].as_str() else {
        return write_error("invalid_input", "missing id");
    };
    match reg.spawn_spec(&ctx, id) {
        Ok(result) => writeln!(io::stdout(), "{}", json!({"result": result}))?,
        Err(error) => writeln!(
            io::stdout(),
            "{}",
            json!({"error":{"code": format!("{:?}", error.code), "message": error.message}})
        )?,
    }
    Ok(())
}

fn call_authority_op(input: Value) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = ctx_from(&input)?;
    let reg = build_registry(&input)?;
    let Some(id) = input["id"].as_str() else {
        return write_error("invalid_input", "missing id");
    };
    let method = input["method"].as_str().unwrap_or("diagnostic.ping");
    let issue: CallIssue =
        serde_json::from_value(input.get("issue").cloned().unwrap_or(json!({})))?;
    match reg.call_authority(&ctx, id, method, &issue) {
        Ok(result) => writeln!(io::stdout(), "{}", json!({"result": result}))?,
        Err(error) => writeln!(
            io::stdout(),
            "{}",
            json!({"error":{"code": format!("{:?}", error.code), "message": error.message}})
        )?,
    }
    Ok(())
}

fn owner_call_op(input: Value) -> Result<(), Box<dyn std::error::Error>> {
    let ctx = ctx_from(&input)?;
    let reg = build_registry(&input)?;
    let Some(id) = input["id"].as_str() else {
        return write_error("invalid_input", "missing id");
    };
    let method = input["method"].as_str().unwrap_or("diagnostic.ping");
    let params = input.get("params").cloned().unwrap_or(json!({}));
    let deadline_ms = input.get("deadlineMs").and_then(Value::as_u64);
    let issue: CallIssue =
        serde_json::from_value(input.get("issue").cloned().unwrap_or(json!({})))?;
    match reg.owner_call(&ctx, id, method, params, deadline_ms, &issue) {
        Ok(result) => writeln!(
            io::stdout(),
            "{}",
            json!({
                "result": {
                    "params": result.params,
                    "hostMethods": result.host_methods,
                    "callerMethods": result.caller_methods,
                }
            })
        )?,
        Err(error) => writeln!(
            io::stdout(),
            "{}",
            json!({"error":{"code": format!("{:?}", error.code), "message": error.message}})
        )?,
    }
    Ok(())
}

fn write_error(code: &str, message: &str) -> Result<(), Box<dyn std::error::Error>> {
    writeln!(
        io::stdout(),
        "{}",
        json!({"error":{"code": code, "message": message}})
    )?;
    Ok(())
}

fn path_field(input: &Value, key: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    input[key]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| format!("missing {key}").into())
}
