//! Hidden `_service-tick <loop>` used by the Rust/TypeScript parity harness.
//!
//! It is refused unless `PACER_DEBUG_NATIVE=1` so it can never be confused with
//! a user command. With `PACER_TEST_CORE_URL` it builds an HTTP `CoreEffects`
//! against a test Core; without one, effects refuse with `plugin_unavailable`.

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_service::{
    CoreEffects, LoopError, LoopName, Pump, Supervise,
    supervise::NoCoreEffects,
    tick_once,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
};

struct HttpCoreEffects {
    target: (u16, String),
}

impl CoreEffects for HttpCoreEffects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        let target = self.target.clone();
        Box::pin(async move { pacer_core_bridge::loop_effects_sync::http(Some(target), &request).await })
    }
}

/// Records effect kinds for the parity harness and delegates to the real
/// bridge when a test Core URL is configured.
struct RecordingCoreEffects {
    inner: Arc<dyn CoreEffects>,
    recorder: PathBuf,
}

impl CoreEffects for RecordingCoreEffects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        let recorder = self.recorder.clone();
        let kind = request["kind"].as_str().unwrap_or("").to_owned();
        if let Some(parent) = recorder.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&recorder) {
            let _ = writeln!(file, "{kind}");
        }
        let inner = self.inner.clone();
        Box::pin(async move { inner.call(request).await })
    }
}

fn effects(env: &HashMap<String, String>) -> Arc<dyn CoreEffects> {
    let inner: Arc<dyn CoreEffects> =
        if let Some(url) = env.get("PACER_TEST_CORE_URL").and_then(|s| url::Url::parse(s).ok()) {
            if let Some(port) = url.port_or_known_default() {
                let token = url
                    .query_pairs()
                    .find(|(key, _)| key == "token")
                    .map(|(_, value)| value.into_owned())
                    .or_else(|| env.get("PACER_TEST_CORE_TOKEN").cloned())
                    .unwrap_or_default();
                Arc::new(HttpCoreEffects { target: (port, token) })
            } else {
                Arc::new(NoCoreEffects)
            }
        } else {
            Arc::new(NoCoreEffects)
        };
    if let Some(path) = env.get("PACER_TEST_EFFECTS_RECORDER") {
        return Arc::new(RecordingCoreEffects { inner, recorder: PathBuf::from(path) });
    }
    inner
}

fn self_command(env: &HashMap<String, String>) -> Vec<String> {
    if let Some(command) = env.get("PACER_TEST_SELF_COMMAND") {
        let parts = command.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        if !parts.is_empty() {
            return parts;
        }
    }
    std::env::current_exe()
        .map(|path| vec![path.to_string_lossy().into_owned()])
        .unwrap_or_default()
}

pub fn run(args: &[String], env: &HashMap<String, String>) -> i32 {
    if env.get("PACER_DEBUG_NATIVE").map(String::as_str) != Some("1") {
        eprintln!("pacer: _service-tick is a test command");
        return 2;
    }
    let Some(name) = args.get(1).and_then(|value| LoopName::parse(value)) else {
        eprintln!("pacer: _service-tick expects a known loop name");
        return 2;
    };
    let home = env
        .get("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let pacer_home = env
        .get("PACER_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".pacer"));
    let now = env
        .get("PACER_TEST_NOW")
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or_else(pacer_foundation::ctx::unix_now);
    let ctx = Ctx::with(home, pacer_home, env.clone(), now);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("pacer-service tick runtime");
    let result = runtime.block_on(async {
        match name {
            LoopName::Supervise => {
                let supervise = Supervise::new(effects(env), self_command(env));
                tick_once(&supervise, &ctx).await
            }
            LoopName::Pump => {
                let pump = Pump::new(effects(env));
                tick_once(&pump, &ctx).await
            }
            other => Err(LoopError::other(format!("service loop {other} is not implemented"))),
        }
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pacer: _service-tick {name} failed: {error}");
            1
        }
    }
}

/// Re-exported for a focused dispatch test.
pub fn is_service_tick(args: &[String]) -> bool {
    args.first().is_some_and(|arg| arg == "_service-tick")
}

/// Keeps the `Code` import honest: the refused-effects path is a real CoreError.
#[allow(dead_code)]
fn no_core() -> CoreError {
    CoreError::new(Code::PluginUnavailable, "no Core for loop effects")
}
