use pacer_foundation::Ctx;
use pacer_service::{LoopError, LoopName, LoopSpec, ServiceLoop, ServiceLoops, StopFlag};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

struct FakeLoop {
    name: LoopName,
    first: Duration,
    every: Duration,
    jitter: Duration,
    sleep: Duration,
    ticks: Arc<AtomicUsize>,
    max_concurrent: Arc<AtomicUsize>,
    concurrent: Arc<AtomicUsize>,
    fail_first: bool,
    done: Arc<std::sync::atomic::AtomicBool>,
}

impl ServiceLoop for FakeLoop {
    fn spec(&self) -> LoopSpec {
        LoopSpec { name: self.name, first_delay: self.first, every: self.every, jitter: self.jitter }
    }
    fn tick<'a>(&'a self, _ctx: &'a Ctx, stop: &'a StopFlag) -> Pin<Box<dyn Future<Output = Result<(), LoopError>> + Send + 'a>> {
        let sleep = self.sleep;
        let ticks = self.ticks.clone();
        let max_c = self.max_concurrent.clone();
        let conc = self.concurrent.clone();
        let fail_first = self.fail_first;
        let done = self.done.clone();
        let stop = stop.clone();
        Box::pin(async move {
            let c = conc.fetch_add(1, Ordering::SeqCst) + 1;
            max_c.fetch_max(c, Ordering::SeqCst);
            let n = ticks.fetch_add(1, Ordering::SeqCst) + 1;
            if sleep > Duration::ZERO {
                tokio::time::sleep(sleep).await;
            }
            conc.fetch_sub(1, Ordering::SeqCst);
            // for stop_waits_for_the_running_tick: mark completion observed after sleep
            if !stop.stopped() || sleep > Duration::ZERO {
                done.store(true, Ordering::SeqCst);
            }
            if fail_first && n == 1 {
                return Err(LoopError::Other("x".into()));
            }
            Ok(())
        })
    }
}

fn ctx(home: &PathBuf) -> Ctx {
    Ctx::with(home.clone(), home.clone(), std::collections::HashMap::new(), 0.0)
}

#[tokio::test]
async fn first_tick_after_first_delay() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(50),
        every: Duration::from_secs(1),
        jitter: Duration::ZERO,
        sleep: Duration::ZERO,
        ticks: ticks.clone(),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: false,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })]);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 0);
    tokio::time::sleep(Duration::from_millis(90)).await;
    assert_eq!(ticks.load(Ordering::SeqCst), 1);
    loops.stop(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn ticks_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let max_c = Arc::new(AtomicUsize::new(0));
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(0),
        every: Duration::from_millis(20),
        jitter: Duration::ZERO,
        sleep: Duration::from_millis(100),
        ticks: ticks.clone(),
        max_concurrent: max_c.clone(),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: false,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })]);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(max_c.load(Ordering::SeqCst), 1);
    assert!(ticks.load(Ordering::SeqCst) >= 2);
    loops.stop(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn stop_waits_for_the_running_tick() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(0),
        every: Duration::from_secs(1),
        jitter: Duration::ZERO,
        sleep: Duration::from_millis(200),
        ticks: ticks.clone(),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: false,
        done: done.clone(),
    })]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let t0 = Instant::now();
    loops.stop(Duration::from_secs(1)).await;
    let elapsed = t0.elapsed();
    assert!(done.load(Ordering::SeqCst), "tick should have completed");
    assert!(elapsed < Duration::from_millis(400), "stop took too long: {elapsed:?}");
}

#[tokio::test]
async fn stop_aborts_after_grace() {
    let dir = tempfile::tempdir().unwrap();
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(0),
        every: Duration::from_secs(1),
        jitter: Duration::ZERO,
        sleep: Duration::from_secs(10),
        ticks: Arc::new(AtomicUsize::new(0)),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: false,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let t0 = Instant::now();
    loops.stop(Duration::from_millis(100)).await;
    let elapsed = t0.elapsed();
    assert!(elapsed < Duration::from_millis(300), "stop took too long: {elapsed:?}");
}

#[tokio::test]
async fn failed_tick_is_recorded_and_next_runs() {
    let dir = tempfile::tempdir().unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(0),
        every: Duration::from_millis(30),
        jitter: Duration::ZERO,
        sleep: Duration::ZERO,
        ticks: ticks.clone(),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: true,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })]);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let health_path = dir.path().join("state/service-loops.json");
    let bytes = std::fs::read(&health_path).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["loops"]["supervise"]["ok"], serde_json::json!(true));
    assert_eq!(v["lastError"], serde_json::json!("x"));
    assert!(ticks.load(Ordering::SeqCst) >= 2);
    loops.stop(Duration::from_millis(100)).await;
}

#[tokio::test]
async fn health_written_only_on_change() {
    let dir = tempfile::tempdir().unwrap();
    let loops = ServiceLoops::start(dir.path().to_path_buf(), dir.path().to_path_buf(), Default::default(), vec![Arc::new(FakeLoop {
        name: LoopName::Supervise,
        first: Duration::from_millis(0),
        every: Duration::from_millis(30),
        jitter: Duration::ZERO,
        sleep: Duration::ZERO,
        ticks: Arc::new(AtomicUsize::new(0)),
        max_concurrent: Arc::new(AtomicUsize::new(0)),
        concurrent: Arc::new(AtomicUsize::new(0)),
        fail_first: false,
        done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    })]);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let health_path = dir.path().join("state/service-loops.json");
    let m1 = std::fs::metadata(&health_path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let m2 = std::fs::metadata(&health_path).unwrap().modified().unwrap();
    assert_eq!(m1, m2, "health file should not be rewritten when unchanged");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&health_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = std::fs::metadata(dir.path().join("state")).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
    loops.stop(Duration::from_millis(100)).await;
}
