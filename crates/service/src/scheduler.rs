//! Single-flight loop scheduler for the Rust service.
//!
//! `ServiceLoops::start` is synchronous so `run_serve` can start it beside the
//! core child; the loops themselves run on a private current-thread Tokio
//! runtime in a dedicated OS thread. `stop` sets a flag, lets in-flight ticks
//! finish within `grace`, then aborts anything still running and writes the
//! final health state.

use crate::{LoopError, ServiceLoop, StopFlag, health};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock_async},
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Tasks = Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>;
type Abort = Arc<AtomicBool>;

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// Spread restarts without pulling in a random generator: a small slice of the
/// wall clock's nanoseconds is enough jitter for loops that tick every 10 s or
/// more. Tests set `jitter` to zero for deterministic timing.
fn jitter_for(spec: &crate::LoopSpec) -> Duration {
    if spec.jitter.is_zero() {
        return Duration::ZERO;
    }
    let spread = (nanos() % spec.jitter.as_nanos().max(1)) as u64;
    Duration::from_nanos(spread)
}

async fn record_health(
    ctx: &Ctx,
    health: &health::SharedHealth,
    name: &str,
    ok: bool,
    error: Option<String>,
) {
    let at = health::now_ms(ctx);
    {
        let mut h = health::lock(health);
        h.record(name, ok, error, at);
    }
    let pacer_home = ctx.pacer_home.clone();
    let ctx = ctx.clone();
    let health = health.clone();
    let _ = with_lock_async(
        &ctx,
        "service-loops",
        LockOptions::default(),
        || async move { health::lock(&health).write(&pacer_home) },
    )
    .await;
}

async fn run_loop(
    loop_: Arc<dyn ServiceLoop>,
    ctx: Ctx,
    stop: StopFlag,
    health: health::SharedHealth,
    abort: Abort,
    notify: Arc<tokio::sync::Notify>,
) {
    let spec = loop_.spec();
    let name = spec.name.as_str().to_owned();
    tokio::time::sleep(spec.first_delay).await;
    if stop.stopped() || abort.load(Ordering::SeqCst) {
        return;
    }
    loop {
        let tick_ctx = ctx.at_now();
        // A `Notify` registered before the tick means a stop during a long
        // pass drops its future at once, instead of waiting out the pass.
        let interrupted = notify.notified();
        if abort.load(Ordering::SeqCst) {
            return;
        }
        let result = tokio::select! {
            result = loop_.tick(&tick_ctx, &stop) => Some(result),
            _ = interrupted => None,
        };
        let Some(result) = result else { return };
        match result {
            Ok(()) => record_health(&tick_ctx, &health, &name, true, None).await,
            Err(error) => {
                let line = error.to_string();
                eprintln!("pacer: service {name} loop failed: {line}");
                record_health(&tick_ctx, &health, &name, false, Some(line)).await;
            }
        }
        if stop.stopped() || abort.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(spec.every + jitter_for(&spec)).await;
        if stop.stopped() || abort.load(Ordering::SeqCst) {
            return;
        }
    }
}

async fn run_all(
    stop: StopFlag,
    loops: Vec<Arc<dyn ServiceLoop>>,
    ctx: Ctx,
    health: health::SharedHealth,
    tasks: Tasks,
    abort: Abort,
    notify: Arc<tokio::sync::Notify>,
) {
    for loop_ in loops {
        let (stop, ctx, health, abort, notify) = (
            stop.clone(),
            ctx.clone(),
            health.clone(),
            abort.clone(),
            notify.clone(),
        );
        let handle =
            tokio::spawn(async move { run_loop(loop_, ctx, stop, health, abort, notify).await });
        #[allow(clippy::unwrap_used)]
        tasks.lock().unwrap().push(handle);
    }
    while !stop.stopped() && !abort.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Wait for in-flight ticks. A graceful tick observes the flag between
    // records; an aborted one is dropped by its `notify` branch. `stop` bounds
    // this wait with `grace`.
    #[allow(clippy::unwrap_used)]
    let in_flight = tasks.lock().unwrap().drain(..).collect::<Vec<_>>();
    for task in in_flight {
        let _ = task.await;
    }
}

