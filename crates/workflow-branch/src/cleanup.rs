//! Local-only run cleanup. Every writer is registered under the owner merge lock.
use crate::{branch, branch_git, model::RunRow, ports::Store, publish_process};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::{defs::internal, schema::StepDef};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{collections::HashSet, process::Command};

pub fn ahead(ctx: &Ctx, run: &RunRow) -> Result<Option<i64>, CoreError> {
    let (Some(branch), Some(base)) = (
        run.branch.as_deref(),
        run.base_sha.as_deref().or(run.base_ref.as_deref()),
    ) else {
        return Ok(None);
    };
    let got = branch::git(
        ctx,
        &run.repo,
        &[
            "rev-list",
            "--count",
            &format!("{base}..refs/heads/{branch}"),
        ],
        15,
    )?;
    Ok((got.code == 0)
        .then(|| got.stdout.trim().parse().ok())
        .flatten())
}
fn top(ctx: &Ctx, run: &RunRow) -> Result<Option<String>, CoreError> {
    let got = branch::git(ctx, &run.repo, &["rev-parse", "--show-toplevel"], 10)?;
    Ok((got.code == 0).then(|| got.stdout.trim().to_owned()))
}
fn shared<S: Store>(db: &Connection, run: &RunRow) -> Result<Vec<RunRow>, CoreError> {
    let all = S::list_runs(db, None)?;
    let mut out = vec![run.clone()];
    let mut i = 0;
    let mut seen = HashSet::new();
    while i < out.len() {
        let parent = out[i].clone();
        i += 1;
        if !seen.insert(parent.id.clone()) {
            return Err(internal("generated run cycle"));
        }
        let def = S::load_def(db, &parent)?;
        out.extend(
            all.iter()
                .filter(|c| {
                    c.parent_run_id.as_deref() == Some(&parent.id)
                        && c.parent_step.as_ref().is_some_and(|s| {
                            def.as_ref().is_some_and(|d| {
                                matches!(d.steps.get(s), Some(StepDef::Generate(_)))
                            })
                        })
                })
                .cloned(),
        );
    }
    Ok(out)
}
fn tasks<S: Store>(db: &Connection, run: &RunRow) -> Result<HashSet<String>, CoreError> {
    let mut out = HashSet::new();
    for shared in shared::<S>(db, run)? {
        out.extend(
            S::steps_of_run(db, &shared.id)?
                .into_iter()
                .filter_map(|s| s.task_id),
        );
    }
    Ok(out)
}
/// Called after the durable child gate, with no caller-controlled Git argv or paths.
pub(crate) fn command<S: Store>(
    ctx: &Ctx,
    id: &str,
    request: &[String],
) -> Result<Command, CoreError> {
    let db = S::open(ctx)?;
    let run = S::require_run(&db, id)?;
    let expected = branch::run_branch_name(id);
    if !run.is_terminal() || run.branch.as_deref() != Some(&expected) {
        return Err(internal("invalid cleanup owner"));
    }
    let top = top(ctx, &run)?.ok_or_else(|| internal("cannot resolve cleanup repository"))?;
    let mut cmd = branch_git::git_command(ctx);
    cmd.arg("-C").arg(&top);
    let req = request.iter().map(String::as_str).collect::<Vec<_>>();
    match req.as_slice() {
        ["cleanup-integration"] => {
            cmd.args(["worktree", "remove", "--force"])
                .arg(branch::integration_path(ctx, &top, id));
        }
        ["cleanup-branch"] => {
            cmd.args(["branch", "-D", &expected]);
        }
        ["cleanup-task", task] if tasks::<S>(&db, &run)?.contains(*task) => {
            let source = format!("pacer/{task}");
            if source == expected
                || !branch_git::valid_ref(&source)
                || branch::git(
                    ctx,
                    &top,
                    &[
                        "merge-base",
                        "--is-ancestor",
                        &format!("refs/heads/{source}"),
                        &format!("refs/heads/{expected}"),
                    ],
                    10,
                )?
                .code
                    != 0
            {
                return Err(internal("task branch is not merged into run"));
            }
            cmd.args(["branch", "-D", &source]);
        }
        _ => return Err(internal("invalid cleanup operation")),
    }
    Ok(cmd)
}
fn settle_locked<S: Store>(ctx: &Ctx, db: &Connection, run: &RunRow) -> Result<(), CoreError> {
    if run.branch.is_none() {
        return Ok(());
    }
    if let Some(top) = top(ctx, run)?
        && branch::integration_path(ctx, &top, &run.id).exists()
    {
        // TS's integration removal is best-effort; explicit branch deletion reports a failure.
        let _ = publish_process::run(ctx, &run.id, &["cleanup-integration"], "", 60)?;
    }
    let target = format!("refs/heads/{}", run.branch.as_deref().unwrap_or(""));
    for task in tasks::<S>(db, run)? {
        let source = format!("refs/heads/pacer/{task}");
        if source == target {
            continue;
        }
        if branch::git(ctx, &run.repo, &["rev-parse", "--verify", &source], 10)?.code != 0 {
            continue;
        }
        if branch::git(
            ctx,
            &run.repo,
            &["merge-base", "--is-ancestor", &source, &target],
            10,
        )?
        .code
            != 0
        {
            continue;
        }
        let _ = publish_process::run(ctx, &run.id, &["cleanup-task", &task], "", 15)?;
    }
    Ok(())
}
fn validate(run: &RunRow, rev: i64) -> Result<(), CoreError> {
    if run.rev != rev {
        return Err(CoreError::new(
            Code::Conflict,
            format!("conflict: run {} changed since rev {rev}", run.id),
        ));
    }
    if !run.is_terminal() {
        return Err(CoreError::new(
            Code::NotAllowed,
            format!(
                "run {} is still {}; cleanup requires a terminal run",
                run.id, run.status
            ),
        ));
    }
    Ok(())
}
pub fn cleanup<S: Store>(
    ctx: &Ctx,
    id: &str,
    rev: i64,
    delete_branch: bool,
) -> Result<Value, CoreError> {
    if ctx
        .env
        .get("PACER_RUN_GRANT")
        .is_some_and(|s| !s.is_empty())
    {
        return Err(CoreError::new(Code::NotAllowed, "unknown run"));
    }
    let db = S::open(ctx)?;
    validate(&S::require_run(&db, id)?, rev)?;
    branch::with_merge_lock(ctx, id, || {
        let run = S::require_run(&db, id)?;
        validate(&run, rev)?;
        let tip = crate::publish::branch_tip(ctx, &run).ok();
        let before = ahead(ctx, &run)?;
        settle_locked::<S>(ctx, &db, &run)?;
        let mut deleted = None;
        if delete_branch {
            let branch = run.branch.as_deref().ok_or_else(|| {
                CoreError::new(
                    Code::InvalidInput,
                    format!("run {id} has no branch to delete"),
                )
            })?;
            if crate::publish::branch_tip(ctx, &run).is_ok() {
                let removed = publish_process::run(ctx, id, &["cleanup-branch"], "", 15)?;
                if removed.code != 0 {
                    return Err(CoreError::new(
                        Code::Unavailable,
                        format!(
                            "cannot delete run branch: {}",
                            branch_git::clean(&removed.stderr)
                        ),
                    ));
                }
            }
            db.execute("UPDATE workflow_runs SET branch=NULL,base_ref=NULL,base_sha=NULL,conflict=NULL,meaningful_at=? WHERE id=?",rusqlite::params![ctx.now,id]).map_err(internal)?;
            deleted = Some(branch.to_owned());
        }
        let updated = S::require_run(&db, id)?;
        let after = ahead(ctx, &updated)?.or(before);
        let mut value = json!({"run":S::entity_value(&updated),"deleted_branch":deleted});
        if let Some(n) = after {
            value["ahead"] = json!(n);
        }
        if let Some(tip) = tip {
            value["deleted_tip"] = json!(tip);
        }
        if let Some(url) = updated.pr_url.as_ref().or(run.pr_url.as_ref()) {
            value["pr_url"] = json!(url);
        }
        Ok(value)
    })
}
/// Terminal transitions return immediately; cleanup has three bounded attempts off-thread.
pub fn schedule<S: Store>(ctx: &Ctx, run: RunRow) {
    if !run.is_terminal() || run.branch.is_none() {
        return;
    }
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        for attempt in 0..3 {
            let result = S::open(&ctx).and_then(|db| {
                branch::with_merge_lock(&ctx, &run.id, || settle_locked::<S>(&ctx, &db, &run))
            });
            match result {
                Ok(()) => return,
                Err(_) if attempt < 2 => {
                    std::thread::sleep(std::time::Duration::from_millis(250 * (attempt + 1)))
                }
                Err(error) => {
                    let message = format!(
                        "run {} terminal settle failed: {}",
                        run.id,
                        branch_git::clean(&error.message)
                            .chars()
                            .take(400)
                            .collect::<String>()
                    );
                    eprintln!("pacer: {message}");
                    let _ = pacer_store::activity::append_activity(
                        &ctx,
                        json!({"kind":"task_settled","level":"warn","text":format!("{message}. The integration worktree and merged task branches are still on disk; run `pacer run cleanup {}` to remove them.",run.id),"repo":run.repo}),
                    );
                }
            }
        }
    });
}
