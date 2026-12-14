//! Helpers used only by protocol stubs' opt-in assistant scenarios.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub fn tool_names() -> Vec<String> {
    let catalog: Value =
        serde_json::from_str(include_str!("../../../mcp/src/assistant_catalog.json"))
            .unwrap_or(Value::Null);
    catalog
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

pub fn version(scenario: &Value, default: &str) -> bool {
    if std::env::args().any(|a| a == "--version") {
        println!(
            "{}",
            scenario["version"]
                .as_str()
                .or_else(|| scenario["agent_version"].as_str())
                .unwrap_or(default)
        );
        true
    } else {
        false
    }
}

pub fn snapshot() -> Value {
    let run = std::env::var("PACER_HOME").unwrap_or_default();
    let grant = std::env::var("PACER_ASSISTANT_GRANT").unwrap_or_default();
    let entries: Vec<_> = std::fs::read_dir(&run).into_iter().flatten().flatten().filter(|e| e.path().is_file())
        .map(|e| json!({"name":e.file_name().to_string_lossy(),"containsGrant":!grant.is_empty() && std::fs::read_to_string(e.path()).unwrap_or_default().contains(&grant)})).collect();
    let child = ordinary_child().output().ok();
    let child_env = child
        .as_ref()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    json!({"unrelatedChildGrant":child_env.as_ref().map(|s| s.contains("PACER_ASSISTANT_GRANT=")),"pid":std::process::id(),"run":run,"runMode":std::fs::metadata(&run).map(|m|m.permissions().mode() & 0o777).ok(),"files":entries,
        "grantInArgv":!grant.is_empty() && std::env::args().any(|a|a.contains(&grant)),
        "grantPresent":!grant.is_empty(),"ambientToken":std::env::var_os("PACER_TOKEN").is_some(),"workGrant":std::env::var_os("PACER_WORK_GRANT").is_some()})
}

/// Parse the actual issued MCP server. Scenario patches only corrupt this input for negative tests.
pub fn injection(mut server: Value, scenario: &Value) -> Value {
    if !server.is_object() || scenario["ask_mcp_fault"] == "absent" {
        return Value::Null;
    }
    if scenario["ask_mcp_fault"] == "malformed" {
        server["args"] = json!("mcp --assistant");
    }
    server
}

pub fn valid_mcp(server: &Value) -> bool {
    server["command"].as_str().is_some_and(|s| !s.is_empty())
        && server["args"] == json!(["mcp", "--assistant"])
        && server["env"].as_object().is_some_and(|env| {
            env.values().all(|v| v.is_string())
                && [
                    "HOME",
                    "PATH",
                    "PACER_LOGIN_ENV",
                    "PACER_ASSISTANT_GRANT",
                    "PACER_ASSISTANT_TURN",
                    "PACER_ASSISTANT_URL",
                    "PACER_HOME",
                ]
                .iter()
                .all(|k| {
                    env.get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                })
        })
}

pub fn claude_mcp(args: &[String], scenario: &Value) -> Value {
    let raw = args.iter().enumerate().find_map(|(i, a)| {
        a.strip_prefix("--mcp-config=").or_else(|| {
            (a == "--mcp-config")
                .then(|| args.get(i + 1).map(String::as_str))
                .flatten()
        })
    });
    let config: Value = raw
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    let mut server = config["mcpServers"]["pacer"].clone();
    if let Some(env) = server["env"].as_object_mut() {
        for value in env.values_mut() {
            if let Some(key) = value
                .as_str()
                .and_then(|s| s.strip_prefix("${"))
                .and_then(|s| s.strip_suffix('}'))
            {
                *value = std::env::var(key).map(Value::String).unwrap_or(Value::Null);
            }
        }
    }
    injection(server, scenario)
}

pub fn codex_mcp(config: &Value, scenario: &Value) -> Value {
    if config["mcp_servers.pacer.enabled"] != true {
        return Value::Null;
    }
    injection(
        json!({"command":config["mcp_servers.pacer.command"],
        "args":config["mcp_servers.pacer.args"], "env":config["mcp_servers.pacer.env"]}),
        scenario,
    )
}

