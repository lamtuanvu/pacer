//! The scheduler (design §3.2): one driver task per loop on the service's multi-thread Tokio
//! runtime, each tick on the blocking pool.
//!
//! - Single flight: a driver awaits its tick before it schedules the next, so one loop never
//!   runs twice at once, whatever wakes it.
//! - Deadlines: a tick still running at its deadline is reported as an overrun; the next tick
//!   waits until it returns.
//! - Restart: an error or a panic is caught at the join boundary; the loop retries after
//!   `min(base·2^(n-1), max)`, and `n` starts again once the loop has gone `reset_after`
//!   without failing.
//! - Shutdown: loops stop phase by phase ([`StopPhase`]) within one deadline; a tick that
//!   does not return in time is abandoned (the process is exiting) and reported.
//!
//! Lock order: `Inner::shared` is a leaf. It is held only to read or change memory: never
//! across an `.await`, a tick, a file write or a lease call.
use crate::{
    contract::{Loop, LoopName, Schedule, StopPhase, TickCx, WakeKey},
    health::{Health, LoopState, RuntimeState},
    keepalive::{KeepAliveTimer, KeepAlives},
    lease::RuntimeLease,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Notify, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

/// A tick that has not started after this long shows as queued in health.
const QUEUE_WARN: Duration = Duration::from_secs(1);

/// How long loops in phases after a missed shutdown deadline still get, together.
const LATE_GRACE: Duration = Duration::from_millis(250);

/// What the aux tasks and the final health write may take together once the loops have stopped.
const TAIL: Duration = Duration::from_millis(500);

/// After this many ticks in a row that ask to run again, a loop waits its normal delay once.
const MAX_AGAIN: u32 = 64;

/// Restart backoff after a failed or panicked tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub base: Duration,
    pub max: Duration,
    /// A loop that has not failed for this long starts its backoff from `base` again.
    pub reset_after: Duration,
}

impl Default for Backoff {
    /// `min(1 s·2^(n-1), 30 s)`, reset after 10 minutes (TS `src/serve/http.ts`).
    fn default() -> Self {
        Self {
            base: Duration::from_secs(1),
            max: Duration::from_secs(30),
            reset_after: Duration::from_secs(600),
        }
    }
}

