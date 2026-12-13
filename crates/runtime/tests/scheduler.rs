//! Scheduler behaviour on a real multi-thread runtime with short, test-sized durations.
//! Bounds are loose on the upper side: the host may be heavily loaded.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use pacer_runtime::{
    Backoff, Loop, LoopError, LoopName, LoopState, RegisterError, Runtime, RuntimeOpts,
    RuntimeState, Schedule, StopPhase, TickCx, TickReport, WakeKey,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

type Behaviour = dyn Fn(&TickCx, u64) -> Result<TickReport, LoopError> + Send + Sync;

/// A loop whose ticks run `behaviour(cx, tick_number)` and record when they start and end,
/// and how many of its ticks ever ran at once.
struct Probe {
    name: &'static str,
    schedule: Schedule,
    behaviour: Box<Behaviour>,
    ticks: AtomicU64,
    running: AtomicU64,
    max_running: AtomicU64,
    starts: Mutex<Vec<Instant>>,
    ends: Mutex<Vec<Instant>>,
}

impl Probe {
    fn new(
        name: &'static str,
        schedule: Schedule,
        behaviour: impl Fn(&TickCx, u64) -> Result<TickReport, LoopError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            schedule,
            behaviour: Box::new(behaviour),
            ticks: AtomicU64::new(0),
            running: AtomicU64::new(0),
            max_running: AtomicU64::new(0),
            starts: Mutex::default(),
            ends: Mutex::default(),
        })
    }
    fn ticks(&self) -> u64 {
        self.ticks.load(Ordering::SeqCst)
    }
}

impl Loop for Probe {
    fn name(&self) -> LoopName {
        LoopName::new(self.name)
    }
    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }
    fn tick(&self, cx: &TickCx) -> Result<TickReport, LoopError> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_running.fetch_max(now, Ordering::SeqCst);
        self.starts.lock().unwrap().push(Instant::now());
        let n = self.ticks.fetch_add(1, Ordering::SeqCst);
        struct Done<'a>(&'a Probe);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.ends.lock().unwrap().push(Instant::now());
                self.0.running.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _done = Done(self);
        (self.behaviour)(cx, n)
    }
}

fn opts(home: &Path) -> RuntimeOpts {
    let mut opts = RuntimeOpts::service(
        home.to_path_buf(),
        Some(home.join("state/background-worker.json")),
    );
    opts.lease_retry = Duration::from_millis(50);
    opts.shutdown_deadline = Duration::from_secs(2);
    opts.backoff = Backoff {
        base: Duration::from_millis(100),
        max: Duration::from_millis(400),
        reset_after: Duration::from_secs(600),
    };
    opts
}

async fn wait_for(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    done()
}

fn ok(_: &TickCx, _: u64) -> Result<TickReport, LoopError> {
    Ok(TickReport::done())
}

