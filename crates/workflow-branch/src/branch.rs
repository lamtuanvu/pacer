//! Run branches and merge serialization, ported from `workflow/branch.ts`.
//! The merge lock covers git and the verdict write, in that order.
use crate::model::RunRow;
use crate::ports::Store;

use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
    lock::{LockOptions, with_lock},
};
use pacer_workflow::defs::internal;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

fn error(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message.into())
}
fn unavailable(message: impl Into<String>) -> CoreError {
    error(Code::Unavailable, message)
}
pub fn is_sha(value: &str) -> bool {
    (40..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Generated children share the parent's branch. Cycles are invalid stored state.
pub fn owner<S: Store>(db: &Connection, run: &RunRow) -> Result<RunRow, CoreError> {
    let mut run = run.clone();
    let mut seen = std::collections::HashSet::new();
    while run.branch.is_none() {
        let Some(parent) = run.parent_run_id.clone() else {
            break;
        };
        let parent = S::require_run(db, &parent)?;
        let generated = if let Some(step) = run.parent_step.as_ref() {
            S::load_def(db, &parent)?.is_some_and(|def| {
                matches!(
                    def.steps.get(step),
                    Some(pacer_workflow::schema::StepDef::Generate(_))
                )
            })
        } else {
            false
        };
        if !generated {
            break;
        }
        if !seen.insert(run.id.clone()) {
            return Err(internal("run parent cycle"));
        }
        run = parent;
    }
    Ok(run)
}

pub fn run_branch_name(id: &str) -> String {
    format!("pacer/run-{}", id.strip_prefix("run_").unwrap_or(id))
}

pub fn with_merge_lock<T>(
    ctx: &Ctx,
    id: &str,
    body: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    with_merge_lock_timeout(ctx, id, Duration::from_secs(150), body)
}

pub fn with_merge_lock_timeout<T>(
    ctx: &Ctx,
    id: &str,
    timeout: Duration,
    body: impl FnOnce() -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let name: String = format!("run-merge-{id}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || ".-_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    with_lock(
        ctx,
        &name,
        LockOptions {
            timeout,
            stale: Duration::from_secs(540),
        },
        || crate::branch_git::under_lock(&name, body),
    )
    .map_err(|e| match e {
        pacer_foundation::lock::LockError::Timeout(_) => {
            unavailable(format!("merge lock timed out for {id}"))
        }
        other => internal(other),
    })?
}

pub fn git(
    ctx: &Ctx,
    top: &str,
    args: &[&str],
    seconds: u64,
) -> Result<crate::branch_git::Output, CoreError> {
    crate::branch_git::run(ctx, top, args, Duration::from_secs(seconds))
}
fn checked(ctx: &Ctx, top: &str, args: &[&str], seconds: u64) -> Result<String, CoreError> {
    let out = git(ctx, top, args, seconds)?;
    if out.code != 0 {
        return Err(unavailable(format!(
            "git failed: {}",
            crate::branch_git::clean(&out.stderr)
        )));
    }
    Ok(out.stdout.trim().to_owned())
}
fn repo_top(ctx: &Ctx, repo: &str) -> Result<String, CoreError> {
    checked(ctx, repo, &["rev-parse", "--show-toplevel"], 10)
}

fn ensure_unlocked<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
) -> Result<RunRow, CoreError> {
    let live = S::require_run(db, &run.id)?;
    if live.branch.is_some() && live.base_ref.is_some() && live.base_sha.is_some() {
        return Ok(live);
    }
    let top = repo_top(ctx, &live.repo)?;
    let head = checked(ctx, &top, &["rev-parse", "--abbrev-ref", "HEAD"], 10)?;
    if head.is_empty() || head == "HEAD" {
        return Err(error(
            Code::InvalidInput,
            "run branch base cannot be a detached HEAD; set execution.baseBranch",
        ));
    }
    let configured = pacer_config::strategy::load_strategy(&ctx.pacer_home)
        .ok()
        .and_then(|s| {
            s.pointer("/execution/base_branch")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let base = configured
        .as_deref()
        .filter(|base| *base != "HEAD")
        .unwrap_or(&head);
    let sha = checked(
        ctx,
        &top,
        &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        10,
    )?;
    if !is_sha(&sha) {
        return Err(unavailable("cannot resolve run branch base"));
    }
    let branch = run_branch_name(&live.id);
    if !local_branch(ctx, &top, &branch)? {
        let created = git(ctx, &top, &["branch", &branch, &sha], 10)?;
        if created.code != 0 && !local_branch(ctx, &top, &branch)? {
            return Err(unavailable("cannot create run branch"));
        }
    }
    db.execute("UPDATE workflow_runs SET branch = ?, base_ref = ?, base_sha = ? WHERE id = ? AND (branch IS NULL OR branch = '')", params![branch, base, sha, live.id]).map_err(internal)?;
    S::require_run(db, &live.id)
}

pub fn ensure_run_branch<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
) -> Result<RunRow, CoreError> {
    #[cfg(feature = "test-seams")]
    if ctx.pacer_home.join(".test-owner-setup-failure").is_file() {
        return Err(unavailable("transient owner setup failure"));
    }
    let run = owner::<S>(db, run)?;
    with_merge_lock(ctx, &run.id, || ensure_unlocked::<S>(ctx, db, &run))
}

pub fn integration_path(ctx: &Ctx, top: &str, id: &str) -> PathBuf {
    pacer_repos::task_worktree_path(&ctx.pacer_home, top, &format!("run-{id}"))
}

pub fn integration_under_lock<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
) -> Result<PathBuf, CoreError> {
    let run = ensure_unlocked::<S>(ctx, db, run)?;
    let top = repo_top(ctx, &run.repo)?;
    let path = integration_path(ctx, &top, &run.id);
    if path.exists() {
        return Ok(path);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(internal)?;
    }
    let name = path.to_string_lossy();
    let branch = run
        .branch
        .as_deref()
        .ok_or_else(|| internal("run branch missing"))?;
    let mut added = git(ctx, &top, &["worktree", "add", "-q", &name, branch], 60)?;
    if added.code != 0 && !path.exists() {
        git(ctx, &top, &["worktree", "prune"], 30)?;
        added = git(ctx, &top, &["worktree", "add", "-q", &name, branch], 60)?;
    }
    if added.code != 0 && !path.exists() {
        return Err(unavailable(format!(
            "cannot create integration worktree: {}",
            crate::branch_git::clean(&added.stderr)
        )));
    }
    Ok(path)
}

fn local_branch(ctx: &Ctx, top: &str, branch: &str) -> Result<bool, CoreError> {
    match git(
        ctx,
        top,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
        5,
    )?
    .code
    {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(unavailable(format!("cannot resolve task branch {branch}"))),
    }
}
fn ancestor(ctx: &Ctx, top: &str, source: &str, branch: &str) -> Result<bool, CoreError> {
    Ok(git(
        ctx,
        top,
        &["merge-base", "--is-ancestor", source, branch],
        10,
    )?
    .code
        == 0)
}

pub fn task_run<S: Store>(db: &Connection, task_id: &str) -> Result<Option<RunRow>, CoreError> {
    let mut id = task_id.to_owned();
    let mut seen = std::collections::HashSet::new();
    while seen.insert(id.clone()) {
        if let Some(step) = S::step_by_task(db, &id)? {
            return owner::<S>(db, &S::require_run(db, &step.key.run_id)?).map(Some);
        }
        let Some(task) = S::read_task(db, &id)? else {
            break;
        };
        let Some(prior) = task["retryOf"].as_str() else {
            break;
        };
        id = prior.to_owned();
    }
    for run in S::list_runs(db, None)? {
        if conflicts(&run)
            .iter()
            .any(|e| e["resolutionTaskId"] == task_id)
        {
            return Ok(Some(run));
        }
    }
    Ok(None)
}
pub(crate) fn conflicts(run: &RunRow) -> Vec<Value> {
    run.conflict
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
        .unwrap_or_default()
}
pub(crate) fn set_conflicts(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
    entries: &[Value],
) -> Result<(), CoreError> {
    let raw = (!entries.is_empty()).then(|| json!(entries).to_string());
    db.execute(
        "UPDATE workflow_runs SET conflict = ?, meaningful_at = ? WHERE id = ?",
        params![raw, ctx.now, id],
    )
    .map_err(internal)?;
    Ok(())
}

pub(crate) fn clear_resolved<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
    top: &str,
    task: &str,
) -> Result<(), CoreError> {
    let live = S::require_run(db, &run.id)?;
    let mut kept = vec![];
    let mut dropped = vec![];
    for e in conflicts(&live) {
        let related = e["taskId"] == task
            || e["resolutionTaskId"] == task
            || e["branch"] == format!("pacer/{task}");
        if related
            && ancestor(
                ctx,
                top,
                e["branch"].as_str().unwrap_or(""),
                live.branch.as_deref().unwrap_or(""),
            )?
        {
            dropped.push(e);
        } else {
            kept.push(e);
        }
    }
    if !dropped.is_empty() {
        set_conflicts(ctx, db, &live.id, &kept)?;
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        for e in dropped {
            if let Some(id) = e["resolutionTaskId"].as_str().filter(|id| *id != task)
                && let Some(t) = store.read(id).map_err(internal)?
                && t["review"].is_null()
                && t["dismissed"] != true
            {
                store
                    .update_current(id, ctx.now, |t| {
                        t["dismissed"] = json!(true);
                        if t["state"] == "needs_input" {
                            t["state"] = json!("stopped");
                        }
                        Ok(())
                    })
                    .map_err(internal)?;
            }
        }
    }
    Ok(())
}

/// Returns the conflicting paths, or `None` after a clean merge. Never leaves MERGE_HEAD.
pub(crate) fn merge<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
    source: &str,
    message: &str,
) -> Result<Option<String>, CoreError> {
    let wt = integration_under_lock::<S>(ctx, db, run)?;
    let wt = wt.to_string_lossy();
    if git(ctx, &wt, &["rev-parse", "--verify", "MERGE_HEAD"], 5)?.code == 0 {
        checked(ctx, &wt, &["merge", "--abort"], 30)?;
    }
    let out = git(
        ctx,
        &wt,
        &[
            "-c",
            "user.email=pacer@localhost",
            "-c",
            "user.name=pacer",
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--no-ff",
            "--no-edit",
            "-m",
            message,
            source,
        ],
        60,
    )?;
    if out.code == 0 {
        return Ok(None);
    }
    let conflicted = format!("{}{}", out.stdout, out.stderr)
        .to_uppercase()
        .contains("CONFLICT")
        || git(ctx, &wt, &["rev-parse", "--verify", "MERGE_HEAD"], 5)?.code == 0;
    if !conflicted {
        return Err(unavailable(format!(
            "merge failed: {}",
            crate::branch_git::clean(&out.stderr)
        )));
    }
    let files = git(ctx, &wt, &["diff", "--name-only", "--diff-filter=U"], 15)?.stdout;
    checked(ctx, &wt, &["merge", "--abort"], 30)?;
    Ok(Some(files))
}

