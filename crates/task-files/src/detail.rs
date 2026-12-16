//! The git and work parts of `task.get` (`gitSummary` and the `work` overlay of
//! `src/core/task-detail.ts`). Every git read is bounded; a slow, missing or
//! remote worktree yields an `unavailable` part, never a hang or an error.
use crate::task_diff::resolve_worktree;
use crate::{DiffOptions, GitRun, task_diff};
use rusqlite::{Connection, OptionalExtension};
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
pub fn git_summary<G: GitRun>(pacer_home: &Path, task: &Value, git: &G) -> GitSummary {
    let (files, files_ready) = match task_diff(
        pacer_home,
        task,
        DiffOptions {
            path: None,
            summary_only: true,
            snapshot: false,
        },
        git,
    ) {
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
    let (branch, branch_ready) = match known_branch(task) {
        Some(branch) => (Some(branch), true),
        None => current_branch(task, git),
    };
    GitSummary {
        files,
        branch,
        files_ready,
        branch_ready,
    }
}

fn current_branch<G: GitRun>(task: &Value, git: &G) -> (Option<String>, bool) {
    let worktree = resolve_worktree(task);
    if worktree.is_empty() {
        return (None, false);
    }
    let argv: Vec<String> = ["git", "-C", &worktree, "branch", "--show-current"]
        .map(str::to_owned)
        .into();
    match git.run(&argv, BRANCH_TIMEOUT_MS) {
        Ok(result) if result.code == 0 => {
            let name = result.stdout.trim();
            ((!name.is_empty()).then(|| name.to_owned()), true)
        }
        _ => (None, false),
    }
}

/// `getWork` plus `userStartedRoot`: `{rootId, parentId, depth, allowDelegation?, userStarted?}`
/// for a managed work node, `None` for unmanaged work.
pub fn work_overlay(db: &Connection, task: &Value) -> Option<Value> {
    let id = task.get("id").and_then(Value::as_str)?;
    let has_table = db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_nodes'",
            [],
            |_| Ok(()),
        )
        .optional()
        .ok()?
        .is_some();
    if !has_table {
        return None;
    }
    let (parent, root, depth, options) = db
        .query_row(
            "SELECT parent_id,root_id,depth,options FROM work_nodes WHERE task_id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .ok()??;
    let options: Value = serde_json::from_str(&options).unwrap_or(Value::Null);
    let mut work = json!({
        "rootId": root,
        "parentId": parent,
        "depth": depth,
    });
    if let Some(allow) = options.get("allowDelegation").filter(|v| !v.is_null()) {
        work["allowDelegation"] = allow.clone();
    }
    if parent.as_deref().is_none_or(str::is_empty)
        && task.get("origin").and_then(Value::as_str) == Some("human")
    {
        work["userStarted"] = json!(true);
    }
    Some(work)
}

#[cfg(test)]
mod tests;