#[test]
fn backoff_doubles_from_one_second_to_thirty() {
    let backoff = Backoff::default();
    let secs: Vec<u64> = (1..=8).map(|n| backoff.delay(n).as_secs()).collect();
    assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
    assert_eq!(backoff.delay(u32::MAX), Duration::from_secs(30));
    assert_eq!(backoff.reset_after, Duration::from_secs(600));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicking_loop_restarts_with_backoff_and_the_service_stays_up() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let flaky = Probe::new(
        "flaky",
        Schedule::every(Duration::from_millis(10)),
        |_, n| {
            if n < 2 {
                panic!("tick {n} panics");
            }
            Ok(TickReport::done())
        },
    );
    let failing = Probe::new(
        "failing",
        Schedule::every(Duration::from_millis(10)),
        |_, n| {
            if n == 0 {
                Err(LoopError::msg("first tick fails"))
            } else {
                Ok(TickReport::done())
            }
        },
    );
    let steady = Probe::new("steady", Schedule::every(Duration::from_millis(10)), ok);
    for probe in [&flaky, &failing, &steady] {
        runtime.register(probe.clone()).unwrap();
    }
    runtime.start().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            runtime.health().loops["flaky"].state == LoopState::Backoff
        })
        .await
    );
    let steady_before = steady.ticks();
    assert!(wait_for(Duration::from_secs(10), || flaky.ticks() >= 3).await);
    // Other loops kept ticking through the backoff, and the runtime still runs them.
    assert!(steady.ticks() > steady_before);
    assert!(runtime.is_owner());
    // 100 ms after the first panic, 200 ms after the second.
    let (starts, ends) = (
        flaky.starts.lock().unwrap().clone(),
        flaky.ends.lock().unwrap().clone(),
    );
    assert!(
        starts[1] - ends[0] >= Duration::from_millis(95),
        "{:?}",
        starts[1] - ends[0]
    );
    assert!(
        starts[2] - ends[1] >= Duration::from_millis(195),
        "{:?}",
        starts[2] - ends[1]
    );
    assert!(
        wait_for(Duration::from_secs(5), || {
            let health = runtime.health();
            health.loops["flaky"].state == LoopState::Ok
                && health.loops["failing"].state == LoopState::Ok
        })
        .await
    );
    let health = runtime.health();
    let flaky_health = &health.loops["flaky"];
    assert_eq!(flaky_health.restarts, 2);
    assert!(flaky_health.last_ok.is_some());
    assert_eq!(
        flaky_health.last_error.as_deref(),
        Some("panicked: tick 1 panics")
    );
    assert_eq!(health.loops["failing"].restarts, 1);
    assert_eq!(health.restarts, 3);
    assert_eq!(health.state, RuntimeState::Running);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backoff_starts_again_after_the_reset_window() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = opts(home.path());
    opts.backoff.reset_after = Duration::ZERO;
    let runtime = Runtime::new(opts);
    let flaky = Probe::new(
        "flaky",
        Schedule::every(Duration::from_millis(10)),
        |_, n| {
            if n < 3 {
                Err(LoopError::msg("fails"))
            } else {
                Ok(TickReport::done())
            }
        },
    );
    runtime.register(flaky.clone()).unwrap();
    runtime.start().unwrap();
    assert!(wait_for(Duration::from_secs(10), || flaky.ticks() >= 4).await);
    let (starts, ends) = (
        flaky.starts.lock().unwrap().clone(),
        flaky.ends.lock().unwrap().clone(),
    );
    // Every failure counts as the first: each wait is the base, never 200 or 400 ms.
    for i in 0..3 {
        let gap = starts[i + 1] - ends[i];
        assert!(gap >= Duration::from_millis(95), "gap {i}: {gap:?}");
    }
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_past_its_deadline_is_reported_and_the_next_waits_for_it() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let slow = Probe::new(
        "slow",
        Schedule::every(Duration::from_millis(5)).deadline(Duration::from_millis(100)),
        |_, n| {
            if n == 0 {
                std::thread::sleep(Duration::from_millis(600));
            }
            Ok(TickReport::done())
        },
    );
    runtime.register(slow.clone()).unwrap();
    runtime.start().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || {
            runtime.health().loops["slow"].state == LoopState::Overrun
        })
        .await
    );
    let health = runtime.health();
    let entry = &health.loops["slow"];
    assert_eq!(entry.overruns, 1);
    assert!(
        entry
            .last_error
            .as_deref()
            .is_some_and(|e| e.contains("deadline")),
        "{entry:?}"
    );
    // The overrun is not a failure and starts no second tick.
    assert_eq!(slow.ticks(), 1);
    assert_eq!(entry.restarts, 0);
    assert!(
        wait_for(Duration::from_secs(5), || {
            runtime.health().loops["slow"].state == LoopState::Ok
        })
        .await
    );
    assert!(wait_for(Duration::from_secs(5), || slow.ticks() >= 3).await);
    assert_eq!(slow.max_running.load(Ordering::SeqCst), 1);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_loop_ever_runs_two_ticks_at_once() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let key = WakeKey::new("tasks");
    let busy = Probe::new(
        "busy",
        Schedule::every(Duration::from_millis(1)).wake_on(key.clone()),
        |_, n| {
            std::thread::sleep(Duration::from_millis(15));
            // Every other tick asks to run again at once.
            Ok(if n % 2 == 0 {
                TickReport::again()
            } else {
                TickReport::done()
            })
        },
    );
    runtime.register(busy.clone()).unwrap();
    runtime.start().unwrap();
    let waker = runtime.clone();
    let spam = tokio::spawn(async move {
        for _ in 0..300 {
            waker.wake(&key);
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    spam.await.unwrap();
    assert!(busy.ticks() >= 3);
    assert_eq!(busy.max_running.load(Ordering::SeqCst), 1);
    let report = runtime.shutdown().await;
    assert_eq!(report.stopped, ["busy"]);
    assert_eq!(busy.max_running.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_cuts_the_interval_short() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let key = WakeKey::new("tasks");
    let other = WakeKey::new("other");
    let idle = Probe::new(
        "idle",
        Schedule::every(Duration::from_secs(3600)).wake_on(key.clone()),
        ok,
    );
    runtime.register(idle.clone()).unwrap();
    runtime.start().unwrap();
    assert!(wait_for(Duration::from_secs(5), || idle.ticks() == 1).await);
    runtime.wake(&other);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(idle.ticks(), 1, "a wake on another key ticked it");
    runtime.wake(&key);
    assert!(wait_for(Duration::from_secs(5), || idle.ticks() == 2).await);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_loop_registered_after_start_runs_and_names_are_unique() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    runtime.start().unwrap();
    assert_eq!(runtime.health().state, RuntimeState::Running);
    let late = Probe::new("late", Schedule::every(Duration::from_millis(10)), ok);
    runtime.register(late.clone()).unwrap();
    assert!(wait_for(Duration::from_secs(5), || late.ticks() >= 2).await);
    assert_eq!(runtime.health().managed, ["late"]);
    let twin = Probe::new("late", Schedule::every(Duration::from_millis(10)), ok);
    assert_eq!(
        runtime.register(twin),
        Err(RegisterError::Duplicate("late".into()))
    );
    runtime.shutdown().await;
    let after = Probe::new("after", Schedule::every(Duration::from_millis(10)), ok);
    assert_eq!(runtime.register(after), Err(RegisterError::ShutDown));
}

/// Blocks until shutdown cancels the tick, then logs the loop's name and returns.
fn until_cancelled(
    log: Arc<Mutex<Vec<&'static str>>>,
    name: &'static str,
) -> impl Fn(&TickCx, u64) -> Result<TickReport, LoopError> + Send + Sync + 'static {
    move |cx, _| {
        while !cx.is_cancelled() {
            std::thread::sleep(Duration::from_millis(2));
        }
        log.lock().unwrap().push(name);
        std::thread::sleep(Duration::from_millis(30));
        Ok(TickReport::done())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_stops_loops_phase_by_phase_within_the_deadline() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let log = Arc::new(Mutex::new(Vec::new()));
    let every = Duration::from_millis(10);
    // Registered in reverse, so the order can only come from the phases.
    let probes = [
        ("usage", StopPhase::Housekeeping),
        ("pump", StopPhase::Publish),
        ("supervise", StopPhase::Track),
        ("drain", StopPhase::Intake),
    ]
    .map(|(name, phase)| {
        Probe::new(
            name,
            Schedule::every(every).phase(phase),
            until_cancelled(log.clone(), name),
        )
    });
    for probe in &probes {
        runtime.register(probe.clone()).unwrap();
    }
    runtime.start().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || probes
            .iter()
            .all(|p| p.ticks() == 1))
        .await
    );
    let started = Instant::now();
    let report = runtime.shutdown().await;
    assert!(started.elapsed() < Duration::from_secs(2), "{report:?}");
    assert_eq!(report.stopped, ["drain", "supervise", "pump", "usage"]);
    assert!(report.abandoned.is_empty());
    assert_eq!(
        *log.lock().unwrap(),
        ["drain", "supervise", "pump", "usage"]
    );
    let health = runtime.health();
    assert_eq!(health.state, RuntimeState::Stopped);
    assert!(health.loops.values().all(|l| l.state == LoopState::Stopped));
    // A stopped loop never ticks again.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(probes.iter().all(|p| p.ticks() == 1));
    // A second shutdown has nothing left to do.
    assert_eq!(runtime.shutdown().await.stopped, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_that_ignores_shutdown_is_abandoned_at_the_deadline() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = opts(home.path());
    opts.shutdown_deadline = Duration::from_millis(300);
    let runtime = Runtime::new(opts);
    let stuck = Probe::new(
        "stuck",
        Schedule::every(Duration::from_millis(10)).phase(StopPhase::Intake),
        |_, _| {
            std::thread::sleep(Duration::from_secs(3));
            Ok(TickReport::done())
        },
    );
    let later = Probe::new(
        "later",
        Schedule::every(Duration::from_millis(10)).phase(StopPhase::Track),
        ok,
    );
    runtime.register(stuck.clone()).unwrap();
    runtime.register(later.clone()).unwrap();
    runtime.start().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || stuck.ticks() == 1
            && later.ticks() >= 1)
        .await
    );
    let started = Instant::now();
    let report = runtime.shutdown().await;
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(290), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
    assert_eq!(report.abandoned, ["stuck"]);
    // The later phase still stopped, within the short grace after the deadline.
    assert_eq!(report.stopped, ["later"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_runtime_on_the_same_home_waits_in_standby_then_takes_over() {
    let home = tempfile::tempdir().unwrap();
    let first = Runtime::new(opts(home.path()));
    let mut second_opts = opts(home.path());
    second_opts.health_file = Some(home.path().join("state/second.json"));
    let second = Runtime::new(second_opts);
    let a = Probe::new("work", Schedule::every(Duration::from_millis(10)), ok);
    let b = Probe::new("work", Schedule::every(Duration::from_millis(10)), ok);
    first.register(a.clone()).unwrap();
    second.register(b.clone()).unwrap();
    first.start().unwrap();
    second.start().unwrap();
    assert!(first.is_owner());
    assert!(!second.is_owner());
    assert_eq!(second.health().state, RuntimeState::Standby);
    assert!(wait_for(Duration::from_secs(5), || a.ticks() >= 2).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.ticks(), 0, "the standby runtime ran a loop");
    assert!(!home.path().join("state/second.json").exists());
    first.shutdown().await;
    assert!(wait_for(Duration::from_secs(5), || second.is_owner()).await);
    assert!(wait_for(Duration::from_secs(5), || b.ticks() >= 1).await);
    assert_eq!(second.health().state, RuntimeState::Running);
    second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_is_written_privately_and_only_on_change() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("state/background-worker.json");
    let runtime = Runtime::new(opts(home.path()));
    let quick = Probe::new("quick", Schedule::every(Duration::from_millis(5)), ok);
    runtime.register(quick.clone()).unwrap();
    runtime.start().unwrap();
    let read = || -> serde_json::Value {
        std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    };
    assert!(
        wait_for(Duration::from_secs(5), || read()["loops"]["quick"]["state"]
            == "ok")
        .await
    );
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    let first = read();
    assert_eq!(first["state"], "running");
    assert_eq!(first["pid"], std::process::id());
    assert_eq!(first["managed"], serde_json::json!(["quick"]));
    // Health counts finished ticks (the probe counts started ones): wait on health.
    assert!(
        wait_for(Duration::from_secs(5), || {
            runtime.health().loops["quick"].ticks >= 20
        })
        .await
    );
    // Twenty healthy ticks later the file still holds the first healthy write.
    assert_eq!(
        read()["loops"]["quick"]["ticks"],
        first["loops"]["quick"]["ticks"]
    );
    assert!(runtime.health().loops["quick"].ticks >= 20);
    runtime.shutdown().await;
    let last = read();
    assert_eq!(last["state"], "stopped");
    assert_eq!(last["loops"]["quick"]["state"], "stopped");
    assert_eq!(
        pacer_runtime::read_health(home.path(), true).await,
        Some(last)
    );
    // The lease file is private too, and free again.
    assert_eq!(mode(&pacer_runtime::lease_path(home.path())), 0o600);
    assert!(
        pacer_runtime::RuntimeLease::try_acquire(home.path())
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_file_locks_are_kept_fresh_by_their_own_timer() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = opts(home.path());
    opts.keepalive_every = Duration::from_millis(50);
    let runtime = Runtime::new(opts);
    runtime.start().unwrap();
    let lock = home.path().join("drain.lock");
    std::fs::write(&lock, "").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(100);
    let age = |p: &Path| {
        std::fs::metadata(p)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap_or_default()
    };
    let set_old = || {
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    set_old();
    let guard = runtime.keepalives().hold(lock.clone());
    assert!(
        wait_for(Duration::from_secs(5), || age(&lock)
            < Duration::from_secs(10))
        .await
    );
    drop(guard);
    set_old();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        age(&lock) > Duration::from_secs(90),
        "refreshed after release"
    );
    // A missing file is never created.
    let gone = home.path().join("gone.lock");
    let _held = runtime.keepalives().hold(gone.clone());
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!gone.exists());
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_outside_tokio_is_an_error_not_a_panic() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let result = std::thread::spawn(move || runtime.start()).join().unwrap();
    assert_eq!(result, Err(pacer_runtime::StartError::NoTokio));
}

#[cfg(feature = "test-seams")]
#[test]
fn the_seam_probe_follows_its_spec() {
    use pacer_runtime::seams::Probe;
    let probe = Probe::parse("panic=2,every_ms=50,deadline_ms=70,bogus=1,hang=x");
    let schedule = probe.schedule();
    assert_eq!(schedule.every, Duration::from_millis(50));
    assert_eq!(schedule.deadline, Duration::from_millis(70));
    assert_eq!(schedule.phase, StopPhase::Intake);
    let cx = TickCx::detached(probe.name(), Duration::from_secs(1));
    let tick = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| probe.tick(&cx)));
    assert!(tick().is_err());
    assert!(tick().is_err());
    assert!(matches!(tick(), Ok(Ok(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_error_while_stopping_is_not_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let quitter = Probe::new(
        "quitter",
        Schedule::every(Duration::from_millis(5)),
        |cx, _| {
            while !cx.is_cancelled() {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(LoopError::msg("cancelled"))
        },
    );
    runtime.register(quitter.clone()).unwrap();
    runtime.start().unwrap();
    assert!(wait_for(Duration::from_secs(5), || quitter.ticks() >= 1).await);
    runtime.shutdown().await;
    let health = runtime.health();
    assert_eq!(health.loops["quitter"].restarts, 0);
    assert_eq!(health.restarts, 0);
    assert_eq!(health.loops["quitter"].state, LoopState::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_loop_that_always_asks_again_still_waits_between_bursts() {
    let home = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(opts(home.path()));
    let eager = Probe::new(
        "eager",
        // Far longer than any stall of this test's thread, so the next burst cannot start
        // between the two reads below.
        Schedule::every(Duration::from_secs(20)),
        |_, _| Ok(TickReport::again()),
    );
    runtime.register(eager.clone()).unwrap();
    runtime.start().unwrap();
    assert!(wait_for(Duration::from_secs(5), || eager.ticks() >= 64).await);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // After the cap the loop waits its interval instead of spinning: exactly one burst.
    assert_eq!(eager.ticks(), 64, "{} ticks", eager.ticks());
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tick_sees_its_full_deadline_when_it_starts() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = opts(home.path());
    opts.lease = false;
    let runtime = Runtime::new(opts);
    let late = Probe::new(
        "late",
        Schedule::every(Duration::from_secs(60)).deadline(Duration::from_millis(300)),
        |cx, _| {
            assert!(cx.remaining() > Duration::from_millis(150));
            Ok(TickReport::done())
        },
    );
    runtime.register(late.clone()).unwrap();
    runtime.start().unwrap();
    assert!(
        wait_for(Duration::from_secs(5), || runtime.health().loops["late"]
            .ticks
            >= 1)
        .await
    );
    // A failed assert inside the tick is a panic, which is a restart: none may have happened.
    let health = runtime.health();
    assert_eq!(
        health.loops["late"].restarts, 0,
        "{:?}",
        health.loops["late"]
    );
    assert_eq!(health.loops["late"].last_error, None);
    assert_eq!(health.loops["late"].overruns, 0);
    runtime.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_read_after_the_owner_is_gone_is_stale() {
    let home = tempfile::tempdir().unwrap();
    let state = home.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    // What a killed owner leaves behind.
    std::fs::write(
        state.join("background-worker.json"),
        br#"{"state":"running","pid":1,"loops":{}}"#,
    )
    .unwrap();
    let health = pacer_runtime::read_health(home.path(), true).await.unwrap();
    assert_eq!(health["state"], "stale");
    assert_eq!(health["stale"], true);
    // With a live owner it is the owner's word.
    let _lease = pacer_runtime::RuntimeLease::try_acquire(home.path())
        .unwrap()
        .unwrap();
    let health = pacer_runtime::read_health(home.path(), true).await.unwrap();
    assert_eq!(health["state"], "running");
    assert!(health.get("stale").is_none());
}

#[test]
fn a_probe_does_not_make_a_starting_owner_lose_the_lease() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_path_buf();
    std::fs::create_dir_all(path.join("run")).unwrap();
    std::fs::write(path.join("run/runtime.lock"), b"").unwrap();
    let probing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let probe = {
        let (path, probing) = (path.clone(), probing.clone());
        std::thread::spawn(move || {
            while probing.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = pacer_runtime::RuntimeLease::is_free(&path);
            }
        })
    };
    for _ in 0..200 {
        let lease = pacer_runtime::RuntimeLease::try_acquire(&path).unwrap();
        assert!(lease.is_some(), "a probe made the acquire fail");
        lease.unwrap().release();
    }
    probing.store(false, std::sync::atomic::Ordering::Relaxed);
    probe.join().unwrap();
}
