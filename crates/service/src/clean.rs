//! Native auto-clean (`src/tasks/cleanup.ts`), the local worktree reclamation
//! that the Rust service performs on review, dismissal, message close and in the
//! hourly sweep. The TypeScript path is deleted with the auto-clean bridge.
//!
//! Safety follows the TypeScript reference: only this task's verified worktree
//! directory is ever removed, a symlinked worktrees root or task directory is
//! kept, and an identity re-check happens immediately before a forced delete.

use crate::{CoreEffects, LoopError, LoopName, LoopSpec, ServiceLoop, StopFlag};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock, with_lock_async},
};
use pacer_store::{TaskFilter, TaskStore, append_activity};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

const NOT_OWN_WORKTREE: &str = "worktree path is not this task's worktree; not deleted";
const WORKTREE_CHANGED: &str = "worktree changed during cleanup; not deleted";
const DELETE_PREFIX: &str = ".pacer-delete-";
const AWAITING_TURN: &str = "task has messages waiting for its next turn; review, dismiss or close it (pacer msg close) to clean";
const DAY_S: f64 = 86_400.0;
const TERMINAL: &[&str] = &[
    "done",
    "partial",
    "failed",
    "limit",
    "stopped",
    "needs_input",
];

/// What the caller asks for. `dry_run` reports what would be removed without
/// touching disk; `force` deletes a cleanable task's verified directory even
/// when the source repository or git cannot check it.
#[derive(Clone, Copy, Debug, Default)]
pub struct CleanOptions {
    pub dry_run: bool,
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanResult {
    pub removed: Vec<String>,
    pub kept: Vec<Kept>,
}

impl CleanResult {
    fn keep(&mut self, id: &str, reason: impl Into<String>) {
        self.kept.push(Kept {
            id: id.to_owned(),
            reason: reason.into(),
        });
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => false,
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn auto_clean_enabled(ctx: &Ctx) -> Result<bool, LoopError> {
    match pacer_config::strategy::load_strategy(&ctx.pacer_home) {
        Ok(strategy) => Ok(strategy["execution"]["auto_clean"] != Value::Bool(false)),
        Err(pacer_config::strategy::StrategyError::Missing(_)) => Ok(true),
        Err(error) => Err(LoopError::other(error.to_string())),
    }
}

fn record_error(ctx: &Ctx, id: &str, message: &str) {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return;
    };
    let Ok(Some(task)) = store.read(id) else {
        return;
    };
    let _ = append_activity(
        ctx,
        json!({"kind":"verdict","level":"info","text":format!("Kept worktree: {message}"),"taskId":task["id"]}),
    );
}

/// Best effort: cleanup must never turn a recorded verdict into an error. Locks
/// the whole retry chain in ascending id order, as `retryTask` does, then
/// re-reads each record under its lock.
pub async fn auto_clean_task(
    ctx: &Ctx,
    id: &str,
    effects: &dyn CoreEffects,
) -> Result<(), LoopError> {
    if let Err(error) = auto_clean_enabled(ctx) {
        record_error(ctx, id, &error.to_string());
        return Ok(());
    }
    if !auto_clean_enabled(ctx).unwrap_or(false) {
        return Ok(());
    }
    let locks = {
        let mut store =
            TaskStore::open(&ctx.pacer_home).map_err(|e| LoopError::other(e.to_string()))?;
        let mut ids = HashSet::new();
        let mut current = Some(id.to_owned());
        while let Some(key) = current {
            if !ids.insert(key.clone()) {
                break;
            }
            current = store
                .read(&key)
                .ok()
                .flatten()
                .and_then(|task| str_field(&task, "retryOf").map(str::to_owned));
        }
        let mut locks: Vec<String> = ids.iter().cloned().collect();
        locks.sort();
        locks
    };
    let outcome = locked(ctx, &locks, 0).await;
    // The remote worktree legs still need Core's one-use SSH grants (B0c deletes
    // them); they run outside every clean lock.
    let remote = locks
        .iter()
        .filter(|key| is_remote(ctx, key))
        .cloned()
        .collect::<Vec<_>>();
    if !remote.is_empty() {
        let _ = effects
            .call(json!({"kind":"clean.remote","ids":remote}))
            .await;
    }
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            record_error(ctx, id, &error.to_string());
            Ok(())
        }
    }
}

