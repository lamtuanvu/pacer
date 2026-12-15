//! Agent drivers (design §3.6): pacer speaks each harness's own protocol over
//! the agent's stdin and stdout, through the wrapper's journaling channel.
//!
//! Each driver implements [`pacer_exec::driver::AgentDriver`]. Drivers never
//! own the pipes and keep their folded state small, so a restarted service
//! rebuilds its view by replaying the journal.

pub mod acp;
pub mod ask_profile;
pub mod claude;
pub mod codex;
pub mod program;
pub mod render;

use pacer_exec::driver::Drivers;
use std::sync::Arc;

/// The drivers a `pacer _attempt` wrapper carries: exec's built-in set plus
/// every protocol driver of this crate.
pub fn registry() -> Drivers {
    let mut drivers = Drivers::builtin();
    drivers.register(Arc::new(claude::ClaudeDriver::default()));
    drivers.register(Arc::new(acp::AcpDriver::default()));
    drivers.register(Arc::new(codex::CodexDriver::default()));
    drivers
}

/// Answers the open question request `req` of the agent behind `ch` with `text`, through the
/// driver `driver_id` and the fold `st` of the attempt's journal. ACP has no question requests
/// (a final-text question is answered by a resumed turn), so it is refused.
pub fn answer_question(
    driver_id: &str,
    ch: &mut dyn pacer_exec::driver::Channel,
    st: &pacer_exec::driver::DriverState,
    req: &pacer_exec::driver::RequestId,
    text: &str,
) -> Result<(), pacer_exec::driver::AdapterError> {
    let answer = pacer_exec::driver::Answer {
        value: serde_json::Value::String(text.to_owned()),
    };
    match driver_id {
        claude::DRIVER_ID => claude::ClaudeDriver::default().answer_open(ch, st, req, &answer),
        codex::DRIVER_ID => codex::CodexDriver::default().answer_open(ch, st, req, &answer),
        other => Err(pacer_exec::driver::AdapterError::Protocol(format!(
            "driver {other} has no question requests"
        ))),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_registry_carries_the_claude_driver() {
        assert!(super::registry().get(super::claude::DRIVER_ID).is_some());
    }

    #[test]
    fn the_registry_carries_the_codex_driver() {
        assert!(super::registry().get(super::codex::DRIVER_ID).is_some());
    }
}
