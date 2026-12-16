//! `clean` and `cleanTask` (R55): remove the worktrees of settled, reviewed, dismissed or
//! resolved tasks, keep their branches, prune their run files.
//!
//! Data safety: only a directory [`verified_task_worktree_root`] accepts is touched, and only
//! under the stored worktrees root. Every path check uses `symlink_metadata`. Git is given
//! `--` before any path. `--force` ignores uncommitted changes and message retention but
//! never ownership or symlinks.
use crate::{
    chain::{
        TERMINAL, ancestor_owns_worktree, cleanable_chain, id, shared_with_other, state, truthy,
    },
    messages::kept_for_messages,
    root::{
        NOT_OWN_WORKTREE, Verified, WORKTREE_CHANGED, delete_aside, leftover_deletes, move_aside,
        tree_bytes, unchanged_dirs, verified_task_worktree_root,
    },
    runs::{clean_task_runs, has_disposable_runs},
};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_repos::{remove_task_worktree, task_worktrees_dir, worktree_dirty};
use pacer_store::{TaskFilter, TaskStore};
use serde_json::Value;
use std::{path::Path, time::Duration};

#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOpts {
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct CleanResult {
    pub removed: Vec<String>,
    pub kept: Vec<Kept>,
    /// FIX19: the bytes each removed (or, with `dry_run`, removable) worktree holds.
    pub worktree_bytes: Vec<(String, u64)>,
}

impl CleanResult {
    fn keep(&mut self, id: &str, reason: impl Into<String>) {
        self.kept.push(Kept {
            id: id.to_owned(),
            reason: reason.into(),
        });
    }
}

const REMOTE: &str = "remote worktree is not cleaned by this service yet; the TypeScript core cleans it while it runs";
const SHARED: &str = "worktree is shared with an active or unreviewed task";
const BUSY: &str = "worktree has an active agent session or pending checks";

enum Outcome {
    Skip,
    Removed(Option<u64>),
    Kept(String),
}

/// One task, with the same ownership and dirty checks as the manual sweep.
pub fn clean_task(ctx: &Ctx, task_id: &str, o: CleanOpts) -> CleanResult {
    let locked = with_lock(
        ctx,
        &format!("clean-{task_id}"),
        LockOptions::default(),
        || clean_task_locked(ctx, task_id, o),
    );
    match locked {
        Ok(Ok(result)) => result,
        Ok(Err(reason)) => failed(task_id, reason),
        Err(error) => failed(task_id, error.to_string()),
    }
}

fn failed(task_id: &str, reason: String) -> CleanResult {
    let mut result = CleanResult::default();
    result.keep(task_id, reason);
    result
}

/// The caller holds this task's clean lock, or all its retry ancestors' locks in sorted order.
pub(crate) fn clean_task_locked(
    ctx: &Ctx,
    task_id: &str,
    o: CleanOpts,
) -> Result<CleanResult, String> {
    let lock = LockOptions {
        timeout: Duration::from_secs(20),
        stale: Duration::from_secs(600),
    };
    with_lock(ctx, "agent-sessions", lock, || {
        sessions_locked(ctx, task_id, o)
    })
    .map_err(|e| e.to_string())?
}

fn sessions_locked(ctx: &Ctx, task_id: &str, o: CleanOpts) -> Result<CleanResult, String> {
    let mut result = CleanResult::default();
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| e.to_string())?;
    let Some(task) = store.read(task_id).map_err(|e| e.to_string())? else {
        return Ok(result);
    };
    if !cleanable_chain(ctx, &mut store, &task) {
        return Ok(result);
    }
    match decide(ctx, &mut store, &task, o) {
        Ok(Outcome::Skip) => {}
        Ok(Outcome::Removed(bytes)) => {
            result.removed.push(task_id.to_owned());
            if let Some(bytes) = bytes {
                result.worktree_bytes.push((task_id.to_owned(), bytes));
            }
        }
        Ok(Outcome::Kept(reason)) | Err(reason) => result.keep(task_id, reason),
    }
    Ok(result)
}

