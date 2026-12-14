//! Workflow hooks (a) drain and (f) list filters (`src/workflow/step-task.ts`,
//! `ordinary-list.ts`): a step task, a retry of one and a child delegated under one are
//! workflow executor work, headless and hidden from ordinary lists unless asked for.
use pacer_hooks::{DrainHook, ListFilterHook, TaskRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashSet;
use std::path::PathBuf;

/// The hooks for one pacer home; every answer is a read of its task store.
pub struct WorkflowHooks {
    home: PathBuf,
}

impl WorkflowHooks {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    fn open(&self) -> Option<Connection> {
        Connection::open_with_flags(
            self.home.join("state/tasks.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()
    }

    /// `isWorkflowExecutorTask`: the task, a task it retries or a work ancestor is a step.
    pub fn is_step_work(&self, task: &TaskRef) -> bool {
        if task.step_marker.is_some() {
            return true;
        }
        if matches!(task.kind.as_deref(), Some("orchestrate" | "workflow-root")) {
            return false;
        }
        let Some(db) = self.open() else {
            return false;
        };
        let mut seen = HashSet::new();
        let mut pending = vec![task.id.clone()];
        if let Some(r) = &task.retry_of {
            pending.push(r.clone());
        }
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) || seen.len() > 256 {
                continue;
            }
            let row: Option<(Option<String>, Option<bool>, Option<String>)> = db
                .query_row(
                    "SELECT json_extract(record, '$.kind'), json_extract(record, '$.workflowStep') = 1, json_extract(record, '$.retryOf') FROM tasks WHERE id = ? AND json_valid(record)",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten();
            let Some((kind, marked, retry_of)) = row else {
                continue;
            };
            if matches!(kind.as_deref(), Some("orchestrate" | "workflow-root")) {
                continue;
            }
            let stepped: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_steps WHERE task_id = ?)",
                    [&id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if marked == Some(true) || stepped {
                return true;
            }
            if let Some(r) = retry_of {
                pending.push(r);
            }
            let parent: Option<String> = db
                .query_row(
                    "SELECT parent_id FROM work_nodes WHERE task_id = ?",
                    [&id],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten()
                .flatten();
            if let Some(p) = parent {
                pending.push(p);
            }
        }
        false
    }
}

impl DrainHook for WorkflowHooks {
    fn is_workflow_executor_task(&self, task: &TaskRef) -> bool {
        self.is_step_work(task)
    }
}

impl ListFilterHook for WorkflowHooks {
    fn visible(&self, task: &TaskRef, include_run_steps: bool) -> bool {
        include_run_steps || !self.is_step_work(task)
    }
}

/// The core's hook set with the workflow's drain and list filters installed.
pub fn hooks(home: impl Into<PathBuf>) -> pacer_hooks::Hooks {
    let workflow = std::sync::Arc::new(WorkflowHooks::new(home));
    pacer_hooks::Hooks {
        drain: workflow.clone(),
        list_filter: workflow,
        ..pacer_hooks::Hooks::default()
    }
}
