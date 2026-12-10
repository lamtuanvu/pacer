//! `service.status`: the login service's registration file and its service-manager state
//! (`serviceBackend(ctx).status(2000)` in `src/service/index.ts`).
use crate::{js, object, refuse_enforcement};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::{Value, json};
use std::path::Path;

/// TypeScript refuses other platforms. Native OTA fixture builds manage a sandbox label that
/// only the compiled TypeScript fixture policy knows.
pub(crate) fn stays_forwarded(ctx: &Ctx) -> bool {
    match std::env::consts::OS {
        "linux" => false,
        "macos" => ota_fixture(ctx),
        _ => true,
    }
}

fn ota_fixture(ctx: &Ctx) -> bool {
    if option_env!("PACER_OTA_FIXTURE_POLICY").is_some_and(|policy| !policy.is_empty()) {
        return true;
    }
    fn name(path: Option<&Path>) -> Option<&str> {
        path.and_then(Path::file_name).and_then(|n| n.to_str())
    }
    let home = ctx.pacer_home.as_path();
    let parent = home.parent();
    let live = parent.and_then(Path::parent);
    name(Some(home)) == Some("home")
        && name(live) == Some("live")
        && name(live.and_then(Path::parent)) == Some(".work")
        && parent.is_some_and(|p| p.join("ota").is_dir())
}

pub fn service_status(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        refuse_enforcement(ctx)?;
        object(&params)?;
        let env = ctx.env.clone();
        // The registration file and the service manager the gate chose: never a bare
        // `launchctl` or `systemctl` run from here.
        let (installed, running, pid) =
            tokio::task::spawn_blocking(move || pacer_install::service::status_brief(&env))
                .await
                .map_err(|e| CoreError::new(Code::Internal, format!("service status: {e}")))?;
        let mut status = json!({"installed": installed, "running": running});
        if let Some(pid) = pid {
            status["pid"] = js::number(f64::from(pid));
        }
        Ok(status)
    })
}
