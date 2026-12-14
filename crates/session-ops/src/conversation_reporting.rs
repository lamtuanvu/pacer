//! Per-run activity hooks, limited to the conversation status-file destination.
#![allow(clippy::result_large_err)]
use crate::conversation::internal;
use pacer_foundation::{api::CoreError, fsutil::write_private};
use serde_json::{Map, Value, json};
use std::{os::unix::fs::PermissionsExt, path::Path};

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
        for event in events {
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