pub(crate) fn conflict_task<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
    task: &Value,
    source: &str,
    files: &str,
) -> Result<String, CoreError> {
    let task_id = task["id"].as_str().unwrap_or("");
    if task_id.starts_with("base:") || task_id.starts_with("child:") {
        for entry in conflicts(&S::require_run(db, &run.id)?) {
            if entry["taskId"] == task_id
                && entry["branch"] == source
                && let Some(id) = entry["resolutionTaskId"].as_str()
                && let Some(record) = S::read_task(db, id)?
                && record["review"].is_null()
                && record["dismissed"] != true
            {
                return Ok(id.into());
            }
        }
        // A moving base/child replaces its previous conflict record; a repeated tip
        // above reuses the open record. Task conflicts below stay keyed by branch too.
        let live = S::require_run(db, &run.id)?;
        let (old, kept): (Vec<_>, Vec<_>) = conflicts(&live)
            .into_iter()
            .partition(|e| e["taskId"] == task_id);
        if !old.is_empty() {
            set_conflicts(ctx, db, &run.id, &kept)?;
            let mut records = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            for entry in old {
                if let Some(id) = entry["resolutionTaskId"].as_str()
                    && let Some(record) = records.read(id).map_err(internal)?
                    && record["review"].is_null()
                    && record["dismissed"] != true
                {
                    records
                        .update_current(id, ctx.now, |t| {
                            t["dismissed"] = json!(true);
                            if t["state"] == "needs_input" {
                                t["state"] = json!("stopped");
                            }
                            Ok(())
                        })
                        .map_err(internal)?;
                }
            }
        }
    }
    let mut attempt = 1;
    let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
    let record = loop {
        let request = format!(
            "wfconflict:{}:{}:{}:{attempt}",
            run.id, task_id, task["rev"]
        );
        match S::task_by_request_id(db, &request)? {
            Some(prior) if prior["review"].is_null() && prior["dismissed"] != true => break prior,
            Some(_) => {
                attempt += 1;
            }
            None => {
                let id = S::new_task_id(ctx)?;
                let files: String = files.chars().take(4096).collect();
                let nonce = uuid::Uuid::new_v4().simple().to_string();
                let preamble = pacer_workflow::template::data_preamble(&nonce);
                let held = S::step_by_task(db, task_id)?;
                let title = if let Some(base) = task_id.strip_prefix("base:") {
                    format!("Merge conflict: update from {base}")
                } else if task_id.starts_with("child:") {
                    "Merge conflict: sub-workflow changes".into()
                } else if let Some(row) = held {
                    format!(
                        "Merge conflict: step \"{}{}\"",
                        row.key.step_id,
                        row.branch().map(|b| format!("/{b}")).unwrap_or_default()
                    )
                } else {
                    "Merge conflict: task changes".into()
                };
                let title: String = title.chars().take(60).collect();
                let mut record = json!({"id": id, "rev": 1, "createdAt": ctx.now, "title": title, "kind": "debug", "state": "needs_input", "requestedExecutor": null, "timeoutS": 3600, "attempts": [], "requestId": request,
                    "brief": {"repo": run.repo, "base": run.branch, "goal": format!("Manual conflict resolution record for run {} (person or orchestrator; no executor runs this task).\nRun branch: {}. Conflicting branch: {source}.\n{preamble}\n--- data {nonce} conflicting-paths ---\n{files}\n--- end data {nonce} ---\nMerge the run branch into the task branch, resolve and commit, then accept {task_id}. For a base conflict, create pacer/{id} from the run branch, merge {source}, resolve and commit, then accept {id}.", run.id, run.branch.as_deref().unwrap_or(""))}});
                record["state"] = json!("queued");
                store.create(&record, ctx.now).map_err(internal)?;
                store
                    .transition(&id, 1, ctx.now, pacer_store::Transition::StepAsk, |t| {
                        t["state"] = json!("needs_input");
                    })
                    .map_err(internal)?;
                break store
                    .read(&id)
                    .map_err(internal)?
                    .ok_or_else(|| internal("conflict task vanished"))?;
            }
        }
    };
    let resolution = record["id"]
        .as_str()
        .ok_or_else(|| internal("conflict task missing id"))?
        .to_owned();
    S::immediate(db, |tx| {
        let live = S::require_run(tx, &run.id)?;
        let mut entries = conflicts(&live);
        entries.retain(|e| !(e["taskId"] == task_id && e["branch"] == source));
        let held = S::step_by_task(tx, task_id)?;
        entries.push(json!({"taskId": task_id, "branch": source, "resolutionTaskId": resolution, "live": held.as_ref().is_some_and(|s| matches!(s.status.as_str(), "running" | "waiting"))}));
        set_conflicts(ctx, tx, &run.id, &entries)?;
        if run.planner.is_some() || run.orchestrator_task_id.is_some() {
            let reference = held
                .as_ref()
                .map(|s| S::step_wake_ref(&s.key))
                .unwrap_or_else(|| format!("{}/conflict#1", run.id));
            let cause = if held.as_ref().is_some_and(|s| s.status == "waiting") {
                "review_due"
            } else {
                "step_failed"
            };
            S::enqueue_wakeup(tx, &run.id, cause, &reference, ctx.now)?;
        }
        Ok(())
    })?;
    Ok(resolution)
}

