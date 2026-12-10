//! The job engine: creates a job record under the shared `jobs` lock, runs its handler as a
//! task, polls the file for a cross-process cancel, and settles the record.
use crate::handler::{JobHandler, JobRun, StepApi, not_yet_kinds};
use crate::store;
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock_async},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const CANCEL_POLL: Duration = Duration::from_millis(100);

pub struct JobEngine {
    handlers: Mutex<HashMap<&'static str, Arc<dyn JobHandler>>>,
    pub(crate) running: Mutex<HashMap<String, CancellationToken>>,
    /// Serializes this process's read-modify-write of job files.
    write: Mutex<()>,
    /// A serving process returns at once and runs the job behind the reply; any other
    /// process (CLI, stdio) waits for the job, as `registerJobDaemon` did.
    daemon: AtomicBool,
}

static ENGINES: OnceLock<Mutex<HashMap<PathBuf, Arc<JobEngine>>>> = OnceLock::new();

/// The engine of this pacer home, one per process.
pub fn engine(ctx: &Ctx) -> Arc<JobEngine> {
    let mut all = ENGINES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    all.entry(ctx.pacer_home.clone())
        .or_insert_with(|| Arc::new(JobEngine::new()))
        .clone()
}

fn alive(pid: f64) -> bool {
    if !pacer_lifecycle::jobs::query_pid(pid) || pid > f64::from(i32::MAX) {
        return false;
    }
    match nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None) {
        Ok(()) => true,
        Err(error) => error == nix::errno::Errno::EPERM,
    }
}

/// A step still open when a job ends is failed (job failed) or skipped.
fn settle(job: &mut Value) {
    let failed = job["state"] == "failed";
    if let Some(steps) = job["steps"].as_array_mut() {
        for step in steps {
            match step["state"].as_str() {
                Some("running") => step["state"] = if failed { "failed" } else { "skipped" }.into(),
                Some("pending") => step["state"] = "skipped".into(),
                _ => {}
            }
        }
    }
}

impl Default for JobEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl JobEngine {
    pub fn new() -> Self {
        let engine = Self {
            handlers: Mutex::default(),
            running: Mutex::default(),
            write: Mutex::new(()),
            daemon: AtomicBool::new(false),
        };
        for handler in not_yet_kinds() {
            engine.register(handler);
        }
        engine
    }