/// Acquire the retry chain's locks in sorted order, then re-read and clean each
/// record. Locks are held only around local file work; the remote leg runs after
/// the innermost lock is released.
fn locked<'a>(
    ctx: &'a Ctx,
    locks: &'a [String],
    index: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), LoopError>> + Send + 'a>> {
    Box::pin(async move {
        if index < locks.len() {
            let name = format!("clean-{}", locks[index]);
            let nested = with_lock_async(ctx, &name, LockOptions::default(), || {
                locked(ctx, locks, index + 1)
            })
            .await
            .map_err(LoopError::from)?;
            return nested;
        }
        for key in locks {
            match clean_task_locked(ctx, key, CleanOptions::default()) {
                Ok(result) => {
                    for kept in result.kept {
                        record_error(ctx, &kept.id, &format!("Kept worktree: {}", kept.reason));
                    }
                }
                Err(error) => record_error(ctx, key, &error.to_string()),
            }
        }
        Ok(())
    })
}

fn is_remote(ctx: &Ctx, id: &str) -> bool {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return false;
    };
    store
        .read(id)
        .ok()
        .flatten()
        .and_then(|task| {
            task.pointer("/run/host")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some()
}

fn cleanable(task: &Value) -> bool {
    let state = str_field(task, "state").unwrap_or("");
    if !TERMINAL.contains(&state) {
        return false;
    }
    if state == "needs_input" && task.pointer("/question/answer").is_none() {
        return false;
    }
    if task.pointer("/question/answer").is_none() && truthy(task.get("question")) {
        return false;
    }
    truthy(task.get("review")) || truthy(task.get("dismissed")) || truthy(task.get("resolved"))
}

#[derive(Clone)]
struct DirId {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

struct Verified {
    path: PathBuf,
    exists: bool,
    symlinked_root: bool,
    ids: Vec<DirId>,
}

fn same_dir(path: &Path, id: &DirId) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
            meta.dev() == id.dev && meta.ino() == id.ino
        }
        _ => false,
    }
}

fn unchanged_dirs(ids: &[DirId]) -> bool {
    ids.iter().all(|id| same_dir(&id.path, id))
}

fn verify_worktree(ctx: &Ctx, id: &str, wt: &Path) -> Result<Verified, String> {
    let root = ctx.pacer_home.join("worktrees");
    let root_text = root.to_string_lossy();
    let wt_text = wt.to_string_lossy();
    let rest = wt_text
        .strip_prefix(&format!("{root_text}/"))
        .ok_or(NOT_OWN_WORKTREE)?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
        || parts[1] != id
    {
        return Err(NOT_OWN_WORKTREE.into());
    }
    let root_meta = match fs::symlink_metadata(&root) {
        Ok(meta) => meta,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound || e.kind() == io::ErrorKind::NotADirectory =>
        {
            return Ok(Verified {
                path: wt.to_owned(),
                exists: false,
                symlinked_root: false,
                ids: Vec::new(),
            });
        }
        Err(e) => return Err(e.to_string()),
    };
    let symlinked_root = root_meta.file_type().is_symlink();
    let root_meta = if symlinked_root {
        match fs::metadata(&root) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Verified {
                    path: wt.to_owned(),
                    exists: false,
                    symlinked_root,
                    ids: Vec::new(),
                });
            }
            Err(e) => return Err(e.to_string()),
        }
    } else {
        root_meta
    };
    if !root_meta.is_dir() {
        return Err("worktrees folder is not a directory; not deleted".into());
    }
    let canonical = fs::canonicalize(&root).map_err(|e| e.to_string())?;
    let tag_dir = canonical.join(parts[0]);
    let real = tag_dir.join(id);
    let mut ids = vec![DirId {
        path: canonical.clone(),
        dev: root_meta.dev(),
        ino: root_meta.ino(),
    }];
    for dir in [&tag_dir, &real] {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || e.kind() == io::ErrorKind::NotADirectory =>
            {
                return Ok(Verified {
                    path: wt.to_owned(),
                    exists: false,
                    symlinked_root,
                    ids: Vec::new(),
                });
            }
            Err(e) => return Err(e.to_string()),
        };
        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || fs::canonicalize(dir).map_err(|e| e.to_string())? != *dir
        {
            return Err(NOT_OWN_WORKTREE.into());
        }
        ids.push(DirId {
            path: dir.clone(),
            dev: meta.dev(),
            ino: meta.ino(),
        });
    }
    Ok(Verified {
        path: wt.to_owned(),
        exists: true,
        symlinked_root,
        ids,
    })
}

