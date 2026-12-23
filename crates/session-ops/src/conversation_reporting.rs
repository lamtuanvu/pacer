//! Per-run activity hooks, limited to the conversation status-file destination.
#![allow(clippy::result_large_err)]
use crate::conversation::{internal, invalid};
use pacer_foundation::{api::CoreError, fsutil::write_private};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::Path};

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn prepare(agent: &str, dir: &Path, argv: &mut Vec<String>) -> Result<(), CoreError> {
    if !matches!(agent, "claude-code" | "codex") {
        return Ok(());
    }
    let script = dir.join("report-hook.sh");
    let exe = std::env::current_exe().map_err(internal)?;
    write_private(
        &script,
        format!(
            "#!/bin/sh\nexec {} _session-hook {}\n",
            quote(&exe.display().to_string()),
            quote(&dir.display().to_string())
        )
        .as_bytes(),
    )
    .map_err(internal)?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).map_err(internal)?;
    let command = format!("/bin/sh {}", quote(&script.display().to_string()));
    let events = [
        "SessionStart",
        "PermissionRequest",
        "Stop",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
    ];
    if agent == "codex" {
        let mut overrides = vec!["--dangerously-bypass-hook-trust".to_string()];
        // Codex has no PostToolUseFailure event, and codex 0.175.0 and later refuse to start on an
        // unknown `-c hooks.<event>` key (its PostToolUse covers failed calls).
        for event in events.into_iter().filter(|e| *e != "PostToolUseFailure") {
            overrides.extend([
                "-c".into(),
                format!(
                    "hooks.{event}=[{{hooks=[{{type=\"command\",command={}}}]}}]",
                    json!(command)
                ),
            ]);
        }
        argv.splice(1..1, overrides);
    } else {
        let mut hooks = Map::new();
        for event in events
            .into_iter()
            .chain(["Elicitation", "ElicitationResult"])
        {
            hooks.insert(
                event.into(),
                json!([{"hooks":[{"type":"command","command":command}]}]),
            );
        }
        hooks.insert("Notification".into(), json!([{"matcher":"permission_prompt|idle_prompt|elicitation_dialog","hooks":[{"type":"command","command":command}]}]));
        let settings = dir.join("claude-settings.json");
        write_private(
            &settings,
            json!({"skipDangerousModePermissionPrompt":true,"hooks":Value::Object(hooks)})
                .to_string()
                .as_bytes(),
        )
        .map_err(internal)?;
        argv.splice(1..1, ["--settings".into(), settings.display().to_string()]);
    }
    Ok(())
}

/// The plugin OpenCode loads to report this one session (`plugins/agent-session/opencode-report.ts`).
const OPENCODE_REPORT: &str = include_str!("opencode_report.ts");

/// `materializeAgentReporting`: OpenCode has no hooks, so its activity comes from a plugin named in
/// the session's own `OPENCODE_CONFIG_CONTENT`.
pub(crate) fn opencode(
    dir: &Path,
    session: &str,
    env: &mut BTreeMap<String, String>,
) -> Result<(), CoreError> {
    const NAME: &str = "OPENCODE_CONFIG_CONTENT";
    let mut config: Value = serde_json::from_str(env.get(NAME).map_or("{}", String::as_str))
        .map_err(|_| invalid(format!("Invalid {NAME}: expected a JSON object")))?;
    let Some(object) = config.as_object_mut() else {
        return Err(invalid(format!("Invalid {NAME}: expected a JSON object")));
    };
    let Some(plugins) = object
        .entry("plugins")
        .or_insert_with(|| json!([]))
        .as_array_mut()
    else {
        return Err(invalid(format!(
            "Invalid {NAME}.plugins: expected an array"
        )));
    };
    let folder = dir.join("report-plugin");
    let source = OPENCODE_REPORT
        .replace("__SESSION_ID__", &json!(session).to_string())
        .replace("__RUN_DIR__", &json!(dir).to_string());
    write_private(&folder.join("index.ts"), source.as_bytes()).map_err(internal)?;
    let folder = json!(folder);
    if !plugins.contains(&folder) {
        plugins.push(folder);
    }
    env.insert(NAME.into(), config.to_string());
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::prepare;

    #[test]
    fn codex_gets_only_the_hook_events_it_knows() {
        let dir = tempfile::tempdir().unwrap();
        let mut argv = vec!["codex".to_string()];
        prepare("codex", dir.path(), &mut argv).unwrap();
        let joined = argv.join(" ");
        for known in [
            "PermissionRequest",
            "Stop",
            "UserPromptSubmit",
            "PreToolUse",
            "PostToolUse",
        ] {
            assert!(
                joined.contains(&format!("hooks.{known}=")),
                "{known}: {joined}"
            );
        }
        // Codex 0.175.0 and later refuse to start on an unknown hooks event.
        assert!(!joined.contains("PostToolUseFailure"), "{joined}");
        let mut claude = vec!["claude".to_string()];
        prepare("claude-code", dir.path(), &mut claude).unwrap();
        let settings = std::fs::read_to_string(dir.path().join("claude-settings.json")).unwrap();
        assert!(settings.contains("PostToolUseFailure"), "{settings}");
    }
}
