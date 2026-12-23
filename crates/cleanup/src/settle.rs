//! Disk release when a task settles, before any review (`src/tasks/settle.ts`, #1538): build
//! output, then the worktree itself when nothing in it is uncommitted, and, on the hourly sweep,
//! old run logs.
//!
//! A settled task's worktree used to keep its Rust `target/` and `node_modules` until a verdict,
//! and an unreviewed task kept them forever. Both are rebuildable and git-ignored, so they go as
//! soon as the task reaches a final state. A clean worktree goes too: its commits stay on the
//! `pacer/<task-id>` branch, the review diff is saved first, and a retry restores the checkout
//! from that branch.
//!
//! Deletion rules are the sweep's: only this task's own verified worktree is touched, only
//! git-ignored build output with no tracked file in it is deleted, and nothing is followed through
//! a symlink.
use crate::{
    auto::{auto_clean_enabled, task_activity},
    chain::{id, review_holds, truthy},
    messages::kept_for_messages,
    root::{Verified, verified_task_worktree_root},
    runs::{clean_task_runs, has_disposable_runs},
};
use pacer_foundation::{
    Ctx,
    lock::{LockOptions, with_lock},
};
use pacer_repos::{RunOut, remove_task_worktree, run, run_with_input, task_worktrees_dir};
use pacer_store::{TaskFilter, TaskStore, settled_at};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// States after which the task's executor no longer uses its worktree. `needs_input` is excluded:
/// its answer resumes there.
pub const FINAL_STATES: [&str; 5] = ["done", "partial", "failed", "limit", "stopped"];
const ACTIVE_STATES: [&str; 3] = ["queued", "running", "needs_input"];
const DAY_S: f64 = 86_400.0;
/// Build output is looked for this many directory levels below the worktree root (for example
/// `desktop/src-tauri/target`).
const MAX_DEPTH: usize = 4;
const GIT: Duration = Duration::from_secs(30);
const UNCOMMITTED: &str = "uncommitted, untracked or ignored files";

/// What settling one task released.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettleResult {
    pub build_output: Vec<String>,
    pub worktree_removed: bool,
    pub branch: Option<String>,
    pub kept: Option<String>,
}

fn cargo_target(dir: &Path) -> bool {
    dir.join("CACHEDIR.TAG").exists() || dir.join(".rustc_info.json").exists()
}