fn move_aside(ids: &[DirId], id: &str) -> Option<PathBuf> {
    let root = &ids[0];
    let task = &ids[2];
    let nonce = format!(
        "{:x}{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
        std::process::id()
    );
    let aside = root.path.join(format!("{DELETE_PREFIX}{id}-{nonce}"));
    fs::rename(&task.path, &aside).ok()?;
    if fs::canonicalize(&aside).ok().as_deref() == Some(aside.as_path())
        && same_dir(&aside, task)
        && same_dir(&root.path, root)
    {
        return Some(aside);
    }
    if fs::symlink_metadata(&task.path).is_err() {
        let _ = fs::rename(&aside, &task.path);
    }
    None
}

fn leftover_deletes(ctx: &Ctx) -> Vec<Kept> {
    let root = ctx.pacer_home.join("worktrees");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(DELETE_PREFIX))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| Kept {
            id: name.clone(),
            reason: format!(
                "unfinished forced cleanup; not deleted, remove {} by hand",
                root.join(name).display()
            ),
        })
        .collect()
}

fn prune_runs(ctx: &Ctx, id: &str) -> Result<(), String> {
    let root = ctx.pacer_home.join("runs").join(id);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) && path.join("diff.json").exists()
        {
            if let Ok(children) = fs::read_dir(&path) {
                for child in children.flatten() {
                    if child.file_name() != "diff.json" {
                        let _ = if child.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            fs::remove_dir_all(child.path())
                        } else {
                            fs::remove_file(child.path())
                        };
                    }
                }
            }
        } else {
            let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
        }
    }
    let empty = fs::read_dir(&root)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false);
    if empty {
        fs::remove_dir(&root).map_err(|e| e.to_string())
    } else {
        Ok(())
    }
}

fn run_git(args: &[&str]) -> Result<(bool, String), String> {
    let output = Command::new("git")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    let first = String::from_utf8_lossy(&output.stderr)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let message = if first.is_empty() {
        format!(
            "git command failed: exit {}",
            output.status.code().unwrap_or(-1)
        )
    } else {
        format!("git worktree remove failed: {first}")
    };
    Ok((output.status.success(), message))
}