fn work_branch<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    top: &str,
    task: &Value,
    run: &RunRow,
    code: bool,
) -> Result<Option<(String, Option<String>)>, CoreError> {
    let own = format!("pacer/{}", task["id"].as_str().unwrap_or(""));
    let base = task["baseSha"].as_str().map(str::to_owned);
    if local_branch(ctx, top, &own)? {
        return Ok(Some((own, base)));
    }
    let mut prior = task["retryOf"].as_str().map(str::to_owned);
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = prior.filter(|id| seen.insert(id.clone())) {
        let Some(t) = S::read_task(db, &id)? else {
            break;
        };
        let branch = format!("pacer/{id}");
        if [
            task["worktree"].as_str(),
            task.pointer("/result/worktree").and_then(Value::as_str),
        ]
        .into_iter()
        .flatten()
        .any(|p| p.contains(&format!("/{id}")))
            && local_branch(ctx, top, &branch)?
        {
            return Ok(Some((branch, t["baseSha"].as_str().map(str::to_owned))));
        }
        prior = t["retryOf"].as_str().map(str::to_owned);
    }
    if code && let Some(wt) = local_worktree(ctx, top, task)? {
        let out = git(
            ctx,
            &wt,
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            10,
        )?;
        let name = out.stdout.trim();
        if out.code == 0 && !name.is_empty() && run.branch.as_deref() != Some(name) {
            return Ok(Some((name.into(), base)));
        }
    }
    Ok(None)
}
fn local_worktree(ctx: &Ctx, top: &str, task: &Value) -> Result<Option<String>, CoreError> {
    for path in [
        task["worktree"].as_str(),
        task.pointer("/result/worktree").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    {
        if !std::path::Path::new(path).exists() {
            continue;
        }
        let info = git(ctx, path, &["rev-parse", "--show-toplevel"], 10)?;
        if info.code != 0
            || pacer_repos::canonical(info.stdout.trim()) != pacer_repos::canonical(top)
        {
            return Ok(Some(path.into()));
        }
    }
    Ok(None)
}

/// Accepted-task recovery skips validation once the branch is integrated (or has no work).
/// Real acceptance still passes through `merge_task_under_lock` and its dirty checks.
pub fn task_work_merged<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    run: &RunRow,
    task: &Value,
) -> Result<bool, CoreError> {
    let Some(branch) = run.branch.as_deref() else {
        return Ok(true);
    };
    let top = repo_top(ctx, &run.repo)?;
    let code = crate::review::is_code_task::<S>(db, task["id"].as_str().unwrap_or(""))?;
    let Some((source, base)) = work_branch::<S>(ctx, db, &top, task, run, code)? else {
        return Ok(true);
    };
    if git(
        ctx,
        &top,
        &["merge-base", "--is-ancestor", &source, branch],
        10,
    )?
    .code
        == 0
    {
        return Ok(true);
    }
    let count = git(
        ctx,
        &top,
        &[
            "rev-list",
            "--count",
            &format!("{}..{source}", base.as_deref().unwrap_or(branch)),
        ],
        10,
    )?;
    Ok(count.code == 0 && count.stdout.trim() == "0")
}

