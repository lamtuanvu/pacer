//! The attempt runner (S1.9b): write-ahead steps 2 to 5, the tracker that folds the agent's
//! protocol, and the outcome. It is the drain's [`Launcher`].
pub mod credentials;
pub(crate) mod interactive;
mod prepare;
mod prompt;
pub(crate) mod settle;
pub(crate) mod store;
pub(crate) mod strict;
pub(crate) mod track;
mod usage;

pub(crate) use prepare::Ready;
pub use settle::end_conversation;

use crate::drain::{DrainHost, LaunchError, Launcher};
use pacer_admission::{Blocker, BlockerKind, WorkLease, begin_work};
use pacer_exec::{login_env::LoginEnv, procs::Reaper};
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// What the service gives the runner.
pub struct AttemptConfig {
    /// The `pacer` executable that runs `_attempt <dir>`.
    pub exe: PathBuf,
    /// This service's pacer version, recorded on the task as `runnerPacer` when its wrapper
    /// starts: the wrapper keeps running that code across an update (`service.work`).
    pub version: String,
    /// The extension points told when a run ends (messaging's run-end report, S5.6).
    pub hooks: pacer_hooks::Hooks,
}

impl AttemptConfig {
    pub fn new(exe: PathBuf) -> Self {
        Self {
            exe,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            hooks: pacer_hooks::Hooks::default(),
        }
    }
}

/// Tells the hooks that `id`'s run ended, once its outcome is committed. A hook's failure is its
/// own: it is logged there and never undoes the settle (S1.H run-end ordering).
pub(crate) fn run_ended(inner: &Inner, id: &str) {
    use pacer_hooks::{RunEnd, TaskRef, TerminalState};
    let Some(task) = store::read(&inner.home, id) else {
        return;
    };
    let outcome = match task["state"].as_str() {
        Some("done") => TerminalState::Completed,
        Some("stopped") => TerminalState::Stopped,
        Some("queued" | "running") => return,
        _ => TerminalState::Failed,
    };
    let attempts = task["attempts"].as_array().map_or(0, Vec::len);
    let end = RunEnd {
        task: TaskRef {
            id: id.to_owned(),
            step_marker: None,
            kind: task["kind"].as_str().map(str::to_owned),
            request_id: task["requestId"].as_str().map(str::to_owned),
            retry_of: task["retryOf"].as_str().map(str::to_owned),
        },
        run_id: format!("{id}#{attempts}"),
        outcome,
    };
    block_on(inner.cfg.hooks.notify_run_ended(&end));
}

/// Runs a hook future to its end on this (tracker or supervision) thread.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Wake, Waker};
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}

pub(crate) struct Inner {
    pub home: PathBuf,
    pub cfg: AttemptConfig,
    pub host: Arc<dyn DrainHost>,
    pub login: LoginEnv,
    pub reaper: Reaper,
    /// Tasks this process is launching or tracking. Supervision leaves them alone: a task is
    /// recovered only when nothing in this process owns it.
    pub active: Mutex<HashSet<String>>,
    /// Startup recovery has run: the drain may launch.
    pub recovered: std::sync::atomic::AtomicBool,
    /// When the leaked runtime entries were last swept.
    pub swept_at: Mutex<Option<std::time::Instant>>,
    /// The lease of a tracker that ended without committing (`Ended::Kept`). Supervision owns
    /// it from then on: the next attach reuses it, and a settle it commits releases it. One
    /// owner per lease: `WorkLease` has no `Drop`, so a lease let go of would stay held for
    /// the life of this process.
    pub kept_leases: Mutex<std::collections::HashMap<String, WorkLease>>,
}

impl Inner {
    /// Claims `id` for this process; `None` when it is already tracked here.
    pub(crate) fn claim_active(self: &Arc<Self>, id: &str) -> Option<ActiveGuard> {
        let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
        set.insert(id.to_owned()).then(|| ActiveGuard {
            inner: self.clone(),
            id: id.to_owned(),
        })
    }

    pub(crate) fn recovered(&self) -> &std::sync::atomic::AtomicBool {
        &self.recovered
    }

    /// Hands a tracker's uncommitted lease to supervision (see `kept_leases`).
    pub(crate) fn keep_lease(&self, id: &str, lease: WorkLease) {
        let mut kept = self.kept_leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(older) = kept.insert(id.to_owned(), lease) {
            // Two held for one task would leave one unowned: the older one is the same lease.
            drop(older);
        }
    }

