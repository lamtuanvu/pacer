//! Strict delegation enforcement in the drain (`runner.ts` `:921` to `:957` and
//! `unmanageUnreachableRoot`): the certificate check made right before a managed task is
//! launched, with its three outcomes (certified, waiting, unmanaged), and the human root that
//! no runner can run strictly, which runs as plain work instead of waiting forever.
use super::{
    Drain, Step,
    hold::{self, Written},
    host::{DrainError, DrainHost},
    managed::release,
};
use pacer_foundation::Ctx;
use pacer_lifecycle::AdmissionState;
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};

/// How long the wait of an unverified runner lasts before the drain asks again.
const WAIT_S: f64 = 30.0;

/// The repository the strict check reads control files in (`task.repo?.path ?? task.brief.repo`).
pub(super) fn repo_of(task: &Value) -> &str {
    task["repo"]["path"]
        .as_str()
        .or(task["brief"]["repo"].as_str())
        .unwrap_or_default()
}

const TABLES: [&str; 6] = [
    "work_reservations",
    "work_decisions",
    "work_waits",
    "work_grants",
    "enforcement_tokens",
    "work_nodes",
];

fn has_children(db: &Connection, id: &str) -> Result<bool, DrainError> {
    Ok(db
        .query_row(
            "SELECT 1 FROM work_nodes WHERE parent_id=? LIMIT 1",
            [id],
            |_| Ok(()),
        )
        .is_ok())
}

/// A table this build never created has nothing to delete.
fn delete(db: &Connection, sql: &str, id: &str) -> Result<(), DrainError> {
    match db.execute(sql, [id]) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("no such table") => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// `unmanageUnreachableRoot`: a human-managed root with no children and no strict-ready
/// route among `routable` loses its work node, so it runs unmanaged before any child
/// exists. `true` when it was removed; the task records why (`managedSkip`).
pub(super) fn unmanage_unreachable_root(
    host: &dyn DrainHost,
    ctx: &Ctx,
    state: &mut AdmissionState,
    task: &Value,
    strategy: &Value,
    routable: &[String],
) -> Result<bool, DrainError> {
    let id = task["id"].as_str().unwrap_or_default();
    let Some(work) = state.work(id)? else {
        return Ok(false);
    };
    if !work["parentId"].is_null()
        || work["options"]["delegationEnforcement"] != "strict"
        || task["origin"] != "human"
        || task["interactionMode"] == "conversation"
        || routable.is_empty()
        || has_children(state.tasks.connection()?, id)?
    {
        return Ok(false);
    }
    let repo = repo_of(task);
    let mut reasons: Vec<String> = Vec::new();
    let mut seen: Vec<&String> = Vec::new();
    for runner in routable {
        if seen.contains(&runner) {
            continue;
        }
        seen.push(runner);
        match host.strict_check(ctx, strategy, runner, repo, false) {
            Ok(_) => return Ok(false),
            Err(reason) => reasons.push(format!("{runner}: {reason}")),
        }
    }
    let db = state.tasks.connection()?;
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if has_children(&tx, id)? {
        return Ok(false);
    }
    for table in TABLES {
        delete(&tx, &format!("DELETE FROM {table} WHERE task_id=?"), id)?;
    }
    delete(&tx, "DELETE FROM work_events WHERE root_id=?", id)?;
    tx.commit()?;
    let detail = reasons.join("; ");
    let _ = state.tasks.update_current(id, ctx.now, |t| {
        t["managedSkip"] = json!({"reason": "refused", "detail": detail, "at": ctx.now});
        Ok(())
    });
    Ok(true)
}

impl Drain {
    /// The strict check right before the launch (`runner.ts` `:921`). `None` when the runner is
    /// certified (the evidence and the `enforcement.checked` event are written by the attempt's own
    /// check, `attempt::strict::prepare`). Otherwise the task is released and either runs unmanaged (a root nothing can run
    /// strictly: read again) or waits `waiting_retry`, never launched on doubt.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn strict_launch(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        task: &Value,
        strategy: &Value,
        routable: &[String],
        queue: &Value,
        report: &mut super::Report,
    ) -> Result<Option<Step>, DrainError> {
        let id = task["id"].as_str().unwrap_or_default();
        let executor = task["executor"].as_str().unwrap_or_default();
        let checked = self.host.strict_check(
            ctx,
            strategy,
            executor,
            repo_of(task),
            task["interactionMode"] == "conversation",
        );
        let reason = match checked {
            // The evidence and the `enforcement.checked` event are written by the attempt's own
            // check (`attempt::strict::prepare`), so a launch that never starts leaves none.
            Ok(_) => return Ok(None),
            Err(reason) => reason,
        };
        if unmanage_unreachable_root(self.host.as_ref(), ctx, state, task, strategy, routable)? {
            release(state, id)?;
            hold::requeue(state, id, ctx.now, queue)?;
            return Ok(Some(Step::Retry));
        }
        self.wait(ctx, state, id, executor, &reason, queue, report)
    }

    #[allow(clippy::too_many_arguments)]
    fn wait(
        &self,
        ctx: &Ctx,
        state: &mut AdmissionState,
        id: &str,
        executor: &str,
        reason: &str,
        queue: &Value,
        report: &mut super::Report,
    ) -> Result<Option<Step>, DrainError> {
        release(state, id)?;
        let waiting = json!({"reason": "waiting_retry",
            "detail": format!("Native subagent control unverified for {executor}: {reason}")
                .chars().take(500).collect::<String>(),
            "since": queue["since"].as_f64().unwrap_or(ctx.now), "position": 1,
            "nextAt": ctx.now + WAIT_S});
        if hold::requeue(state, id, ctx.now, &waiting)? == Written::Yes {
            report.held.push(id.to_owned());
        }
        Ok(Some(Step::Done))
    }
}