/// Handle to the running loops. Dropping it without `stop` aborts the loops:
/// the service owns it for its whole lifetime.
pub struct ServiceLoops {
    stop: StopFlag,
    done: Arc<AtomicBool>,
    abort: Abort,
    notify: Arc<tokio::sync::Notify>,
    pacer_home: PathBuf,
    health: health::SharedHealth,
}

impl ServiceLoops {
    /// Start every loop on a private runtime. Each loop is single-flight, and
    /// every tick gets a fresh `Ctx` whose `now` comes from the wall clock.
    pub fn start(
        home: PathBuf,
        pacer_home: PathBuf,
        env: HashMap<String, String>,
        loops: Vec<Arc<dyn ServiceLoop>>,
    ) -> Self {
        let managed = loops
            .iter()
            .map(|looop| looop.spec().name.as_str().to_owned())
            .collect::<Vec<_>>();
        let now = pacer_foundation::ctx::unix_now();
        let mut health_doc = health::Health::starting(managed, now * 1000.0);
        let _ = health_doc.write(&pacer_home);
        let health = Arc::new(Mutex::new(health_doc));
        let ctx = Ctx::with(home, pacer_home.clone(), env, now);
        let stop = StopFlag::default();
        let done = Arc::new(AtomicBool::new(false));
        let abort: Abort = Arc::new(AtomicBool::new(false));
        let notify: Arc<tokio::sync::Notify> = Arc::new(tokio::sync::Notify::new());
        let tasks: Tasks = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = stop.clone();
        let thread_health = health.clone();
        let thread_ctx = ctx.clone();
        let thread_done = done.clone();
        let thread_tasks = tasks.clone();
        let thread_abort = abort.clone();
        let thread_notify = notify.clone();
        // A start failure must not panic the service (RUST-2): the loops stay
        // off, and the health file says why so `pacer doctor` reports it.
        let failed = |health: &health::SharedHealth, pacer_home: &PathBuf, reason: String| {
            eprintln!("pacer: service loops did not start: {reason}");
            let mut doc = health::lock(health);
            doc.set_state("failed");
            doc.last_error = Some(reason);
            let _ = doc.write(pacer_home);
        };
        let thread_failed_health = health.clone();
        let thread_pacer_home = pacer_home.clone();
        let spawned = std::thread::Builder::new()
            .name("pacer-service-loops".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(run_all(
                        thread_stop,
                        loops,
                        thread_ctx,
                        thread_health,
                        thread_tasks,
                        thread_abort,
                        thread_notify,
                    )),
                    Err(error) => failed(
                        &thread_failed_health,
                        &thread_pacer_home,
                        format!("loop runtime: {error}"),
                    ),
                }
                thread_done.store(true, Ordering::SeqCst);
            });
        if let Err(error) = spawned {
            failed(&health, &pacer_home, format!("loop thread: {error}"));
            done.store(true, Ordering::SeqCst);
        }
        Self {
            stop,
            done,
            abort,
            notify,
            pacer_home,
            health,
        }
    }

    fn abort_loops(&self) {
        self.abort.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Set the stop flag, wait up to `grace` for in-flight ticks, then abort
    /// anything still running and write the final health state.
    pub async fn stop(self, grace: Duration) {
        self.stop.set();
        let mut waited = Duration::ZERO;
        while waited < grace && !self.done.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
            waited += Duration::from_millis(10);
        }
        if !self.done.load(Ordering::SeqCst) {
            self.abort_loops();
            for _ in 0..20 {
                if self.done.load(Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        {
            let mut doc = health::lock(&self.health);
            doc.set_state("stopped");
            doc.heartbeat(pacer_foundation::ctx::unix_now() * 1000.0);
            let _ = doc.write(&self.pacer_home);
        }
    }

    /// The health document handle, for tests and `doctor` wiring.
    pub fn health(&self) -> health::SharedHealth {
        self.health.clone()
    }
}

impl Drop for ServiceLoops {
    fn drop(&mut self) {
        self.abort_loops();
    }
}

/// One pass of one loop, for `_service-tick` and parity tests.
pub async fn tick_once(loop_: &dyn ServiceLoop, ctx: &Ctx) -> Result<(), LoopError> {
    let stop = StopFlag::default();
    loop_.tick(ctx, &stop).await
}
