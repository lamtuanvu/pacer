//! What a job kind plugs into the engine.
use crate::{engine::JobEngine, store};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::Arc};
use tokio_util::sync::CancellationToken;

pub type JobFuture<'a> = Pin<Box<dyn Future<Output = Result<(), CoreError>> + Send + 'a>>;

/// One job kind. Kinds owned by a later piece register [`NotYet`] until that piece plugs in.
pub trait JobHandler: Send + Sync {
    fn kind(&self) -> &'static str;
    /// The step names, in order, the job shows before it runs.
    fn steps(&self, target: &str, params: &Value) -> Vec<String>;
    fn cancellable(&self) -> bool {
        false
    }
    /// Refuses before a job exists (a typed "not yet", an invalid target).
    fn admit(&self, _ctx: &Ctx, _target: &str, _params: &Value) -> Result<(), CoreError> {
        Ok(())
    }
    fn run<'a>(&'a self, run: JobRun<'a>) -> JobFuture<'a>;
}

/// What a running handler gets.
pub struct JobRun<'a> {
    pub ctx: Ctx,
    pub target: String,
    pub params: Value,
    pub steps: StepApi<'a>,
}

/// `StepApi` of `src/jobs/registry.ts`: persisted step transitions and the cancel signal.
pub struct StepApi<'a> {
    pub(crate) engine: &'a JobEngine,
    pub(crate) ctx: Ctx,
    pub(crate) id: String,
    pub(crate) cancel: CancellationToken,
}

impl StepApi<'_> {
    pub fn start(&self, name: &str, detail: Option<&str>) {
        self.set(name, "running", detail);
    }
    pub fn pass(&self, name: &str, detail: Option<&str>) {
        self.set(name, "passed", detail);
    }
    pub fn fail(&self, name: &str, detail: &str) {
        self.set(name, "failed", Some(detail));
    }
    pub fn skip(&self, name: &str, detail: Option<&str>) {
        self.set(name, "skipped", detail);
    }
    /// True once the job was cancelled; the handler future is dropped soon after.
    pub fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
    pub fn signal(&self) -> &CancellationToken {
        &self.cancel
    }
    fn set(&self, name: &str, state: &str, detail: Option<&str>) {
        let _guard = self.engine.write_guard();
        let Some(mut job) = store::read(&self.ctx, &self.id) else {
            return;
        };
        if job["state"] != "running" {
            return;
        }
        let Some(step) = job["steps"]
            .as_array_mut()
            .and_then(|steps| steps.iter_mut().find(|s| s["name"] == name))
        else {
            return;
        };
        step["state"] = state.into();
        if let Some(detail) = detail {
            step["detail"] = detail.into();
        }
        if let Err(error) = store::save(&self.ctx, &job) {
            eprintln!("pacer: job {} not saved: {error}", self.id);
        }
    }
}

/// A kind whose owning piece has not landed: starting it answers a typed `unavailable`.
pub struct NotYet {
    pub kind: &'static str,
    pub owner: &'static str,
}

impl JobHandler for NotYet {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn steps(&self, _: &str, _: &Value) -> Vec<String> {
        vec![]
    }
    fn admit(&self, _: &Ctx, _: &str, _: &Value) -> Result<(), CoreError> {
        Err(CoreError::new(
            Code::Unavailable,
            format!("{} jobs arrive with {}", self.kind, self.owner),
        )
        .hint("This job kind is not native yet."))
    }
    fn run<'a>(&'a self, _: JobRun<'a>) -> JobFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

pub fn not_yet_kinds() -> Vec<Arc<dyn JobHandler>> {
    [
        ("host.check", "S5.10"),
        ("host.repo.setup", "S5.10"),
        ("host.clean", "S5.10"),
        ("runner.check", "S2.7"),
        ("update.apply", "S4.7"),
        ("enforcement.probe", "S1.14"),
    ]
    .into_iter()
    .map(|(kind, owner)| Arc::new(NotYet { kind, owner }) as Arc<dyn JobHandler>)
    .collect()
}
