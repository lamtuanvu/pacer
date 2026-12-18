//! The workflow engine's task layer in this process (S6.W2): step tasks are admitted, stopped
//! and named by the task operations, which the workflow crate cannot depend on.
use pacer_foundation::{Ctx, api::CoreError};
use pacer_task_ops::workflow_step_ops;
use pacer_workflow_run::{StepDelegation, StepTasks};
use serde_json::Value;
use std::sync::Arc;

pub struct NativeStepTasks;

impl StepTasks for NativeStepTasks {
    fn delegate(&self, ctx: &Ctx, mut request: StepDelegation) -> Result<Value, CoreError> {
        // The public flat delegate schema omits this trusted workflow-only brief field.
        // Preserve the normal resolved brief while adding the run's evidence directory.
        if let Some(evidence) = request.input.get("evidenceDir") {
            let projects = pacer_lifecycle::read_project_strategies(&ctx.pacer_home)
                .map_err(pacer_dispatch_ops::policy::policy_error)?;
            let repo = pacer_dispatch_ops::policy::policy_repo(
                ctx,
                request.input["repo"].as_str().unwrap_or(""),
                &projects,
            )?;
            let mut path = repo["path"].as_str().unwrap_or("").to_owned();
            if let Some(parent) = &request.work_parent {
                let conn = pacer_workflow_run::db::open(ctx)?;
                if let Some(parent) = pacer_workflow_run::db::read_task(&conn, parent)?
                    && let Some(prior) = parent.pointer("/brief/repo").and_then(Value::as_str)
                    && (prior == path
                        || matches!((std::fs::canonicalize(prior), std::fs::canonicalize(&path)), (Ok(a),Ok(b)) if a == b))
                {
                    path = prior.to_owned();
                }
            }
            let mut raw = request.input.clone();
            raw["repo"] = serde_json::json!(path);
            let parsed = pacer_lifecycle::parse_delegate_brief(&raw, &path).map_err(|e| {
                pacer_foundation::api::CoreError::new(
                    pacer_foundation::api::Code::InvalidInput,
                    e.0,
                )
            })?;
            let mut brief = parsed["brief"].clone();
            brief["evidenceDir"] = evidence.clone();
            if raw["worktree_reason"] == "workflow code step" {
                brief["commitWork"] = serde_json::json!(true);
            }
            request.extra.insert("brief".into(), brief);
        }
        workflow_step_ops::delegate_workflow_step(
            ctx,
            request.input,
            request.work_parent,
            request.extra,
        )
    }
    fn stop(&self, ctx: &Ctx, task_id: &str) -> Result<(), CoreError> {
        workflow_step_ops::stop_workflow_step(ctx, task_id)
    }
    fn answer_question(
        &self,
        ctx: &Ctx,
        id: &str,
        body: &str,
        message: bool,
        request: &str,
    ) -> Result<(), CoreError> {
        use pacer_foundation::api::Code;
        use pacer_store::{TaskStore, messages};
        let err = |e: &dyn std::fmt::Display| CoreError::new(Code::Internal, e.to_string());
        let mut store = TaskStore::open(&ctx.pacer_home).map_err(|e| err(&e))?;
        let task = store
            .read(id)
            .map_err(|e| err(&e))?
            .ok_or_else(|| CoreError::new(Code::NotFound, format!("unknown task {id}")))?;
        if message {
            let to = format!("task:{id}");
            let root = messages::root_of(&mut store, &to).map_err(|e| err(&e))?;
            messages::insert(
                &mut store,
                &messages::NewMessage {
                    task_id: Some(id),
                    root_id: &root,
                    from: "human",
                    to: &to,
                    kind: "message",
                    body,
                    reply_to: None,
                    request_id: Some(request),
                    held: false,
                },
                ctx.now,
            )
            .map_err(|e| err(&e))?;
            return Ok(());
        }
        if task["state"] == "running" || task["workflowQuestionDeliveries"][request].is_object() {
            return live_answer::answer(ctx, &mut store, id, body, request);
        }
        if task["state"] != "needs_input" {
            return Err(CoreError::new(
                Code::Conflict,
                "asker is not waiting for an answer yet; retry when the task needs input",
            ));
        }
        pacer_cleanup::with_clean_locks(ctx, &[id.to_owned()], || {
            pacer_lifecycle::resume_turn(
                &mut store,
                id,
                task["rev"].as_i64().unwrap_or(1),
                &pacer_lifecycle::Turn::Answer(body.into()),
                ctx.now,
            )
        })
        .map_err(|e| err(&e))?
        .map_err(|e| CoreError::new(Code::Conflict, e.to_string()))?;
        #[cfg(feature = "test-seams")]
        if std::fs::remove_file(ctx.pacer_home.join(".test-question-resume-crash")).is_ok() {
            return Err(CoreError::new(
                Code::Internal,
                "test seam: crash after queued answer delivery",
            ));
        }
        Ok(())
    }
    fn new_task_id(&self, ctx: &Ctx) -> String {
        workflow_step_ops::new_workflow_task_id(ctx)
    }
}

/// Installs the step layer for the run operations of this process (both doors).
pub fn install() {
    workflow_step_ops::install_run_review(Arc::new(NativeRunReview));
    pacer_workflow_run::install_step_tasks(Arc::new(NativeStepTasks));
}

