//! `desktop.update.*` against the runtime of this service home (`src/api/ops-desktop-update.ts`
//! and `desktopUpdateRuntime`). Parameters arrive already validated by
//! `pacer_config_ops::desktop_update_ops::bridge_params`. Without a registered runtime the
//! operations answer what TypeScript answers now that the desktop app manages its own updates
//! (ADR 0034) and adoption is retired (ADR 0036): `status` is always idle, the rest refuse.
use crate::machine::Runtime;
use crate::policy::Request;
use pacer_foundation::api::{Code, CoreError};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

fn registry() -> &'static Mutex<HashMap<PathBuf, Weak<Runtime>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<Runtime>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(home: &Path) -> PathBuf {
    home.canonicalize().unwrap_or_else(|_| home.to_path_buf())
}

/// Registers the runtime of `home` (`registerDesktopUpdateRuntime`); it stays registered while
/// the returned runtime lives.
pub fn register(runtime: &Arc<Runtime>) {
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key(runtime.home()), Arc::downgrade(runtime));
}

pub fn unregister(home: &Path) {
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key(home));
}

/// The live runtime of `home`, if any.
pub fn runtime(home: &Path) -> Option<Arc<Runtime>> {
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key(home))
        .and_then(Weak::upgrade)
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, CoreError> {
    params[key]
        .as_str()
        .ok_or_else(|| CoreError::new(Code::InvalidInput, format!("{key} is required")))
}

fn request(params: &Value) -> Result<Request, CoreError> {
    Ok(Request {
        installation_id: text(params, "installationId")?.to_owned(),
        request_id: text(params, "requestId")?.to_owned(),
        expect_revision: params["expectRevision"]
            .as_u64()
            .ok_or_else(|| CoreError::new(Code::InvalidInput, "expectRevision is required"))?,
    })
}

/// Where a person gets the latest app by hand (`LATEST_RELEASE_URL` of `src/update/desktop-status.ts`).
const LATEST_RELEASE_URL: &str = "https://github.com/lamtuanvu/pacer/releases/latest";

/// What `src/api/ops-desktop-update.ts` answers: an idle, app-managed status and no action.
fn retired(op: &str, params: &Value) -> Result<Value, CoreError> {
    match op {
        "desktop.update.status" => Ok(serde_json::json!({
            "installationId": text(params, "installationId")?, "revision": 0, "phase": "idle",
            "transactionId": null, "autoDownload": false, "checkedAt": null, "blockers": [],
            "downloadedBytes": 0, "totalBytes": null, "current": pacer_update::current_version(),
            "target": null, "releaseNotes": null, "ownership": "managed", "actions": [],
            "error": {"code": "app_managed", "message": "The desktop app manages its own updates",
                "hint": format!("Open pacer and use Settings > Updates. An app from 0.22.x or earlier can't update itself: get the latest pacer app at {LATEST_RELEASE_URL}")},
        })),
        "desktop.update.adopt" | "desktop.update.adoptCancel" => Err(CoreError::new(
            Code::NotAllowed,
            "Service adoption is retired",
        )
        .hint("Open pacer and choose Use the app's service in Settings > Updates.")),
        _ => Err(
            CoreError::new(Code::NotAllowed, "The desktop app manages its own updates")
                .hint("Open pacer and use Settings > Updates."),
        ),
    }
}

/// Runs one validated `desktop.update.*` operation.
pub fn call(home: &Path, op: &str, params: &Value) -> Result<Value, CoreError> {
    let Some(runtime) = runtime(home) else {
        return retired(op, params);
    };
    match op {
        "desktop.update.status" => runtime.status(text(params, "installationId")?),
        "desktop.update.check" => runtime.check(&request(params)?),
        "desktop.update.download" => runtime.download(&request(params)?),
        "desktop.update.restart" => {
            let request = request(params)?;
            // The client is the verified desktop session's, never the caller's.
            runtime.bound_client_id(&request.installation_id)?;
            runtime.restart(&request, text(params, "version")?)
        }
        "desktop.update.cancel" => runtime.cancel(&request(params)?),
        "desktop.update.configure" => runtime.configure(
            &request(params)?,
            params["autoDownload"]
                .as_bool()
                .ok_or_else(|| CoreError::new(Code::InvalidInput, "autoDownload is required"))?,
        ),
        "desktop.update.adopt" | "desktop.update.adoptCancel" => runtime.adopt(&request(params)?),
        _ => Err(CoreError::new(Code::NotFound, "unknown desktop update op")),
    }
}
