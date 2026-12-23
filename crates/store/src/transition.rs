//! Named task state transitions (design §3.3, FIX18 table).
//!
//! Every stored-state change is one row of [`TABLE`]. A write either names its
//! transition ([`crate::TaskStore::transition`]) or has it inferred from the
//! state pair (the generic `update*` paths); a pair that no enabled row allows
//! is refused with [`StoreError::StateChanged`] ("task state changed").
//!
//! Rows owned by later slices (S5 sessions, S6 workflow steps, Orca) are
//! defined here and refuse until those slices enable them, including the
//! S6 `wfconflict` accept (needs_input to done) and the S5 agent-check
//! failure (done to partial). `resume_turn` is
//! owned by S1 and enabled by S1.14 (managed dispatch retry and answer).
use crate::StoreError;

/// Every stored task state.
pub const STATES: &[&str] = &[
    "queued",
    "running",
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// States that settle a task. `needs_input` counts, as in TypeScript `TERMINAL_STATES`.
const SETTLED: &[&str] = &[
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transition {
    Create,
    Reserve,
    Refallback,
    Refuse,
    RefuseLimit,
    Requeue,
    Settle,
    Stop,
    StopForced,
    ResumeTurn,
    OwnerRestart,
    Reattach,
    SessionFail,
    SessionResume,
    StepStart,
    StepStop,
    StepHold,
    StepAsk,
    StepConflictAccept,
    AgentCheckFail,
    OrcaSettle,
    Annotate,
}

/// The states a row starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// No record yet.
    Nothing,
    States(&'static [&'static str]),
    Any,
}

/// The states a row ends in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    States(&'static [&'static str]),
    /// The state does not change.
    Same,
}

/// One row of the transition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub transition: Transition,
    pub name: &'static str,
    pub from: Before,
    pub to: After,
    /// The slice that owns (and enables) the row.
    pub owner: &'static str,
    /// Disabled rows refuse every write until their owner enables them.
    pub enabled: bool,
}

const fn row(
    transition: Transition,
    name: &'static str,
    from: Before,
    to: After,
    owner: &'static str,
    enabled: bool,
) -> Row {
    Row {
        transition,
        name,
        from,
        to,
        owner,
        enabled,
    }
}

use After::{Same, States as T};
use Before::{Any, Nothing, States as F};

/// The table, in design order. Sources are the TypeScript `t.state =` writes.
#[rustfmt::skip]
pub const TABLE: &[Row] = &[
    // tasks/store.ts:386; api.ts:455
    row(Transition::Create, "create", Nothing, T(&["queued"]), "S1", true),
    // drain.ts:316
    row(Transition::Reserve, "reserve", F(&["queued"]), T(&["running"]), "S1", true),
    // runner.ts:632: the executor changes, the state does not.
    row(Transition::Refallback, "refallback", F(&["running"]), T(&["running"]), "S1", true),
    // drain.ts:123,137,168,178,195; runner.ts:397,565
    row(Transition::Refuse, "refuse", F(&["queued"]), T(&["failed"]), "S1", true),
    // drain.ts:273. DROP4 later writes `failed` instead; until then TypeScript's write is kept.
    row(Transition::RefuseLimit, "refuse_limit", F(&["queued"]), T(&["limit"]), "S1", true),
    // drain.ts:341; runner.ts:223,553,602,615,660,922
    row(Transition::Requeue, "requeue", F(&["running"]), T(&["queued"]), "S1", true),
    // runner.ts:153; api.ts:787
    row(Transition::Settle, "settle", F(&["running"]), T(SETTLED), "S1", true),
    // api.ts:887,902
    row(Transition::Stop, "stop", F(&["queued", "running", "needs_input"]), T(&["stopped"]), "S1", true),
    // api.ts:866: terminal with active agent sessions.
    row(Transition::StopForced, "stop_forced", F(SETTLED), T(&["stopped"]), "S1", true),
    // core/work.ts:265,299; messaging/turns.ts:131; api/ops-session.ts:145. Enabled by S1.14.
    // Named-only (S1.11): a generic write from done/failed/partial/limit/needs_input to queued is refused.
    row(Transition::ResumeTurn, "resume_turn", F(&["done", "failed", "partial", "limit", "needs_input"]), T(&["queued"]), "S1", true),
    // core/work.ts:182-188: only the owner restarts stopped work. Named-only: never inferred for a generic write.
    row(Transition::OwnerRestart, "owner_restart", F(&["stopped"]), T(&["queued"]), "S1", true),
    // runner.ts:267: cutover adoption of a handed-over task.
    row(Transition::Reattach, "reattach", F(&["stopped"]), T(&["running"]), "S1", true),
    // session/create.ts:210; ops-session.ts:157
    row(Transition::SessionFail, "session_fail", F(&["queued"]), T(&["failed"]), "S5", false),
    // Human-attended conversation resume; independent of delegated message turns.
    row(Transition::SessionResume, "session_resume", F(SETTLED), T(&["queued"]), "S5.8", true),
    // workflow/worknode.ts, hold.ts, engine.ts, orchestrator.ts, branch.ts, workflow/review.ts:280
    // Enabled by S6.W2: the engine starts its `workflow-root` work node.
    row(Transition::StepStart, "step_start", F(&["queued"]), T(&["running"]), "S6", true),
    row(Transition::StepStop, "step_stop", F(&["queued", "running", "needs_input"]), T(&["stopped"]), "S6", false),
    row(Transition::StepHold, "step_hold", F(&["running", "needs_input"]), T(&["queued"]), "S6", false),
    row(Transition::StepAsk, "step_ask", F(&["queued", "running"]), T(&["needs_input"]), "S6", true),
    // core/tasks.ts:294: a review accepts a `wfconflict:` record.
    row(Transition::StepConflictAccept, "step_conflict_accept", F(&["needs_input"]), T(&["done"]), "S6", true),
    // session/agents-checks.ts:106: a failed acceptance after a settled task's added agent sessions.
    row(Transition::AgentCheckFail, "agent_check_fail", F(&["done", "failed", "limit", "needs_input"]), T(&["partial"]), "S5", true),
    // plugins/orca-attempt.ts:162-168 (Orca excluded in S1, delivery-plan decision 4)
    row(Transition::OrcaSettle, "orca_settle", F(&["needs_input"]), T(&["partial"]), "Orca", false),
    // Field changes only: review, dismissed, resolved, archived, queue.
    row(Transition::Annotate, "annotate", Any, Same, "all", true),
];

