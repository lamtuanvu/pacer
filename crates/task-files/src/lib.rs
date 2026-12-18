//! File search over registered repositories and the task diff, split out of
//! `pacer-lifecycle`. Both read git and the task store; neither admits work.
pub mod detail;
pub mod files_search;
mod task_diff;
pub use task_diff::{
    CommandGit, DiffFile, DiffOptions, GitRun, GitRunResult, TaskDiff, TaskDiffError,
    persist_task_diff, progress_base, task_diff, task_diff_to_json,
};
