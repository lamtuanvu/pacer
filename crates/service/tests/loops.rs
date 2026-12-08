#![allow(clippy::unwrap_used)]
//! The four loops retired from the TypeScript background worker: cadences,
//! effect kinds and the per-account automatic usage throttle (`automaticAt`).

use pacer_foundation::{Ctx, api::CoreError};
use pacer_service::{
    Broker, Certification, CoreEffects, LoopError, LoopName, LoopSpec, Observations, ServiceLoop,
    StopFlag, Usage, UsageRefresher,
    supervise::NoCoreEffects,
    tick_once,
    usage::{RefreshOutcome, RefreshResult},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;

#[derive(Default)]
struct RecordingEffects {
    calls: Arc<Mutex<Vec<Value>>>,
}

impl CoreEffects for RecordingEffects {
    fn call<'a>(
        &'a self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, CoreError>> + Send + 'a>> {
        let calls = self.calls.clone();
        Box::pin(async move {
            calls.lock().unwrap().push(request.clone());
            Ok(serde_json::json!({ "ok": true }))
        })
    }
}

struct Recorder {
    accounts: Vec<String>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl UsageRefresher for Recorder {
    fn accounts(&self, _ctx: &Ctx) -> Result<Vec<String>, LoopError> {
        Ok(self.accounts.clone())
    }

    fn refresh<'a>(
        &'a self,
        _ctx: &'a Ctx,
        account: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RefreshResult, LoopError>> + Send + 'a>> {
        self.calls.lock().unwrap().push(account.to_owned());
        let account = account.to_owned();
        Box::pin(async move {
            Ok(RefreshResult {
                account,
                outcome: RefreshOutcome::Updated,
            })
        })
    }
}

fn ctx(tmp: &TempDir, now: f64) -> Ctx {
    Ctx::with(
        PathBuf::from("/"),
        tmp.path().to_path_buf(),
        HashMap::new(),
        now,
    )
}

fn spec(name: LoopName, first: u64, every: u64) -> LoopSpec {
    LoopSpec {
        name,
        first_delay: Duration::from_secs(first),
        every: Duration::from_secs(every),
        jitter: Duration::ZERO,
    }
}

#[tokio::test]
async fn cadences_match_the_retired_worker() {
    let effects = Arc::new(NoCoreEffects);
    let refresher = Arc::new(Recorder {
        accounts: Vec::new(),
        calls: Arc::new(Mutex::new(Vec::new())),
    });
    let broker = Broker {
        effects: effects.clone(),
    };
    let certification = Certification {
        effects: effects.clone(),
    };
    let observations = Observations {
        effects: effects.clone(),
    };
    let usage = Usage::new(refresher);
    assert_eq!(broker.spec(), spec(LoopName::Broker, 1, 15));
    assert_eq!(certification.spec(), spec(LoopName::Certification, 2, 600));
    assert_eq!(usage.spec(), spec(LoopName::Usage, 3, 900));
    assert_eq!(observations.spec(), spec(LoopName::Observations, 1, 60));
}

#[tokio::test]
async fn each_loop_calls_its_private_effect() {
    let tmp = TempDir::new().unwrap();
    let ctx = ctx(&tmp, 1_000_000.0);
    let stop = StopFlag::default();
    let effects = Arc::new(RecordingEffects::default());
    let calls = effects.calls.clone();
    tick_once(
        &Broker {
            effects: effects.clone(),
        },
        &ctx,
    )
    .await
    .unwrap();
    tick_once(
        &Certification {
            effects: effects.clone(),
        },
        &ctx,
    )
    .await
    .unwrap();
    tick_once(
        &Observations {
            effects: effects.clone(),
        },
        &ctx,
    )
    .await
    .unwrap();
    let kinds = calls
        .lock()
        .unwrap()
        .iter()
        .map(|request| request["kind"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        ["broker.tick", "certification.tick", "observations.refresh"]
    );
    let _ = stop;
}

#[tokio::test]
async fn usage_refreshes_each_account_then_throttles_for_15_minutes() {
    let tmp = TempDir::new().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let refresher = Arc::new(Recorder {
        accounts: ["claude".to_owned(), "codex".to_owned()].to_vec(),
        calls: calls.clone(),
    });
    let usage = Usage::new(refresher);

    let first = usage
        .refresh_all(&ctx(&tmp, 1_000_000.0), &StopFlag::default())
        .await
        .unwrap();
    assert_eq!(
        first
            .iter()
            .map(|result| result.account.as_str())
            .collect::<Vec<_>>(),
        ["claude", "codex"]
    );
    assert!(
        first
            .iter()
            .all(|result| result.outcome == RefreshOutcome::Updated)
    );
    assert_eq!(calls.lock().unwrap().as_slice(), ["claude", "codex"]);

    // A second tick within the 15-minute window reports `unchanged` and makes
    // no read at all, exactly as `automaticAt` does in TypeScript.
    let second_ctx = ctx(&tmp, 1_000_000.0 + 60.0);
    let second = usage
        .refresh_all(&second_ctx, &StopFlag::default())
        .await
        .unwrap();
    assert!(
        second
            .iter()
            .all(|result| result.outcome == RefreshOutcome::Unchanged)
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(usage.last_results().len(), 2);

    // After the window elapses the read happens again.
    let later_ctx = ctx(&tmp, 1_000_000.0 + 901.0);
    let third = usage
        .refresh_all(&later_ctx, &StopFlag::default())
        .await
        .unwrap();
    assert!(
        third
            .iter()
            .all(|result| result.outcome == RefreshOutcome::Updated)
    );
    assert_eq!(calls.lock().unwrap().len(), 4);
}