/// Directories named `target` (cargo output) or `node_modules` under `root`, never following
/// symlinks or entering `.git`.
pub fn find_build_output(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name == ".git" {
                continue;
            }
            let path = entry.path();
            if name == "node_modules" || (name == "target" && cargo_target(&path)) {
                found.push(path);
            } else if depth < MAX_DEPTH {
                walk(&path, depth + 1, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, 1, &mut found);
    // The directory order is the filesystem's; a stable one keeps the activity line the same.
    found.sort();
    found
}

fn git_error(what: &str, out: &RunOut) -> String {
    let stderr = out.stderr.trim();
    if stderr.is_empty() {
        format!("{what} failed: exit {}", out.code)
    } else {
        format!("{what} failed: {stderr}")
    }
}

/// Deletes build output in a worktree. Only directories git ignores and that hold no tracked file
/// are deleted. Returns the deleted paths, relative to the worktree, and any failure.
pub fn release_build_output(worktree: &Path) -> (Vec<String>, Option<String>) {
    let found: Vec<String> = find_build_output(worktree)
        .iter()
        .filter_map(|p| p.strip_prefix(worktree).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if found.is_empty() {
        return (Vec::new(), None);
    }
    let wt = worktree.to_string_lossy();
    // -z and literal pathspecs keep unusual folder names intact.
    let stdin: String = found.iter().map(|p| format!("{p}\0")).collect();
    let ignored = run_with_input(
        &["git", "-C", &wt, "check-ignore", "-z", "--stdin"],
        None,
        Some(&stdin),
        GIT,
    );
    // check-ignore exits 1 when nothing is ignored.
    if ignored.code != 0 && ignored.code != 1 {
        return (Vec::new(), Some(git_error("git check-ignore", &ignored)));
    }
    let ignored_set: Vec<&str> = ignored
        .stdout
        .split('\0')
        .filter(|s| !s.is_empty())
        .collect();
    let candidates: Vec<&String> = found
        .iter()
        .filter(|p| ignored_set.contains(&p.as_str()))
        .collect();
    if candidates.is_empty() {
        return (Vec::new(), None);
    }
    let mut argv = vec![
        "git",
        "--literal-pathspecs",
        "-C",
        &wt,
        "ls-files",
        "-z",
        "--",
    ];
    argv.extend(candidates.iter().map(|p| p.as_str()));
    let tracked = run(&argv, None, GIT);
    if tracked.code != 0 {
        return (Vec::new(), Some(git_error("git ls-files", &tracked)));
    }
    let tracked_files: Vec<&str> = tracked
        .stdout
        .split('\0')
        .filter(|s| !s.is_empty())
        .collect();
    let mut removed = Vec::new();
    for rel in candidates {
        if tracked_files
            .iter()
            .any(|f| f == rel || f.starts_with(&format!("{rel}/")))
        {
            continue;
        }
        let path = worktree.join(rel);
        let outcome = match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => continue,
            Ok(_) => fs::remove_dir_all(&path),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(()) => removed.push(rel.clone()),
            Err(e) => return (removed, Some(format!("could not delete {rel}: {e}"))),
        }
    }
    (removed, None)
}

/// Files git status would show, including untracked and ignored ones whatever the user's status
/// settings; `None` when git fails. `git worktree remove` deletes ignored files, so anything left
/// after build output is deleted keeps the worktree (an ignored `.env` or notes file is work too).
fn leftover_files(worktree: &Path) -> Option<Vec<String>> {
    let out = run(
        &[
            "git",
            "-C",
            &worktree.to_string_lossy(),
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
        ],
        None,
        GIT,
    );
    (out.code == 0).then(|| {
        out.stdout
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// An added agent, or the checks of `task` or another after one, hold `path`. Reservations that cannot
/// be read hold everything: nothing is deleted on a guess.
pub(crate) fn agents_hold(ctx: &Ctx, task: Option<&str>, path: &Path) -> bool {
    use pacer_sessions::agents::{agent_workspace_busy, pending_agent_checks};
    pending_agent_checks(ctx).map_or(true, |checks| {
        checks.iter().any(|c| Some(c.task.as_str()) == task)
    }) || agent_workspace_busy(ctx, path, None).unwrap_or(true)
}

fn state(t: &Value) -> &str {
    t.get("state").and_then(Value::as_str).unwrap_or("")
}

fn text<'a>(t: &'a Value, pointer: &str) -> Option<&'a str> {
    t.pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn real(path: &str) -> String {
    pacer_repos::cached_path(path).real
}

/// Tasks whose recorded paths hold a worktree: queued, running and waiting tasks, and settled tasks
/// still waiting for a verdict (a child task delegated from inside the worktree, for example).
/// Read once per sweep.
pub fn path_holders(store: &mut TaskStore) -> Vec<Value> {
    store
        .list(&TaskFilter::default())
        .unwrap_or_default()
        .into_iter()
        .filter(|t| {
            ACTIVE_STATES.contains(&state(t))
                || !(truthy(t.get("review"))
                    || truthy(t.get("dismissed"))
                    || truthy(t.get("resolved")))
        })
        .collect()
}

/// Another holder uses this path. Retries of `t` are not counted: settling `t` covers the checkout
/// they reused.
fn used_by_other_task(t: &Value, path: &str, holders: &[Value]) -> bool {
    let by_id = |wanted: &str| holders.iter().find(|h| id(h) == wanted);
    let retries = |other: &Value| {
        if ACTIVE_STATES.contains(&state(other)) {
            return false;
        }
        let mut next = other.get("retryOf").and_then(Value::as_str);
        for _ in 0..50 {
            let Some(current) = next.filter(|s| !s.is_empty()) else {
                break;
            };
            if current == id(t) {
                return true;
            }
            next = by_id(current)
                .and_then(|h| h.get("retryOf"))
                .and_then(Value::as_str);
        }
        false
    };
    let b = real(path);
    holders.iter().any(|other| {
        id(other) != id(t)
            && !retries(other)
            && [
                other.get("worktree"),
                other.pointer("/result/worktree"),
                other.pointer("/run/workdir"),
                other.pointer("/brief/repo"),
            ]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|p| !p.is_empty())
            .any(|p| {
                let a = real(p);
                a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
            })
    })
}

/// The local pacer worktree a settled task ran in, or `None`. A run record names it; an attempt
/// that ended on a limit or an unresponsive executor clears the run, and then the task's recorded
/// worktree does. Either path is only used after `verified_task_worktree_root` confirms it is this
/// task's own folder under `<pacerHome>/worktrees`.
pub fn settled_worktree(t: &Value) -> Option<String> {
    if truthy(t.get("run")) {
        let local = t.pointer("/run/mode").and_then(Value::as_str) == Some("new")
            && !truthy(t.pointer("/run/host"));
        return local
            .then(|| text(t, "/run/workdir").map(str::to_owned))
            .flatten();
    }
    // A remote run reports "<host>:<path>"; its checkout is the host's to clean.
    if let Some(reported) = text(t, "/result/worktree")
        && !reported.starts_with('/')
    {
        return None;
    }
    text(t, "/worktree")
        .filter(|w| w.starts_with('/'))
        .map(str::to_owned)
}

/// Releases one settled task's disk under its clean lock and the agent-session lock (as cleanup
/// takes them).
pub fn settle_task(
    ctx: &Ctx,
    task_id: &str,
    holders: Option<&[Value]>,
) -> Result<Option<SettleResult>, String> {
    let sessions = LockOptions {
        timeout: Duration::from_secs(20),
        stale: Duration::from_secs(600),
    };
    with_lock(
        ctx,
        &format!("clean-{task_id}"),
        LockOptions::default(),
        || {
            with_lock(ctx, "agent-sessions", sessions, || {
                settle_task_locked(ctx, task_id, holders)
            })
            .map_err(|e| e.to_string())?
        },
    )
    .map_err(|e| e.to_string())?
}

fn settle_task_locked(
    ctx: &Ctx,
    task_id: &str,
    holders: Option<&[Value]>,
) -> Result<Option<SettleResult>, String> {
    let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| e.to_string())?;
    let Some(t) = store.read(task_id).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    // A takeover that is claimed or driving owns the checkout: its PTY starts in it.
    if matches!(
        t.pointer("/takeover/state").and_then(Value::as_str),
        Some("starting" | "driving" | "handing_back")
    ) {
        return Ok(None);
    }
    let Some(wt) = FINAL_STATES
        .contains(&state(&t))
        .then(|| settled_worktree(&t))
        .flatten()
    else {
        return Ok(None);
    };
    if let Some(retry) = t
        .get("retriedBy")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let retry_state = store
            .read(retry)
            .ok()
            .flatten()
            .and_then(|r| r.get("state").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| "done".to_owned());
        if ACTIVE_STATES.contains(&retry_state.as_str()) {
            return Ok(None);
        }
    }
    let worktrees = task_worktrees_dir(&ctx.pacer_home);
    let own =
        match verified_task_worktree_root(&worktrees, id(&t), &wt).map_err(|e| e.to_string())? {
            Verified::Own(own) if own.exists => own,
            _ => return Ok(None),
        };
    let root = own.path;
    let owned_holders;
    let holders = match holders {
        Some(holders) => holders,
        None => {
            owned_holders = path_holders(&mut store);
            &owned_holders
        }
    };
    if agents_hold(ctx, Some(id(&t)), &root)
        || used_by_other_task(&t, &root.to_string_lossy(), holders)
    {
        return Ok(None);
    }
    let (build_output, error) = release_build_output(&root);
    let mut result = SettleResult {
        build_output,
        ..SettleResult::default()
    };
    if let Some(error) = error {
        result.kept = Some(error);
        return Ok(Some(result));
    }
    let held = if review_holds(ctx, &t) {
        Some("a review is in progress".to_owned())
    } else {
        kept_for_messages(ctx, &mut store, &t)
    };
    if let Some(held) = held {
        result.kept = Some(held);
        return Ok(Some(result));
    }
    let keep = |mut result: SettleResult, why: String| {
        result.kept = Some(why);
        Ok(Some(result))
    };
    let Some(top) = text(&t, "/brief/repo").and_then(|r| fs::canonicalize(r).ok()) else {
        return keep(result, "source repository is missing".to_owned());
    };
    let root_text = root.to_string_lossy().into_owned();
    match leftover_files(&root) {
        None => return keep(result, "git status failed".to_owned()),
        Some(left) if !left.is_empty() => return keep(result, UNCOMMITTED.to_owned()),
        Some(_) => {}
    }
    // Commits on a detached HEAD belong to no branch and would be lost with the checkout.
    let head = run(
        &[
            "git",
            "-C",
            &root_text,
            "symbolic-ref",
            "--quiet",
            "--short",
            "HEAD",
        ],
        None,
        Duration::from_secs(10),
    );
    if head.code != 0 {
        return keep(result, "HEAD is detached".to_owned());
    }
    // The review diff must outlive the checkout; without it the worktree stays.
    if let Err(e) =
        pacer_task_files::persist_task_diff(&ctx.pacer_home, &t, &pacer_task_files::CommandGit)
    {
        return keep(result, format!("could not save the review diff: {e}"));
    }
    if let Err(why) = remove_task_worktree(&top.to_string_lossy(), &root_text, false) {
        return keep(result, why);
    }
    result.worktree_removed = true;
    result.branch = Some(head.stdout.trim().to_owned());
    Ok(Some(result))
}