fn text<'a>(t: &'a Value, pointer: &str) -> Option<&'a str> {
    t.pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn prune_runs(ctx: &Ctx, task_id: &str) -> Option<String> {
    clean_task_runs(&ctx.pacer_home, task_id)
        .err()
        .map(|e| format!("worktree deleted; run files could not be pruned: {e}"))
}

fn decide(ctx: &Ctx, store: &mut TaskStore, t: &Value, o: CleanOpts) -> Result<Outcome, String> {
    let tid = id(t);
    let busy_path = text(t, "/worktree")
        .or_else(|| text(t, "/run/workdir"))
        .or_else(|| text(t, "/brief/repo"))
        .unwrap_or("");
    if pacer_sessions::agents::agent_checks_pending(ctx, tid)
        || pacer_sessions::agents::agent_workspace_busy(ctx, Path::new(busy_path), None)
    {
        return Ok(Outcome::Kept(BUSY.to_owned()));
    }
    if truthy(t.pointer("/run/host")) || truthy(t.pointer("/run/remoteWorktree")) {
        return Ok(Outcome::Kept(REMOTE.to_owned()));
    }
    if t.pointer("/run/mode").and_then(Value::as_str) != Some("new") {
        return Ok(Outcome::Skip);
    }
    let top = match crate::bounded::canonicalize(
        text(t, "/brief/repo").unwrap_or(""),
        crate::bounded::PROBE,
    ) {
        Ok(top) => Some(top),
        Err(e)
            if matches!(e.kind(), std::io::ErrorKind::NotFound) || e.raw_os_error() == Some(20) =>
        {
            None
        }
        Err(e) => return Err(e.to_string()),
    };
    let worktrees = task_worktrees_dir(&ctx.pacer_home);
    let Some(wt) = text(t, "/run/workdir") else {
        return Ok(Outcome::Skip);
    };
    if !format!("{wt}/").starts_with(&format!("{}/", worktrees.display())) {
        return Ok(Outcome::Skip);
    }
    let own = match verified_task_worktree_root(&worktrees, tid, wt).map_err(|e| e.to_string())? {
        Verified::Invalid(reason) => {
            let owned_by_ancestor =
                reason == NOT_OWN_WORKTREE && ancestor_owns_worktree(store, &worktrees, t, wt);
            return Ok(if owned_by_ancestor {
                Outcome::Skip
            } else {
                Outcome::Kept(reason.to_owned())
            });
        }
        Verified::Own(own) => own,
    };
    if !own.exists {
        // Already gone, possibly by an earlier clean whose run-file pruning failed: retry that.
        if !has_disposable_runs(&ctx.pacer_home, tid) {
            return Ok(Outcome::Skip);
        }
        return Ok(match (!o.dry_run).then(|| prune_runs(ctx, tid)).flatten() {
            Some(reason) => Outcome::Kept(reason),
            None => Outcome::Removed(None),
        });
    }
    if !Path::new(wt).exists() {
        return Ok(Outcome::Skip);
    }
    let path = own.path.clone();
    // A resolved task without a verdict still accepts messages, and its next turn resumes in
    // this worktree; --force ignores that.
    if !o.force
        && let Some(reason) = kept_for_messages(ctx, store, t)
    {
        return Ok(Outcome::Kept(reason));
    }
    if shared_with_other(store, t, &path)
        || pacer_sessions::agents::agent_workspace_busy(ctx, &path, None)
    {
        return Ok(Outcome::Kept(SHARED.to_owned()));
    }
    let Some(top) = top else {
        // Without the repository git cannot check or remove the worktree; --force deletes only
        // this task's verified directory.
        if !o.force {
            return Ok(Outcome::Kept(
                "source repository is missing; use --force to delete the worktree".to_owned(),
            ));
        }
        if own.symlinked_root {
            return Ok(Outcome::Kept(
                "worktrees folder is a symlink; not deleted".to_owned(),
            ));
        }
        if !unchanged_dirs(&own.ids) {
            return Ok(Outcome::Kept(WORKTREE_CHANGED.to_owned()));
        }
        let bytes = tree_bytes(&own.real);
        if !o.dry_run {
            if crate::bounded::expired() {
                return Ok(Outcome::Kept(crate::bounded::TIMED_OUT.to_owned()));
            }
            let Some(aside) = move_aside(&own.ids, tid) else {
                return Ok(Outcome::Kept(WORKTREE_CHANGED.to_owned()));
            };
            if let Some(task_dir) = own.ids.get(2) {
                delete_aside(&aside, task_dir).map_err(|e| e.to_string())?;
            }
            if let Some(reason) = prune_runs(ctx, tid) {
                return Ok(Outcome::Kept(reason));
            }
        }
        return Ok(Outcome::Removed(Some(bytes)));
    };
    let path_text = path.to_string_lossy().into_owned();
    if path.exists() && !o.force && worktree_dirty(&path_text) != Some(false) {
        return Ok(Outcome::Kept("uncommitted changes; use --force".to_owned()));
    }
    let bytes = tree_bytes(&own.real);
    if o.dry_run {
        return Ok(Outcome::Removed(Some(bytes)));
    }
    if crate::bounded::expired() {
        return Ok(Outcome::Kept(crate::bounded::TIMED_OUT.to_owned()));
    }
    if path.exists()
        && let Err(reason) = remove_task_worktree(&top.to_string_lossy(), &path_text, o.force)
    {
        return Ok(Outcome::Kept(reason));
    }
    if let Some(reason) = prune_runs(ctx, tid) {
        return Ok(Outcome::Kept(reason));
    }
    Ok(Outcome::Removed(Some(bytes)))
}