impl Transition {
    pub fn row(self) -> &'static Row {
        // Every variant has exactly one row; the table test proves it.
        TABLE
            .iter()
            .find(|row| row.transition == self)
            .unwrap_or(&TABLE[TABLE.len() - 1])
    }
    pub fn name(self) -> &'static str {
        self.row().name
    }
    /// Whether this row allows `from` (None: no record yet) to become `to`, ignoring `enabled`.
    pub fn allows(self, from: Option<&str>, to: &str) -> bool {
        let row = self.row();
        let from_ok = match (row.from, from) {
            (Nothing, None) => true,
            (Nothing, Some(_)) | (_, None) => false,
            (Any, Some(_)) => true,
            (F(states), Some(state)) => states.contains(&state),
        };
        let to_ok = match row.to {
            Same => from == Some(to),
            T(states) => states.contains(&to),
        };
        from_ok && to_ok && STATES.contains(&to)
    }
    /// Refuses a disabled row or a pair the row does not allow.
    pub fn check(self, from: Option<&str>, to: &str) -> Result<(), StoreError> {
        if self.row().enabled && self.allows(from, to) {
            Ok(())
        } else {
            Err(refused(Some(self.name()), from, to))
        }
    }
    /// The enabled row a write from `from` to `to` belongs to. An unchanged
    /// state is `annotate` (refallback is a named annotate of a running task).
    pub fn infer(from: Option<&str>, to: &str) -> Result<Transition, StoreError> {
        if from == Some(to) && STATES.contains(&to) {
            return Ok(Transition::Annotate);
        }
        TABLE
            .iter()
            .filter(|row| {
                row.enabled
                    && row.transition != Transition::SessionResume
                    && !row.transition.named_only()
            })
            .map(|row| row.transition)
            .find(|t| t.allows(from, to))
            .ok_or_else(|| refused(None, from, to))
    }
    /// Rows a generic write never reaches: requeueing settled work is a decision the owner of
    /// the operation names (`resume_turn`: an answer, send-back or restart; `owner_restart`;
    /// `agent_check_fail`).
    pub fn named_only(self) -> bool {
        matches!(
            self,
            Transition::OwnerRestart | Transition::ResumeTurn | Transition::AgentCheckFail
        )
    }
    /// Create and every state change commit with `synchronous=FULL`.
    pub fn durable(self) -> bool {
        self != Transition::Annotate
    }
}

fn refused(name: Option<&'static str>, from: Option<&str>, to: &str) -> StoreError {
    StoreError::StateChanged {
        transition: name,
        from: from.unwrap_or("").to_owned(),
        to: to.to_owned(),
    }
}

#[cfg(test)]
#[path = "transition/tests.rs"]
mod tests;