impl Backoff {
    /// The wait after the `failures`-th failure in a row (1-based).
    pub fn delay(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(31);
        self.base
            .checked_mul(1u32 << shift)
            .map_or(self.max, |delay| delay.min(self.max))
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeOpts {
    pub pacer_home: PathBuf,
    /// Where health is written on change; `None` writes nothing.
    pub health_file: Option<PathBuf>,
    /// Take `run/runtime.lock` before running any loop. Only tests turn this off.
    pub lease: bool,
    /// How often a process in standby tries the lease again.
    pub lease_retry: Duration,
    /// Shutdown gives the loops this long, all phases together.
    pub shutdown_deadline: Duration,
    /// How often held file locks are refreshed.
    pub keepalive_every: Duration,
    pub backoff: Backoff,
}

impl RuntimeOpts {
    /// The service's settings (design §3.2).
    pub fn service(pacer_home: PathBuf, health_file: Option<PathBuf>) -> Self {
        Self {
            pacer_home,
            health_file,
            lease: true,
            lease_retry: Duration::from_secs(5),
            shutdown_deadline: Duration::from_secs(5),
            keepalive_every: Duration::from_secs(30),
            backoff: Backoff::default(),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RegisterError {
    #[error("a loop named {0} is already registered")]
    Duplicate(String),
    #[error("the runtime is shutting down")]
    ShutDown,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StartError {
    #[error("the runtime must start inside a Tokio runtime")]
    NoTokio,
}

/// What shutdown did, in the order it happened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Loops that stopped within the deadline, in stop order.
    pub stopped: Vec<String>,
    /// Loops whose tick was still running at the deadline.
    pub abandoned: Vec<String>,
    pub elapsed: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Created,
    Standby,
    Owner,
    Stopping,
    Stopped,
}

/// A pending wake-up. Several wakes before the loop looks collapse into one tick.
#[derive(Default)]
struct Wake {
    pending: AtomicBool,
    notify: Notify,
}

impl Wake {
    fn wake(&self) {
        self.pending.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }
    fn take(&self) -> bool {
        self.pending.swap(false, Ordering::SeqCst)
    }
    fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }
    async fn wait(&self) {
        while !self.pending() {
            self.notify.notified().await;
        }
    }
}

struct Entry {
    name: LoopName,
    schedule: Schedule,
    looop: Arc<dyn Loop>,
    cancel: CancellationToken,
    wake: Arc<Wake>,
    driver: Option<JoinHandle<()>>,
}

struct Shared {
    stage: Stage,
    health: Health,
    loops: Vec<Entry>,
    lease: Option<RuntimeLease>,
    aux: Vec<JoinHandle<()>>,
    keepalive_timer: Option<KeepAliveTimer>,
    handle: Option<tokio::runtime::Handle>,
}

struct Inner {
    opts: RuntimeOpts,
    shared: Mutex<Shared>,
    changed: Notify,
    /// Stops the keep-alive timer and the health writer, after the loops.
    aux: CancellationToken,
    /// Stops the standby lease retry.
    standby: CancellationToken,
    keepalives: KeepAlives,
}

/// The scheduler. Cloning shares it.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut Health)) {
        change(&mut self.lock().health);
        self.changed.notify_one();
    }
}

fn jitter(max: Duration) -> Duration {
    if max.is_zero() {
        return Duration::ZERO;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let spread = u64::from(nanos) % u64::try_from(max.as_nanos().max(1)).unwrap_or(u64::MAX);
    Duration::from_nanos(spread)
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        format!("panicked: {text}")
    } else if let Some(text) = payload.downcast_ref::<String>() {
        format!("panicked: {text}")
    } else {
        "panicked".to_owned()
    }
}

/// Waits `delay`, or less if the loop is woken (when `wake` is given). False when cancelled.
async fn pause(cancel: &CancellationToken, wake: Option<&Wake>, delay: Duration) -> bool {
    if cancel.is_cancelled() {
        return false;
    }
    if wake.is_some_and(Wake::pending) {
        return true;
    }
    let woken = async {
        match wake {
            Some(wake) => wake.wait().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(delay) => true,
        _ = woken => true,
    }
}

/// One loop's life: tick, record, wait, until cancelled.
async fn drive(
    inner: Arc<Inner>,
    name: LoopName,
    looop: Arc<dyn Loop>,
    schedule: Schedule,
    cancel: CancellationToken,
    wake: Arc<Wake>,
) {
    let listens = schedule.wake.is_some();
    let wake_ref = listens.then_some(&*wake);
    if !pause(&cancel, wake_ref, schedule.first_delay).await {
        return;
    }
    let mut failures: u32 = 0;
    let mut consecutive_again: u32 = 0;
    let mut last_failure: Option<Instant> = None;
    loop {
        wake.take();
        // The deadline starts when the tick does, not when it queues for a blocking thread.
        let (started_tx, mut started_rx) = tokio::sync::oneshot::channel();
        let ticking = looop.clone();
        let (tick_name, tick_cancel, tick_keepalives, allowed) = (
            name.clone(),
            cancel.child_token(),
            inner.keepalives.clone(),
            schedule.deadline,
        );
        let mut tick = tokio::task::spawn_blocking(move || {
            let deadline = Instant::now() + allowed;
            let _ = started_tx.send(deadline);
            let cx = TickCx::new(tick_name, tick_cancel, deadline, tick_keepalives);
            ticking.tick(&cx)
        });
        // A tick queued behind a saturated blocking pool is visible in health: after
        // `QUEUE_WARN` it shows as `queuedSince`, and when it starts its wait is recorded.
        let queued_at = Instant::now();
        let mut flagged = false;
        let started = loop {
            tokio::select! {
                joined = &mut tick => break Err(joined),
                started = &mut started_rx => break Ok(started),
                _ = tokio::time::sleep(QUEUE_WARN), if !flagged => {
                    flagged = true;
                    eprintln!("pacer: loop {name}: tick still queued for a blocking thread after {QUEUE_WARN:?}");
                    inner.update(|health| health.queued_since(name.as_str(), Some(crate::health::now_ms())));
                }
            }
        };
        if flagged && !matches!(started, Ok(Ok(_))) {
            // The tick ended (or was dropped) before it signalled a start: it is not queued.
            inner.update(|health| health.queued_since(name.as_str(), None));
        }
        if matches!(started, Ok(Ok(_))) {
            let waited = queued_at.elapsed();
            inner.update(|health| health.queue_wait(name.as_str(), waited));
        }
        let joined = match started {
            Err(joined) => joined,
            Ok(Err(_)) => tick.await,
            Ok(Ok(deadline)) => {
                tokio::select! {
                    joined = &mut tick => joined,
                    _ = tokio::time::sleep_until(deadline) => {
                        let error = format!(
                            "tick still running after its {:?} deadline; the next tick waits for it",
                            schedule.deadline
                        );
                        eprintln!("pacer: loop {name}: {error}");
                        inner.update(|health| health.overrun(name.as_str(), error));
                        tick.await
                    }
                }
            }
        };
        let failure = match joined {
            Ok(Ok(report)) => {
                inner.update(|health| health.ok(name.as_str()));
                Ok(report.again)
            }
            // Stopping: a tick that gives up because it was cancelled is not a restart.
            Ok(Err(_)) if cancel.is_cancelled() => return,
            Ok(Err(error)) => Err(error.to_string()),
            Err(error) if error.is_panic() => Err(panic_text(error.into_panic())),
            // Cancelled: the Tokio runtime itself is going away.
            Err(_) => return,
        };
        let delay = match failure {
            Ok(again) => {
                consecutive_again = if again { consecutive_again + 1 } else { 0 };
                if again && consecutive_again < MAX_AGAIN {
                    Duration::ZERO
                } else {
                    consecutive_again = 0;
                    schedule.every + jitter(schedule.jitter)
                }
            }
            Err(error) => {
                if last_failure.is_some_and(|at| at.elapsed() >= inner.opts.backoff.reset_after) {
                    failures = 0;
                }
                failures = failures.saturating_add(1);
                last_failure = Some(Instant::now());
                let delay = inner.opts.backoff.delay(failures);
                eprintln!("pacer: loop {name} failed: {error}; retrying in {delay:?}");
                inner.update(|health| health.failed(name.as_str(), error));
                // A backoff is not cut short by a wake-up.
                if !pause(&cancel, None, delay).await {
                    return;
                }
                continue;
            }
        };
        if !pause(&cancel, wake_ref, delay).await {
            return;
        }
    }
}

/// Aborts the task it holds when dropped, so aborting the supervisor stops its driver too.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs `drive` and starts it again, after a backoff, if the driver itself panics. A tick's
/// panic never gets here (`drive` contains it); this guards the driver's own code.
async fn supervise(
    inner: Arc<Inner>,
    name: LoopName,
    looop: Arc<dyn Loop>,
    schedule: Schedule,
    cancel: CancellationToken,
    wake: Arc<Wake>,
) {
    let mut failures: u32 = 0;
    loop {
        let mut driver = AbortOnDrop(tokio::spawn(drive(
            inner.clone(),
            name.clone(),
            looop.clone(),
            schedule.clone(),
            cancel.clone(),
            wake.clone(),
        )));
        let error = match (&mut driver.0).await {
            Err(error) if error.is_panic() => panic_text(error.into_panic()),
            _ => return,
        };
        failures = failures.saturating_add(1);
        let delay = inner.opts.backoff.delay(failures);
        eprintln!("pacer: loop {name}: its driver {error}; restarting in {delay:?}");
        inner.update(|health| health.failed(name.as_str(), error));
        if !pause(&cancel, None, delay).await {
            return;
        }
    }
}

impl Runtime {
    pub fn new(opts: RuntimeOpts) -> Self {
        Self {
            inner: Arc::new(Inner {
                opts,
                shared: Mutex::new(Shared {
                    stage: Stage::Created,
                    health: Health::new(),
                    loops: Vec::new(),
                    lease: None,
                    aux: Vec::new(),
                    keepalive_timer: None,
                    handle: None,
                }),
                changed: Notify::new(),
                aux: CancellationToken::new(),
                standby: CancellationToken::new(),
                keepalives: KeepAlives::default(),
            }),
        }
    }

    /// Adds a loop, before or after `start`. A running owner starts it at once.
    pub fn register(&self, looop: Arc<dyn Loop>) -> Result<(), RegisterError> {
        let name = looop.name();
        let schedule = looop.schedule();
        {
            let mut shared = self.inner.lock();
            if matches!(shared.stage, Stage::Stopping | Stage::Stopped) {
                return Err(RegisterError::ShutDown);
            }
            if shared.loops.iter().any(|entry| entry.name == name) {
                return Err(RegisterError::Duplicate(name.to_string()));
            }
            shared.health.add(name.as_str());
            let mut entry = Entry {
                name,
                schedule,
                looop,
                cancel: CancellationToken::new(),
                wake: Arc::default(),
                driver: None,
            };
            if shared.stage == Stage::Owner
                && let Some(handle) = shared.handle.clone()
            {
                entry.driver = Some(self.spawn_driver(&handle, &entry));
            }
            shared.loops.push(entry);
        }
        self.inner.changed.notify_one();
        Ok(())
    }

    fn spawn_driver(&self, handle: &tokio::runtime::Handle, entry: &Entry) -> JoinHandle<()> {
        handle.spawn(supervise(
            self.inner.clone(),
            entry.name.clone(),
            entry.looop.clone(),
            entry.schedule.clone(),
            entry.cancel.clone(),
            entry.wake.clone(),
        ))
    }

    /// Starts the loops if this process gets the lease; otherwise waits in standby and tries
    /// again every `lease_retry`. Calling it twice does nothing.
    pub fn start(&self) -> Result<(), StartError> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| StartError::NoTokio)?;
        let mut shared = self.inner.lock();
        if shared.stage != Stage::Created {
            return Ok(());
        }
        shared.handle = Some(handle.clone());
        if !self.inner.opts.lease {
            self.become_owner(&mut shared, &handle, None);
            drop(shared);
            self.inner.changed.notify_one();
            return Ok(());
        }
        match RuntimeLease::try_acquire(&self.inner.opts.pacer_home) {
            Ok(Some(lease)) => self.become_owner(&mut shared, &handle, Some(lease)),
            Ok(None) => self.enter_standby(&mut shared, &handle, None),
            Err(error) => self.enter_standby(&mut shared, &handle, Some(error.to_string())),
        }
        drop(shared);
        self.inner.changed.notify_one();
        Ok(())
    }

    fn become_owner(
        &self,
        shared: &mut Shared,
        handle: &tokio::runtime::Handle,
        lease: Option<RuntimeLease>,
    ) {
        shared.stage = Stage::Owner;
        shared.lease = lease;
        shared.health.state = RuntimeState::Running;
        shared.health.started_at = crate::health::now_ms();
        let drivers: Vec<_> = shared
            .loops
            .iter()
            .map(|entry| self.spawn_driver(handle, entry))
            .collect();
        for (entry, driver) in shared.loops.iter_mut().zip(drivers) {
            entry.driver = Some(driver);
        }
        shared.keepalive_timer = Some(
            self.inner
                .keepalives
                .spawn_timer(self.inner.opts.keepalive_every),
        );
        if let Some(path) = self.inner.opts.health_file.clone() {
            shared
                .aux
                .push(handle.spawn(write_health(self.inner.clone(), path)));
        }
    }

    fn enter_standby(
        &self,
        shared: &mut Shared,
        handle: &tokio::runtime::Handle,
        error: Option<String>,
    ) {
        shared.stage = Stage::Standby;
        shared.health.state = RuntimeState::Standby;
        if let Some(error) = &error {
            eprintln!("pacer: runtime lease: {error}");
        }
        shared.health.last_error = error
            .or_else(|| Some("another pacer serve runs the loops for this PACER_HOME".to_owned()));
        let runtime = self.clone();
        shared.aux.push(handle.spawn(async move {
            runtime.retry_lease().await;
        }));
    }

    async fn retry_lease(&self) {
        loop {
            tokio::select! {
                _ = self.inner.standby.cancelled() => return,
                _ = tokio::time::sleep(self.inner.opts.lease_retry) => {}
            }
            let home = self.inner.opts.pacer_home.clone();
            let lease = tokio::task::spawn_blocking(move || RuntimeLease::try_acquire(&home)).await;
            let Ok(Ok(Some(lease))) = lease else { continue };
            {
                let mut shared = self.inner.lock();
                if shared.stage != Stage::Standby {
                    return;
                }
                let Some(handle) = shared.handle.clone() else {
                    return;
                };
                shared.health.last_error = None;
                self.become_owner(&mut shared, &handle, Some(lease));
            }
            eprintln!("pacer: runtime lease taken over; loops started");
            self.inner.changed.notify_one();
            return;
        }
    }

    /// Makes every loop that listens on `key` tick at once (or right after its current tick).
    pub fn wake(&self, key: &WakeKey) {
        let shared = self.inner.lock();
        for entry in &shared.loops {
            if entry.schedule.wake.as_ref() == Some(key) {
                entry.wake.wake();
            }
        }
    }

    /// A copy of the current health. Never waits for a loop.
    pub fn health(&self) -> Health {
        self.inner.lock().health.clone()
    }

    pub fn health_value(&self) -> serde_json::Value {
        self.health().to_value()
    }

    /// True while this process holds the lease and runs the loops.
    pub fn is_owner(&self) -> bool {
        self.inner.lock().stage == Stage::Owner
    }

    pub fn keepalives(&self) -> KeepAlives {
        self.inner.keepalives.clone()
    }

    /// Stops every loop, phase by phase, within the shutdown deadline; then writes the final
    /// health and releases the lease. Later calls return an empty report.
    pub async fn shutdown(&self) -> ShutdownReport {
        let started = Instant::now();
        let deadline = started + self.inner.opts.shutdown_deadline;
        let (owner, mut items) = {
            let mut shared = self.inner.lock();
            if matches!(shared.stage, Stage::Stopping | Stage::Stopped) {
                return ShutdownReport::default();
            }
            let owner = shared.stage == Stage::Owner;
            shared.stage = Stage::Stopping;
            shared.health.state = RuntimeState::Stopping;
            let items: Vec<(StopPhase, String, CancellationToken, Option<JoinHandle<()>>)> = shared
                .loops
                .iter_mut()
                .map(|entry| {
                    (
                        entry.schedule.phase,
                        entry.name.to_string(),
                        entry.cancel.clone(),
                        entry.driver.take(),
                    )
                })
                .collect();
            (owner, items)
        };
        self.inner.changed.notify_one();
        self.inner.standby.cancel();
        // Stable: within a phase, registration order.
        items.sort_by_key(|item| item.0);
        let mut report = ShutdownReport::default();
        let mut index = 0;
        while index < items.len() {
            let phase = items[index].0;
            let end = items[index..]
                .iter()
                .position(|item| item.0 != phase)
                .map_or(items.len(), |offset| index + offset);
            for item in &items[index..end] {
                item.2.cancel();
            }
            // Once the deadline has passed (a stuck tick in an earlier phase), the remaining
            // phases share one short grace instead of being abandoned unpolled.
            let wait_until = if Instant::now() < deadline {
                deadline
            } else {
                deadline + LATE_GRACE
            };
            for item in &mut items[index..end] {
                let stopped = match item.3.as_mut() {
                    None => true,
                    Some(driver) => tokio::time::timeout_at(wait_until, driver).await.is_ok(),
                };
                if stopped {
                    report.stopped.push(item.1.clone());
                } else {
                    if let Some(driver) = &item.3 {
                        driver.abort();
                    }
                    eprintln!(
                        "pacer: loop {}: tick did not finish within the shutdown deadline; abandoned",
                        item.1
                    );
                    report.abandoned.push(item.1.clone());
                }
                self.inner.update(|health| {
                    health.entry(&item.1).state = LoopState::Stopped;
                });
            }
            index = end;
        }
        // The keep-alive timer and the writer outlive the loops; stop them now.
        self.inner.aux.cancel();
        let (aux, timer) = {
            let mut shared = self.inner.lock();
            (
                std::mem::take(&mut shared.aux),
                shared.keepalive_timer.take(),
            )
        };
        drop(timer);
        // Together with the final write below this adds at most `TAIL`, so the whole shutdown
        // stays inside the 6 s of scenario P6 (loops: deadline + `LATE_GRACE`).
        let tail_ends = Instant::now() + TAIL / 2;
        for mut task in aux {
            if tokio::time::timeout_at(tail_ends, &mut task).await.is_err() {
                task.abort();
            }
        }
        let (lease, bytes) = {
            let mut shared = self.inner.lock();
            shared.stage = Stage::Stopped;
            shared.health.state = RuntimeState::Stopped;
            (shared.lease.take(), serde_json::to_vec(&shared.health))
        };
        // Only the owner ever writes the file: a standby process must not overwrite it.
        if owner && let (Some(path), Ok(bytes)) = (self.inner.opts.health_file.clone(), bytes) {
            let write = tokio::task::spawn_blocking(move || {
                pacer_foundation::fsutil::write_private(&path, &bytes)
            });
            let _ = tokio::time::timeout(TAIL / 2, write).await;
        }
        if let Some(lease) = lease {
            lease.release();
        }
        report.elapsed = started.elapsed();
        report
    }
}

/// Rewrites the health file whenever its signature changes, until the runtime stops.
async fn write_health(inner: Arc<Inner>, path: PathBuf) {
    let mut written = String::new();
    loop {
        let (signature, bytes) = {
            let shared = inner.lock();
            (
                shared.health.signature(),
                serde_json::to_vec(&shared.health),
            )
        };
        if signature != written
            && let Ok(bytes) = bytes
        {
            let target = path.clone();
            let wrote = tokio::task::spawn_blocking(move || {
                pacer_foundation::fsutil::write_private(&target, &bytes)
            })
            .await;
            match wrote {
                Ok(Ok(())) => written = signature,
                Ok(Err(error)) => eprintln!("pacer: cannot write {}: {error}", path.display()),
                Err(_) => {}
            }
        }
        tokio::select! {
            _ = inner.changed.notified() => {}
            _ = inner.aux.cancelled() => return,
        }
    }
}