fn describe(r: &SettleResult, report_kept: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if !r.build_output.is_empty() {
        parts.push(format!(
            "deleted build output ({})",
            r.build_output.join(", ")
        ));
    }
    if r.worktree_removed {
        parts.push(format!(
            "removed the clean worktree; branch {} keeps its commits",
            r.branch.as_deref().unwrap_or("")
        ));
    } else if let Some(kept) = &r.kept
        && (report_kept || !parts.is_empty())
    {
        parts.push(format!("kept the worktree: {kept}"));
    }
    (!parts.is_empty()).then(|| format!("Settled: {}", parts.join("; ")))
}

/// Saves the review diff of a settled task whose checkout is still there (`persistTaskDiff`, which
/// the TypeScript runner calls as it records the result), so a later verdict that removes the
/// worktree keeps the evidence. Best effort.
pub fn save_review_diff(ctx: &Ctx, task_id: &str) {
    let Some(task) = TaskStore::open(&ctx.pacer_home)
        .ok()
        .and_then(|mut store| store.read(task_id).ok().flatten())
    else {
        return;
    };
    if FINAL_STATES.contains(&state(&task))
        && settled_worktree(&task).is_some_and(|wt| Path::new(&wt).exists())
    {
        let _ = pacer_task_files::persist_task_diff(
            &ctx.pacer_home,
            &task,
            &pacer_task_files::CommandGit,
        );
    }
}

