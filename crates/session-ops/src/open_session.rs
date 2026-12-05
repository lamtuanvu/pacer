//! Native `task.attach` target launcher (`src/session/service.ts` `openSession`).
#![allow(clippy::result_large_err)]

use crate::info::session_info;
use crate::opener::{NativeTerminalOpener, TerminalDeps, TerminalOpener};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_sessions::targets::{attach_command, terminal_recipe, valid_task_id};
use pacer_store::TaskStore;
use serde_json::{Value, json};

fn internal(error: impl std::fmt::Display) -> CoreError {
    CoreError::new(Code::Internal, error.to_string())
}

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
    let info = session_info(ctx, id, None, true).await?;
    let targets = info["targets"].as_array().cloned().unwrap_or_default();
    let has_target = targets.iter().any(|entry| entry.as_str() == Some(target));
    if !has_target || target == "app" || target == "here" {
        return Ok(fallback);
    }
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let task = store
        .read(id)
        .map_err(internal)?
        .ok_or_else(|| CoreError::new(Code::UnknownTask, format!("unknown task {id}")))?;

    if target == "orca" {
        let workers = load_orca_workers(ctx);
        let worker = workers
            .into_iter()
            .find(|entry| entry.get("taskId").and_then(Value::as_str) == Some(id));
        let response = if info["host"].as_str() == Some("orca")
            && worker.as_ref().and_then(|w| w.get("terminal")).is_some()
        {
            deps.run(
                vec![
                    "orca".into(),
                    "terminal".into(),
                    "switch".into(),
                    "--terminal".into(),
                    worker
                        .as_ref()
                        .and_then(|w| w.get("terminal"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .into(),
                ],
                15_000,
            )
            .await
        } else {
            let worktree = task
                .pointer("/result/worktree")
                .or_else(|| task.get("worktree"))
                .and_then(Value::as_str)
                .or_else(|| task.pointer("/brief/repo").and_then(Value::as_str))
                .unwrap_or("");
            let attach = attach_command(id).map_err(|_| {
                CoreError::new(Code::InvalidInput, "invalid session task id")
            })?;
            deps.run(
                vec![
                    "orca".into(),
                    "terminal".into(),
                    "create".into(),
                    "--worktree".into(),
                    format!("path:{worktree}"),
                    "--title".into(),
                    format!("pacer {id}"),
                    "--command".into(),
                    attach,
                ],
                15_000,
            )
            .await
        };
        return Ok(if response.code == 0 {
            json!({"opened": true})
        } else {
            fallback
        });
    }

    let attach = attach_command(id).map_err(|_| {
        CoreError::new(Code::InvalidInput, "invalid session task id")
    })?;
    if target == "tmux" {
        let argv = vec![
            "tmux".into(),
            "split-window".into(),
            attach.clone(),
        ];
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
        let argv = terminal_recipe(&setting, id, deps.platform)
            .map_err(|error| CoreError::new(Code::InvalidInput, error.to_string()))?;
        return Ok(if launch_viewer(&argv, deps).await {
            json!({"opened": true})
        } else {
            fallback
        });
    }

    let _ = opener;
    Ok(fallback)
}

fn load_orca_workers(ctx: &Ctx) -> Vec<Value> {
    let path = ctx.pacer_home.join("orca.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    value
        .get("workers")
        .and_then(Value::as_object)
        .map(|workers| workers.values().cloned().collect())
        .unwrap_or_default()
}


pub(crate) async fn open_session_native(
    ctx: &Ctx,
    id: &str,
    target: &str,
) -> Result<Value, CoreError> {
    let deps = TerminalDeps::native(ctx);
    open_session(ctx, id, target, &NativeTerminalOpener, &deps).await
}