/// Removes the worktrees of settled, reviewed, dismissed or resolved tasks. Local branches stay.
pub fn clean(ctx: &Ctx, o: CleanOpts) -> CleanResult {
    clean_until(ctx, o, &|| false)
}

/// Whether any terminal task ran on a remote host (`run.host` or `run.remoteWorktree`), which the
/// sweep keeps ([`REMOTE`]). Reads the store read-only; a legacy `tasks/<id>.json` that the
/// one-time import has not brought into the store yet counts too (read-only: nothing is imported
/// or written). `Ok(false)` when there is no store and no such copy.
pub fn remote_work_present(home: &Path) -> Result<bool, String> {
    let mut known = std::collections::HashSet::new();
    match pacer_store::read_only::open_read_only(&home.join("state/tasks.db")) {
        Ok(Some(store)) if store.tables.contains("tasks") => {
            let mut stmt = store
                .db
                .prepare("SELECT record FROM tasks")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for row in rows {
                let task: Value = serde_json::from_str(&row.map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                if remote_and_terminal(&task) {
                    return Ok(true);
                }
                known.insert(id(&task).to_owned());
            }
        }
        Ok(_) => {}
        Err(error) => return Err(error.to_string()),
    }
    let entries = match std::fs::read_dir(home.join("tasks")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // A copy that cannot be read or parsed is the importer's to report, not a remote task.
        let Some(task) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            continue;
        };
        if !known.contains(id(&task)) && remote_and_terminal(&task) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A settled task whose run was on a remote host.
fn remote_and_terminal(task: &Value) -> bool {
    TERMINAL.contains(&state(task))
        && (truthy(task.pointer("/run/host")) || truthy(task.pointer("/run/remoteWorktree")))
}

/// [`clean`] that stops between tasks once `stop` says so (the service is shutting down).
pub fn clean_until(ctx: &Ctx, o: CleanOpts, stop: &dyn Fn() -> bool) -> CleanResult {
    let mut result = CleanResult::default();
    let ids = match TaskStore::open(&ctx.pacer_home).and_then(|mut s| {
        s.list(&TaskFilter {
            states: Some(&TERMINAL),
            ..Default::default()
        })
    }) {
        Ok(tasks) => tasks.iter().map(|t| id(t).to_owned()).collect::<Vec<_>>(),
        Err(error) => {
            result.keep("", error.to_string());
            return result;
        }
    };
    for tid in ids {
        if stop() {
            break;
        }
        let one = clean_task(ctx, &tid, o);
        result.removed.extend(one.removed);
        result.kept.extend(one.kept);
        result.worktree_bytes.extend(one.worktree_bytes);
    }
    for (name, reason) in leftover_deletes(&task_worktrees_dir(&ctx.pacer_home)) {
        result.keep(&name, reason);
    }
    result
}
