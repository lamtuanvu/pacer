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
    json!({"pid":std::process::id(),"run":run,"runMode":std::fs::metadata(&run).map(|m|m.permissions().mode() & 0o777).ok(),"files":entries,
        "grantInArgv":!grant.is_empty() && std::env::args().any(|a|a.contains(&grant)),
        "grantPresent":!grant.is_empty(),"ambientToken":std::env::var_os("PACER_TOKEN").is_some(),"workGrant":std::env::var_os("PACER_WORK_GRANT").is_some()})
}

/// Runs only the explicitly injected MCP executable. The same scoped grant is needed by its intended MCP child;
/// every ambient owner/work/run credential is excluded. The surrounding agent process owns this child group.
pub fn call_mcp(scenario: &Value) -> Value {
    let Some(command) = scenario["ask_mcp_command"].as_str() else {
        return json!({"error":"no MCP fixture command"});
    };
    let mut cmd = Command::new(command);
    cmd.args(["mcp", "--assistant"])
        .env_clear()
        .env("PACER_CORE", "off")
        .env("PACER_NO_SELF_REPAIR", "1")
        .env("PACER_LOGIN_ENV", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for k in [
        "HOME",
        "PATH",
        "PACER_HOME",
        "PACER_ASSISTANT_GRANT",
        "PACER_ASSISTANT_TURN",
        "PACER_ASSISTANT_URL",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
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
