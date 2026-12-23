//! The `terminal-liveness` loop (S5.5): publishes a terminal's exit, restart or disappearance to
//! the link outbox that `/v3/events` serves, even when no client polls `terminal.list`. It
//! replaces the 2 s terminal pass inside the TypeScript pump (`src/link/pump.ts`,
//! `TERMINAL_LIVENESS_MS`) and is registered only when the core is off; while the core runs, its
//! pump keeps doing it. A check with no live or published terminal reads one directory. The same
//! two-second tick polls live interactive sessions for messages to type in (`liveTick`, A6b).
use pacer_foundation::Ctx;
use pacer_runtime::{Loop, LoopError, LoopName, Schedule, TickCx, TickReport};
use std::time::Duration;

/// How often the registry is compared with the published markers.
pub(super) const INTERVAL: Duration = Duration::from_secs(2);

pub(super) struct TerminalLivenessLoop(pub Ctx);

impl Loop for TerminalLivenessLoop {
    fn name(&self) -> LoopName {
        LoopName::new("terminal-liveness")
    }
    fn schedule(&self) -> Schedule {
        Schedule::every(INTERVAL).deadline(Duration::from_secs(10))
    }
    fn tick(&self, _: &TickCx) -> Result<TickReport, LoopError> {
        pacer_session_ops::liveness::terminal_liveness_events(&self.0.at_now());
        // Messages for a live interactive session are typed in between turns.
        pacer_message_turns::live_tick(&self.0.at_now());
        // A task whose added agent sessions have all ended is checked again.
        pacer_session_ops::agent_checks::supervise(&self.0.at_now());
        Ok(TickReport::done())
    }
}
