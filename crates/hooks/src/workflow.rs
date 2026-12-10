//! The seven workflow hook points: drain, runner, review, cleanup holds,
//! list filters, grants, run end. All defaults are no-ops that leave the
//! core behavior unchanged.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;

use crate::profile::SecretEnv;

/// Boxed future returned by hooks that do work.
pub type HookFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Minimal view of a task handed to hooks (the core loop owns the record).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskRef {
    pub id: String,
    /// Opaque marker set by the owning step (for example a workflow step id).
    pub step_marker: Option<String>,
    /// Task kind (for example `orchestrate`).
    pub kind: Option<String>,
    /// Request id; the orchestrator root run is derived from it.
    pub request_id: Option<String>,
    /// The task this one retries (step retries are executor tasks too).
    pub retry_of: Option<String>,
}

impl TaskRef {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }
}

/// Drain: the task runner asks before launching a task.
pub trait DrainHook: Send + Sync {
    /// Whether the task (or a retry of one) is a workflow executor task;
    /// forces a headless launch.
    fn is_workflow_executor_task(&self, _task: &TaskRef) -> bool {
        false
    }
}
pub struct NoopDrain;
impl DrainHook for NoopDrain {}

/// A planner chosen for one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannerPin {
    pub planner: String,
}

/// Why a pinned planner cannot run now; becomes the queue "waiting for
/// planner" detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitReason {
    pub detail: String,
}

/// Runner: pin the planner for a turn and gate on planner eligibility.
pub trait RunnerHook: Send + Sync {
    /// A pool of one: the only planner the router may consider. The hook
    /// only names it; the core writes it to the task's requested executor.
    fn pin_planner(&self, _task: &TaskRef) -> Option<PlannerPin> {
        None
    }
    /// Whether the pinned planner may run now (pacing, usage). `Err` keeps
    /// the task queued with the reason as its detail. Reads cached status.
    fn planner_eligible(&self, _task: &TaskRef, _planner: &str) -> Result<(), WaitReason> {
        Ok(())
    }
}
pub struct NoopRunner;
impl RunnerHook for NoopRunner {}

/// Result of the review-time merge hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Nothing for the hook to do; the core merges as usual.
    NotApplicable,
    /// The hook merged the task into its run branch.
    Merged,
    /// Conflict; the accept returns `accepted:false, merge:"conflict"` with
    /// the resolution task.
    Conflict { resolution_task: Option<String> },
    /// Refused, with a reason shown to the caller.
    Refused(String),
}

/// Review: acceptance of a task.
pub trait ReviewHook: Send + Sync {
    /// Cheap read: does accepting this task merge into a run branch first?
    /// Used by the accept gate, the serialization wrapper and the worktree
    /// executor's base preservation.
    fn needs_run_branch_merge(&self, _task: &TaskRef) -> bool {
        false
    }
    /// Called on accept when [`ReviewHook::needs_run_branch_merge`] is true.
    fn merge_on_accept<'a>(&'a self, _task: &'a TaskRef) -> HookFuture<'a, MergeOutcome> {
        Box::pin(async { MergeOutcome::NotApplicable })
    }
}
pub struct NoopReview;
impl ReviewHook for NoopReview {}

/// What the core is about to do to the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HoldAction {
    Dismiss,
    Archive,
    Clean,
    Retention,
    /// `send_back` / resume (TS `resumeBlocked`).
    SendBack,
}

/// Cleanup holds: reviews that keep a task from being removed or resumed.
pub trait CleanupHoldsHook: Send + Sync {
    /// `Some(reason)` blocks the action.
    fn review_hold(&self, _task: &TaskRef, _action: HoldAction) -> Option<String> {
        None
    }
}
pub struct NoopCleanupHolds;
impl CleanupHoldsHook for NoopCleanupHolds {}

