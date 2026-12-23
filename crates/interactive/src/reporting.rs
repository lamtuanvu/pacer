//! How a live agent tells pacer what it is doing: `planInteractive` (`src/session/reports.ts`)
//! for the agents with hooks, `materializeAgentReporting` for OpenCode, which has none. The
//! settings belong to the run: nothing of the account's own configuration changes.
use crate::trust::Choices;
use pacer_exec::login_env::Env;
use pacer_foundation::fsutil::write_private;
use serde_json::{Map, Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path};

const EVENTS: [&str; 5] = [
    "PermissionRequest",
    "Stop",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
];

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn save(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    write_private(path, text.as_bytes())
        .and_then(|()| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Adds the run's hooks to `argv`. `exe` answers `_session-hook <dir>`. `mcp` holds the person's
/// answers to Claude's project MCP prompt; without them Claude asks.
pub fn hooks(
    agent: &str,
    exe: &Path,
    dir: &Path,
    argv: &mut Vec<String>,
    mcp: Option<&Choices>,
) -> Result<(), String> {
    if !matches!(agent, "claude-code" | "codex") {
        return Ok(());
    }
    let script = dir.join("report-hook.sh");
    let call = format!(
        "#!/bin/sh\nexec {} _session-hook {}\n",
        quote(&exe.display().to_string()),
        quote(&dir.display().to_string())
    );
    save(&script, &call, 0o700)?;
    let command = format!("/bin/sh {}", quote(&script.display().to_string()));
    if agent == "codex" {
        // Codex refuses to start on an unknown `-c hooks.<event>` key, and has no
        // PostToolUseFailure: its PostToolUse covers failed calls.
        let mut overrides = vec!["--dangerously-bypass-hook-trust".to_owned()];
        for event in EVENTS {
            overrides.push("-c".into());
            overrides.push(format!(
                "hooks.{event}=[{{hooks=[{{type=\"command\",command={}}}]}}]",
                json!(command)
            ));
        }
        argv.splice(1..1, overrides);
        return Ok(());
    }
    let hook = json!([{"hooks": [{"type": "command", "command": command}]}]);
    let mut hooks = Map::new();
    for event in
        EVENTS
            .into_iter()
            .chain(["PostToolUseFailure", "Elicitation", "ElicitationResult"])
    {
        hooks.insert(event.into(), hook.clone());
    }
    hooks.insert(
        "Notification".into(),
        json!([{"matcher": "permission_prompt|idle_prompt|elicitation_dialog",
            "hooks": [{"type": "command", "command": command}]}]),
    );
    let mut settings = json!({"skipDangerousModePermissionPrompt": true});
    if let Some(mcp) = mcp {
        settings["enableAllProjectMcpServers"] = json!(true);
        if !mcp.disabled.is_empty() {
            settings["disabledMcpjsonServers"] = json!(mcp.disabled);
        }
        if !mcp.enabled.is_empty() {
            settings["enabledMcpjsonServers"] = json!(mcp.enabled);
        }
    }
    settings["hooks"] = Value::Object(hooks);
    let file = dir.join("claude-settings.json");
    save(&file, &settings.to_string(), 0o600)?;
    argv.splice(1..1, ["--settings".into(), file.display().to_string()]);
    Ok(())
}

const CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
/// The plugin OpenCode loads (`plugins/agent-session/opencode-report.ts`).
const OPENCODE_REPORT: &str = include_str!("opencode_report.ts");

fn opencode_config(env: &Env) -> Result<Map<String, Value>, String> {
    serde_json::from_str::<Value>(env.get(CONFIG).map_or("{}", String::as_str))
        .ok()
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .ok_or_else(|| format!("Invalid {CONFIG}: expected a JSON object"))
}

/// `runnerEnv`: OpenCode's TUI takes its agent and model from the configuration.
pub fn opencode_model(env: &mut Env, model: Option<&str>) -> Result<(), String> {
    let mut config = opencode_config(env)?;
    config.insert("default_agent".into(), json!("build"));
    if let Some(model) = model {
        config.insert("model".into(), json!(model));
    }
    env.insert(CONFIG.into(), Value::Object(config).to_string());
    Ok(())
}

/// Names the reporting plugin of this one session in the run's own configuration.
pub fn opencode_plugin(dir: &Path, session: &str, env: &mut Env) -> Result<(), String> {
    let mut config = opencode_config(env)?;
    let folder = dir.join("report-plugin");
    let Some(plugins) = config
        .entry("plugins")
        .or_insert_with(|| json!([]))
        .as_array_mut()
    else {
        return Err(format!("Invalid {CONFIG}.plugins: expected an array"));
    };
    let source = OPENCODE_REPORT
        .replace("__SESSION_ID__", &json!(session).to_string())
        .replace("__RUN_DIR__", &json!(dir).to_string());
    save(&folder.join("index.ts"), &source, 0o600)?;
    let name = json!(folder);
    if !plugins.contains(&name) {
        plugins.push(name);
    }
    env.insert(CONFIG.into(), Value::Object(config).to_string());
    Ok(())
}

#[cfg(test)]
mod tests;