/// Called under the owner's lock; `Some(id)` means conflict and no verdict may land.
pub fn merge_task_under_lock<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
    task: &Value,
) -> Result<Option<String>, CoreError> {
    let run = S::require_run(db, &run.id)?;
    if run.is_terminal() {
        return Ok(None);
    }
    let id = task["id"].as_str().unwrap_or("");
    let top = repo_top(ctx, &run.repo)?;
    let code = crate::review::is_code_task::<S>(db, id)?;
    let work = work_branch::<S>(ctx, db, &top, task, &run, code)?;
    let branch = run
        .branch
        .as_deref()
        .ok_or_else(|| internal("run branch missing"))?;
    let wt = local_worktree(ctx, &top, task)?;
    if code {
        if let Some(wt) = &wt {
            let dirty = checked(ctx, wt, &["status", "--porcelain"], 15)?;
            if !dirty.is_empty() {
                return Err(error(
                    Code::InvalidInput,
                    "uncommitted changes in the task worktree: commit them on the task branch (or remove stray files), then accept again",
                ));
            }
            let out = git(
                ctx,
                wt,
                &[
                    "merge-base",
                    "--is-ancestor",
                    "HEAD",
                    &format!(
                        "refs/heads/{}",
                        work.as_ref().map_or(branch, |w| w.0.as_str())
                    ),
                ],
                10,
            )?;
            if out.code == 1 {
                return Err(error(
                    Code::InvalidInput,
                    "the task worktree has commits that are not on the task branch",
                ));
            }
            if out.code != 0 {
                return Err(unavailable("cannot compare the task worktree"));
            }
        }
        if work.is_none() && task.pointer("/run/host").and_then(Value::as_str).is_some() {
            return Err(error(
                Code::InvalidInput,
                "the work of this task is not in the local repository",
            ));
        }
    }
    if let Some((source, base)) = work {
        let range = format!("{}..{source}", base.as_deref().unwrap_or(branch));
        let count = git(ctx, &top, &["rev-list", "--count", &range], 10)?;
        if count.code != 0 || count.stdout.trim() != "0" {
            if !code
                && let Some(wt) = wt
                && !checked(ctx, &wt, &["status", "--porcelain"], 15)?.is_empty()
            {
                return Err(error(
                    Code::InvalidInput,
                    "uncommitted changes in the task worktree",
                ));
            }
            if let Some(files) = merge::<S>(
                ctx,
                db,
                &run,
                &source,
                &format!("Accept {id} into {branch}"),
            )? {
                return conflict_task::<S>(ctx, db, &run, task, &source, &files).map(Some);
            }
        }
    }
    clear_resolved::<S>(ctx, db, &run, &top, id)?;
    if conflicts(&S::require_run(db, &run.id)?).iter().any(|e| {
        e["resolutionTaskId"] == id
            && e["taskId"]
                .as_str()
                .is_some_and(|s| s.starts_with("base:") || s.starts_with("child:"))
    }) {
        return Err(error(
            Code::NotAllowed,
            "the conflict is not resolved yet: commit the merge on the resolution task branch, then accept",
        ));
    }
    Ok(None)
}

