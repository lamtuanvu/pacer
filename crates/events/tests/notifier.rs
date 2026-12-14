#![allow(clippy::unwrap_used)]
//! S2.4 / F8: `dispatch` never holds the `notifications` lock while a notifier runs, bounds each
//! delivery, and clears the recovery handoff when no notifier can ever deliver.
use pacer_events::{
    Notifier, NullNotifier, RecordingNotifier,
    notifier::{Message, dispatch},
};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

fn ctx(home: &Path) -> Ctx {
    Ctx::with(
        home.to_path_buf(),
        home.to_path_buf(),
        HashMap::new(),
        1200.0,
    )
}

fn items() -> Vec<Value> {
    vec![json!({"id":"update:x","kind":"update","severity":"decide",
        "title":"Update ready","detail":"v2","actions":[],"since":1000,"notify":"important"})]
}

fn ledger(home: &Path) -> Value {
    std::fs::read_to_string(home.join("state/notified.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

/// Asks, from inside `deliver`, whether another writer could take the `notifications` lock.
struct LockProbe {
    other_writer_got_lock: AtomicBool,
    calls: Mutex<u32>,
}
impl Notifier for LockProbe {
    fn deliver(&self, ctx: &Ctx, _: &Message) -> Result<bool, String> {
        *self.calls.lock().unwrap() += 1;
        let options = LockOptions {
            timeout: Duration::from_millis(400),
            ..LockOptions::default()
        };
        let got = with_lock(ctx, "notifications", options, || ()).is_ok();
        self.other_writer_got_lock.store(got, Ordering::SeqCst);
        Ok(true)
    }
}

#[test]
fn the_notifier_runs_without_the_notifications_lock() {
    let dir = tempfile::tempdir().unwrap();
    let probe = Arc::new(LockProbe {
        other_writer_got_lock: AtomicBool::new(false),
        calls: Mutex::new(0),
    });
    let notifier: Arc<dyn Notifier> = probe.clone();
    let acked = AtomicBool::new(false);
    dispatch(&ctx(dir.path()), &items(), &[], &notifier, || {
        acked.store(true, Ordering::SeqCst)
    });
    assert_eq!(*probe.calls.lock().unwrap(), 1);
    assert!(probe.other_writer_got_lock.load(Ordering::SeqCst));
    assert!(acked.load(Ordering::SeqCst));
    assert!(ledger(dir.path()).get("update:x:1000").is_some());
}

#[test]
fn a_notifier_that_declines_keeps_the_candidate_and_the_handoff_pending() {
    let dir = tempfile::tempdir().unwrap();
    let recording = Arc::new(RecordingNotifier::new());
    recording.refuse(true);
    let notifier: Arc<dyn Notifier> = recording.clone();
    let acked = AtomicBool::new(false);
    dispatch(&ctx(dir.path()), &items(), &[], &notifier, || {
        acked.store(true, Ordering::SeqCst)
    });
    assert!(!acked.load(Ordering::SeqCst));
    assert!(ledger(dir.path()).get("update:x:1000").is_none());
    // Retried on the next pass once it can deliver.
    recording.refuse(false);
    dispatch(&ctx(dir.path()), &items(), &[], &notifier, || {
        acked.store(true, Ordering::SeqCst)
    });
    assert!(acked.load(Ordering::SeqCst));
    assert_eq!(recording.messages().len(), 1);
}

#[test]
fn with_no_notifier_and_no_presenter_the_handoff_is_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let notifier: Arc<dyn Notifier> = Arc::new(NullNotifier);
    let acked = AtomicBool::new(false);
    dispatch(&ctx(dir.path()), &items(), &[], &notifier, || {
        acked.store(true, Ordering::SeqCst)
    });
    assert!(acked.load(Ordering::SeqCst));
    // Nothing was delivered, so nothing is recorded and a later notifier still gets it.
    assert!(ledger(dir.path()).get("update:x:1000").is_none());
}

#[test]
fn a_duplicate_candidate_in_one_pass_is_delivered_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        r#"{"notifications":"all"}"#,
    )
    .unwrap();
    let ev = json!({"type":"task","data":{"id":"t1","state":"done","updatedAt":1100,"goal":"g"}});
    let recording = Arc::new(RecordingNotifier::new());
    let notifier: Arc<dyn Notifier> = recording.clone();
    dispatch(&ctx(dir.path()), &[], &[ev.clone(), ev], &notifier, || {});
    assert_eq!(recording.messages().len(), 1, "{:?}", recording.messages());
}

struct Hangs;
impl Notifier for Hangs {
    fn deliver(&self, _: &Ctx, _: &Message) -> Result<bool, String> {
        std::thread::sleep(Duration::from_secs(9));
        Ok(true)
    }
}

#[test]
fn a_hung_notifier_is_abandoned_after_the_bound_and_the_lock_stays_free() {
    let dir = tempfile::tempdir().unwrap();
    let notifier: Arc<dyn Notifier> = Arc::new(Hangs);
    let start = Instant::now();
    let c = ctx(dir.path());
    let other = {
        let c = c.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let options = LockOptions {
                timeout: Duration::from_millis(500),
                ..LockOptions::default()
            };
            with_lock(&c, "notifications", options, || ()).is_ok()
        })
    };
    let acked = AtomicBool::new(false);
    dispatch(&c, &items(), &[], &notifier, || {
        acked.store(true, Ordering::SeqCst)
    });
    let took = start.elapsed();
    assert!(
        took >= Duration::from_secs(6) && took < Duration::from_secs(8),
        "{took:?}"
    );
    assert!(other.join().unwrap(), "the lock was held during delivery");
    assert!(!acked.load(Ordering::SeqCst));
    assert!(ledger(dir.path()).get("update:x:1000").is_none());
}
