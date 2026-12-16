//! The git part of `task.get` (`gitSummary` of `src/core/task-detail.ts`). Every git read is bounded; a slow, missing or
//! remote worktree yields an `unavailable` part, never a hang or an error.
use crate::task_diff::{mark_unreachable, path_blocked};
use crate::{DiffOptions, GitRun, TaskDiffError, task_diff};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// Timeout of the branch read, as TypeScript's `boundedGitRead` default.
const BRANCH_TIMEOUT_MS: u64 = 250;

/// `GitSummary`: the changed files and the branch, each with its own state.
pub struct GitSummary {
    pub files: Vec<Value>,
    pub branch: Option<String>,
    pub files_ready: bool,
    pub branch_ready: bool,
}

/// `known_branch` of TypeScript: the remote branch, else `pacer/<id>` for a new worktree.
fn known_branch(task: &Value) -> Option<String> {
    if let Some(branch) = task.pointer("/run/remoteBranch").and_then(Value::as_str) {
        return Some(branch.to_owned());
    }
    (task.pointer("/run/mode").and_then(Value::as_str) == Some("new")).then(|| {
        format!(
            "pacer/{}",
            task.get("id").and_then(Value::as_str).unwrap_or("")
        )
    })
}

/// The summary diff (name-status, numstat, untracked) and the branch of `task`.
/// A current-mode task asks git for `branch --show-current`.
pub fn git_summary<G: GitRun + Sync>(pacer_home: &Path, task: &Value, git: &G) -> GitSummary {
    let known = known_branch(task);
    // The files and the branch are read side by side, each under its own bound, as TypeScript
    // starts both in one `Promise.all`.
    let (diff, branch) = std::thread::scope(|scope| {
        let branch = known
            .is_none()
            .then(|| scope.spawn(|| current_branch(task, git)));
        let diff = task_diff(
            pacer_home,
            task,
            DiffOptions {
                path: None,
                summary_only: true,
                snapshot: false,
            },
            git,
        );
        let branch = match (known, branch) {
            (Some(known), _) => (Some(known), true),
            (None, Some(handle)) => handle.join().unwrap_or((None, false)),
            (None, None) => (None, false),
        };
        (diff, branch)
    });
    let (files, files_ready) = match diff {
        Ok(diff) => {
            let mut seen: HashSet<String> = diff.files.iter().map(|f| f.path.clone()).collect();
            let mut files: Vec<Value> = diff
                .files
                .iter()
                .filter_map(|f| serde_json::to_value(f).ok())
                .collect();
            // Untracked files count as added, with no line counts.
            for path in diff.untracked {
                if seen.insert(path.clone()) {
                    files.push(json!({"path": path, "status": "added", "added": 0, "removed": 0, "binary": false}));
                }
            }
            (files, true)
        }
        Err(_) => (Vec::new(), false),
    };
    GitSummary {
        files,
        branch: branch.0,
        files_ready,
        branch_ready: branch.1,
    }
}

/// The worktree `gitSummary` reads: a host task's own result worktree (which names the host, so
/// git cannot read it), else the run's directory.
fn summary_worktree(task: &Value) -> String {
    let text = |p: &str| task.pointer(p).and_then(Value::as_str).map(str::to_owned);
    let repo = || text("/brief/repo");
    if task.pointer("/run/host").and_then(Value::as_str).is_some() {
        return text("/result/worktree").or_else(repo).unwrap_or_default();
    }
    text("/run/workdir")
        .or_else(|| text("/worktree"))
        .or_else(|| text("/result/worktree"))
        .or_else(repo)
        .unwrap_or_default()
}

fn current_branch<G: GitRun + Sync>(task: &Value, git: &G) -> (Option<String>, bool) {
    let worktree = summary_worktree(task);
    if worktree.is_empty() {
        return (None, false);
    }
    let argv: Vec<String> = ["git", "-C", &worktree, "branch", "--show-current"]
        .map(str::to_owned)
        .into();
    // A path that missed a bound lately, or still holds something stuck, starts no git: a hung
    // mount costs one stuck git, not one per re-read.
    if path_blocked(&worktree) {
        return (None, false);
    }
    match git.run(&argv, BRANCH_TIMEOUT_MS) {
        Ok(result) if result.code == 0 => {
            let name = result.stdout.trim();
            ((!name.is_empty()).then(|| name.to_owned()), true)
        }
        Err(TaskDiffError::Git(message)) if message.contains("timed out") => {
            mark_unreachable(&worktree);
            (None, false)
        }
        _ => (None, false),
    }
}

#[cfg(test)]
mod tests;
