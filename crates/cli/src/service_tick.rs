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
    Broker, Certification, CoreEffects, CoreUsageRefresher, LoopError, LoopName, Observations,
    Supervise, Usage,
    clean::sweep_once,
    recover_jobs,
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

fn effects(env: &HashMap<String, String>) -> Arc<dyn CoreEffects> {
    if let Some(url) = env.get("PACER_TEST_CORE_URL").and_then(|s| url::Url::parse(s).ok()) {
        if let Some(port) = url.port_or_known_default() {
            let token = url
                .query_pairs()
                .find(|(key, _)| key == "token")
                .map(|(_, value)| value.into_owned())
                .or_else(|| env.get("PACER_TEST_CORE_TOKEN").cloned())
                .unwrap_or_default();
            return Arc::new(HttpCoreEffects { target: (port, token) });
        }
    }
    Arc::new(NoCoreEffects)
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
    // Job recovery is a once-at-start step, not a scheduled service loop: it has
    // no `LoopName`, and parity tests drive it through the same hidden command.
    let jobs = args.get(1).is_some_and(|value| value == "jobs");
    let name = if jobs {
        None
    } else {
        match args.get(1).and_then(|value| LoopName::parse(value)) {
            Some(name) => Some(name),
            None => {
                eprintln!("pacer: _service-tick expects a known loop name");
                return 2;
            }
        }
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
        if jobs {
            recover_jobs(&ctx).map(|_| ())
        } else {
            match name {
                Some(LoopName::Supervise) => {
                    let supervise = Supervise::new(effects(env), self_command(env));
                    tick_once(&supervise, &ctx).await
                }
                Some(LoopName::Sweep) => sweep_once(&ctx, effects(env).as_ref()).await,
                Some(LoopName::History) => {
                    let ctx = ctx.clone();
                    tokio::task::spawn_blocking(move || pacer_service::maintain_history(&ctx))
                        .await
                        .map_err(|error| LoopError::other(error.to_string()))?
                }
                Some(LoopName::Broker) => {
                    let broker = Broker {
                        effects: effects(env),
                    };
                    tick_once(&broker, &ctx).await
                }
                Some(LoopName::Certification) => {
                    let certification = Certification {
                        effects: effects(env),
                    };
                    tick_once(&certification, &ctx).await
                }
                Some(LoopName::Usage) => {
                    let usage = Usage::new(Arc::new(CoreUsageRefresher {
                        effects: effects(env),
                    }));
                    tick_once(&usage, &ctx).await
                }
                Some(LoopName::Observations) => {
                    let observations = Observations {
                        effects: effects(env),
                    };
                    tick_once(&observations, &ctx).await
                }
                Some(other) => Err(LoopError::other(format!("service loop {other} is not implemented"))),
                None => unreachable!("validated above"),
            }
        }
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("pacer: _service-tick {} failed: {error}", args[1]);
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
