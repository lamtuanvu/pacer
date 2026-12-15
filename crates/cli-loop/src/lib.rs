//! The core-loop verbs: the reads `status`, `tasks`, `limits` and `route`, and the lifecycle
//! verbs `delegate`, `wait`, `stop` and `retry`, and the review verbs `review`, `task request-review`, `dismiss`,
//! `answer`, `send`, `tasks prune` and `tasks restore`, and the housekeeping verbs `clean`, `report`,
//! `report-limit` and `config`, and the `dispatch` family. Each calls the operation
//! the TypeScript command computed in process, prints the operation result unchanged for `--json`
//! and renders the text the TypeScript CLI printed otherwise. The rows live here so the table in
//! `pacer-cli-verbs` only lists them.
pub use pacer_cli_kit::{error, invocation, roles, table};

pub mod clean;
mod common;
pub mod config;
pub mod dispatch;
mod dispatch_text;
pub mod lifecycle;
pub mod limits;
pub mod prune;
pub mod report;
pub mod review;
pub mod route;
pub mod rows;
pub mod status;
pub mod tasks;
