//! Native `task.attach` target launcher (`src/session/service.ts` `openSession`): the terminal
//! app (a preset or a `{cmd}` template split without a shell) or a tmux split. A headless host
//! (no desktop, or an SSH session) lists neither and gets the copyable `pacer attach <id>`.
#![allow(clippy::result_large_err)]

use crate::info::session_info;
use crate::opener::{NativeTerminalOpener, TerminalDeps, TerminalOpener};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_sessions::targets::{attach_command, terminal_recipe, valid_task_id};
use serde_json::{Value, json};

async fn launch_viewer(argv: &[String], deps: &TerminalDeps) -> bool {
    if argv.is_empty() {
        return false;
    }
    if cfg!(target_os = "macos") && (argv[0] == "open" || argv[0] == "osascript") {
        return deps.run(argv.to_vec(), 15_000).await.code == 0;
    }
    deps.run(argv.to_vec(), 15_000).await.code == 0
}

pub async fn open_session(
    ctx: &Ctx,
    id: &str,
    target: &str,
    opener: &dyn TerminalOpener,
    deps: &TerminalDeps,
) -> Result<Value, CoreError> {
    if !valid_task_id(id) {
        return Err(CoreError::new(
            Code::InvalidInput,
            "invalid session task id",
        ));
    }
    let fallback = json!({
        "opened": false,
        "command": attach_command(id).map_err(|_| CoreError::new(Code::InvalidInput, "invalid session task id"))?,
    });
    let info = session_info(ctx, id, true).await?;
    let targets = info["targets"].as_array().cloned().unwrap_or_default();
    let has_target = targets.iter().any(|entry| entry.as_str() == Some(target));
    // `orca` stays in the schema for old clients but is never listed or opened (Orca dropped).
    if !has_target || matches!(target, "app" | "here" | "orca") {
        return Ok(fallback);
    }

    let attach = attach_command(id)
        .map_err(|_| CoreError::new(Code::InvalidInput, "invalid session task id"))?;
    if target == "tmux" {
        let argv = vec!["tmux".into(), "split-window".into(), attach.clone()];
        return Ok(if deps.run(argv, 15_000).await.code == 0 {
            json!({"opened": true})
        } else {
            fallback
        });
    }

    if target == "terminal" {
        let setting = crate::info::terminal_setting(ctx);
        let Some(setting) = setting else {
            return Ok(fallback);
        };
        // As in TypeScript, a setting that does not make a recipe falls back to the command.
        let Ok(argv) = terminal_recipe(&setting, id, deps.platform) else {
            return Ok(fallback);
        };
        return Ok(if launch_viewer(&argv, deps).await {
            json!({"opened": true})
        } else {
            fallback
        });
    }

    let _ = opener;
    Ok(fallback)
}

pub(crate) async fn open_session_native(
    ctx: &Ctx,
    id: &str,
    target: &str,
) -> Result<Value, CoreError> {
    let deps = TerminalDeps::native(ctx);
    open_session(ctx, id, target, &NativeTerminalOpener, &deps).await
}