/// Called when a task reaches a final state, and by the sweep. Settles the task and the retry
/// ancestors whose checkout it reused. Disabled together with `execution.auto_clean`. Records what
/// it did in task activity. `report_kept` says whether a worktree that stays is reported (the
/// runner reports why once; the hourly sweep only reports what it deleted).
pub fn auto_settle_task(ctx: &Ctx, task_id: &str, holders: Option<&[Value]>, report_kept: bool) {
    if !auto_clean_enabled(ctx).unwrap_or(false) {
        return;
    }
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    let mut next = store.read(task_id).ok().flatten();
    while let Some(t) = next {
        if !seen.insert(id(&t).to_owned()) {
            break;
        }
        match settle_task(ctx, id(&t), holders) {
            Ok(Some(result)) => {
                if let Some(line) = describe(&result, report_kept) {
                    let current = store
                        .read(id(&t))
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| t.clone());
                    task_activity(ctx, &current, line);
                }
            }
            Ok(None) => {}
            Err(error) => task_activity(ctx, &t, format!("Settle cleanup failed: {error}")),
        }
        next = t
            .get("retryOf")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .and_then(|parent| store.read(parent).ok().flatten());
    }
}

/// Settles every final local task that still has a worktree. Stops between tasks once `stop` says
/// so (the service is shutting down).
pub fn settle_sweep(ctx: &Ctx, stop: &dyn Fn() -> bool) {
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return;
    };
    let Ok(mut tasks) = store.list(&TaskFilter {
        states: Some(&FINAL_STATES),
        ..Default::default()
    }) else {
        return;
    };
    // Newest first, as the TypeScript pages walk them.
    tasks.sort_by(|a, b| id(b).cmp(id(a)));
    let mut holders: Option<Vec<Value>> = None;
    for t in &tasks {
        if stop() {
            return;
        }
        if !settled_worktree(t).is_some_and(|wt| Path::new(&wt).exists()) {
            continue;
        }
        let held = holders.get_or_insert_with(|| path_holders(&mut store));
        auto_settle_task(ctx, id(t), Some(held), false);
    }
}