    /// The lease supervision holds for `id`, if any.
    pub(crate) fn take_kept_lease(&self, id: &str) -> Option<WorkLease> {
        self.kept_leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
    }

    /// True at most once per `every`.
    pub(crate) fn sweep_due(&self, every: std::time::Duration) -> bool {
        let mut at = self.swept_at.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_some_and(|t| t.elapsed() < every) {
            return false;
        }
        *at = Some(std::time::Instant::now());
        true
    }

    pub(crate) fn is_active(&self, id: &str) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }
}

/// Releases a task's claim when the launch or the tracker ends, however it ends.
pub(crate) struct ActiveGuard {
    inner: Arc<Inner>,
    id: String,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.inner
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// Launches reserved tasks as attempts.
#[derive(Clone)]
pub struct AttemptRunner {
    inner: Arc<Inner>,
}

impl AttemptRunner {
    pub fn new(
        home: PathBuf,
        cfg: AttemptConfig,
        host: Arc<dyn DrainHost>,
        login: LoginEnv,
    ) -> Self {
        let inner = Arc::new(Inner {
            home,
            cfg,
            host,
            login,
            reaper: Reaper::default(),
            active: Mutex::new(HashSet::new()),
            recovered: std::sync::atomic::AtomicBool::new(false),
            swept_at: Mutex::new(None),
            kept_leases: Mutex::new(std::collections::HashMap::new()),
        });
        // Wrappers are our children: reap them so they never linger as zombies.
        let weak = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("attempt-reaper".into())
            .spawn(move || {
                while let Some(inner) = weak.upgrade() {
                    let _ = inner.reaper.poll();
                    drop(inner);
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            });
        Self { inner }
    }
}

/// What a tracker thread takes over: the attempt, its lease, its claim on the task and, for a
/// reattached wrapper, the connection already made to it.
pub(crate) struct Attached {
    pub ready: Ready,
    pub held: Option<WorkLease>,
    pub guard: ActiveGuard,
    pub client: Option<pacer_exec::client::AttemptClient>,
    pub start: track::Start,
}

impl AttemptRunner {
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// Starts again the attempt of a task that is `running` with `run.state: reserved` and no
    /// wrapper (R45): a fresh lease, then the same launch the drain makes.
    pub(crate) fn launch_reserved(&self, ctx: &Ctx, task: &Value) -> Result<(), LaunchError> {
        let id = task["id"].as_str().unwrap_or("").to_owned();
        let lease = begin_work(
            &self.inner.home,
            Blocker {
                kind: BlockerKind::Task,
                id: id.clone(),
                label: format!("Recovering task {id}"),
            },
        )
        .map_err(|e| LaunchError(format!("{e:?}")))?;
        let started = lease
            .mark_launch_started()
            .map_err(|e| LaunchError(format!("{e:?}")))
            .and_then(|()| self.launch(ctx, task, lease.id()));
        if started.is_err() {
            release(ctx, &lease, &id);
        }
        started.map(|_| ())
    }