fn kept_for_messages(ctx: &Ctx, task: &Value) -> Option<String> {
    if truthy(task.get("closed")) || str_field(task, "interactionMode") == Some("conversation") {
        return None;
    }
    let executor = task
        .pointer("/run/executor")
        .and_then(Value::as_str)
        .or_else(|| str_field(task, "requestedExecutor"))
        .unwrap_or("");
    if executor.contains('@') || truthy(task.pointer("/run/host")) {
        return None;
    }
    let id = str_field(task, "id").unwrap_or("");
    let db = ctx.pacer_home.join("state/tasks.db");
    let connection =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
    let awaiting = connection
        .as_ref()
        .and_then(|db| {
            db.query_row(
                "SELECT COUNT(*) FROM messages WHERE (recipient=?1 AND status IN ('pending','held')) OR (sender=?1 AND kind='question' AND status IN ('pending','delivered'))",
                rusqlite::params![format!("task:{id}")],
                |row| row.get::<_, i64>(0),
            )
            .ok()
        })
        .unwrap_or(0);
    if truthy(task.get("pendingTurn")) || awaiting > 0 {
        return Some(AWAITING_TURN.into());
    }
    let days = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| s["messaging"]["keep_worktree_days"].as_f64())
        .unwrap_or(0.0);
    if days == 0.0 {
        return None;
    }
    let last = connection
        .as_ref()
        .and_then(|db| {
            db.query_row(
                "SELECT MAX(created_at) FROM messages WHERE task_id=?1",
                rusqlite::params![id],
                |row| row.get::<_, Option<f64>>(0),
            )
            .ok()
            .flatten()
        })
        .unwrap_or(0.0);
    let last = last
        .max(
            str_field(task, "settledAt")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0),
        )
        .max(
            task.get("attempts")
                .and_then(Value::as_array)
                .and_then(|a| a.last())
                .and_then(|a| a["endedAt"].as_f64())
                .unwrap_or(0.0),
        );
    if ctx.now - last >= days * DAY_S {
        return None;
    }
    Some(format!(
        "task is open for messages (last activity under {days} day{} ago); review, dismiss or close it (pacer msg close) to clean",
        if days == 1.0 { "" } else { "s" }
    ))
}

fn worktree_of(task: &Value) -> Option<String> {
    task.pointer("/run/workdir")
        .and_then(Value::as_str)
        .or_else(|| str_field(task, "worktree"))
        .or_else(|| task.pointer("/result/worktree").and_then(Value::as_str))
        .map(str::to_owned)
}

fn read_db(ctx: &Ctx) -> Option<rusqlite::Connection> {
    rusqlite::Connection::open_with_flags(
        ctx.pacer_home.join("state/tasks.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()
}

fn has_table(db: &rusqlite::Connection, name: &str) -> bool {
    db.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        rusqlite::params![name],
        |_| Ok(()),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn canonical(path: &str) -> std::path::PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
}

fn paths_overlap(a: &str, b: &str) -> bool {
    let (a, b) = (canonical(a), canonical(b));
    a == b || a.starts_with(&b) || b.starts_with(&a)
}

/// Conservative equivalent of `agentChecksPending` + `agentWorkspaceBusy`:
/// a live agent session or an unverified check generation keeps ownership of
/// the checkout across restarts, so cleanup must keep it.
fn agent_holds_workspace(ctx: &Ctx, path: &str) -> bool {
    let Some(db) = read_db(ctx) else {
        return false;
    };
    if has_table(&db, "agent_sessions") {
        if let Ok(mut stmt) = db.prepare("SELECT task, record FROM agent_sessions") {
            let rows: Vec<(String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default();
            for (_task, record) in rows {
                // Like Core's agentWorkspaceBusy, no task exclusion: a task's own
                // still-live session holds its checkout too.
                let record: Value = serde_json::from_str(&record).unwrap_or(Value::Null);
                let cwd = record
                    .get("cwd")
                    .and_then(Value::as_str)
                    .or_else(|| record.get("workdir").and_then(Value::as_str));
                if cwd.is_some_and(|cwd| paths_overlap(cwd, path)) {
                    return true;
                }
            }
        }
    }
    if has_table(&db, "agent_session_checks") {
        if let Ok(mut stmt) = db
            .prepare("SELECT task, workspace FROM agent_session_checks WHERE generation > verified")
        {
            let rows: Vec<(String, Option<String>)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1).ok().flatten())))
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default();
            let mut store = TaskStore::open(&ctx.pacer_home).ok();
            for (task, workspace) in rows {
                let workspace = workspace.or_else(|| {
                    store
                        .as_mut()
                        .and_then(|store| store.read(&task).ok().flatten())
                        .and_then(|task| worktree_of(&task))
                });
                if workspace.is_some_and(|workspace| paths_overlap(&workspace, path)) {
                    return true;
                }
            }
        }
    }
    false
}

