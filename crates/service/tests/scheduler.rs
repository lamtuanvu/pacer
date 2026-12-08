#![allow(clippy::unwrap_used)]
//! Scheduler contract: single-flight ticks, graceful stop, sticky grace abort,
//! health recording and an atomic, private health file written only on change.

use pacer_foundation::Ctx;
use pacer_service::{LoopError, LoopName, LoopSpec, ServiceLoop, ServiceLoops, StopFlag};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    os::unix::fs::PermissionsExt,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[derive(Clone, Copy)]
enum Outcome {
    Ok,
    FirstError,
    LongSleep,
}

struct FakeLoop {
    first: Duration,
    every: Duration,
    jitter: Duration,
    delay: Duration,
    outcome: Outcome,
    ticks: Arc<AtomicUsize>,
    live: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    completed: Arc<AtomicBool>,
}

impl FakeLoop {
    fn new(outcome: Outcome, delay: Duration) -> Self {
        Self {
            first: Duration::ZERO,
            every: Duration::from_millis(1),
            jitter: Duration::ZERO,
            delay,
            outcome,
            ticks: Arc::new(AtomicUsize::new(0)),
            live: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl ServiceLoop for FakeLoop {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Supervise,
            first_delay: self.first,
            every: self.every,
            jitter: self.jitter,
        }
    }

    fn tick<'a>(
        &'a self,
        _ctx: &'a Ctx,
        stop: &'a StopFlag,
    ) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        let n = self.ticks.fetch_add(1, Ordering::SeqCst) + 1;
        let live = self.live.clone();
        let peak = self.peak.clone();
        let completed = self.completed.clone();
        let delay = self.delay;
        let outcome = self.outcome;
        Box::pin(async move {
            let now = live.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(delay).await;
            live.fetch_sub(1, Ordering::SeqCst);
            completed.store(true, Ordering::SeqCst);
            let _ = stop;
            match outcome {
                Outcome::Ok => Ok(()),
                Outcome::FirstError if n == 1 => Err(LoopError::other("x")),
                Outcome::FirstError => Ok(()),
                Outcome::LongSleep => Ok(()),
            }
        })
    }
}

fn fixture() -> (TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let pacer_home = home.join(".pacer");
    std::fs::create_dir_all(pacer_home.join("state")).unwrap();
    (dir, home, pacer_home)
}

fn start(
    home: &std::path::Path,
    pacer_home: &std::path::Path,
    loop_: Arc<dyn ServiceLoop>,
) -> ServiceLoops {
    ServiceLoops::start(
        home.to_path_buf(),
        pacer_home.to_path_buf(),
        HashMap::new(),
        vec![loop_],
    )
}

fn health(path: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[tokio::test]
async fn first_tick_after_first_delay() {
    let (_dir, home, pacer_home) = fixture();
    let mut loop_ = FakeLoop::new(Outcome::Ok, Duration::ZERO);
    loop_.first = Duration::from_millis(50);
    loop_.every = Duration::from_secs(1);
    let loop_ = Arc::new(loop_);
    let handles = start(&home, &pacer_home, loop_.clone());
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(loop_.ticks.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(loop_.ticks.load(Ordering::SeqCst), 1);
    handles.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn ticks_never_overlap() {
    let (_dir, home, pacer_home) = fixture();
    let mut loop_ = FakeLoop::new(Outcome::Ok, Duration::from_millis(100));
    loop_.every = Duration::from_millis(20);
    let loop_ = Arc::new(loop_);
    let handles = start(&home, &pacer_home, loop_.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(loop_.peak.load(Ordering::SeqCst), 1);
    handles.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn stop_waits_for_the_running_tick() {
    let (_dir, home, pacer_home) = fixture();
    let loop_ = Arc::new(FakeLoop::new(Outcome::Ok, Duration::from_millis(200)));
    let handles = start(&home, &pacer_home, loop_.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let began = Instant::now();
    handles.stop(Duration::from_secs(1)).await;
    assert!(began.elapsed() < Duration::from_millis(400));
    assert!(loop_.completed.load(Ordering::SeqCst));
}

#[tokio::test]
async fn stop_aborts_after_grace() {
    let (_dir, home, pacer_home) = fixture();
    let loop_ = Arc::new(FakeLoop::new(Outcome::LongSleep, Duration::from_secs(10)));
    let handles = start(&home, &pacer_home, loop_.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let began = Instant::now();
    handles.stop(Duration::from_millis(100)).await;
    assert!(began.elapsed() < Duration::from_millis(300));
}

#[tokio::test]
async fn failed_tick_is_recorded_and_next_runs() {
    let (_dir, home, pacer_home) = fixture();
    let mut loop_ = FakeLoop::new(Outcome::FirstError, Duration::ZERO);
    loop_.every = Duration::from_millis(40);
    let loop_ = Arc::new(loop_);
    let handles = start(&home, &pacer_home, loop_.clone());
    let path = pacer_home.join("state/service-loops.json");
    let mut seen_false = false;
    for _ in 0..40 {
        if path.exists() {
            let doc = health(&path);
            if doc["loops"]["supervise"]["ok"] == false {
                seen_false = true;
                assert_eq!(doc["lastError"], "x");
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(seen_false, "first failed tick was not recorded");
    for _ in 0..40 {
        let doc = health(&path);
        if doc["loops"]["supervise"]["ok"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(health(&path)["loops"]["supervise"]["ok"], true);
    handles.stop(Duration::from_secs(1)).await;
}

#[tokio::test]
async fn health_written_only_on_change() {
    let (_dir, home, pacer_home) = fixture();
    let mut loop_ = FakeLoop::new(Outcome::Ok, Duration::ZERO);
    loop_.every = Duration::from_millis(20);
    let loop_ = Arc::new(loop_);
    let handles = start(&home, &pacer_home, loop_.clone());
    let path = pacer_home.join("state/service-loops.json");
    while loop_.ticks.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let after = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(before, after);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let state_dir = pacer_home.join("state");
    assert_eq!(
        std::fs::metadata(state_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    handles.stop(Duration::from_secs(1)).await;
}