    /// Plugs a kind in (replacing the "not yet" handler of a kind that has landed).
    pub fn register(&self, handler: Arc<dyn JobHandler>) {
        self.handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handler.kind(), handler);
    }

    /// Marks this process as the service that owns background work.
    pub fn set_daemon(&self, daemon: bool) {
        self.daemon.store(daemon, Ordering::SeqCst);
    }

    pub(crate) fn write_guard(&self) -> MutexGuard<'_, ()> {
        self.write.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a job, or returns the running one of the same kind and target.
    ///
    /// # Errors
    /// An unknown kind, a handler refusal, or a store that cannot be written.
    pub async fn start(
        self: &Arc<Self>,
        ctx: &Ctx,
        kind: &str,
        target: &str,
        params: Value,
    ) -> Result<Value, CoreError> {
        let handler = self
            .handlers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(kind)
            .cloned()
            .ok_or_else(|| {
                CoreError::new(Code::InvalidInput, format!("unknown job kind {kind}"))
            })?;
        handler.admit(ctx, target, &params)?;
        let cancellable = handler.cancellable();
        let steps: Vec<Value> = handler
            .steps(target, &params)
            .into_iter()
            .map(|name| json!({"name": name, "state": "pending"}))
            .collect();
        let created = with_lock_async(ctx, "jobs", LockOptions::default(), || async {
            let existing = store::list(ctx)
                .into_iter()
                .find(|j| j["kind"] == kind && j["target"] == target && j["state"] == "running");
            if let Some(job) = existing {
                return Ok((job, false));
            }
            let job = json!({
                "id": uuid::Uuid::new_v4().to_string(), "kind": kind, "target": target,
                "state": "running", "steps": steps, "startedAt": store::num(ctx.now),
                "pid": std::process::id(), "cancellable": cancellable,
            });
            store::save(ctx, &job).map_err(|e| CoreError::new(Code::Internal, e.to_string()))?;
            Ok::<_, CoreError>((job, true))
        })
        .await
        .map_err(|e| CoreError::new(Code::Unavailable, format!("jobs lock: {e}")))??;
        let (job, created) = created;
        if !created {
            return Ok(job);
        }
        let id = job["id"].as_str().unwrap_or_default().to_owned();
        let cancel = CancellationToken::new();
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), cancel.clone());
        let me = Arc::clone(self);
        let (run_ctx, target) = (ctx.clone(), target.to_owned());
        let task = tokio::spawn(async move {
            let (inner, panic_ctx, panic_id) = (Arc::clone(&me), run_ctx.clone(), id.clone());
            let work = tokio::spawn(async move {
                inner
                    .execute(run_ctx, id.clone(), target, params, handler, cancel)
                    .await
            });
            let last = match work.await {
                Ok(job) => job,
                Err(error) => me.fail_panicked(&panic_ctx, &panic_id, &error.to_string()),
            };
            me.running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&panic_id);
            last
        });
        if self.daemon.load(Ordering::SeqCst) {
            return Ok(job);
        }
        task.await
            .map_err(|e| CoreError::new(Code::Internal, format!("job task: {e}")))
    }

    /// A handler that panicked fails its job, so dedup does not hand the dead job out again.
    fn fail_panicked(&self, ctx: &Ctx, id: &str, detail: &str) -> Value {
        let _guard = self.write_guard();
        let Some(mut job) = store::read(ctx, id) else {
            return Value::Null;
        };
        if job["state"] == "running" {
            job["state"] = "failed".into();
            job["error"] = json!({"code": "internal", "message": "the job stopped unexpectedly"});
            job["endedAt"] = store::num(ctx.now);
            settle(&mut job);
            eprintln!("pacer: job {id} handler failed: {detail}");
            if let Err(error) = store::save(ctx, &job) {
                eprintln!("pacer: job {id} not saved: {error}");
            }
        }
        job
    }

    async fn execute(
        &self,
        ctx: Ctx,
        id: String,
        target: String,
        params: Value,
        handler: Arc<dyn JobHandler>,
        cancel: CancellationToken,
    ) -> Value {
        let started = Instant::now();
        let run = handler.run(JobRun {
            ctx: ctx.clone(),
            target,
            params,
            steps: StepApi {
                engine: self,
                ctx: ctx.clone(),
                id: id.clone(),
                cancel: cancel.clone(),
            },
        });
        let watch = async {
            loop {
                tokio::time::sleep(CANCEL_POLL).await;
                if store::read(&ctx, &id).is_none_or(|j| j["state"] != "running") {
                    cancel.cancel();
                    return;
                }
            }
        };
        let outcome = if handler.cancellable() {
            tokio::select! { r = run => Some(r), () = watch => None }
        } else {
            Some(run.await)
        };
        let _guard = self.write_guard();
        let Some(mut job) = store::read(&ctx, &id) else {
            return Value::Null;
        };
        if job["state"] != "running" {
            return job;
        }
        let failed_step = job["steps"]
            .as_array()
            .and_then(|s| s.iter().find(|s| s["state"] == "failed"))
            .map(|s| {
                s["detail"].as_str().map_or_else(
                    || format!("step failed: {}", s["name"].as_str().unwrap_or_default()),
                    str::to_owned,
                )
            });
        match outcome {
            Some(Err(error)) => {
                job["state"] = "failed".into();
                job["error"] = json!({"code": error.code, "message": error.message});
                if let Some(hint) = error.hint.filter(|h| !h.is_empty()) {
                    job["error"]["hint"] = hint.into();
                }
            }
            Some(Ok(())) if failed_step.is_some() => {
                job["state"] = "failed".into();
                job["error"] = json!({"code": "failed", "message": failed_step});
            }
            _ => job["state"] = "passed".into(),
        }
        job["endedAt"] = store::num(ctx.now + started.elapsed().as_secs_f64());
        settle(&mut job);
        if let Err(error) = store::save(&ctx, &job) {
            eprintln!("pacer: job {id} not saved: {error}");
        }
        job
    }

    /// Fails the jobs a dead process left running (`recoverJobs`). `update.apply`'s restart
    /// handover belongs to the update piece (S4.7).
    pub fn recover(&self, ctx: &Ctx) -> usize {
        let _guard = self.write_guard();
        let mut changed = 0;
        for job in store::list(ctx) {
            let id = job["id"].as_str().unwrap_or_default();
            let owned = self
                .running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(id);
            let live = owned || alive(job["pid"].as_f64().unwrap_or(0.0));
            let (next, action) = pacer_lifecycle::jobs::recover(&job, ctx.now, "", live, false);
            if action == pacer_lifecycle::jobs::Recovery::Save && store::save(ctx, &next).is_ok() {
                changed += 1;
            }
        }
        changed
    }
}
