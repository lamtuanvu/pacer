//! Task worktrees, from `src/supervisor/worktree.ts`: the placement path, create, remove,
//! restore and the dirty and unchanged reads. Every git call goes through `run` with the
//! TypeScript timeouts; messages are the TypeScript texts.
use super::{basename, run::run};
use pacer_js_json::js_semantics::path_tag;
use sha1::{Digest, Sha1};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The parts of `gitInfo` a worktree needs: the checkout's top level and the sub-path of the
/// brief's repo inside it ("" at the top).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    pub top: String,
    pub sub: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktree {
    pub path: PathBuf,
    pub workdir: PathBuf,
    pub branch: String,
    pub base: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restored {
    /// The checkout exists again (or never left); the workdir to run in.
    Ready(PathBuf),
    /// `pacer/<task>` is gone: nothing to restore from, and no replacement is created.
    MissingBranch,
}

const WRITE: Duration = Duration::from_secs(60);
const READ: Duration = Duration::from_secs(15);

pub fn task_worktrees_dir(pacer_home: &Path) -> PathBuf {
    pacer_home.join("worktrees")
}

/// `realpathSafe`: the real path, or the input when it cannot be resolved.
pub(crate) fn real_path(path: &str) -> String {
    std::fs::canonicalize(path)
        .map_or_else(|_| path.to_owned(), |p| p.to_string_lossy().into_owned())
}

/// `<pacerHome>/worktrees/<repo name>-<8 hex of its real path>/<task-id>`: stable per repo,
/// readable, collision-free.
pub fn task_worktree_path(pacer_home: &Path, top: &str, task_id: &str) -> PathBuf {
    let real = real_path(top);
    let digest: String = Sha1::digest(real.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let tag = format!("{}-{}", path_tag(basename(&real)), &digest[..8]);
    task_worktrees_dir(pacer_home).join(tag).join(task_id)
}

pub(crate) fn first_line(text: &str) -> &str {
    pacer_js_json::js_semantics::trim(text)
        .split('\n')
        .next()
        .unwrap_or("")
}

fn why(stderr: &str, code: i32) -> String {
    let line = first_line(stderr);
    if line.is_empty() {
        format!("exit {code}")
    } else {
        line.to_owned()
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `git worktree add -q -b pacer/<id> <path> <base>`; the branch is created at `base`.
pub fn create_task_worktree(
    pacer_home: &Path,
    info: &RepoInfo,
    task_id: &str,
    base: &str,
) -> Result<TaskWorktree, String> {
    let path = task_worktree_path(pacer_home, &info.top, task_id);
    let branch = format!("pacer/{task_id}");
    let target = text(&path);
    let r = run(
        &[
            "git", "-C", &info.top, "worktree", "add", "-q", "-b", &branch, &target, base,
        ],
        None,
        WRITE,
    );
    if r.code != 0 {
        return Err(format!(
            "git worktree add failed: {}",
            why(&r.stderr, r.code)
        ));
    }
    let workdir = if info.sub.is_empty() {
        path.clone()
    } else {
        path.join(&info.sub)
    };
    Ok(TaskWorktree {
        path,
        workdir,
        branch,
        base: base.to_owned(),
    })
}

/// `Some(true)` when `git status --porcelain` lists anything; `None` when git fails. A user's
/// `status.showUntrackedFiles=no` must not hide untracked files from a check that precedes deletion.
pub fn worktree_dirty(path: &str) -> Option<bool> {
    let r = run(
        &[
            "git",
            "-C",
            path,
            "status",
            "--porcelain",
            "--untracked-files=all",
        ],
        None,
        READ,
    );
    (r.code == 0).then(|| !pacer_js_json::js_semantics::trim(&r.stdout).is_empty())
}

/// Removes the worktree only; the `pacer/<task-id>` branch always stays.
pub fn remove_task_worktree(top: &str, path: &str, force: bool) -> Result<(), String> {
    let mut argv = vec!["git", "-C", top, "worktree", "remove"];
    if force {
        argv.push("--force");
    }
    argv.push("--");
    argv.push(path);
    let r = run(&argv, None, WRITE);
    if r.code == 0 {
        Ok(())
    } else {
        Err(format!(
            "git worktree remove failed: {}",
            why(&r.stderr, r.code)
        ))
    }
}

/// True when the worktree has no uncommitted changes and no commits beyond `base`; `None`
/// when git fails or no base is known, since a clean tree may still hold commits.
pub fn worktree_unchanged(path: &str, base: Option<&str>) -> Option<bool> {
    if worktree_dirty(path)? {
        return Some(false);
    }
    let base = base.filter(|b| !b.is_empty())?;
    let range = format!("{base}..HEAD");
    let c = run(
        &["git", "-C", path, "rev-list", "--count", &range],
        None,
        READ,
    );
    if c.code != 0 {
        return None;
    }
    Some(pacer_js_json::js_semantics::string_to_number(&c.stdout) == 0.0)
}

const UNAVAILABLE: &str = "Task worktree is unavailable; restore it before retrying";

/// Restores a cleaned checkout from its retained branch; never creates a replacement branch.
/// `workdir` must sit lexically at `<home>/worktrees/<tag>/<owner>[/sub]` with no empty, `.`
/// or `..` segment (a symlinked or escaping path is refused here, as in TypeScript).
pub fn restore_task_worktree(
    pacer_home: &Path,
    repo: &str,
    workdir: &str,
    owner_id: &str,
) -> Result<Restored, String> {
    let dir = text(&task_worktrees_dir(pacer_home));
    let prefix = format!("{dir}/");
    let Some(rest) = workdir.strip_prefix(&prefix) else {
        return Err(UNAVAILABLE.to_owned());
    };
    let tail: Vec<&str> = rest.split('/').collect();
    if tail.get(1) != Some(&owner_id) || tail.iter().any(|p| matches!(*p, "" | "." | "..")) {
        return Err(UNAVAILABLE.to_owned());
    }
    let branch = format!("pacer/{owner_id}");
    let heads = format!("refs/heads/{branch}");
    let r = run(
        &["git", "-C", repo, "rev-parse", "--verify", &heads],
        None,
        Duration::from_secs(10),
    );
    if r.code != 0 {
        return Ok(Restored::MissingBranch);
    }
    // A brief may target a subdirectory of the original checkout.
    let path = task_worktrees_dir(pacer_home).join(tail[0]).join(owner_id);
    if !path.exists() {
        let target = text(&path);
        let added = run(
            &["git", "-C", repo, "worktree", "add", "-q", &target, &branch],
            None,
            WRITE,
        );
        if added.code != 0 {
            return Err(format!(
                "cannot restore task worktree: {}",
                first_line(&added.stderr)
            ));
        }
    }
    Ok(Restored::Ready(PathBuf::from(workdir)))
}