/// `reviewHolds` for the native sweep: a workflow step still waiting for a
/// review keeps its checkout, even when the task record is already resolved.
fn review_holds(ctx: &Ctx, id: &str, task: &Value) -> bool {
    if task.get("review").is_some_and(|v| !v.is_null()) || str_field(task, "retriedBy").is_some() {
        return false;
    }
    let Some(db) = read_db(ctx) else {
        return false;
    };
    if !has_table(&db, "workflow_steps") {
        return false;
    }
    let step: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT s.status, r.status FROM workflow_steps s LEFT JOIN workflow_runs r ON r.id=s.run_id WHERE s.task_id=?1",
            rusqlite::params![id],
            |row| Ok((row.get(0).unwrap_or_default(), row.get(1).ok().flatten())),
        )
        .optional()
        .ok()
        .flatten();
    step.is_some_and(|(step, run)| {
        ["running", "waiting"].contains(&step.as_str())
            || run.is_some_and(|run| ["running", "waiting"].contains(&run.as_str()))
    })
}

fn clean_task_locked(ctx: &Ctx, id: &str, o: CleanOptions) -> Result<CleanResult, LoopError> {
    with_lock(
        ctx,
        "agent-sessions",
        LockOptions {
            stale: Duration::from_secs(600),
            ..LockOptions::default()
        },
        || clean_task_sessions_locked(ctx, id, o),
    )
    .map_err(LoopError::from)?
}

