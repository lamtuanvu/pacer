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
use pacer_routing::{
    capacity::{Block, local_machine_guard},
    enforcement::EVIDENCE_UNREADABLE,
};
use pacer_store::StoreError;
use rusqlite::Connection;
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

fn has_children(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    let children = db.query_row(
        "SELECT 1 FROM work_nodes WHERE parent_id=? LIMIT 1",
        [id],
        |_| Ok(()),
    );
    match children {
        Ok(()) => Ok(true),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        // An unreadable table is not "no children": the caller deletes the node on that.
        Err(e) => Err(e),
    }
}

/// A table this build never created has nothing to delete.
fn delete(db: &Connection, sql: &str, id: &str) -> rusqlite::Result<()> {
    match db.execute(sql, [id]) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("no such table") => Ok(()),
        Err(e) => Err(e),
    }
}

/// What [`unmanage_unreachable_root`] did.
#[derive(Debug, PartialEq)]
pub(super) enum Root {
    /// The work node is gone: the task runs as plain work and records why (`managedSkip`).
    Unmanaged,
    /// Not a root this applies to, or a runner can run it strictly.
    Kept,
    /// It must wait, and says why: the machine guard holds a runner it could use, so a check that
    /// fails now proves nothing, or the store could not record that it runs unguarded.
    Held(String),
}

/// `unmanageUnreachableRoot`: a human-managed root with no children and no strict-ready
/// route among `routable` (the whole ranking, not only a runner it asked for) loses its work node, so it runs unmanaged before any child
/// exists. This is the only place a work node is deleted, and never during a machine hold
/// (stricter than TypeScript): the pressure itself can make a check fail, and the root would
/// stay unguarded after the hold. The guard is read before the checks and again after them.
pub(super) fn unmanage_unreachable_root(
    host: &dyn DrainHost,
    ctx: &Ctx,
    state: &mut AdmissionState,
    task: &Value,
    strategy: &Value,
    routable: &[String],
) -> Result<Root, DrainError> {
    let id = task["id"].as_str().unwrap_or_default();
    let Some(work) = state.work(id)? else {
        return Ok(Root::Kept);
    };
    if !work["parentId"].is_null()
        || work["options"]["delegationEnforcement"] != "strict"
        || task["origin"] != "human"
        || task["interactionMode"] == "conversation"
        || routable.is_empty()
        || has_children(state.tasks.connection()?, id)?
    {
        return Ok(Root::Kept);
    }
    let held = || {
        let signals = host.machine_signals();
        let guard = |runner| local_machine_guard(strategy, runner, &signals);
        let guard = routable.iter().find_map(|runner| guard(runner))?;
        Some(Root::Held(Block::Machine(guard).text()))
    };
    if let Some(held) = held() {
        return Ok(held);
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
            Ok(_) => return Ok(Root::Kept),
            // The runner is certified and only its evidence cannot be read: the launch waits,
            // as in TypeScript, where `enforcementExclusion` passes such a runner.
            Err(reason) if reason == EVIDENCE_UNREADABLE => return Ok(Root::Kept),
            Err(reason) => reasons.push(format!("{runner}: {reason}")),
        }
    }
    if let Some(held) = held() {
        return Ok(held);
    }
    let Some(rev) = state.read(id)?.and_then(|t| t["rev"].as_i64()) else {
        return Ok(Root::Kept);
    };
    // One transaction: the node never goes without the record that says the task is unguarded.
    let detail = reasons.join("; ");
    let written = state.tasks.update_admitted(id, rev, ctx.now, |db, t| {
        if has_children(db, id)? {
            return Err(StoreError::Unchanged);
        }
        for table in TABLES {
            delete(db, &format!("DELETE FROM {table} WHERE task_id=?"), id)?;
        }
        delete(db, "DELETE FROM work_events WHERE root_id=?", id)?;
        t["managedSkip"] = json!({"reason": "refused", "detail": detail, "at": ctx.now});
        Ok(())
    });
    Ok(match written {
        Ok(_) => Root::Unmanaged,
        // It has a child now, or the task changed: judged again on a later look.
        Err(StoreError::Unchanged | StoreError::Conflict | StoreError::UnknownTask(_)) => {
            Root::Kept
        }
        Err(error) => Root::Held(format!("could not record that it runs unguarded: {error}")),
    })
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
        let mut reason = match checked {
            // The evidence and the `enforcement.checked` event are written by the attempt's own
            // check (`attempt::strict::prepare`), so a launch that never starts leaves none.
            Ok(_) => return Ok(None),
            Err(reason) => reason,
        };
        let host = self.host.as_ref();
        match unmanage_unreachable_root(host, ctx, state, task, strategy, routable)? {
            Root::Unmanaged => {
                release(state, id)?;
                hold::requeue(state, id, ctx.now, queue)?;
                return Ok(Some(Step::Retry));
            }
            Root::Held(why) => reason = format!("{reason}; {why}"),
            Root::Kept => {}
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
