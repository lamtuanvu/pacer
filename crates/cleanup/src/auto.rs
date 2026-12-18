//! `autoCleanTask` and the hourly sweep: cleanup that never turns a recorded verdict into an
//! error, and that honours `execution.auto_clean: false` on every door (FIX20).
use crate::{
    chain::{cleanable, id, truthy},
    sweep::{CleanOpts, CleanResult, clean_task_locked, clean_until},
};
use pacer_config::strategy::{StrategyError, load_strategy};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_store::{TaskStore, append_activity};
use serde_json::{Value, json};

/// `execution.auto_clean` is not false. A missing strategy takes the default (on).
pub fn auto_clean_enabled(ctx: &Ctx) -> Result<bool, String> {
    match load_strategy(&ctx.pacer_home) {
        Ok(strategy) => Ok(strategy.pointer("/execution/auto_clean") != Some(&Value::Bool(false))),
        Err(StrategyError::Missing(_)) => Ok(true),
        Err(error) => Err(error.to_string()),
    }
}

/// The verdict activity line a kept worktree leaves, with the repo, executor and host of the task.
pub(crate) fn task_activity(ctx: &Ctx, task: &Value, text: String) {
    let executor = task
        .pointer("/result/executor")
        .filter(|v| truthy(Some(v)))
        .or_else(|| task.get("executor").filter(|v| truthy(Some(v))))
        .or_else(|| {
            task.get("attempts")
                .and_then(Value::as_array)
                .and_then(|a| a.last())
                .and_then(|a| a.get("executor"))
                .filter(|v| truthy(Some(v)))
        })
        .or_else(|| task.get("requestedExecutor").filter(|v| truthy(Some(v))));
    let repo = task
        .pointer("/repo/key")
        .or_else(|| task.get("repo"))
        .or_else(|| task.pointer("/brief/repo"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let mut entry = json!({"kind": "verdict", "level": "info", "text": text, "taskId": id(task)});
    if let Some(repo) = repo {
        entry["repo"] = json!(repo);
    }
    if let Some(executor) = executor {
        entry["executor"] = executor.clone();
    }
    if let Some(host) = task.pointer("/run/host").filter(|v| truthy(Some(v))) {
        entry["host"] = host.clone();
    }
    let _ = append_activity(ctx, entry);
}

/// Writes "Kept worktree: <reason>" to the task's activity.
pub(crate) fn record_kept(ctx: &Ctx, task_id: &str, reason: &str) {
    record_error(ctx, task_id, reason);
}

fn record_error(ctx: &Ctx, task_id: &str, error: &str) {
    if let Ok(mut store) = TaskStore::open(&ctx.pacer_home)
        && let Ok(Some(task)) = store.read(task_id)
    {
        task_activity(ctx, &task, format!("Kept worktree: {error}"));
    }
}

/// Best effort. A retry's ancestors may own the reused checkout: lock them in sorted order, then
/// re-read each record and its successors before deleting anything.
pub fn auto_clean_task(ctx: &Ctx, task_id: &str) {
    match auto_clean_enabled(ctx) {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => return record_error(ctx, task_id, &error),
    }
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return;
    };
    let mut ids = std::collections::BTreeSet::new();
    let mut next = store.read(task_id).ok().flatten();
    while let Some(task) = next {
        if !ids.insert(id(&task).to_owned()) {
            break;
        }
        next = task
            .get("retryOf")
            .and_then(Value::as_str)
            .and_then(|parent| store.read(parent).ok().flatten());
    }
    let ids: Vec<String> = ids.into_iter().collect();
    lock_all(ctx, &ids, &ids, &mut |key| clean_one(ctx, key));
}

/// A task and the retry ancestors that may own its checkout, whose clean locks a retry takes.
pub fn retry_lock_ids(ctx: &Ctx, task_id: &str) -> Vec<String> {
    let mut ids = std::collections::BTreeSet::from([task_id.to_owned()]);
    if let Ok(mut store) = TaskStore::open(&ctx.pacer_home) {
        let mut seen = std::collections::HashSet::new();
        let mut next = store.read(task_id).ok().flatten();
        while let Some(task) = next {
            if !seen.insert(id(&task).to_owned()) {
                break;
            }
            ids.insert(id(&task).to_owned());
            next = task
                .get("retryOf")
                .and_then(Value::as_str)
                .and_then(|parent| store.read(parent).ok().flatten());
        }
    }
    ids.into_iter().collect()
}

/// Runs `f` holding the `clean-<id>` lock of every id, taken in sorted order (R37: a retry or a
/// resumed turn reuses a worktree a sweep could otherwise delete). `Err` when a lock times out.
pub fn with_clean_locks<T>(ctx: &Ctx, ids: &[String], f: impl FnOnce() -> T) -> Result<T, String> {
    let mut sorted = ids.to_vec();
    sorted.sort();
    sorted.dedup();
    nest(ctx, &sorted, Box::new(f))
}

fn nest<'a, T>(ctx: &Ctx, ids: &[String], f: Box<dyn FnOnce() -> T + 'a>) -> Result<T, String> {
    match ids.split_first() {
        None => Ok(f()),
        Some((first, rest)) => with_lock(
            ctx,
            &format!("clean-{first}"),
            LockOptions::default(),
            || nest(ctx, rest, f),
        )
        .map_err(|error| error.to_string())?,
    }
}

fn lock_all(ctx: &Ctx, locks: &[String], keys: &[String], each: &mut dyn FnMut(&str)) {
    let Some((first, rest)) = locks.split_first() else {
        keys.iter().for_each(|key| each(key));
        return;
    };
    let held = with_lock(
        ctx,
        &format!("clean-{first}"),
        LockOptions::default(),
        || lock_all(ctx, rest, keys, each),
    );
    if let Err(error) = held {
        record_error(ctx, first, &error.to_string());
    }
}

fn clean_one(ctx: &Ctx, key: &str) {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return;
    };
    let Ok(Some(task)) = store.read(key) else {
        return;
    };
    let has_worktree = truthy(task.get("run"))
        || truthy(task.get("worktree"))
        || truthy(task.pointer("/result/worktree"));
    if !cleanable(&task) || !has_worktree {
        return;
    }
    match clean_task_locked(ctx, key, CleanOpts::default()) {
        Ok(result) => {
            for kept in result.kept {
                // The caller of a bounded clean writes the timeout line, once.
                if kept.reason == crate::bounded::TIMED_OUT {
                    continue;
                }
                if let Ok(Some(current)) = store.read(key) {
                    task_activity(ctx, &current, format!("Kept worktree: {}", kept.reason));
                }
            }
        }
        Err(error) => record_error(ctx, key, &error),
    }
}

/// The hourly and start-up sweep; disabled together with lifecycle cleanup.
pub fn auto_clean_sweep(ctx: &Ctx, stop: &dyn Fn() -> bool) -> Result<Option<CleanResult>, String> {
    if !auto_clean_enabled(ctx)? {
        return Ok(None);
    }
    let swept = clean_until(ctx, CleanOpts::default(), stop);
    // Settled tasks that are not yet reviewed: build output, clean worktrees and old run logs
    // (`src/tasks/settle.ts`, #1538).
    crate::settle::settle_sweep(ctx, stop);
    let (days, max) = pacer_config::execution::run_log_limits(&ctx.pacer_home);
    crate::settle::prune_run_logs(ctx, days, max);
    Ok(Some(swept))
}
