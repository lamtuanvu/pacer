//! The attempt runner (S1.9b): write-ahead steps 2 to 5, the tracker that folds the agent's
//! protocol, and the outcome. It is the drain's [`Launcher`].
mod prepare;
mod prompt;
mod settle;
mod store;
mod track;
mod usage;

use crate::drain::{DrainHost, LaunchError, Launcher};
use pacer_admission::WorkLease;
use pacer_exec::{login_env::LoginEnv, procs::Reaper};
use pacer_foundation::Ctx;
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};

/// What the service gives the runner.
pub struct AttemptConfig {
    /// The `pacer` executable that runs `_attempt <dir>`.
    pub exe: PathBuf,
}

pub(crate) struct Inner {
    pub home: PathBuf,
    pub cfg: AttemptConfig,
    pub host: Arc<dyn DrainHost>,
    pub login: LoginEnv,
    pub reaper: Reaper,
}

/// Launches reserved tasks as attempts.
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
        Self {
            inner: Arc::new(Inner {
                home,
                cfg,
                host,
                login,
                reaper: Reaper::default(),
            }),
        }
    }
}

impl Launcher for AttemptRunner {
    fn launch(&self, ctx: &Ctx, task: &Value, lease: &str) -> Result<Option<u32>, LaunchError> {
        match prepare::prepare(&self.inner, ctx, task) {
            Ok(ready) => {
                // The launched lease belongs to this process until the attempt settles.
                let held = WorkLease::resume(&self.inner.home, lease);
                let _ = held.claim();
                let _ = held.attach_run_evidence(&ready.dir);
                let (inner, ctx, task) = (self.inner.clone(), ctx.clone(), task.clone());
                std::thread::Builder::new()
                    .name(format!("attempt-{}", ready.id))
                    .spawn(move || {
                        track::run(inner.clone(), ctx, task, ready);
                        let _ = held.finish();
                    })
                    .map_err(|e| LaunchError(e.to_string()))?;
                // DROP7: the wrapper's pid stays in `run.pid`, not `runnerPid`.
                Ok(None)
            }
            Err(refusal) => {
                settle::refuse(&self.inner, ctx, task, &refusal);
                let held = WorkLease::resume(&self.inner.home, lease);
                let _ = held.claim();
                let _ = held.finish();
                Ok(None)
            }
        }
    }
}
