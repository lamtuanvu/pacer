//! The `workflow` loop (S6.W2): once at start-up the reconcile for rows the TypeScript service
//! or a crash left, then every second one engine pass over task settlements and step rows
//! that lost their delegation. With the TypeScript core running it owns every run.
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) struct WorkflowLoop {
    ctx: Ctx,
    started: AtomicBool,
}

impl WorkflowLoop {
    pub(super) fn new(ctx: &Ctx) -> Self {
        Self {
            ctx: ctx.clone(),
            started: AtomicBool::new(false),
        }
    }
}

impl Loop for WorkflowLoop {
    fn name(&self) -> LoopName {
        LoopName::new("workflow")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(std::time::Duration::from_secs(1))
            .deadline(std::time::Duration::from_secs(60))
    }
    fn tick(&self, _cx: &TickCx) -> Result<TickReport, LoopError> {
        let ctx = self.ctx.at_now();
        let tasks = crate::native::workflow_steps::NativeStepTasks;
        let first = !self.started.load(Ordering::SeqCst);
        let report = if first {
            pacer_workflow::run::tick::startup(&ctx, &tasks)
        } else {
            pacer_workflow::run::tick::tick(&ctx, &tasks)
        }
        .map_err(|e| LoopError::msg(e.message))?;
        self.started.store(true, Ordering::SeqCst);
        Ok(TickReport {
            again: report.settled >= 500,
        })
    }
}
