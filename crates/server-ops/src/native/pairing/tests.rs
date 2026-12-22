#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use pacer_foundation::api::{Code, CoreError, OpFuture};
use pacer_plugin_ops::extension::EntriesFuture;
use pacer_plugin_ops::public::Entry;
use std::sync::Mutex;

#[derive(Clone, Copy)]
enum Answer {
    Accept,
    Refuse,
    Fail,
    Hang,
}

/// A registry with fixed plugins and one scripted answer per plugin; every call is recorded.
struct Fake {
    entries: Result<Vec<(&'static str, Answer)>, ()>,
    calls: Arc<Mutex<Vec<(String, String, Value)>>>,
}

fn entry(id: &str) -> Entry {
    serde_json::from_value(json!({
        "id": id, "manifest": {"contributes": {"pairing": {}}}, "bundled": false, "grant": {},
        "state": "ready", "error": null, "pid": null, "served": [], "protocol": null, "restarts": 0,
    }))
    .expect("valid entry")
}

impl ExtensionCalls for Fake {
    fn entries<'a>(&'a mut self, _: &'a Ctx) -> EntriesFuture<'a> {
        Box::pin(async move {
            match &self.entries {
                Ok(list) => Ok(list.iter().map(|(id, _)| entry(id)).collect()),
                Err(()) => Err(CoreError::new(
                    Code::Internal,
                    "core plugin channel is not ready",
                )),
            }
        })
    }

    fn call<'a>(
        &'a mut self,
        _: &'a Ctx,
        id: &'a str,
        method: &'a str,
        params: Value,
    ) -> OpFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((id.into(), method.into(), params));
            let answer = self
                .entries
                .as_ref()
                .ok()
                .and_then(|l| l.iter().find(|(i, _)| *i == id))
                .map(|(_, a)| *a)
                .unwrap_or(Answer::Refuse);
            match answer {
                Answer::Accept => Ok(json!({"accepted": true})),
                Answer::Refuse => Ok(json!({"accepted": false})),
                Answer::Fail => Err(CoreError::new(Code::Internal, "boom")),
                Answer::Hang => std::future::pending().await,
            }
        })
    }
}

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

fn handler(entries: Result<Vec<(&'static str, Answer)>, ()>) -> (CorePairing, Calls) {
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    let ctx = Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        Default::default(),
        1.0,
    );
    let pairing = CorePairing::with_calls(ctx, move || {
        Box::new(Fake {
            entries: entries.clone(),
            calls: seen.clone(),
        })
    });
    (pairing, calls)
}

fn target() -> PairTarget {
    PairTarget {
        discovery_id: "a".repeat(26),
        name: "studio".into(),
        hints: "port=7".into(),
    }
}

const BUDGET: Duration = Duration::from_millis(400);

#[tokio::test]
async fn an_accepting_plugin_takes_the_hand_over() {
    let (h, calls) = handler(Ok(vec![("demo", Answer::Accept)]));
    let got = h.hand_over(target(), BUDGET).await;
    assert_eq!(
        (got.handed_over, got.plugin.as_deref()),
        (true, Some("demo"))
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "pairing.start");
    assert_eq!(
        calls[0].2,
        json!({"discoveryId": "a".repeat(26), "name": "studio", "hints": "port=7"})
    );
}

#[tokio::test]
async fn a_failing_plugin_is_skipped_and_the_next_one_accepts() {
    let (h, calls) = handler(Ok(vec![
        ("a-broken", Answer::Fail),
        ("b-good", Answer::Accept),
    ]));
    let got = h.hand_over(target(), BUDGET).await;
    assert_eq!(
        (got.handed_over, got.plugin.as_deref()),
        (true, Some("b-good"))
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_slow_plugin_hits_the_budget_and_the_next_is_not_tried() {
    let (h, calls) = handler(Ok(vec![
        ("a-slow", Answer::Hang),
        ("b-never", Answer::Accept),
    ]));
    let started = std::time::Instant::now();
    let got = h.hand_over(target(), Duration::from_millis(80)).await;
    assert!(!got.handed_over && got.plugin.is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
    let ids: Vec<String> = calls.lock().unwrap().iter().map(|c| c.0.clone()).collect();
    assert_eq!(ids, ["a-slow"]);
}

#[tokio::test]
async fn refusals_and_no_pairing_plugin_hand_nothing_over() {
    let (h, _) = handler(Ok(vec![("no", Answer::Refuse)]));
    assert!(!h.hand_over(target(), BUDGET).await.handed_over);
    let (h, calls) = handler(Ok(vec![]));
    assert!(!h.hand_over(target(), BUDGET).await.handed_over);
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_core_that_is_down_hands_nothing_over() {
    let (h, calls) = handler(Err(()));
    let got = h.hand_over(target(), BUDGET).await;
    assert!(!got.handed_over && got.plugin.is_none());
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn a_handler_is_installed_with_or_without_a_core() {
    let make = || handler(Ok(vec![])).0;
    assert!(installed(true, make).is_some());
    assert!(installed(false, make).is_some());
}

/// With no serving plugin host in the process, the native handler asks nobody.
#[tokio::test]
async fn the_native_handler_without_a_host_hands_nothing_over() {
    let ctx = Ctx::with(
        "/nonexistent".into(),
        "/nonexistent".into(),
        Default::default(),
        1.0,
    );
    let got = NativePairing::new(ctx).hand_over(target(), BUDGET).await;
    assert!(!got.handed_over && got.plugin.is_none());
}