/// List filters: hide step tasks from ordinary lists.
///
/// The core filters before applying query and limit, otherwise a page can
/// come back short.
pub trait ListFilterHook: Send + Sync {
    /// Single-record check. `include_run_steps` is the caller's opt-in.
    fn visible(&self, _task: &TaskRef, _include_run_steps: bool) -> bool {
        true
    }
    /// Ids to drop from a candidate set.
    fn hidden(&self, tasks: &[TaskRef], include_run_steps: bool) -> HashSet<String> {
        tasks
            .iter()
            .filter(|t| !self.visible(t, include_run_steps))
            .map(|t| t.id.clone())
            .collect()
    }
}
pub struct NoopListFilter;
impl ListFilterHook for NoopListFilter {}

/// Inputs for issuing a run grant at orchestrator launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunGrantRequest {
    pub task: TaskRef,
    pub run_id: String,
    pub turn_id: String,
    /// Epoch ms; the grant expires with the turn.
    pub deadline_ms: u64,
}

/// A grant issued at launch. `env` goes to the child by environment only
/// (`PACER_RUN_GRANT`, `PACER_ROLE`, `PACER_RUN_ID`, `PACER_TURN_ID`,
/// `PACER_TASK_ID`); values never print.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedGrant {
    pub kind: String,
    pub env: Vec<SecretEnv>,
}

/// The target of an operation a bearer is authorized for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrantTarget {
    pub run_id: Option<String>,
    pub task_id: Option<String>,
}

/// The caller of a read, for the participant read rule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallerRef {
    pub bearer_kind: String,
    pub run_id: Option<String>,
    pub task_id: Option<String>,
}

/// Outcome of a hook's grant check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantDecision {
    /// Not this hook's concern; the core decides.
    Defer,
    Allow,
    Deny(String),
}

/// Combine the core's verdict with a hook's decision. Precedence, which every
/// caller must use:
/// - a core denial always beats a hook `Allow`;
/// - a hook `Deny` always denies;
/// - `Defer` is the core's verdict, and a bearer kind the core does not know
///   is denied.
pub fn resolve_grant(core_allows: bool, bearer_known: bool, hook: &GrantDecision) -> bool {
    match hook {
        GrantDecision::Deny(_) => false,
        GrantDecision::Allow => core_allows,
        GrantDecision::Defer => core_allows && bearer_known,
    }
}

/// Grants: run and assistant grant kinds.
pub trait GrantHook: Send + Sync {
    /// Issue a run grant at orchestrator launch.
    fn issue_run_grant(&self, _req: &RunGrantRequest) -> Option<IssuedGrant> {
        None
    }
    /// Revoke the grant of one turn (it ended).
    fn revoke_run_grant(&self, _turn_id: &str) {}
    /// Revoke every grant of a run.
    fn revoke_for_run(&self, _run_id: &str) {}
    /// Revoke grants whose turn no longer exists (startup sweep).
    fn revoke_orphans(&self) {}
    /// Authorize `op` on `target` for a bearer token of a hook-owned kind.
    /// Combine with the core verdict through [`resolve_grant`].
    fn authorize(&self, _bearer: &str, _op: &str, _target: &GrantTarget) -> GrantDecision {
        GrantDecision::Defer
    }
    /// Participant read rule: may `caller` read this run?
    fn can_read_run(&self, _caller: &CallerRef, _run_id: &str) -> GrantDecision {
        GrantDecision::Defer
    }
}
pub struct NoopGrant;
impl GrantHook for NoopGrant {}

/// Terminal state of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalState {
    Completed,
    Failed,
    Stopped,
    Interrupted,
}

/// A run (attempt) that has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub task: TaskRef,
    pub run_id: String,
    pub outcome: TerminalState,
}

/// Run end: the supervisor reports every ended run, before auto-clean and
/// queue drain. Failures are logged and swallowed by the caller.
pub trait RunEndHook: Send + Sync {
    fn on_run_ended<'a>(&'a self, _end: &'a RunEnd) -> HookFuture<'a, ()> {
        Box::pin(async {})
    }
}
pub struct NoopRunEnd;
impl RunEndHook for NoopRunEnd {}
