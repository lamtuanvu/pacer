//! Legacy generated children may still own branches. New generated children share them.
use crate::{branch, model::RunRow, ports::Store, publish_hold, publish_process};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::{defs::internal, schema::StepDef};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub(crate) fn pending<S: Store>(
    db: &Connection,
    parent: &RunRow,
) -> Result<Vec<RunRow>, CoreError> {
    let Some(def) = S::load_def(db, parent)? else {
        return Ok(vec![]);
    };
    Ok(S::list_runs(db, None)?
        .into_iter()
        .filter(|c| {
            c.parent_run_id.as_deref() == Some(&parent.id)
                && c.is_terminal()
                && c.branch.is_some()
                && c.parent_step
                    .as_ref()
                    .is_some_and(|s| matches!(def.steps.get(s), Some(StepDef::Generate(_))))
        })
        .collect())
}

pub(crate) fn adopt<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    parent: &RunRow,
) -> Result<bool, CoreError> {
    adopt_inner::<S>(ctx, db, parent, false)
}

/// Explicit publication and approval must preserve the adoption error class.
pub(crate) fn require_adoption<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    parent: &RunRow,
) -> Result<(), CoreError> {
    adopt_inner::<S>(ctx, db, parent, true).map(|_| ())
}

fn adopt_inner<S: Store>(
    ctx: &Ctx,
    db: &mut Connection,
    parent: &RunRow,
    require_complete: bool,
) -> Result<bool, CoreError> {
    let mut all = true;
    for child in pending::<S>(db, parent)? {
        let result = (|| {
            let owner = branch::owner::<S>(db, parent)?;
            if owner.is_terminal() {
                return Ok(());
            }
            let owner = branch::ensure_run_branch::<S>(ctx, db, &owner)?;
            branch::with_merge_lock(ctx, &owner.id, || {
                let child = S::require_run(db, &child.id)?;
                let Some(source) = child.branch.as_deref() else {
                    return Ok(());
                };
                let present = branch::git(
                    ctx,
                    &child.repo,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{source}"),
                    ],
                    5,
                )?
                .code
                    == 0;
                if present {
                    if owner.branch.as_deref() != Some(source)
                        && branch::git(
                            ctx,
                            &owner.repo,
                            &[
                                "merge-base",
                                "--is-ancestor",
                                source,
                                owner.branch.as_deref().unwrap_or(""),
                            ],
                            10,
                        )?
                        .code
                            != 0
                    {
                        if let Some(files) =
                            branch::merge::<S>(ctx, db, &owner, source, &format!("Adopt {source}"))?
                        {
                            branch::conflict_task::<S>(
                                ctx,
                                db,
                                &owner,
                                &json!({"id":format!("child:{}",child.id),"rev":0}),
                                source,
                                &files,
                            )?;
                            return Err(CoreError::new(
                                Code::NotAllowed,
                                "generated branch has a merge conflict",
                            ));
                        }
                        branch::clear_resolved::<S>(
                            ctx,
                            db,
                            &owner,
                            &owner.repo,
                            &format!("child:{}", child.id),
                        )?;
                    }
                    let held = branch::integration_path(ctx, &owner.repo, &child.id);
                    if held.exists() {
                        let out = publish_process::run(
                            ctx,
                            &owner.id,
                            &["publish-adopt-remove", &child.id],
                            "",
                            60,
                        )?;
                        if out.code != 0 {
                            return Err(CoreError::new(
                                Code::Unavailable,
                                crate::branch_git::clean(&out.stderr),
                            ));
                        }
                    }
                    let mut conflicts = branch::conflicts(&S::require_run(db, &owner.id)?);
                    for entry in branch::conflicts(&child) {
                        conflicts.retain(|e| {
                            !(e["taskId"] == entry["taskId"] && e["branch"] == entry["branch"])
                        });
                        conflicts.push(entry);
                    }
                    branch::set_conflicts(ctx, db, &owner.id, &conflicts)?;
                }
                db.execute("UPDATE workflow_runs SET branch=NULL,base_ref=NULL,base_sha=NULL,conflict=NULL,meaningful_at=? WHERE id=?",params![ctx.now,child.id]).map_err(internal)?;
                Ok(())
            })
        })();
        all &= result.is_ok();
        // A failed adoption remains recoverable, with its reason on the waiting generate row.
        for row in S::steps_of_run(db, &parent.id)?.into_iter().filter(|r| {
            r.status == "waiting" && publish_hold::child(r.result.as_ref()) == Some(&child.id)
        }) {
            let mut result_value = row
                .result
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            match &result {
                Ok(()) => {
                    result_value.remove("adoptError");
                }
                Err(e) => {
                    result_value.insert(
                        "adoptError".into(),
                        json!(crate::branch_git::clean(&e.message)),
                    );
                }
            }
            db.execute("UPDATE workflow_steps SET result=? WHERE run_id=? AND step_id=? AND attempt=? AND branch=?",params![Value::Object(result_value).to_string(),row.key.run_id,row.key.step_id,row.key.attempt,row.key.branch]).map_err(internal)?;
        }
        if require_complete {
            result?;
        }
    }
    Ok(all)
}