/// Serialize reject as well as accept against an accept's merge and verdict.
pub fn with_task_review<S: Store>(
    ctx: &Ctx,
    id: &str,
    accept: bool,
    body: &mut dyn FnMut() -> Result<Value, CoreError>,
) -> Result<Value, CoreError> {
    let mut db = S::open(ctx)?;
    let Some(run) = task_run::<S>(&db, id)?.filter(|r| r.branch.is_some()) else {
        return body();
    };
    with_merge_lock(ctx, &run.id, || {
        let task = S::read_task(&db, id)?.ok_or_else(|| error(Code::NotFound, "unknown task"))?;
        if accept && let Some(resolution) = merge_task_under_lock::<S>(ctx, &mut db, &run, &task)? {
            return Ok(
                json!({"accepted": false, "merge": "conflict", "resolution_task": resolution}),
            );
        }
        let outcome = body()?;
        if accept
            && task["state"] == "needs_input"
            && task["requestId"]
                .as_str()
                .is_some_and(|s| s.starts_with("wfconflict:"))
        {
            let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
            if let Some(current) = store.read(id).map_err(internal)? {
                store
                    .transition(
                        id,
                        current["rev"].as_i64().unwrap_or(1),
                        ctx.now,
                        pacer_store::Transition::StepConflictAccept,
                        |t| {
                            t["state"] = json!("done");
                        },
                    )
                    .map_err(internal)?;
            }
        }
        Ok(outcome)
    })
}