fn clean_task_sessions_locked(
    ctx: &Ctx,
    id: &str,
    o: CleanOptions,
) -> Result<CleanResult, LoopError> {
    let mut result = CleanResult::default();
    let mut store =
        TaskStore::open(&ctx.pacer_home).map_err(|e| LoopError::other(e.to_string()))?;
    let Some(task) = store.read(id).map_err(LoopError::store)? else {
        return Ok(result);
    };
    if !cleanable(&task) || review_holds(ctx, id, &task) {
        return Ok(result);
    }
    // A cleanable chain: no successor may still hold a review.
    let mut cursor = task.clone();
    loop {
        let successor = str_field(&cursor, "retriedBy").map(str::to_owned);
        match successor {
            None => break,
            Some(next) => {
                let Some(follower) = store.read(&next).map_err(LoopError::store)? else {
                    result.keep(id, NOT_OWN_WORKTREE);
                    return Ok(result);
                };
                if !cleanable(&follower) || review_holds(ctx, &next, &follower) {
                    return Ok(result);
                }
                cursor = follower;
            }
        }
    }
    let Some(wt) = worktree_of(&task) else {
        return Ok(result);
    };
    if task.pointer("/run/mode").and_then(Value::as_str) != Some("new") {
        // Legacy records without an explicit mode still own a worktree.
        if task.pointer("/run").is_some()
            && str_field(&task, "worktree").is_none()
            && task.pointer("/result/worktree").is_none()
        {
            return Ok(result);
        }
    }
    let root = ctx.pacer_home.join("worktrees");
    if !Path::new(&wt).starts_with(&root) {
        return Ok(result);
    }
    let verified = match verify_worktree(ctx, id, Path::new(&wt)) {
        Ok(verified) => verified,
        Err(reason) => {
            result.keep(id, reason);
            return Ok(result);
        }
    };
    if !verified.exists {
        // The worktree is gone: retry run-file pruning from an earlier clean.
        if let Err(error) = prune_runs(ctx, id) {
            result.keep(
                id,
                format!("worktree deleted; run files could not be pruned: {error}"),
            );
        } else {
            result.removed.push(id.to_owned());
        }
        return Ok(result);
    }
    if let Some(reason) = kept_for_messages(ctx, &task) {
        result.keep(id, reason);
        return Ok(result);
    }
    // A live agent session or an unverified check generation keeps ownership
    // of the checkout across restarts, as `agentWorkspaceBusy` does in Core.
    if agent_holds_workspace(ctx, &wt) {
        result.keep(id, "worktree has an active agent session or pending checks");
        return Ok(result);
    }
    // Shared with an active or unreviewed task: keep. Canonicalise every
    // recorded path and allow prefix overlap, as `shared()` does in Core.
    let others = store
        .list(&TaskFilter {
            all: true,
            ..Default::default()
        })
        .unwrap_or_default();
    let paths = |task: &Value| {
        [
            worktree_of(task),
            task.pointer("/brief/repo")
                .and_then(Value::as_str)
                .map(str::to_owned),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
    };
    let mine = paths(&task);
    if others.iter().any(|other| {
        str_field(other, "id") != Some(id)
            && !cleanable(other)
            && paths(other)
                .iter()
                .any(|p| mine.iter().any(|m| paths_overlap(p, m)))
    }) {
        result.keep(id, "worktree is shared with an active or unreviewed task");
        return Ok(result);
    }
    let repo = task
        .pointer("/brief/repo")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| str_field(&task, "repo").map(str::to_owned));
    let top = repo.as_deref().and_then(|repo| fs::canonicalize(repo).ok());
    let remote = task.pointer("/run/host").and_then(Value::as_str).is_some();
    if remote {
        // The remote worktree leg is issued to Core outside every lock.
        return Ok(result);
    }
    if top.is_none() {
        if !o.force {
            result.keep(
                id,
                "source repository is missing; use --force to delete the worktree",
            );
            return Ok(result);
        }
        if verified.symlinked_root {
            result.keep(id, "worktrees folder is a symlink; not deleted");
            return Ok(result);
        }
        if !unchanged_dirs(&verified.ids) {
            result.keep(id, WORKTREE_CHANGED);
            return Ok(result);
        }
        if !o.dry_run {
            let Some(aside) = move_aside(&verified.ids, id) else {
                result.keep(id, WORKTREE_CHANGED);
                return Ok(result);
            };
            let _ = fs::remove_dir_all(&aside);
            if let Err(error) = prune_runs(ctx, id) {
                result.keep(
                    id,
                    format!("worktree deleted; run files could not be pruned: {error}"),
                );
                return Ok(result);
            }
        }
        result.removed.push(id.to_owned());
        return Ok(result);
    }
    if fs::symlink_metadata(&verified.path).is_ok() && !o.force {
        let dirty = Command::new("git")
            .args(["-C", &wt, "status", "--porcelain"])
            .output()
            .map(|out| {
                out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
            })
            .unwrap_or(true);
        if dirty {
            result.keep(id, "uncommitted changes; use --force");
            return Ok(result);
        }
    }
    if o.dry_run {
        result.removed.push(id.to_owned());
        return Ok(result);
    }
    if fs::symlink_metadata(&verified.path).is_ok() {
        let top = top
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut args = vec!["-C", top.as_str(), "worktree", "remove"];
        if o.force {
            args.push("--force");
        }
        args.push(wt.as_str());
        let (ok, message) = run_git(&args).unwrap_or((false, "git worktree remove failed".into()));
        if !ok {
            result.keep(id, message);
            return Ok(result);
        }
    }
    if let Err(error) = prune_runs(ctx, id) {
        result.keep(
            id,
            format!("worktree deleted; run files could not be pruned: {error}"),
        );
        return Ok(result);
    }
    result.removed.push(id.to_owned());
    Ok(result)
}

