//! The Claude done rule (R3-B2).
//!
//! `result` (which resolves every open request) -> close stdin (stdout is still read to the
//! end) -> wait for the process to exit within a grace of min(remaining
//! deadline, 10 min, the CLI's own background-wait ceiling). A `result` in
//! that window replaces the outcome and the report. If the grace ends first:
//! signals (stdin is closed, so no interrupt can be written), the outcome
//! from the last `result`, and the warning "background work cut off".
//!
//! Pure: the caller feeds decoded events, the exit and the clock, and carries
//! out the steps it gets back.

use pacer_exec::driver::{AgentEvent, TurnStatus};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const DONE_GRACE_CAP: Duration = Duration::from_secs(600);
pub const CUT_OFF_WARNING: &str = "background work cut off";

/// min(remaining deadline, 10 min, the CLI's ceiling when known).
pub fn done_grace(remaining: Duration, cli_ceiling: Option<Duration>) -> Duration {
    let grace = remaining.min(DONE_GRACE_CAP);
    cli_ceiling.map_or(grace, |c| grace.min(c))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub status: TurnStatus,
    /// The report (R43b).
    pub final_text: Option<String>,
    /// Usage of the `result` the outcome came from.
    pub tokens: BTreeMap<String, u64>,
    pub cost: Option<f64>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DoneStep {
    Wait,
    /// The turn is done: close the agent's stdin and keep reading stdout.
    CloseStdin,
    /// The grace ran out: stop the agent group (SIGTERM, then SIGKILL).
    CutOff,
    Finished(Outcome),
}

#[derive(Debug, Clone)]
pub struct DoneRule {
    grace: Duration,
    outcome: Option<Outcome>,
    usage: (BTreeMap<String, u64>, Option<f64>),
    closed_at: Option<Instant>,
    cut_off: bool,
    finished: bool,
}

impl DoneRule {
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            outcome: None,
            usage: (BTreeMap::new(), None),
            closed_at: None,
            cut_off: false,
            finished: false,
        }
    }

    /// The outcome so far (the last `result`).
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    pub fn on_event(&mut self, ev: &AgentEvent, now: Instant) -> DoneStep {
        match ev {
            AgentEvent::Usage { tokens, cost, .. } => self.usage = (tokens.clone(), *cost),
            AgentEvent::TurnEnded { status, final_text } => {
                let (tokens, cost) = std::mem::take(&mut self.usage);
                // A later result replaces the outcome and the report.
                self.outcome = Some(Outcome {
                    status: status.clone(),
                    final_text: final_text.clone(),
                    tokens,
                    cost,
                    warning: None,
                });
                // `result` resolves every request still open (the fold
                // does so before the turn end), so the turn end alone
                // decides: no request count can hold stdin open.
                if self.closed_at.is_none() {
                    self.closed_at = Some(now);
                    return DoneStep::CloseStdin;
                }
            }
            _ => {}
        }
        DoneStep::Wait
    }

    /// Call on every loop pass.
    pub fn tick(&mut self, now: Instant) -> DoneStep {
        match self.closed_at {
            Some(at) if !self.cut_off && now.duration_since(at) >= self.grace => {
                self.cut_off = true;
                DoneStep::CutOff
            }
            _ => DoneStep::Wait,
        }
    }

    /// The process exited and stdout reached its end.
    pub fn on_exit(&mut self) -> DoneStep {
        if self.finished {
            return DoneStep::Wait;
        }
        self.finished = true;
        let mut outcome = self.outcome.clone().unwrap_or(Outcome {
            status: TurnStatus::Failed {
                category: "no_result".into(),
                text: "claude exited without a result".into(),
            },
            final_text: None,
            tokens: BTreeMap::new(),
            cost: None,
            warning: None,
        });
        if self.cut_off {
            outcome.warning = Some(CUT_OFF_WARNING.into());
        }
        DoneStep::Finished(outcome)
    }
}
