//! `pacer-cleanup`: what the service may delete about a settled task, and when.
//!
//! - [`sweep`] (R55): worktree removal for settled, reviewed, dismissed or resolved tasks,
//!   the `--force` path, run-file pruning, and the sizes a dry run reports (FIX19).
//! - [`auto`]: the best-effort clean after a verdict, a dismissal or `msg close`, and the
//!   hourly sweep, both off when `execution.auto_clean` is false (FIX20).
//! - [`settle`] (#1538): build output and clean worktrees go as a task settles, before any review;
//!   the sweep also prunes old run logs.
//! - [`resolution`] (R57): partial or failed work already on its base becomes `resolved`.
//! - [`retention`] (R56): the daily archive, draft expiry and change-log trim.
//!
//! Deletion rules: only a directory `<worktrees>/<tag>/<task>` that [`root`] verified
//! (`symlink_metadata`, no symlink tag or task directory, canonical path equal to itself) is
//! touched; git always gets `--` before a path; nothing is ever followed out of the root.
//! Tests use temporary repositories and homes only.
pub mod auto;
pub mod bounded;
mod chain;
mod messages;
pub mod resolution;
pub mod retention;
pub mod root;
mod runs;
pub mod settle;
pub mod sweep;

pub use auto::{
    auto_clean_enabled, auto_clean_sweep, auto_clean_task, retry_checkout, retry_lock_ids,
    with_clean_locks,
};
pub use bounded::auto_clean_bounded;
pub use chain::{cleanable, cleanable_chain};
pub use resolution::{Resolver, resolution_reason};
pub use retention::{Maintenance, maintain, prune_task_changes, retention_days};
pub use runs::{clean_task_runs, has_disposable_runs};
pub use sweep::{
    CleanOpts, CleanResult, Kept, clean, clean_task, clean_until, remote_work_present,
};
