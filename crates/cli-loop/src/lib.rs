//! The core-loop read verbs: `status`, `tasks`, `limits` and `route`. Each calls the operation
//! the TypeScript command computed in process, prints the operation result unchanged for `--json`
//! and renders the text the TypeScript CLI printed otherwise. The rows live here so the table in
//! `pacer-cli-verbs` only lists them.
pub use pacer_cli_kit::{error, invocation, roles, table};

mod common;
pub mod limits;
pub mod route;
pub mod rows;
pub mod status;
pub mod tasks;