pub fn sync_base<S: Store>(ctx: &Ctx, id: &str, rev: i64) -> Result<Value, CoreError> {
    let mut db = S::open(ctx)?;
    let asked = S::require_run(&db, id)?;
    if asked.rev != rev {
        return Err(error(Code::Conflict, "run changed"));
    }
    let run = owner::<S>(&db, &asked)?;
    if run.branch.is_none() || run.base_ref.is_none() {
        return Err(error(Code::InvalidInput, "run has no branch to sync"));
    }
    with_merge_lock(ctx, &run.id, || {
        let live = S::require_run(&db, &run.id)?;
        if live.rev != run.rev {
            return Err(error(Code::Conflict, "run changed"));
        }
        let base = live
            .base_ref
            .as_deref()
            .ok_or_else(|| internal("base missing"))?;
        if base.starts_with("origin/") {
            checked(ctx, &live.repo, &["fetch", "--quiet", "origin"], 120)?;
        }
        let sha = checked(
            ctx,
            &live.repo,
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
            10,
        )?;
        if !is_sha(&sha) {
            return Err(unavailable("cannot resolve base tip"));
        }
        let resolution = match merge::<S>(
            ctx,
            &db,
            &live,
            &sha,
            &format!(
                "Sync base {base} into {}",
                live.branch.as_deref().unwrap_or("")
            ),
        )? {
            Some(files) => Some(conflict_task::<S>(
                ctx,
                &mut db,
                &live,
                &json!({"id": format!("base:{base}"), "rev": live.rev}),
                &sha,
                &files,
            )?),
            None => {
                clear_resolved::<S>(ctx, &db, &live, &live.repo, &format!("base:{base}"))?;
                None
            }
        };
        let mut result = json!({"ok": resolution.is_none(), "run": S::entity_value(&S::require_run(&db, &asked.id)?)});
        if let Some(id) = resolution {
            result["merge"] = json!("conflict");
            result["resolution_task"] = json!(id);
        }
        Ok(result)
    })
}

