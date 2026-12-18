//! A decision engine that is a plugin (`dispatch.engine: plugin:<id>`): `pluginDecisionEngine`
//! in `src/dispatch/plugin-adapters.ts` and the fallback of `previewDispatch`
//! (`src/core/dispatch.ts`).
//!
//! The service that hosts plugins registers an [`EnginePlugins`](pacer_dispatch::engine_host::EnginePlugins) for its home; with none
//! registered no plugin is ready and none can be asked. A preview asks the plugin
//! (`decision.decide`) under the decision's own timer, a read-only explanation asks it only when
//! it is already `ready` (it starts nothing). Anything but a valid proposal is a failed
//! decision: the ladder answers when `engineFallback` is `ladder`, with the failure recorded as
//! `fallback`; otherwise the preview carries the failure and its `onNoMatch` action.
#![allow(clippy::result_large_err)]
use pacer_dispatch::engine_host::provider;
use pacer_dispatch::{Outcome, begin, run_ladder};
use pacer_foundation::{Ctx, api::CoreError};
use serde_json::{Value, json};
use std::time::Duration;
use std::time::Instant;

/// What a decision ran as.
pub struct Decided {
    /// The `DispatchPreview` (without `excluded` and `uncertainty`).
    pub preview: Value,
    /// A read-only decision whose plugin was not running: `engine_not_running`.
    pub not_running: Option<String>,
}

/// `runDecision` with the engine the strategy names, then the ladder when the engine failed and
/// `engineFallback` says so. `read_only` is an explanation (no plugin is started).
pub async fn decide(
    ctx: &Ctx,
    config: &Value,
    request: Value,
    read_only: bool,
) -> Result<Decided, CoreError> {
    let engine = config["engine"].as_str().unwrap_or("ladder");
    let plugin = engine.strip_prefix("plugin:");
    let host = plugin.and_then(|_| provider(&ctx.pacer_home));
    let now = ctx.now;
    let clock = || {
        let started = Instant::now();
        move || now + started.elapsed().as_secs_f64()
    };
    let (Some(id), host) = (plugin, host) else {
        let preview = run_ladder(request, clock())?;
        return Ok(Decided {
            preview,
            not_running: None,
        });
    };
    if read_only && !host.as_ref().is_some_and(|host| host.is_ready(ctx, id)) {
        let preview = run_ladder(request, clock())?;
        return Ok(Decided {
            preview,
            not_running: Some(engine.to_owned()),
        });
    }
    let pending = begin(request.clone())?;
    let read = clock();
    let budget = pending.budget_ms(read());
    let outcome = match host {
        _ if budget.is_nan() || budget <= 0.0 => Outcome::Timeout,
        None => Outcome::Failed,
        Some(host) => {
            let asked = host.decide(ctx, id, pending.request().clone());
            match tokio::time::timeout(Duration::from_secs_f64(budget / 1000.0), asked).await {
                Err(_) => Outcome::Timeout,
                Ok(Err(_)) => Outcome::Failed,
                Ok(Ok(output)) => Outcome::Output(output),
            }
        }
    };
    let mut preview = pending.finish((engine, "1"), outcome, read);
    if preview["validation"] != "valid" && config["engineFallback"] == "ladder" {
        let reason = preview["validation"].clone();
        preview = run_ladder(request, clock())?;
        preview["fallback"] = json!({"from": engine, "reason": reason});
    }
    Ok(Decided {
        preview,
        not_running: None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pacer_dispatch::engine_host::{EnginePlugins, set_provider};
    use std::{future::Future, path::Path, pin::Pin, sync::Arc};

    struct Fake {
        ready: bool,
        answer: Result<Value, String>,
        hang: bool,
    }

    impl EnginePlugins for Fake {
        fn is_ready(&self, _: &Ctx, _: &str) -> bool {
            self.ready
        }
        fn decide<'a>(
            &'a self,
            _: &'a Ctx,
            _: &'a str,
            _: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
            Box::pin(async move {
                if self.hang {
                    std::future::pending::<()>().await;
                }
                self.answer.clone()
            })
        }
    }

    fn config(fallback: &str) -> Value {
        json!({"engine": "plugin:fake", "engineFallback": fallback, "timeoutMs": 200,
            "onNoMatch": "queue", "tierTargets": {"simple": "small", "standard": "medium", "complex": "frontier"},
            "comfortablePct": 20, "reservePct": 0, "steps": []})
    }

    fn request(config: &Value, now: f64) -> Value {
        json!({"schemaVersion": 1, "requestId": "r", "now": now, "deadline": now + 0.2,
            "task": {"kind": null, "requirements": {}, "preferences": {"models": [], "strengths": []}, "provenance": "request"},
            "candidates": [], "observations": [], "observationRevision": "o", "strategyHash": "s", "config": config})
    }

    async fn run(ctx: &Ctx, fake: Fake, fallback: &str, read_only: bool) -> Decided {
        let _guard = set_provider(&ctx.pacer_home, Arc::new(fake));
        let config = config(fallback);
        decide(ctx, &config, request(&config, ctx.now), read_only)
            .await
            .unwrap()
    }

    fn ctx(home: &Path) -> Ctx {
        Ctx::with(home.into(), home.join(".pacer"), Default::default(), 100.0)
    }

    #[tokio::test]
    async fn a_valid_answer_is_the_engines_and_a_failure_falls_back_or_queues() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let no_match = json!({"state": "no-match", "reason": "none", "skipped": []});
        let fake = |answer, hang| Fake {
            ready: true,
            answer,
            hang,
        };
        let valid = run(&ctx, fake(Ok(no_match), false), "queue", false).await;
        assert_eq!(valid.preview["engine"]["id"], "plugin:fake");
        assert_eq!(valid.preview["validation"], "valid");
        let bad = run(&ctx, fake(Err("x".into()), false), "queue", false).await;
        assert_eq!(bad.preview["validation"], "invalid");
        assert!(bad.preview.get("fallback").is_none());
        let slow = run(&ctx, fake(Ok(json!({})), true), "ladder", false).await;
        assert_eq!(slow.preview["engine"]["id"], "ladder");
        assert_eq!(
            slow.preview["fallback"],
            json!({"from": "plugin:fake", "reason": "timeout"})
        );
    }

    #[tokio::test]
    async fn a_read_only_decision_never_asks_a_plugin_that_is_not_running() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let idle = Fake {
            ready: false,
            answer: Err("asked".into()),
            hang: false,
        };
        let decided = run(&ctx, idle, "queue", true).await;
        assert_eq!(decided.not_running.as_deref(), Some("plugin:fake"));
        assert_eq!(decided.preview["engine"]["id"], "ladder");
        // No service at all: a preview fails the decision, an explanation is not running.
        let config = config("queue");
        let none = decide(&ctx, &config, request(&config, ctx.now), false)
            .await
            .unwrap();
        assert_eq!(none.preview["validation"], "invalid");
    }
}
