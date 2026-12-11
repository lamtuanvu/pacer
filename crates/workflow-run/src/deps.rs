//! What the engine needs from layers above it (TypeScript `EngineDeps`): delegating a step task
//! through the one admission path, and the plugin registry for the start gate. The service
//! installs both once per process; a process with none installed refuses to delegate.
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::{Host, HostConfig};
use serde_json::Value;
use std::sync::{Arc, OnceLock, RwLock};

/// One step task delegation: `task.delegate` input in its public (flat) form, the parent work
/// node, and the record fields set at creation (`workflowStep`). Returns the task record.
pub struct StepDelegation {
    pub input: Value,
    pub work_parent: Option<String>,
    pub extra: serde_json::Map<String, Value>,
}

/// The task-layer calls the engine makes. `delegate` is `task.delegate` with the step's request
/// id (a replay returns the task already created), `stop` is `task.stop`, and `new_task_id`
/// names the engine-owned root work node.
pub trait StepTasks: Send + Sync {
    fn delegate(&self, ctx: &Ctx, request: StepDelegation) -> Result<Value, CoreError>;
    fn stop(&self, ctx: &Ctx, task_id: &str) -> Result<(), CoreError>;
    fn new_task_id(&self, ctx: &Ctx) -> String;
}

static TASKS: OnceLock<RwLock<Option<Arc<dyn StepTasks>>>> = OnceLock::new();
static HOST: OnceLock<RwLock<Option<Arc<Host>>>> = OnceLock::new();

fn tasks_slot() -> &'static RwLock<Option<Arc<dyn StepTasks>>> {
    TASKS.get_or_init(|| RwLock::new(None))
}

fn host_slot() -> &'static RwLock<Option<Arc<Host>>> {
    HOST.get_or_init(|| RwLock::new(None))
}

/// Installs the delegation path (the server's admission host). Replaces an earlier one.
pub fn install_step_tasks(tasks: Arc<dyn StepTasks>) {
    pacer_runner::attempt::credentials::install(Arc::new(crate::planner::Credentials));
    if let Ok(mut slot) = tasks_slot().write() {
        *slot = Some(tasks);
    }
}

/// Installs the serving plugin registry, so the start gate sees live plugin state.
pub fn install_plugin_host(host: Arc<Host>) {
    if let Ok(mut slot) = host_slot().write() {
        *slot = Some(host);
    }
}

/// The installed delegation path, or `unavailable`.
pub fn step_tasks() -> Result<Arc<dyn StepTasks>, CoreError> {
    tasks_slot()
        .read()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| {
            CoreError::new(
                Code::Unavailable,
                "workflow step delegation is not available in this process",
            )
        })
}

/// The serving registry, or a disk-only reader of the same home (the stdio door).
pub(crate) fn plugin_host(ctx: &Ctx) -> Arc<Host> {
    if let Some(host) = host_slot().read().ok().and_then(|s| s.clone()) {
        return host;
    }
    Host::disk_only(HostConfig::from_ctx(ctx, None, false))
}

static SERVICE_PROCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Marks this process as the service (`pacer serve`): its run operations answer HTTP callers,
/// whose working directory it does not know.
pub fn mark_service_process() {
    SERVICE_PROCESS.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn is_service_process() -> bool {
    SERVICE_PROCESS.load(std::sync::atomic::Ordering::SeqCst)
}
