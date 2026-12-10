//! The `DoctorCheck` registry: any crate contributes checks, the runner bounds each one.
use crate::{
    env::DoctorEnv,
    model::{Check, Evidence, Level, with_remedies},
};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

/// The longest a check may take before the run reports it "unverified" and moves on.
pub const DEFAULT_BOUND: Duration = Duration::from_secs(10);

pub trait DoctorCheck: Send + Sync {
    /// The name shown when the check cannot say anything for itself (hung, panicked, skipped).
    fn id(&self) -> &'static str;

    fn bound(&self) -> Duration {
        DEFAULT_BOUND
    }

    /// True when the check reads an agent's own folders, which an executor session may not.
    fn reads_agent_folders(&self) -> bool {
        false
    }

    fn run(&self, env: &DoctorEnv) -> Vec<Check>;
}

enum Pending {
    Waiting(mpsc::Receiver<Vec<Check>>),
    Skipped,
    NotRun,
}

#[derive(Default)]
pub struct Registry {
    checks: Vec<Arc<dyn DoctorCheck>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, check: impl DoctorCheck + 'static) -> &mut Self {
        self.checks.push(Arc::new(check));
        self
    }

    pub fn len(&self) -> usize {
        self.checks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    /// Runs every check at once, each on its own thread, and gathers them in registration
    /// order. A check that outlives its bound is reported as unverified and left behind (it
    /// only reads, so a late finish changes nothing); a check that panics is the same. Every
    /// warning or failure leaves with one remedy.
    pub fn run(&self, env: &Arc<DoctorEnv>, executor_session: bool) -> Vec<Check> {
        let started = Instant::now();
        let mut pending = Vec::new();
        for check in &self.checks {
            if executor_session && check.reads_agent_folders() {
                pending.push((Arc::clone(check), Pending::Skipped));
                continue;
            }
            let (tx, rx) = mpsc::channel();
            let (check_env, runner) = (Arc::clone(env), Arc::clone(check));
            let spawned = std::thread::Builder::new()
                .name(format!("doctor-{}", check.id()))
                .spawn(move || {
                    let _ = tx.send(runner.run(&check_env));
                });
            pending.push((
                Arc::clone(check),
                match spawned {
                    Ok(_) => Pending::Waiting(rx),
                    Err(_) => Pending::NotRun,
                },
            ));
        }
        let mut checks = Vec::new();
        for (check, rx) in pending {
            let id = check.id();
            let rx = match rx {
                Pending::Waiting(rx) => rx,
                Pending::Skipped => {
                    checks.push(
                        Check::info(
                            id,
                            "Skipped in an executor session; agent folders are not read",
                        )
                        .evidence(Evidence::Unverified),
                    );
                    continue;
                }
                Pending::NotRun => {
                    checks.push(Check::internal(
                        id,
                        "The check could not start; its result is unverified",
                    ));
                    continue;
                }
            };
            let left = check.bound().saturating_sub(started.elapsed());
            match rx.recv_timeout(left) {
                Ok(found) => checks.extend(found),
                Err(mpsc::RecvTimeoutError::Timeout) => checks.push(Check::internal(
                    id,
                    format!(
                        "The check did not finish within {} seconds; its result is unverified",
                        check.bound().as_secs()
                    ),
                )),
                Err(mpsc::RecvTimeoutError::Disconnected) => checks.push(Check::internal(
                    id,
                    "The check stopped before it could report; its result is unverified",
                )),
            }
        }
        with_remedies(checks)
    }
}

/// True when any finding is a failure: the CLI's exit code.
pub fn has_failure(checks: &[Check]) -> bool {
    checks.iter().any(|check| check.level == Level::Fail)
}
