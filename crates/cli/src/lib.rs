//! Native CLI entry and compatibility handoff to the core.
mod commands;
mod dispatch;
mod hooks;
pub mod router;
pub mod self_repair;
pub mod status_line;
pub use dispatch::main;
pub use pacer_cli_kit::{args, caller_policy, client, core_exec, env, error, exit, output, roles};
pub use pacer_cli_verbs::verbs;
pub mod table {
    pub use pacer_cli_kit::table::*;
    pub use pacer_cli_verbs::VERBS;
}
pub mod help {
    pub use pacer_cli_kit::help::*;
    pub fn top_level() -> String {
        pacer_cli_kit::help::top_level(crate::table::VERBS)
    }
    pub fn docs_verb_list() -> String {
        pacer_cli_kit::help::docs_verb_list(crate::table::VERBS)
    }
}