/// The local sweep: removes settled, reviewed/dismissed/resolved task worktrees.
pub async fn clean(
    ctx: &Ctx,
    effects: &dyn CoreEffects,
    o: CleanOptions,
) -> Result<CleanResult, LoopError> {
    let mut result = CleanResult::default();
    let mut store =
        TaskStore::open(&ctx.pacer_home).map_err(|e| LoopError::other(e.to_string()))?;
    let tasks = store
        .list(&TaskFilter {
            states: Some(TERMINAL),
            awaiting_answer: true,
            ..Default::default()
        })
        .map_err(LoopError::store)?;
    let ids: Vec<String> = tasks
        .iter()
        .filter_map(|task| str_field(task, "id").map(str::to_owned))
        .collect();
    let remote = tasks
        .iter()
        .filter(|task| task.pointer("/run/host").and_then(Value::as_str).is_some())
        .filter_map(|task| str_field(task, "id").map(str::to_owned))
        .collect::<Vec<_>>();
    for id in ids {
        match with_lock_async(
            ctx,
            &format!("clean-{id}"),
            LockOptions::default(),
            || async { clean_task_locked(ctx, &id, o) },
        )
        .await
        {
            Ok(Ok(one)) => {
                result.removed.extend(one.removed);
                result.kept.extend(one.kept);
            }
            Ok(Err(error)) => result.keep(&id, error.to_string()),
            Err(error) => result.keep(&id, error.to_string()),
        }
    }
    result.kept.extend(leftover_deletes(ctx));
    if !remote.is_empty() && !o.dry_run {
        let _ = effects
            .call(json!({"kind":"clean.remote","ids":remote}))
            .await;
    }
    Ok(result)
}

/// Service sweep loop: first 500 ms, then hourly, disabled with auto_clean.
pub struct Sweep {
    pub effects: Arc<dyn CoreEffects>,
}

impl ServiceLoop for Sweep {
    fn spec(&self) -> LoopSpec {
        LoopSpec {
            name: LoopName::Sweep,
            first_delay: Duration::from_millis(500),
            every: Duration::from_secs(3600),
            jitter: Duration::ZERO,
        }
    }

    fn tick<'a>(
        &'a self,
        ctx: &'a Ctx,
        _stop: &'a StopFlag,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), LoopError>> + Send + 'a>>
    {
        Box::pin(async move {
            if !auto_clean_enabled(ctx)? {
                return Ok(());
            }
            let _ = clean(ctx, self.effects.as_ref(), CleanOptions::default()).await?;
            Ok(())
        })
    }
}

