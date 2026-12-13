//! Agent drivers (design §3.6): pacer speaks each harness's own protocol over
//! the agent's stdin and stdout, through the wrapper's journaling channel.
//!
//! Each driver implements [`pacer_exec::driver::AgentDriver`]. Drivers never
//! own the pipes and keep their folded state small, so a restarted service
//! rebuilds its view by replaying the journal.

pub mod acp;
pub mod claude;
pub mod codex;
pub mod program;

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