/// Reporting code work has the same dirty-worktree refusal as accepting it.
pub fn assert_step_committed<S: Store>(
    ctx: &Ctx,
    db: &Connection,
    id: &str,
) -> Result<(), CoreError> {
    if !crate::review::is_code_task::<S>(db, id)? {
        return Ok(());
    }
    let Some(task) = S::read_task(db, id)? else {
        return Ok(());
    };
    if task.pointer("/run/host").and_then(Value::as_str).is_some() {
        return Ok(());
    }
    let Some(run) = task_run::<S>(db, id)? else {
        return Ok(());
    };
    let top = repo_top(ctx, &run.repo)?;
    if let Some(wt) = local_worktree(ctx, &top, &task)? {
        let out = git(ctx, &wt, &["status", "--porcelain"], 15)?;
        if out.code == 0 && !out.stdout.trim().is_empty() {
            return Err(error(
                Code::InvalidInput,
                "uncommitted changes in the task worktree: commit them on the task branch (or remove stray files), then report the step result again",
            ));
        }
    }
    Ok(())
}

/// Rejected, retried, skipped or stopped step work no longer holds a merge conflict open.
pub fn prune_abandoned<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    of: &RunRow,
) -> Result<(), CoreError> {
    let run = owner::<S>(db, of)?;
    if run.conflict.is_none() {
        return Ok(());
    }
    with_merge_lock(ctx, &run.id, || {
        let removed = S::immediate(db, |tx| {
            let live = S::require_run(tx, &run.id)?;
            let mut kept = conflicts(&live);
            let mut removed: Vec<Value> = vec![];
            loop {
                let mut next = vec![];
                for e in kept {
                    let id = e["taskId"].as_str().unwrap_or("");
                    let task = S::read_task(tx, id)?;
                    let row = S::step_by_task(tx, id)?;
                    let was_step = task.as_ref().is_some_and(|t| {
                        t["workflowStep"] == true
                            || t["requestId"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("wf:"))
                    });
                    let abandoned = was_step
                        && (task.as_ref().is_some_and(|t| {
                            t["review"]["accepted"] == false || t["retriedBy"].is_string()
                        }) || (e["live"] != false
                            && row.as_ref().is_some_and(|r| {
                                matches!(r.status.as_str(), "failed" | "stopped")
                                    || (r.status == "done"
                                        && r.result.as_ref().is_some_and(|v| v["skipped"] == true))
                            })));
                    if abandoned || removed.iter().any(|r| r["resolutionTaskId"] == id) {
                        removed.push(e);
                    } else {
                        next.push(e);
                    }
                }
                if next.len() + removed.len() == conflicts(&live).len()
                    && next
                        .iter()
                        .all(|e| !removed.iter().any(|r| r["resolutionTaskId"] == e["taskId"]))
                {
                    kept = next;
                    break;
                }
                kept = next;
            }
            if !removed.is_empty() {
                set_conflicts(ctx, tx, &run.id, &kept)?;
            }
            Ok(removed)
        })?;
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home).map_err(internal)?;
        for e in removed {
            if let Some(id) = e["resolutionTaskId"].as_str()
                && let Some(t) = store.read(id).map_err(internal)?
                && t["review"].is_null()
                && t["dismissed"] != true
            {
                store
                    .update_current(id, ctx.now, |t| {
                        t["dismissed"] = json!(true);
                        if t["state"] == "needs_input" {
                            t["state"] = json!("stopped");
                        }
                        Ok(())
                    })
                    .map_err(internal)?;
            }
        }
        Ok(())
    })
}
