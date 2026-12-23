//! The bundled plugins in the registry: their rows, and the calls the host answers itself.
//!
//! `Host::snapshot` lists one row per entry of `pacer_plugin_ops::bundled` before any folder,
//! with the state that module derives. A folder named like a bundled plugin is not listed and is
//! logged once (TypeScript `refusedShadows`).
//!
//! A request to a bundled plugin never starts a child. A plugin the host runs in-process (class B)
//! registers a [`Builtin`]; its `capability.*` requests go to the same [`Session`] an installed
//! plugin's do, granted the capability names its manifest declares. A bundled plugin whose consumer
//! is compiled-in code (class A) registers nothing and answers only `diagnostic.ping`.

use crate::{
    error::CallError,
    host::Host,
    seal::CallSeal,
    session::{Opening, Session},
};
use pacer_foundation::Ctx;
use pacer_plugin_host::{ParsedManifest, parse_manifest};
use pacer_plugin_ops::{
    bundled::{self, Builtin, BuiltinCaps, Row},
    public::Entry,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::time::{Instant, timeout_at};

/// What the host keeps for its bundled plugins.
#[derive(Default)]
pub(crate) struct Builtins {
    table: OnceLock<HashMap<&'static str, Arc<dyn Builtin>>>,
    /// One turn at a time for a plugin whose manifest says `reentrant: false`.
    serial: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Folders already logged as shadowing a bundled plugin.
    shadows: Mutex<HashSet<String>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The parsed manifest of bundled plugin `id`, once.
fn parsed(id: &str) -> Option<&'static ParsedManifest> {
    static PARSED: OnceLock<HashMap<String, ParsedManifest>> = OnceLock::new();
    PARSED
        .get_or_init(|| {
            bundled::rows()
                .iter()
                .filter_map(|row| {
                    Some((row.id.clone(), parse_manifest(row.manifest.clone()).ok()?))
                })
                .collect()
        })
        .get(id)
}

/// `net_scopes`, read again only when the strategy file changes (a snapshot is taken per call).
fn classifier_scopes(home: &std::path::Path) -> Option<Vec<String>> {
    type Cached = (std::path::PathBuf, u128, u64, Option<Vec<String>>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let meta = std::fs::metadata(home.join("strategy.yaml")).ok();
    let stamp = meta.as_ref().map_or((0, 0), |m| {
        let at = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        (at, m.len())
    });
    if let Some((path, at, len, scopes)) = locked(&CACHE).as_ref()
        && path == home
        && (*at, *len) == stamp
    {
        return scopes.clone();
    }
    let scopes = pacer_routing::classifier::net_scopes(home);
    *locked(&CACHE) = Some((home.to_path_buf(), stamp.0, stamp.1, scopes.clone()));
    scopes
}

/// The manifest a row lists. `pacer-classify` shows the `net.http` scopes of the configured adapters
/// (TypeScript `classifierGeneration`); every other row lists its embedded manifest.
fn listed(ctx: &Ctx, row: &Row) -> Value {
    let mut manifest = row.manifest.clone();
    if row.id == "pacer-classify"
        && let Some(scopes) = classifier_scopes(&ctx.pacer_home)
        && let Some(capabilities) = manifest["capabilities"].as_array_mut()
    {
        for capability in capabilities.iter_mut().filter(|c| c["name"] == "net.http") {
            capability["scopes"] = json!(scopes);
        }
    }
    manifest
}

impl Host {
    /// Register the plugins this host runs in-process, by id. Once, before the first request;
    /// a later call is ignored.
    pub fn set_builtins(&self, builtins: HashMap<&'static str, Arc<dyn Builtin>>) {
        let _ = self.builtins.table.set(builtins);
    }

    /// Whether a plugin runs in-process under `id` (`false` for a bundled plugin whose consumer is compiled-in code).
    pub fn has_builtin(&self, id: &str) -> bool {
        self.builtins
            .table
            .get()
            .is_some_and(|table| table.contains_key(id))
    }

    /// The bundled rows, in table order.
    pub(crate) fn bundled_rows(&self, ctx: &Ctx, config: &Value) -> Vec<Entry> {
        bundled::rows()
            .iter()
            .map(|row| {
                let state = bundled::state_in(ctx, row, config);
                let grant = config["installed"]
                    .get(&row.id)
                    .cloned()
                    .unwrap_or(Value::Null);
                bundled::entry(row, listed(ctx, row), grant, &state)
            })
            .collect()
    }

    /// Whether folder `id` is hidden by a bundled plugin of the same name; logs it the first time.
    pub(crate) fn shadowed(&self, id: &str) -> bool {
        if !bundled::is_bundled(id) {
            return false;
        }
        if locked(&self.builtins.shadows).insert(id.to_owned()) {
            self.log_tagged(
                id,
                "refused",
                &format!("installed folder shadows the bundled plugin {id}"),
            );
        }
        true
    }

    /// Forget logged shadows whose folder is gone, so a folder that comes back is logged again.
    pub(crate) fn forget_shadows(&self, present: &HashSet<String>) {
        locked(&self.builtins.shadows).retain(|id| present.contains(id));
    }

    /// A request to bundled plugin `id`: refused unless the row is on; otherwise the registered
    /// [`Builtin`] answers through a [`Session`] built exactly as an installed plugin's.
    pub(crate) async fn call_builtin(
        &self,
        ctx: &Ctx,
        id: &str,
        method: &str,
        params: Value,
        deadline: Duration,
        seal: CallSeal,
    ) -> Result<Value, CallError> {
        let until = Instant::now() + deadline;
        if !self.is_serving() {
            return Err(CallError::Unavailable(format!(
                "plugin {id} is not running: the pacer service is not running, and plugins run only inside it"
            )));
        }
        let unavailable = |m: String| CallError::Unavailable(m);
        let state = bundled::state(ctx, id)
            .map_err(|e| unavailable(e.message))?
            .ok_or_else(|| CallError::Unknown(format!("unknown plugin {id}")))?;
        if !state.is_on() {
            return Err(unavailable(format!(
                "plugin {id} is {}{}",
                state.state,
                state.error.map_or(String::new(), |e| format!(": {e}"))
            )));
        }
        let table = self.builtins.table.get();
        let Some(builtin) = table.and_then(|t| t.get(id)).cloned() else {
            // Nothing in-process answers for it: the liveness check still does, as a plugin's would.
            if method == "diagnostic.ping" {
                return Ok(bundled::ping());
            }
            return Err(unavailable(format!(
                "plugin {id} answers no request in this build: {method}"
            )));
        };
        let manifest = parsed(id)
            .cloned()
            .ok_or_else(|| unavailable(format!("plugin {id} has no valid manifest")))?;
        let reentrant = manifest.wire.reentrant;
        let turn = if reentrant {
            None
        } else {
            let lock = locked(&self.builtins.serial)
                .entry(id.to_owned())
                .or_default()
                .clone();
            Some(timeout_at(until, lock.lock_owned()).await.map_err(|_| {
                CallError::Timeout(format!(
                    "plugin {id} was busy past the deadline of {method}"
                ))
            })?)
        };
        let config = pacer_plugin_ops::settings::effective_config(ctx, id)
            .map_err(|e| unavailable(e.message))?;
        let session = Session::open(Opening {
            ctx,
            cfg: self.config(),
            plugin: id,
            method,
            manifest,
            observe: None,
            granted: bundled::granted(id),
            features: Vec::new(),
            config,
            seal,
            deadline: std::time::Instant::now() + until.saturating_duration_since(Instant::now()),
            budget: self.budget(),
        })
        .map_err(|why| {
            CallError::Refused(format!("plugin {id}: the call seal was refused: {why}"))
        })?;
        let (ctx_own, name, who) = (ctx.clone(), method.to_owned(), id.to_owned());
        // Its own task, so a dropped caller stops it and a panic is an answer, not a crash.
        let task = tokio::spawn(pacer_foundation::blocking::may_block(async move {
            let _turn = turn;
            let mut caps = SessionCaps(session);
            let answer = timeout_at(until, builtin.call(&ctx_own, &name, params, &mut caps)).await;
            let mut session = caps.0;
            let answer = match answer {
                Ok(Ok(value)) => session
                    .assemble(value)
                    .map_err(|e| CallError::Refused(format!("plugin {who}: {e}"))),
                Ok(Err(error)) => Err(CallError::Unavailable(format!(
                    "plugin {who}: {}",
                    error.message
                ))),
                Err(_) => Err(CallError::Timeout(format!(
                    "plugin {who} did not answer {name} in time"
                ))),
            };
            session.revoke();
            answer
        }));
        let _abort = AbortOnDrop(task.abort_handle());
        match task.await {
            Ok(answer) => answer,
            Err(error) => Err(unavailable(format!("plugin {id}: {error}"))),
        }
    }
}

/// Ends the call's task when the caller goes away.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The broker a built-in reaches the world through: the call's [`Session`].
struct SessionCaps(Session);

impl BuiltinCaps for SessionCaps {
    fn capability<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, (String, String)>> + Send + 'a>> {
        Box::pin(async move {
            self.0.answer(method, params).await.map_err(|error| {
                (
                    error["data"]["code"].as_str().unwrap_or("error").to_owned(),
                    error["message"].as_str().unwrap_or_default().to_owned(),
                )
            })
        })
    }
}

/// `discover::find` for a plugin folder: an id the bundled table owns names no folder (the
/// shadow rule), so a folder with that id is never read as a policy, classifier or decision plugin.
pub(crate) fn find_folder(
    pacer_home: &std::path::Path,
    id: &str,
) -> Option<crate::discover::Found> {
    if pacer_plugin_ops::bundled::is_bundled(id) {
        return None;
    }
    crate::discover::find(pacer_home, id)
}

#[cfg(test)]
mod find_folder_tests {
    #![allow(clippy::unwrap_used)]
    #[test]
    fn a_folder_with_a_bundled_id_is_not_found() {
        let home = std::env::temp_dir().join(format!("pacer-find-folder-{}", std::process::id()));
        for id in ["pacer-classify", "fx-own"] {
            let dir = home.join("plugins").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("pacer-plugin.json"), "{}").unwrap();
        }
        assert!(super::find_folder(&home, "pacer-classify").is_none());
        assert!(super::find_folder(&home, "fx-own").is_some());
        let _ = std::fs::remove_dir_all(&home);
    }
}
