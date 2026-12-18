//! The install half of `config.set planner` (`set` in `src/core/config.ts`): after the strategy
//! edit, a front door's installer connects the new planner and retires the old one, and the
//! strategy goes back if it fails. The installer is the door's (`pacer-server-ops`), which owns the
//! compiled-in planners; without one the change is refused rather than half done.
#![allow(clippy::result_large_err)]
use std::{fs, path::Path};

use pacer_config::{strategy::load_strategy, write::atomic_strategy_write};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;

/// Connects `new` and retires `old`: planner objects with `agent` and `account`.
pub type PlannerInstall = fn(&Ctx, &Value, &Value) -> Result<(), CoreError>;

tokio::task_local! {
    pub(crate) static PLANNER_INSTALL: PlannerInstall;
}

/// Runs `config.set` with `install` as the installer of a changed planner.
pub async fn with_planner_install<F: std::future::Future>(
    install: PlannerInstall,
    work: F,
) -> F::Output {
    PLANNER_INSTALL.scope(install, work).await
}

/// The strategy text and planner before the edit.
pub(super) struct Before {
    text: String,
    old: Value,
}

fn same(a: &Value, b: &Value) -> bool {
    a["agent"] == b["agent"] && a["account"] == b["account"]
}

impl Before {
    /// `None` when the strategy cannot be read: the edit itself reports why.
    pub(super) fn read(ctx: &Ctx, path: &Path) -> Option<Self> {
        Some(Self {
            text: fs::read_to_string(path).ok()?,
            old: load_strategy(&ctx.pacer_home).ok()?["planner"].clone(),
        })
    }
}

/// Runs after the edit was written. An unchanged agent and account installs nothing.
pub(super) fn run(ctx: &Ctx, path: &Path, before: &Before) -> Result<(), CoreError> {
    let written =
        fs::read_to_string(path).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
    let strategy = load_strategy(&ctx.pacer_home)
        .map_err(|e| CoreError::new(Code::InvalidInput, e.to_string()))?;
    let new = &strategy["planner"];
    if same(&before.old, new) {
        return Ok(());
    }
    let install = PLANNER_INSTALL.try_with(|install| *install).map_err(|_| {
        CoreError::new(
            Code::Unavailable,
            "changing the planner with integrations: \"install\" is not available in this build yet",
        )
    });
    install
        .and_then(|install| install(ctx, &before.old, new))
        .inspect_err(|_| {
            // Roll back only our own write; do not overwrite a concurrent editor.
            if fs::read_to_string(path).is_ok_and(|now| now == written) {
                let _ = atomic_strategy_write(path, &before.text);
            }
        })
}