/// One sweep pass for `_service-tick` and the parity harness.
pub async fn sweep_once(ctx: &Ctx, effects: &dyn CoreEffects) -> Result<(), LoopError> {
    if !auto_clean_enabled(ctx)? {
        return Ok(());
    }
    clean(ctx, effects, CleanOptions::default())
        .await
        .map(|_| ())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pacer_foundation::fsutil::write_json_atomic;

    fn ctx(home: &Path) -> Ctx {
        Ctx::with(home.into(), home.into(), Default::default(), 1000.0)
    }

    fn write_task(ctx: &Ctx, id: &str, worktree: &str, repo: &Path) {
        write_json_atomic(
            &ctx.pacer_home.join("tasks").join(format!("{id}.json")),
            &json!({
                "id":id,"rev":1,"state":"done","createdAt":10.0,"updatedAt":20.0,"settledAt":20.0,
                "attempts":[],"brief":{"goal":"g","repo":repo.to_string_lossy()},
                "run":{"mode":"new","workdir":worktree,"executor":"pacer-exec-direct"},
                "review":{"accepted":true},
            }),
        )
        .unwrap();
        // Opening the store imports the JSON copies into the task database.
        let mut store = TaskStore::open(&ctx.pacer_home).unwrap();
        assert!(
            store.read(id).unwrap().is_some(),
            "task {id} was not imported"
        );
    }

    #[test]
    fn cleanable_requires_a_terminal_verdict() {
        let mut task = json!({"state":"done","review":{"accepted":true}});
        assert!(cleanable(&task));
        task["state"] = Value::from("running");
        assert!(!cleanable(&task));
        task["state"] = Value::from("done");
        task["review"] = Value::Null;
        assert!(!cleanable(&task));
    }

    #[tokio::test]
    async fn a_verified_worktree_is_removed_and_branches_are_kept() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let repo = home.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.invalid"]);
        git(&["config", "user.name", "Test"]);
        fs::write(repo.join("README"), "hello").unwrap();
        git(&["add", "README"]);
        git(&["commit", "-qm", "init"]);
        let wt = ctx.pacer_home.join("worktrees/tag/t-20261130-120000-aaaa");
        fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "pacer/t-20261130-120000-aaaa",
            wt.to_str().unwrap(),
            "HEAD",
        ]);
        write_task(&ctx, "t-20261130-120000-aaaa", wt.to_str().unwrap(), &repo);
        let result =
            clean_task_locked(&ctx, "t-20261130-120000-aaaa", CleanOptions::default()).unwrap();
        assert_eq!(result.removed, vec!["t-20261130-120000-aaaa".to_owned()]);
        assert!(!wt.exists());
    }

    #[tokio::test]
    async fn a_symlinked_worktree_dir_is_kept_without_deleting_the_target() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let repo = home.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let outside = home.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "keep").unwrap();
        let tag = ctx.pacer_home.join("worktrees/tag");
        fs::create_dir_all(&tag).unwrap();
        std::os::unix::fs::symlink(&outside, tag.join("t-20261130-120001-bbbb")).unwrap();
        write_task(
            &ctx,
            "t-20261130-120001-bbbb",
            tag.join("t-20261130-120001-bbbb").to_str().unwrap(),
            &repo,
        );
        let result = clean_task_locked(
            &ctx,
            "t-20261130-120001-bbbb",
            CleanOptions {
                force: true,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(result.removed.is_empty());
        assert_eq!(result.kept[0].reason, NOT_OWN_WORKTREE);
        assert!(outside.join("keep.txt").exists());
    }

    #[tokio::test]
    async fn pending_agent_check_keeps_the_worktree() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let repo = home.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let id = "t-20261130-120004-dddd";
        let wt = ctx.pacer_home.join("worktrees/tag").join(id);
        fs::create_dir_all(&wt).unwrap();
        write_task(&ctx, id, wt.to_str().unwrap(), &repo);
        let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_session_checks(task TEXT PRIMARY KEY, generation INTEGER NOT NULL, verified INTEGER NOT NULL, workspace TEXT);",
        )
        .unwrap();
        // An unverified check owned by another task retains this checkout.
        let other = "t-20261130-120005-eeee";
        db.execute(
            "INSERT INTO agent_session_checks(task,generation,verified,workspace) VALUES(?1,1,0,?2)",
            rusqlite::params![other, wt.to_string_lossy()],
        )
        .unwrap();
        assert!(agent_holds_workspace(&ctx, &wt.to_string_lossy()));
        let result = clean_task_locked(&ctx, id, CleanOptions::default()).unwrap();
        assert_eq!(result.removed, Vec::<String>::new());
        assert_eq!(
            result.kept[0].reason,
            "worktree has an active agent session or pending checks"
        );
    }

    #[test]
    fn missing_repo_keeps_without_force_and_removes_with_force() {
        let home = tempfile::tempdir().unwrap();
        let ctx = ctx(home.path());
        let wt = ctx.pacer_home.join("worktrees/tag/t-20261130-120002-cccc");
        fs::create_dir_all(&wt).unwrap();
        write_task(
            &ctx,
            "t-20261130-120002-cccc",
            wt.to_str().unwrap(),
            &home.path().join("gone"),
        );
        let result =
            clean_task_locked(&ctx, "t-20261130-120002-cccc", CleanOptions::default()).unwrap();
        assert!(result.removed.is_empty());
        assert!(wt.exists());
        let result = clean_task_locked(
            &ctx,
            "t-20261130-120002-cccc",
            CleanOptions {
                force: true,
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(result.removed, vec!["t-20261130-120002-cccc".to_owned()]);
        assert!(!wt.exists());
    }
}
