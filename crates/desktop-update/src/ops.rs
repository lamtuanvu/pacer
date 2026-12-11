//! `desktop.update.*` against the runtime of this service home (`src/api/ops-desktop-update.ts`
//! and `desktopUpdateRuntime`). Parameters arrive already validated by
//! `pacer_config_ops::desktop_update_ops::bridge_params`. Without a registered runtime every
//! operation is unavailable, exactly as a TypeScript service with no native registration.
use crate::deps::unavailable;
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

/// Runs one validated `desktop.update.*` operation.
pub fn call(home: &Path, op: &str, params: &Value) -> Result<Value, CoreError> {
    let runtime = runtime(home).ok_or_else(unavailable)?;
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
        "desktop.update.adopt" => runtime.adopt(&request(params)?),
        "desktop.update.adoptCancel" => runtime.adopt_cancel(&request(params)?),
        _ => Err(CoreError::new(Code::NotFound, "unknown desktop update op")),
    }
}