pub fn acp_mcp(servers: &Value, scenario: &Value) -> Value {
    let Some(server) = servers
        .as_array()
        .filter(|s| s.len() == 1)
        .and_then(|s| s.first())
        .filter(|s| s["name"] == "pacer")
    else {
        return Value::Null;
    };
    let mut env = serde_json::Map::new();
    for entry in server["env"].as_array().into_iter().flatten() {
        let Some(name) = entry["name"].as_str() else {
            return Value::Null;
        };
        if env.insert(name.into(), entry["value"].clone()).is_some() {
            return Value::Null;
        }
    }
    injection(
        json!({"command":server["command"], "args":server["args"], "env":env}),
        scenario,
    )
}

/// An unrelated CLI child gets only ordinary process settings, never the MCP grant.
fn ordinary_child() -> Command {
    let mut cmd = Command::new("/usr/bin/env");
    cmd.env_clear();
    for key in ["HOME", "PATH"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

/// Launch only the issued command, argv and explicit MCP env. No ambient grant fallback.
pub fn call_mcp(server: &Value) -> Value {
    if !valid_mcp(server) {
        return json!({"error":"missing or malformed MCP injection"});
    }
    let mut cmd = Command::new(server["command"].as_str().unwrap_or_default());
    cmd.env_clear();
    cmd.args(
        server["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
    .env("PACER_CORE", "off")
    .env("PACER_NO_SELF_REPAIR", "1")
    .env("PACER_LOGIN_ENV", "off")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    for (key, value) in server["env"].as_object().into_iter().flatten() {
        cmd.env(key, value.as_str().unwrap_or_default());
    }
    let Ok(mut child) = cmd.spawn() else {
        return json!({"error":"MCP spawn failed"});
    };
    let mut input = child.stdin.take();
    if let Some(input) = &mut input {
        for msg in [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"stub","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"tasks_list","arguments":{}}}),
        ] {
            let _ = writeln!(input, "{msg}");
        }
    }
    let (send, receive) = std::sync::mpsc::channel();
    let reader = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    let _ = send.send(value);
                }
            }
        })
    });
    let until = Instant::now() + Duration::from_secs(5);
    let result = loop {
        match receive.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(value) if value["id"] == 2 => break value,
            Ok(_) => continue,
            Err(_) => break json!({"error":"no MCP result"}),
        }
    };
    drop(input);
    let _ = child.kill();
    let _ = child.wait();
    if let Some(reader) = reader {
        let _ = reader.join();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_malformed_injection_never_uses_ambient_credentials() {
        let server = json!({"command":"never-spawn", "args":["mcp","--assistant"], "env":{
            "PACER_ASSISTANT_GRANT":"fixture-grant", "PACER_ASSISTANT_TURN":"fixture-turn",
            "PACER_ASSISTANT_URL":"http://127.0.0.1:1", "PACER_HOME":"fixture-home",
            "HOME":"fixture-home", "PATH":"fixture-bin", "PACER_LOGIN_ENV":"off"
        }});
        assert!(valid_mcp(&server));
        for bad in [Value::Null, json!({}), json!("bad")] {
            assert!(call_mcp(&bad).get("error").is_some());
        }
        for key in ["command", "args", "env"] {
            let mut bad = server.clone();
            bad[key] = Value::Null;
            assert!(call_mcp(&bad).get("error").is_some());
        }
        for key in [
            "PACER_ASSISTANT_GRANT",
            "PACER_ASSISTANT_TURN",
            "PACER_ASSISTANT_URL",
            "PACER_HOME",
        ] {
            let mut bad = server.clone();
            bad["env"][key] = Value::Null;
            assert!(call_mcp(&bad).get("error").is_some());
        }
        let codex = json!({"mcp_servers.pacer.enabled":true,
            "mcp_servers.pacer.command":server["command"], "mcp_servers.pacer.args":server["args"],
            "mcp_servers.pacer.env":server["env"]});
        assert_eq!(codex_mcp(&codex, &Value::Null), server);
        assert!(!valid_mcp(&codex_mcp(&json!({}), &Value::Null)));
        assert!(!valid_mcp(&acp_mcp(
            &json!([{"name":"pacer","command":"bad","env":{}}]),
            &Value::Null
        )));
    }
}
