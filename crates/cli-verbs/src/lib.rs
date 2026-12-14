//! Native CLI handlers and their argument registry.
pub use pacer_cli_kit::{
    args, caller_policy, client, core_exec, env, error, exit, help, invocation, output, roles,
    table,
};
mod rows;
pub mod verbs;
pub use rows::VERBS;