/// Whether `state/tasks.db` already holds the workflow tables; false when it is missing or
/// unreadable. Never creates or changes anything.
fn workflow_tables_present(ctx: &Ctx) -> bool {
    let Ok(db) = pacer_store::db_open::open_read(&ctx.pacer_home.join("state/tasks.db")) else {
        return false;
    };
    db.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('workflow_runs','workflow_steps')",
        [],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|n| n == 2)
}

struct NativeRunReview;
impl workflow_step_ops::RunReview for NativeRunReview {
    fn retry_base(&self, ctx: &Ctx, id: &str) -> Result<Option<String>, CoreError> {
        // A home that never held a workflow has no run to continue from, and `db::open` would
        // create the workflow schema in it (a TS-owned home included): look read-only first.
        if !workflow_tables_present(ctx) {
            return Ok(None);
        }
        Ok(
            pacer_workflow_run::branch::task_run(&pacer_workflow_run::db::open(ctx)?, id)?
                .and_then(|r| r.branch),
        )
    }
    fn person_reviewed(&self, ctx: &Ctx, id: &str) -> Result<bool, CoreError> {
        // Read-only first: a home without workflow tables has no such step (and `db::open`
        // would create the schema).
        if !workflow_tables_present(ctx) {
            return Ok(false);
        }
        let db = pacer_workflow_run::db::open(ctx)?;
        let Some(row) = pacer_workflow_run::db::step_by_task(&db, id)? else {
            return Ok(false);
        };
        let Some(run) = pacer_workflow_run::db::get_run(&db, &row.key.run_id)? else {
            return Ok(false);
        };
        let Some(def) = pacer_workflow_run::engine::load_def(&db, &run)? else {
            return Ok(false);
        };
        Ok(match def.steps.get(&row.key.step_id) {
            Some(pacer_workflow::schema::StepDef::Agent(step)) => {
                step.review == Some(pacer_workflow::schema::ReviewBy::Person)
            }
            Some(pacer_workflow::schema::StepDef::Fanout(step)) => {
                !row.key.branch.is_empty()
                    && step.each.review == Some(pacer_workflow::schema::ReviewBy::Person)
            }
            _ => false,
        })
    }
    fn adopt_retry(
        &self,
        ctx: &Ctx,
        db: &rusqlite::Connection,
        id: &str,
        next: &str,
    ) -> Result<(), CoreError> {
        // A home that never held a workflow has no step to adopt (and no schema to create here).
        let present = db
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='workflow_steps'",
                [],
                |_| Ok(()),
            )
            .is_ok();
        if !present {
            return Ok(());
        }
        pacer_workflow_run::review::adopt_retried_step(ctx, db, id, next)
    }
    fn review(
        &self,
        ctx: &Ctx,
        id: &str,
        accept: bool,
        body: &mut dyn FnMut() -> Result<Value, CoreError>,
    ) -> Result<Value, CoreError> {
        pacer_workflow_run::branch::with_task_review(ctx, id, accept, body)
    }
}

/// Preserve the ordinary admission path unless a structured person question owns delivery.
#[allow(clippy::result_large_err)]
pub fn admit(
    ctx: &Ctx,
    op: &str,
    p: &Value,
) -> Result<pacer_task_ops::task_delegation_ops::Admission, CoreError> {
    if op == "task.answer"
        && pacer_foundation::core_off::is_off()
        && p["text"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 2000)
        && p.get("expect_rev").is_none_or(|v| {
            v.as_f64()
                .is_some_and(|n| n > 0.0 && n.fract() == 0.0 && n <= 9_007_199_254_740_991.0)
        })
        && pacer_workflow_run::answer_linked_question(ctx, p)?
    {
        let mut store = pacer_store::TaskStore::open(&ctx.pacer_home)
            .map_err(|e| CoreError::new(pacer_foundation::api::Code::Internal, e.to_string()))?;
        let task = store
            .read(p["id"].as_str().unwrap_or_default())
            .map_err(|e| CoreError::new(pacer_foundation::api::Code::Internal, e.to_string()))?
            .unwrap_or_default();
        let task = pacer_task_ops::task_reads::summarize_api_task(&task);
        return Ok(pacer_task_ops::task_delegation_ops::Admission::Native(
            serde_json::json!({"task":task,"retry":task}),
        ));
    }
    pacer_task_ops::task_delegation_ops::admit(ctx, op, p)
}

#[path = "workflow_steps/live_answer.rs"]
mod live_answer;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use pacer_task_ops::workflow_step_ops::RunReview;

    /// A home that never held a workflow (a TS-owned one) answers no retry base and is left
    /// without workflow tables: `retry_base` must not run the schema DDL.
    #[test]
    fn retry_base_leaves_a_home_without_a_workflow_alone() {
        let dir = tempfile::tempdir().unwrap();
        let pacer_home = dir.path().join(".pacer");
        std::fs::create_dir_all(&pacer_home).unwrap();
        drop(pacer_store::TaskStore::open(&pacer_home).unwrap());
        let ctx = Ctx::with(
            dir.path().to_path_buf(),
            pacer_home.clone(),
            Default::default(),
            10.0,
        );
        let tables = |ctx: &Ctx| {
            let db = rusqlite::Connection::open(ctx.pacer_home.join("state/tasks.db")).unwrap();
            db.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'workflow%'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(tables(&ctx), 0);
        assert_eq!(
            NativeRunReview
                .retry_base(&ctx, "t-20261119-000000-abcd")
                .unwrap(),
            None
        );
        assert_eq!(tables(&ctx), 0, "retry_base created the workflow schema");
    }
}
