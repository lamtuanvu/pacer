//! Supervision and restart recovery (S1.10; R44 to R46, design §3.5).
//!
//! The service owns the state machine and the wrapper outlives the service, so a running task
//! whose attempt nothing in this process tracks is one of three things: a live wrapper to take up
//! again (journal re-fold, [`Plan::Attach`]), an attempt whose wrapper ended (settled from its
//! receipt, or `lost`), or a launch that did not get as far as an agent (relaunched once, then
//! queued again). [`AttemptRunner::recover`] is the pass at service start, before the drain
//! launches anything; [`AttemptRunner::supervise`] is the same pass on the supervise loop's
//! tick, which also keeps the control-socket directories free of what killed wrappers leave.
mod legacy;
mod plan;
mod recover;

use crate::attempt::AttemptRunner;
use pacer_foundation::Ctx;
use pacer_lifecycle::AdmissionState;
use pacer_store::TaskFilter;
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(crate) use plan::{Facts, Plan, decide};

/// The wait before a leaked runtime-directory entry may be swept: a launch that is still
/// preparing owns a socket path it has not bound yet.
const SWEEP_MIN_AGE: Duration = Duration::from_secs(120);
/// The sweep runs this often (the supervise tick is much faster).
const SWEEP_EVERY: Duration = Duration::from_secs(300);
/// R46: a stop that cannot be confirmed in this long settles unverified.
pub(crate) const STOP_DEADLINE_S: f64 = 600.0;
/// A reserved task nothing in this process launches is taken up after this long (a launch that
/// died inside a running service; startup recovery has no such wait).
const RESERVED_AFTER_S: f64 = 600.0;

/// What one pass did, by task id.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// A live wrapper was taken up again.
    pub attached: Vec<String>,
    /// Settled from a receipt, or as lost, or as an unverified stop.
    pub settled: Vec<String>,
    /// The same attempt was started again.
    pub relaunched: Vec<String>,
    /// Put back in the queue.
    pub requeued: Vec<String>,
    /// Stopped before an executor ran.
    pub stopped: Vec<String>,
    /// Could not be decided or finished this time (a process that would not die, a busy store).
    pub kept: Vec<String>,
    /// Leaked runtime entries removed.
    pub swept: usize,
}

impl AttemptRunner {
    /// Startup recovery (R45): every running task is decided once. The drain does not launch
    /// before this has run ([`AttemptRunner::recovered`]).
    pub fn recover(&self, ctx: &Ctx) -> Report {
        let report = self.pass(ctx, true);
        self.recovered_flag().store(true, Ordering::SeqCst);
        report
    }

    /// One supervision tick (R44): the same decision for tasks nothing here tracks, without the
    /// startup-only rows.
    pub fn supervise(&self, ctx: &Ctx) -> Report {
        self.pass(ctx, false)
    }

    /// True once [`AttemptRunner::recover`] has run in this process.
    pub fn recovered(&self) -> bool {
        self.recovered_flag().load(Ordering::SeqCst)
    }

    fn recovered_flag(&self) -> &AtomicBool {
        self.inner().recovered()
    }

