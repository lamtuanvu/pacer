//! The seven workflow hook points: drain, runner, review, cleanup holds,
//! list filters, grants, run end. All defaults are no-ops that leave the
//! core behavior unchanged.

use std::collections::HashSet;

/// Minimal view of a task handed to hooks (the core loop owns the record).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRef {
    pub id: String,
    /// Opaque marker set by the owning step (for example a workflow step id).
    pub step_marker: Option<String>,
}

impl TaskRef {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            step_marker: None,
        }
    }
}

/// Drain: the task runner asks before launching a task.
pub trait DrainHook: Send + Sync {
    /// Whether the task is a workflow executor task (forces a headless launch).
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

/// Runner: pin the planner for a turn and gate on planner eligibility.
pub trait RunnerHook: Send + Sync {
    /// A pool of one: the only planner the router may consider.
    fn pin_planner(&self, _task: &TaskRef) -> Option<PlannerPin> {
        None
    }
    /// Whether the pinned planner may run now (pacing, usage).
    fn planner_eligible(&self, _task: &TaskRef, _planner: &str) -> bool {
        true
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
    /// Refused, with a reason shown to the caller.
    Refused(String),
}

/// Review: acceptance of a task.
pub trait ReviewHook: Send + Sync {
    /// Called on accept; a run task merges into its run branch first.
    fn merge_on_accept(&self, _task: &TaskRef) -> MergeOutcome {
        MergeOutcome::NotApplicable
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
}

/// Cleanup holds: reviews that keep a task from being removed.
pub trait CleanupHoldsHook: Send + Sync {
    /// `Some(reason)` blocks the action.
    fn review_hold(&self, _task: &TaskRef, _action: HoldAction) -> Option<String> {
        None
    }
}
pub struct NoopCleanupHolds;
impl CleanupHoldsHook for NoopCleanupHolds {}

/// List filters: hide step tasks from ordinary lists.
pub trait ListFilterHook: Send + Sync {
    /// Ids to drop from an ordinary task list page.
    fn hidden(&self, _tasks: &[TaskRef]) -> HashSet<String> {
        HashSet::new()
    }
}
pub struct NoopListFilter;
impl ListFilterHook for NoopListFilter {}

/// A grant issued at launch; `secret` goes to the child by environment only.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedGrant {
    pub kind: String,
    pub secret: String,
}

impl std::fmt::Debug for IssuedGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedGrant")
            .field("kind", &self.kind)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Outcome of a grant authorization check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantDecision {
    /// Not this hook's grant kind; the core decides.
    Defer,
    Allow,
    Deny(String),
}

/// Grants: run and assistant grant kinds.
pub trait GrantHook: Send + Sync {
    /// Issue a run grant at orchestrator launch.
    fn issue_run_grant(&self, _task: &TaskRef) -> Option<IssuedGrant> {
        None
    }
    /// Authorize `op` for a bearer token of a hook-owned kind.
    fn authorize(&self, _bearer_kind: &str, _op: &str) -> GrantDecision {
        GrantDecision::Defer
    }
    /// Participant read rule: may `caller` read this run?
    fn can_read_run(&self, _caller: &str, _run_id: &str) -> GrantDecision {
        GrantDecision::Defer
    }
}
pub struct NoopGrant;
impl GrantHook for NoopGrant {}

/// A run (attempt) that has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEnd {
    pub task: TaskRef,
    pub run_id: String,
    pub outcome: String,
}

/// Run end: the supervisor reports every ended run.
pub trait RunEndHook: Send + Sync {
    fn on_run_ended(&self, _end: &RunEnd) {}
}
pub struct NoopRunEnd;
impl RunEndHook for NoopRunEnd {}