/// Days a settled task keeps its run logs when `execution.run_log_days` is unset.
pub const DEFAULT_RUN_LOG_DAYS: u64 = 7;
/// Settled tasks whose run logs are kept when `execution.run_log_max` is unset.
pub const DEFAULT_RUN_LOG_MAX: u64 = 200;

/// `runLogLimits`: `(run_log_days, run_log_max)` from the active strategy. A missing or unreadable
/// strategy, or an `execution` section TypeScript's `validateExecution` refuses (a value that is
/// not an integer in `0..=3650` days or `0..=100000` tasks), gives both defaults.
pub fn run_log_limits(home: &std::path::Path) -> (u64, u64) {
    let defaults = (DEFAULT_RUN_LOG_DAYS, DEFAULT_RUN_LOG_MAX);
    let Ok(strategy) = pacer_config::strategy::load_strategy(home) else {
        return defaults;
    };
    let limit = |key: &str, max: f64, default: u64| -> Option<u64> {
        match strategy.pointer(&format!("/execution/{key}")) {
            None | Some(Value::Null) => Some(default),
            Some(v) => v
                .as_f64()
                .filter(|n| n.fract() == 0.0 && (0.0..=max).contains(n))
                .map(|n| n as u64),
        }
    };
    match (
        limit("run_log_days", 3650.0, DEFAULT_RUN_LOG_DAYS),
        limit("run_log_max", 100_000.0, DEFAULT_RUN_LOG_MAX),
    ) {
        (Some(days), Some(max)) => (days, max),
        _ => defaults,
    }
}

/// Prunes run logs under `<pacerHome>/runs` of settled tasks: those settled more than `days` ago,
/// and all but the `max` most recently settled. Each attempt's saved review diff (`diff.json`)
/// stays. Queued, running and waiting tasks, tasks under review and folders that are not a task's
/// keep everything. `0` turns a limit off. Returns the pruned task ids.
pub fn prune_run_logs(ctx: &Ctx, days: u64, max: u64) -> Vec<String> {
    let root = ctx.pacer_home.join("runs");
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let Ok(mut store) = TaskStore::open(&ctx.pacer_home) else {
        return Vec::new();
    };
    let mut settled: Vec<(f64, Value)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) || name.starts_with('.') {
            continue;
        }
        // Other folders live here too (assistant turns, planner resumes); only a task's own folder is pruned.
        if let Ok(Some(task)) = store.read(&name)
            && FINAL_STATES.contains(&state(&task))
        {
            settled.push((settled_at(&task), task));
        }
    }
    settled.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut pruned = Vec::new();
    for (index, (at, task)) in settled.iter().enumerate() {
        let old = days > 0 && *at < ctx.now - days as f64 * DAY_S;
        let over = max > 0 && index as u64 >= max;
        if !old && !over {
            continue;
        }
        if review_holds(ctx, task) || !has_disposable_runs(&ctx.pacer_home, id(task)) {
            continue;
        }
        // Retried on the next sweep when it fails.
        if clean_task_runs(&ctx.pacer_home, id(task)).is_ok() {
            pruned.push(id(task).to_owned());
        }
    }
    pruned
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod agent_tests {
    use super::*;

    #[test]
    fn reservations_that_cannot_be_read_hold_every_checkout() {
        let home = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            home.path().into(),
            home.path().into(),
            Default::default(),
            1.0,
        );
        let path = home.path().join("tree");
        // No database: no agents.
        assert!(!agents_hold(&ctx, Some("t"), &path));
        let mut store = TaskStore::open(home.path()).unwrap();
        let db = store.connection().unwrap();
        db.execute_batch("CREATE TABLE agent_sessions(id TEXT PRIMARY KEY, record TEXT)")
            .unwrap();
        assert!(!agents_hold(&ctx, Some("t"), &path));
        db.execute("INSERT INTO agent_sessions VALUES ('a', '{')", [])
            .unwrap();
        assert!(agents_hold(&ctx, Some("t"), &path));
        assert!(agents_hold(&ctx, None, &path));
    }
}