    /// Starts the tracker thread of an attempt whose wrapper runs. The lease and the slot are
    /// freed only once the outcome is committed.
    pub(crate) fn track(
        &self,
        ctx: &Ctx,
        task: &Value,
        attached: Attached,
    ) -> Result<(), LaunchError> {
        let Attached {
            ready,
            held,
            guard,
            client,
            start,
        } = attached;
        let (inner, ctx, task) = (self.inner.clone(), ctx.clone(), task.clone());
        let ready_id = ready.id.clone();
        std::thread::Builder::new()
            .name(format!("attempt-{}", ready.id))
            .spawn(move || {
                let _guard = guard;
                let ended = match ready.terminal {
                    Some(kind) => interactive::run(&inner, &ctx, &task, &ready, kind),
                    None => track::run(inner.clone(), ctx.clone(), task, ready, client, start),
                };
                match ended {
                    track::Ended::Committed => {
                        // Run end before the slot is freed and the drain runs (S1.H ordering).
                        run_ended(&inner, &ready_id);
                        if let Some(held) = held {
                            release(&ctx, &held, &ready_id);
                        }
                    }
                    // Settled with an agent that may still be there: its lease stays (R46).
                    track::Ended::Unconfirmed => {
                        run_ended(&inner, &ready_id);
                        if let Some(held) = held {
                            inner.keep_lease(&ready_id, held);
                        }
                    }
                    // The task is still `running`: supervision launches it again with a lease
                    // of its own, so this one is freed now.
                    track::Ended::NoAgentRan => {
                        if let Some(held) = held {
                            release(&ctx, &held, &ready_id);
                        }
                    }
                    // Not committed: the lease is handed to supervision, which reuses it when
                    // it attaches again and frees it once it commits the outcome.
                    track::Ended::Kept => {
                        if let Some(held) = held {
                            inner.keep_lease(&ready_id, held);
                        }
                    }
                }
            })
            .map(|_| ())
            .map_err(|e| LaunchError(e.to_string()))
    }
}

impl Launcher for AttemptRunner {
    fn launch(&self, ctx: &Ctx, task: &Value, lease: &str) -> Result<Option<u32>, LaunchError> {
        let id = task["id"].as_str().unwrap_or("");
        let Some(guard) = self.inner.claim_active(id) else {
            return Err(LaunchError(format!("{id} is already being run")));
        };
        // The launched lease belongs to this process from before the agent exists (N6).
        let held = WorkLease::resume(&self.inner.home, lease);
        held.claim()
            .map_err(|e| LaunchError(format!("claiming the work lease failed: {e:?}")))?;
        match prepare::prepare(&self.inner, ctx, task) {
            Ok(ready) => {
                let _ = held.attach_run_evidence(&ready.dir);
                // DROP7: the wrapper's pid stays in `run.pid`, not `runnerPid`.
                self.track(
                    ctx,
                    task,
                    Attached {
                        ready,
                        held: Some(held),
                        guard,
                        client: None,
                        start: track::Start::Fresh,
                    },
                )?;
                Ok(None)
            }
            Err(refusal) => {
                let settled = if refusal.stopped {
                    settle::stopped_unlaunched(&self.inner, task, &refusal)
                } else if let Some(detail) = &refusal.unverified {
                    settle::requeue_unverified(&self.inner, task, detail)
                } else {
                    settle::refuse(&self.inner, task, &refusal)
                };
                // The claimed lease is freed whether or not the record could be written (R1-N2):
                // the drain requeues a task it could not settle, and a lease left Active would
                // outlive it until this process exits.
                release(ctx, &held, task["id"].as_str().unwrap_or(""));
                settled.map_err(LaunchError)?;
                run_ended(&self.inner, task["id"].as_str().unwrap_or(""));
                Ok(None)
            }
        }
    }
}

/// Tries to free a lease: the slot of a finished task stays taken until the lease is gone.
const RELEASE_TRIES: u32 = 5;

/// Frees `lease`, retrying with a growing pause (1, 2, 3 and 4 s) when the admission store is
/// busy or refuses. The last error is logged with the task and the lease, never dropped. A lease
/// that still fails stays held until admission's own liveness rule (the holder process is gone)
/// or a restart frees it: R46 keeps the lease of an unverified stop, so nothing here guesses.
pub(crate) fn release(ctx: &Ctx, lease: &WorkLease, task: &str) {
    let mut last = String::new();
    for attempt in 1..=RELEASE_TRIES {
        match finish_once(ctx, lease) {
            Ok(()) => return,
            Err(e) => last = e,
        }
        if attempt < RELEASE_TRIES {
            std::thread::sleep(std::time::Duration::from_secs(u64::from(attempt)));
        }
    }
    eprintln!(
        "pacer: releasing lease {} of task {task} failed after {RELEASE_TRIES} tries: {last}",
        lease.id()
    );
}

/// Test seam: `PACER_TEST_FINISH_FAILS=N` makes the first N releases of this process fail.
#[cfg(feature = "test-seams")]
fn finish_once(ctx: &Ctx, lease: &WorkLease) -> Result<(), String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LEFT: std::sync::OnceLock<AtomicU32> = std::sync::OnceLock::new();
    let left = LEFT.get_or_init(|| {
        AtomicU32::new(
            ctx.env
                .get("PACER_TEST_FINISH_FAILS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        )
    });
    if left
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return Err("injected release failure".into());
    }
    lease.finish().map_err(|e| format!("{e:?}"))
}
#[cfg(not(feature = "test-seams"))]
fn finish_once(_: &Ctx, lease: &WorkLease) -> Result<(), String> {
    lease.finish().map_err(|e| format!("{e:?}"))
}