    fn pass(&self, ctx: &Ctx, startup: bool) -> Report {
        let mut report = Report::default();
        let home = ctx.pacer_home.clone();
        let Ok(mut state) = AdmissionState::open(&home) else {
            return report;
        };
        let running = state
            .tasks
            .list(&TaskFilter {
                states: Some(&["running"]),
                ..Default::default()
            })
            .unwrap_or_default();
        // The one-time TypeScript handovers: a stopped task whose wrapper still runs (X5).
        let gaps: Vec<Value> = state
            .tasks
            .list(&TaskFilter {
                states: Some(&["stopped"]),
                updated_since: Some(ctx.now - 86_400.0),
                ..Default::default()
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t["handover"]["state"] == "handed-over")
            .collect();
        let live_dirs: Vec<PathBuf> = running
            .iter()
            .filter_map(|t| t["run"]["dir"].as_str().map(PathBuf::from))
            .collect();
        for task in running.iter().chain(gaps.iter()) {
            self.task(ctx, task, startup, &mut report);
        }
        self.sweep_leases(ctx, &mut state);
        // Leases of an earlier service life whose attempts are gone expire by process identity.
        let _ = pacer_admission::reconcile(&home);
        if startup || self.sweep_due() {
            let env = |k: &str| ctx.env.get(k).cloned().or_else(|| std::env::var(k).ok());
            let swept = pacer_exec::runtime::sweep_leaked(
                &env,
                &sweep_base(&env),
                &live_dirs,
                if startup {
                    Duration::from_secs(5)
                } else {
                    SWEEP_MIN_AGE
                },
            );
            report.swept = swept.dirs + swept.sockets;
        }
        report
    }

    /// A task that is over and whose wrapper is gone holds no slot: a release that failed in the
    /// tracker (busy store, refusal) is made good here, with a log line.
    fn sweep_leases(&self, ctx: &Ctx, state: &mut AdmissionState) {
        let Ok(ids) = pacer_admission::task_lease_ids(&ctx.pacer_home) else {
            return;
        };
        for id in ids {
            if self.inner().is_active(&id) {
                continue;
            }
            let Ok(Some(task)) = state.read(&id) else {
                continue;
            };
            let over = matches!(
                task["state"].as_str(),
                Some("done" | "partial" | "failed" | "limit" | "stopped")
            );
            let wrapper = task["run"]["pid"]
                .as_u64()
                .zip(task["run"]["dir"].as_str())
                .is_some_and(|(pid, dir)| {
                    pacer_exec::procs::wrapper_alive(pid as i32, std::path::Path::new(dir))
                });
            if over
                && !wrapper
                && let Ok(n) = pacer_admission::release_task_leases(&ctx.pacer_home, &id)
                && n > 0
            {
                eprintln!(
                    "pacer: freed {n} lease(s) left by task {id} ({})",
                    task["state"]
                );
            }
        }
    }

    fn sweep_due(&self) -> bool {
        self.inner().sweep_due(SWEEP_EVERY)
    }

    fn task(&self, ctx: &Ctx, task: &Value, startup: bool, report: &mut Report) {
        let id = task["id"].as_str().unwrap_or("");
        if id.is_empty() || self.inner().is_active(id) {
            return;
        }
        if task["kind"] == "workflow-root" || task["run"]["host"].is_string() {
            return;
        }
        // X4: a TypeScript runner that is alive finishes its own task; one finisher.
        if task["state"] == "running" && runner_alive(task) {
            return;
        }
        let dir = PathBuf::from(task["run"]["dir"].as_str().unwrap_or(""));
        if dir.as_os_str().is_empty() {
            return;
        }
        // A reserved task of this life is the drain's: its launch is in progress. Only startup
        // (nothing of this life exists yet) or a long-stale reservation is recovered.
        if !startup
            && task["run"]["state"] == "reserved"
            && ctx.now - task["updatedAt"].as_f64().unwrap_or(ctx.now) < RESERVED_AFTER_S
        {
            return;
        }
        if legacy::is_legacy(&dir) {
            legacy::task(self, ctx, task, report);
            return;
        }
        if task["state"] == "stopped" {
            // A stopped task is only here for a TypeScript wrapper handed over to this version.
            return;
        }
        recover::task(self, ctx, task, report);
    }
}

/// Where one-off runtime directories and the shared per-user directory live: `/tmp`. A test-seams
/// build with `PACER_RUNTIME_DIR` set sweeps beside that directory instead, so a test run never
/// touches the shared `/tmp/pacer-<uid>`.
fn sweep_base(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    #[cfg(feature = "test-seams")]
    if let Some(dir) = env("PACER_RUNTIME_DIR")
        && let Some(parent) = std::path::Path::new(&dir).parent()
    {
        return parent.to_path_buf();
    }
    let _ = env;
    PathBuf::from("/tmp")
}

/// A TypeScript runner is alive when its pid names a live process that was born no later than
/// the attempt it runs. A pid reused after a reboot is born later and does not count. Without a
/// process table the runner is taken to be alive (nothing is recovered from under it).
fn runner_alive(task: &Value) -> bool {
    let Some(pid) = task["runnerPid"].as_i64().map(|p| p as i32) else {
        return false;
    };
    let Some(rows) = pacer_exec::procs::table() else {
        return pacer_exec::procs::pid_exists(pid);
    };
    let reference = task["attemptStartedAt"]
        .as_f64()
        .or(task["startedAt"].as_f64())
        .map(|t| t as i64);
    rows.iter().any(|p| {
        p.pid == pid
            && !p.is_dead()
            && match (p.birth(), reference) {
                (Some(born), Some(at)) => born <= at + 2,
                _ => true,
            }
    })
}
