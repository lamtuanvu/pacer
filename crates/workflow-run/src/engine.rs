//! The run state machine (`src/workflow/engine.ts` for agent, human and end steps). Every
//! transition is one immediate transaction: a settlement claims its step, records its result,
//! fires the outgoing edges, inserts the successor rows and moves the run, or none of it lands.
//! What leaves the database (delegating a successor's task, stopping a task, settling the root
//! work node, publishing the run) is collected as [`Effects`] and applied after the commit; each
//! effect is idempotent, so a crash between the commit and an effect is repaired by the tick.
use crate::db::{self, RunPatch, StepPatch};
use crate::deps::{StepDelegation, StepTasks};
use crate::model::{RunRow, SETTLE_STATES, StepKey, StepRow, step_request_id, step_wake_ref};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::condition::{CondScope, eval_condition, parse_condition};
use pacer_workflow::defs::internal;
use pacer_workflow::schema::{
    AgentRole, AgentStep, Decision, HumanStep, StepDef, StepResultSchema, WorkflowDef,
};
use pacer_workflow::template::{RenderScope, render_prompt};
use rusqlite::{Connection, Transaction, params};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// The engine's work outside the transaction that decided it.
#[derive(Default, Debug, Clone)]
pub struct Effects {
    /// Agent rows written `running` with no task yet: delegate them.
    pub delegate: Vec<StepKey>,
    /// Step tasks to stop.
    pub stop: Vec<String>,
    /// Root work nodes to settle, with the run's terminal status.
    pub roots: Vec<(String, String)>,
    /// Runs whose entity changed.
    pub runs: Vec<String>,
    /// Changed questions, published as redacted entities after commit.
    pub questions: Vec<String>,
    /// `choose_workflow` rows started: their choices are checked after commit.
    pub choices: Vec<StepKey>,
    /// Runs whose failure (`failingRuns`) or stop (`stoppingRuns`) is cascading through their
    /// children in this transaction: a child's end then settles the parent's choose step
    /// quietly.
    pub failing: Vec<String>,
    pub stopping: Vec<String>,
}

impl Effects {
    pub fn publish(&mut self, run_id: &str) {
        if !self.runs.iter().any(|r| r == run_id) {
            self.runs.push(run_id.to_owned());
        }
    }
    fn absorb(&mut self, other: Effects) {
        self.delegate.extend(other.delegate);
        self.stop.extend(other.stop);
        self.roots.extend(other.roots);
        self.choices.extend(other.choices);
        self.questions.extend(other.questions);
        for run in other.runs {
            self.publish(&run);
        }
    }
}

pub fn conflict(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::Conflict, message.into())
}

fn not_allowed(message: impl Into<String>) -> CoreError {
    CoreError::new(Code::NotAllowed, message.into())
}

/// `loadDefinition`: the run's pinned `id@version`, else the newest version of the id.
pub fn load_def(db: &Connection, run: &RunRow) -> Result<Option<WorkflowDef>, CoreError> {
    let row = match pacer_workflow::defs::find(db, &run.workflow, run.version)? {
        Some(row) => Some(row),
        None => pacer_workflow::plugin_store::row_by_ref(db, &run.workflow)?,
    };
    Ok(row.and_then(|r| WorkflowDef::from_json(&r.def).ok()))
}

/// A busy database or a lock another writer holds (the admission's request-id lock times out
/// while a slow delegation of the same row runs): the row is retried on the next pass.
pub fn transient(error: &CoreError) -> bool {
    let text = error.message.to_lowercase();
    text.contains("database is locked")
        || text.contains("busy")
        || text.contains("timed out waiting for")
}

/// A live run whose definition row is gone (TS `missing definition for run <id>`): the engine
/// cannot move it, so its row errors and the run fails with the reason instead of waiting.
pub fn missing_definition(run_id: &str) -> CoreError {
    CoreError::new(
        Code::NotFound,
        format!("missing definition for run {run_id}"),
    )
}

/// The orchestrator-role agent step is owned by the later turn-loop piece (S6.W5).
pub fn unsupported_step(_step: &StepDef) -> Option<&'static str> {
    // All S6 runtime variants now have an owner, including question-held planner steps.
    None
}

fn is_terminal_status(status: &str) -> bool {
    crate::model::RUN_TERMINAL.contains(&status)
}

/// `backEdgeIndexes`: depth-first from the entry, then every unvisited step in step order;
/// an edge is a back edge when its target is on the stack when it is followed.
pub fn back_edges(def: &WorkflowDef) -> HashSet<usize> {
    let mut adjacency: HashMap<&str, Vec<(&str, usize)>> = HashMap::new();
    for (index, edge) in def.edges.iter().enumerate() {
        if def.steps.contains_key(&edge.from) && def.steps.contains_key(&edge.to) {
            adjacency
                .entry(edge.from.as_str())
                .or_default()
                .push((edge.to.as_str(), index));
        }
    }
    struct Walk<'a> {
        adjacency: HashMap<&'a str, Vec<(&'a str, usize)>>,
        on_stack: HashSet<&'a str>,
        visited: HashSet<&'a str>,
        out: HashSet<usize>,
    }
    fn visit<'a>(w: &mut Walk<'a>, node: &'a str) {
        w.on_stack.insert(node);
        let next = w.adjacency.get(node).cloned().unwrap_or_default();
        for (to, index) in next {
            if w.on_stack.contains(to) {
                w.out.insert(index);
            } else if !w.visited.contains(to) {
                visit(w, to);
            }
        }
        w.on_stack.remove(node);
        w.visited.insert(node);
    }
    let mut walk = Walk {
        adjacency,
        on_stack: HashSet::new(),
        visited: HashSet::new(),
        out: HashSet::new(),
    };
    if def.steps.contains_key(&def.entry) {
        visit(&mut walk, def.entry.as_str());
    }
    for name in def.steps.keys() {
        if !walk.visited.contains(name.as_str()) {
            visit(&mut walk, name.as_str());
        }
    }
    walk.out
}

/// `matchedEdges`: outgoing edges whose `when` holds; a malformed condition never fires.
pub(crate) fn matched_edges<'a>(
    def: &'a WorkflowDef,
    brief: &str,
    step_id: &str,
    result: Option<&Value>,
) -> Vec<(usize, &'a pacer_workflow::schema::EdgeDef)> {
    def.edges
        .iter()
        .enumerate()
        .filter(|(_, edge)| edge.from == step_id)
        .filter(|(_, edge)| match &edge.when {
            None => true,
            Some(when) => parse_condition(when)
                .map(|ast| eval_condition(&ast, &CondScope { result, brief }))
                .unwrap_or(false),
        })
        .collect()
}

fn strict_steps(run: &RunRow) -> Vec<String> {
    run.strict_steps
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

/// `canAutoDecide`: the run's auto flag on, the step `auto`, not made strict, not a publish
/// approval.
pub fn can_auto_decide(root: &RunRow, step_id: &str, step: &HumanStep) -> bool {
    root.auto.is_some_and(|a| a != 0)
        && step.approves.as_deref() != Some("publish")
        && !strict_steps(root).iter().any(|s| s == step_id)
        && step.decision == Decision::Auto
}

// ---- run status writes -------------------------------------------------------------------

/// A status write inside the transaction (`patchRun` without the rev check): terminal runs
/// stay terminal, a terminal status withdraws the run's open questions, settles its root and,
/// for a chosen child, the parent's choose step.
pub fn set_status(
    tx: &Transaction<'_>,
    run_id: &str,
    status: &str,
    reason: Option<Option<String>>,
    loops: Option<Map<String, Value>>,
    now: f64,
    fx: &mut Effects,
) -> Result<Option<RunRow>, CoreError> {
    let Some(current) = db::get_run(tx, run_id)? else {
        return Ok(None);
    };
    if current.is_terminal() {
        return Ok(None);
    }
    let (status, reason) = pacer_workflow_branch::publish_hold::finish_status::<
        crate::branch_ports::Owner,
    >(tx, &current.into(), status, reason, now)?;
    let patch = RunPatch {
        status: Some(status.to_owned()),
        reason,
        loops,
    };
    let updated = db::patch_run(tx, run_id, None, &patch, now)?;
    if is_terminal_status(status) {
        fx.questions
            .extend(db::withdraw_questions(tx, run_id, None)?);
        if let Some(root) = &updated.root_task_id {
            fx.roots.push((root.clone(), status.to_owned()));
        }
        fx.publish(run_id);
        // Isolate a deterministic parent error from the child's terminal write. Database
        // errors still abort the outer transaction; recovery can retry it safely.
        isolate_parent_settlement(tx, run_id, fx, |tx, fx| {
            crate::choose::settle_parent_tx(tx, &updated, now, fx)
        })?;
        return Ok(Some(updated));
    }
    fx.publish(run_id);
    Ok(Some(updated))
}

pub(crate) fn isolate_parent_settlement(
    tx: &Transaction<'_>,
    run_id: &str,
    fx: &mut Effects,
    settle: impl FnOnce(&Transaction<'_>, &mut Effects) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    tx.execute_batch("SAVEPOINT parent_settlement")
        .map_err(internal)?;
    let before = fx.clone();
    match settle(tx, fx) {
        Ok(()) => tx
            .execute_batch("RELEASE parent_settlement")
            .map_err(internal)?,
        Err(error) if error.code != Code::Internal && error.code != Code::Unavailable => {
            tx.execute_batch("ROLLBACK TO parent_settlement; RELEASE parent_settlement")
                .map_err(internal)?;
            *fx = before;
            eprintln!(
                "workflow: parent settlement for {run_id} deferred: {}",
                error.message
            );
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn mark_waiting(
    tx: &Transaction<'_>,
    run_id: &str,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    if db::get_run(tx, run_id)?.is_some_and(|r| r.status == "running") {
        set_status(tx, run_id, "waiting", None, None, now, fx)?;
    }
    Ok(())
}

fn mark_running(
    tx: &Transaction<'_>,
    run_id: &str,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    if db::get_run(tx, run_id)?.is_some_and(|r| r.status == "waiting") {
        set_status(tx, run_id, "running", None, None, now, fx)?;
    }
    Ok(())
}

fn live_children(tx: &Transaction<'_>, run_id: &str) -> Result<Vec<String>, CoreError> {
    let mut stmt = tx
        .prepare("SELECT id FROM workflow_runs WHERE parent_run_id = ? AND status IN ('running', 'waiting')")
        .map_err(internal)?;
    stmt.query_map([run_id], |r| r.get(0))
        .map_err(internal)?
        .collect::<Result<_, _>>()
        .map_err(internal)
}

/// `failRun`: live children first, then the run (with its loop counters when given); its
/// running rows stop with their tasks. Waiting rows stay as they are, as in TypeScript.
pub fn fail_run_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    reason: &str,
    loops: Option<Map<String, Value>>,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let Some(run) = db::get_run(tx, run_id)? else {
        return Err(db::not_found_run(run_id));
    };
    if run.is_terminal() {
        return Ok(());
    }
    fx.failing.push(run_id.to_owned());
    for child in live_children(tx, run_id)? {
        fail_run_tx(tx, &child, reason, None, now, fx)?;
    }
    set_status(
        tx,
        run_id,
        "failed",
        Some(Some(reason.to_owned())),
        loops,
        now,
        fx,
    )?;
    for row in db::steps_of_run(tx, run_id)? {
        if row.status != "running" {
            continue;
        }
        let patch = StepPatch {
            status: "stopped".into(),
            error: Some("run failed".into()),
            ended_at: Some(now),
            ..StepPatch::default()
        };
        if db::set_step_from(tx, &row.key, "running", &patch, now)?
            && let Some(task) = &row.task_id
        {
            fx.stop.push(task.clone());
        }
    }
    Ok(())
}

/// `stopRun` inside one transaction: children, every running or waiting row, then the run.
pub fn stop_run_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    fx.stopping.push(run_id.to_owned());
    for child in live_children(tx, run_id)? {
        stop_run_tx(tx, &child, now, fx)?;
    }
    for row in db::steps_of_run(tx, run_id)? {
        if row.status != "running" && row.status != "waiting" {
            continue;
        }
        let patch = StepPatch {
            status: "stopped".into(),
            ended_at: Some(now),
            ..StepPatch::default()
        };
        if db::set_step_from(tx, &row.key, &row.status, &patch, now)?
            && let Some(task) = &row.task_id
        {
            fx.stop.push(task.clone());
        }
    }
    set_status(tx, run_id, "stopped", None, None, now, fx)?;
    Ok(())
}

// ---- starting steps ----------------------------------------------------------------------

/// Writes one new step instance (`startStep`) inside the transaction. An agent row (and every
/// branch row of a fan-out) is `running` with no task: the caller delegates it after commit. A
/// human or `choose_workflow` row waits.
#[allow(clippy::too_many_arguments)]
pub fn start_step_tx(
    tx: &Transaction<'_>,
    run: &RunRow,
    def: &WorkflowDef,
    step_id: &str,
    attempt: i64,
    trigger: Option<&str>,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let step = def.steps.get(step_id).ok_or_else(|| {
        CoreError::new(
            Code::NotFound,
            format!("workflow '{}' has no step '{step_id}'", def.id),
        )
    })?;
    let key = StepKey {
        run_id: run.id.clone(),
        step_id: step_id.to_owned(),
        attempt,
        branch: String::new(),
    };
    match step {
        StepDef::End {} => Err(CoreError::new(
            Code::InvalidInput,
            format!("step '{step_id}' is an end step and never runs as a task"),
        )),
        StepDef::Human(human) => {
            db::insert_step(tx, &key, "waiting", now, trigger)?;
            db::touch_meaningful(tx, &run.id, now)?;
            let root_id = db::root_run_id(tx, &run.id)?;
            let root = db::get_run(tx, &root_id)?.unwrap_or_else(|| run.clone());
            let auto = can_auto_decide(&root, step_id, human);
            let options = human.question.options.as_deref();
            let kind = serde_json::to_value(human.question.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "text".into());
            let scope = pacer_workflow::template::RenderScope {
                brief: run.brief.clone(),
                steps: step_results(tx, &run.id)?,
                branch: Some(key.branch.clone()).filter(|b| !b.is_empty()),
                run_id: run.id.clone(),
                step_id: step_id.to_owned(),
            };
            let link = match pacer_workflow::question_link::resolve(human, &scope) {
                Ok(link) => link,
                Err(error) => {
                    // A link that is not a canvas id fails the step start, naming the step.
                    let reason = if trigger.is_some() {
                        format!("start failed: {step_id}: {}", error.message)
                    } else {
                        format!("entry start failed: {}", error.message)
                    };
                    return fail_run_tx(tx, &run.id, &reason, None, now, fx);
                }
            };
            let question = db::insert_human_question(
                tx,
                &key,
                &human.question.text,
                &kind,
                options,
                if auto { "orchestrator" } else { "person" },
                link.as_deref(),
                now,
            )?;
            fx.questions.push(question);
            if auto {
                db::enqueue_wakeup(tx, &root_id, "question", &step_wake_ref(&key), now)?;
            }
            mark_waiting(tx, &run.id, now, fx)?;
            fx.publish(&run.id);
            Ok(())
        }
        StepDef::Fanout(fanout) => {
            crate::fanout::start_tx(tx, &run.id, step_id, fanout, attempt, trigger, now, fx)?;
            mark_running(tx, &run.id, now, fx)
        }
        StepDef::Generate(_) => {
            db::insert_step(tx, &key, "waiting", now, trigger)?;
            db::touch_meaningful(tx, &run.id, now)?;
            let root = db::root_run_id(tx, &run.id)?;
            db::enqueue_wakeup(tx, &root, "orchestrator_step", &step_wake_ref(&key), now)?;
            mark_waiting(tx, &run.id, now, fx)?;
            fx.publish(&run.id);
            Ok(())
        }
        StepDef::ChooseWorkflow(_) => crate::choose::start_tx(tx, run, &key, trigger, now, fx),
        StepDef::Agent(a) if a.role == Some(AgentRole::Orchestrator) => {
            db::insert_step(tx, &key, "running", now, trigger)?;
            let root = db::root_run_id(tx, &run.id)?;
            db::enqueue_wakeup(tx, &root, "orchestrator_step", &step_wake_ref(&key), now)?;
            db::touch_meaningful(tx, &run.id, now)?;
            fx.publish(&run.id);
            Ok(())
        }
        StepDef::Agent(_) if unsupported_step(step).is_none() => {
            db::insert_step(tx, &key, "running", now, trigger)?;
            db::touch_meaningful(tx, &run.id, now)?;
            mark_running(tx, &run.id, now, fx)?;
            fx.delegate.push(key);
            fx.publish(&run.id);
            Ok(())
        }
        other => Err(CoreError::new(
            Code::Unavailable,
            format!(
                "step type '{}' is not started by this release yet",
                unsupported_step(other).unwrap_or("unknown")
            ),
        )),
    }
}

// ---- advancing ---------------------------------------------------------------------------

/// What one advancement did.
#[derive(Debug, PartialEq, Eq)]
pub enum Advanced {
    /// The edges were decided (fired, handled, ended or failed the run).
    Done,
    /// The run is terminal or paused: nothing happened, `advanced_at` stays unset.
    Skipped,
    /// A successor's step type is a later piece: the row waits unadvanced for it.
    Deferred,
    /// An end edge waits for other busy rows of the run.
    EndDeferred,
}

/// `edgeTrigger`: what makes one edge firing from one step instance single-fire.
fn edge_trigger(from: &StepKey, index: usize) -> String {
    format!(
        "{}/{}#{}/{}@{index}",
        from.run_id, from.step_id, from.attempt, from.branch
    )
}

/// `advanceFrom` for a settled (`done`) row, inside the settlement's transaction.
pub fn advance_tx(
    tx: &Transaction<'_>,
    def: &WorkflowDef,
    settled: &StepRow,
    result: Option<&Value>,
    now: f64,
    fx: &mut Effects,
) -> Result<Advanced, CoreError> {
    let run_id = settled.key.run_id.as_str();
    let Some(run) = db::get_run(tx, run_id)? else {
        return Ok(Advanced::Skipped);
    };
    if run.is_terminal() || run.paused().is_some() {
        return Ok(Advanced::Skipped);
    }
    let step_id = settled.key.step_id.as_str();
    let matched = matched_edges(def, &run.brief, step_id, result);
    if matched.is_empty() {
        fail_run_tx(
            tx,
            run_id,
            &format!("no edge matched after {step_id}"),
            None,
            now,
            fx,
        )?;
        db::mark_advanced(tx, &settled.key, now)?;
        return Ok(Advanced::Done);
    }
    let mut ends = vec![];
    let mut nexts = vec![];
    for (index, edge) in matched {
        match def.steps.get(&edge.to) {
            None => {
                fail_run_tx(
                    tx,
                    run_id,
                    &format!("unknown step '{}' after {step_id}", edge.to),
                    None,
                    now,
                    fx,
                )?;
                db::mark_advanced(tx, &settled.key, now)?;
                return Ok(Advanced::Done);
            }
            Some(StepDef::End {}) => ends.push((index, edge)),
            Some(target) => {
                if unsupported_step(target).is_some() {
                    return Ok(Advanced::Deferred);
                }
                nexts.push((index, edge));
            }
        }
    }
    let back = back_edges(def);
    let mut started = false;
    for (index, edge) in nexts {
        let Some(current) = db::get_run(tx, run_id)? else {
            return Ok(Advanced::Skipped);
        };
        if current.is_terminal() {
            return Ok(Advanced::Done);
        }
        let target = &def.steps[&edge.to];
        let trigger = edge_trigger(&settled.key, index);
        let handled: bool = tx
            .query_row(
                r#"SELECT EXISTS(SELECT 1 FROM workflow_steps WHERE "trigger" = ?)"#,
                [&trigger],
                |r| r.get(0),
            )
            .map_err(internal)?;
        if handled {
            if matches!(target, StepDef::Human(_)) {
                mark_waiting(tx, run_id, now, fx)?;
            }
            started = true;
            continue;
        }
        if back.contains(&index) {
            let key = format!("{}->{}", edge.from, edge.to);
            let mut loops = current.loops.clone();
            let count = loops.get(&key).and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
            loops.insert(key.clone(), crate::model::num(count));
            tx.execute(
                "UPDATE workflow_runs SET loops = ?, rev = rev + 1, updated_at = ? WHERE id = ?",
                params![Value::Object(loops.clone()).to_string(), now, run_id],
            )
            .map_err(internal)?;
            fx.publish(run_id);
            if count > edge.max_loops.unwrap_or(0) as f64 {
                fail_run_tx(
                    tx,
                    run_id,
                    &format!("loop limit {}->{}", edge.from, edge.to),
                    Some(loops),
                    now,
                    fx,
                )?;
                db::mark_advanced(tx, &settled.key, now)?;
                return Ok(Advanced::Done);
            }
        }
        let attempt = db::next_attempt(tx, run_id, &edge.to)?;
        let fresh = db::require_run(tx, run_id)?;
        start_step_tx(tx, &fresh, def, &edge.to, attempt, Some(&trigger), now, fx)?;
        started = true;
    }
    if !ends.is_empty() && !started {
        let current = db::require_run(tx, run_id)?;
        if current.is_terminal() {
            return Ok(Advanced::Done);
        }
        if busy_elsewhere(tx, def, &current, settled)? {
            return Ok(Advanced::EndDeferred);
        }
        set_status(tx, run_id, "done", None, None, now, fx)?;
    }
    db::mark_advanced(tx, &settled.key, now)?;
    Ok(Advanced::Done)
}

/// Whether another row of the run still owns its ending: running, waiting, or done but not
/// yet advanced toward anything other than an end.
fn busy_elsewhere(
    tx: &Transaction<'_>,
    def: &WorkflowDef,
    run: &RunRow,
    settled: &StepRow,
) -> Result<bool, CoreError> {
    let rows = db::steps_of_run(tx, &run.id)?;
    for row in &rows {
        if row.key == settled.key {
            continue;
        }
        // A fan-out attempt's branch rows are covered by its join row once it resolved.
        let branch_open = !row.key.branch.is_empty() && !crate::fanout::joined(&rows, row);
        let held = crate::fanout::is_held(row) && row.advanced_at.is_none();
        if row.status == "running" || row.status == "waiting" || held {
            if row.key.branch.is_empty() || branch_open {
                return Ok(true);
            }
            continue;
        }
        if row.status != "done" || row.advanced_at.is_some() {
            continue;
        }
        if !row.key.branch.is_empty() {
            if branch_open {
                return Ok(true);
            }
            continue;
        }
        let sibling = matched_edges(def, &run.brief, &row.key.step_id, row.result.as_ref());
        if sibling.is_empty()
            || sibling
                .iter()
                .any(|(_, e)| !matches!(def.steps.get(&e.to), Some(StepDef::End {})))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// ---- settlement --------------------------------------------------------------------------

/// `onTaskSettled` for an agent step's task, inside one transaction: claim the row, then
/// advance (done) or wait for retry or skip (failed). Returns whether it claimed anything.
pub fn settle_task_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    now: f64,
    fx: &mut Effects,
) -> Result<bool, CoreError> {
    let Some(step) = db::step_by_task(tx, task_id)? else {
        return Ok(false);
    };
    let Some(run) = db::get_run(tx, &step.key.run_id)? else {
        return Ok(false);
    };
    let Some(task) = db::read_task(tx, task_id)? else {
        return Ok(false);
    };
    let def = load_def(tx, &run)?;
    let state = task["state"].as_str().unwrap_or("");
    if !SETTLE_STATES.contains(&state) || step.status != "running" || run.is_terminal() {
        return Ok(false);
    }
    let Some(def) = def else {
        return Err(missing_definition(&run.id));
    };
    if def.steps.get(&step.key.step_id).is_some_and(|s| {
        unsupported_step(s).is_some()
            && !matches!(s, StepDef::Agent(a) if a.role == Some(AgentRole::Orchestrator))
    }) {
        // W5 owns orchestrator-role task settlement; other later step types
        // still belong to their engine pieces.
        return Ok(false);
    }
    // A driver may record refusal after the tick's recovery scan. Never claim
    // this step's settlement: W6 must rebind its same-turn replacement first.
    if matches!(def.steps.get(&step.key.step_id), Some(StepDef::Agent(a)) if a.role == Some(AgentRole::Orchestrator))
        && crate::planner::resume_rejected(&task)
    {
        return Ok(false);
    }
    let done = state == "done" && step.result.is_some();
    if !done
        && state == "done"
        && matches!(def.steps.get(&step.key.step_id), Some(StepDef::Agent(a)) if a.role == Some(AgentRole::Orchestrator))
        && pacer_workflow_orchestration::questions::held::<crate::orchestration_ports::Owner>(
            tx,
            &step.key.clone().into(),
        )?
    {
        let patch = StepPatch {
            status: "waiting".into(),
            ..Default::default()
        };
        if db::set_step_from(tx, &step.key, "running", &patch, now)? {
            mark_waiting(tx, &run.id, now, fx)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let tool_miss = task
        .pointer("/toolRoute/missing")
        .and_then(Value::as_array)
        .is_some_and(|m| !m.is_empty())
        && task.pointer("/toolRoute/chosen").is_none_or(Value::is_null);
    let error = if done {
        None
    } else if state == "done" {
        Some("no step result".to_owned())
    } else if tool_miss {
        Some(
            task.pointer("/toolRoute/why")
                .and_then(Value::as_str)
                .unwrap_or(state)
                .to_owned(),
        )
    } else {
        Some(state.to_owned())
    };
    if done && crate::review::needs_review(tx, &def, &step)? {
        let patch = StepPatch {
            status: "waiting".into(),
            ..Default::default()
        };
        if db::set_step_from(tx, &step.key, "running", &patch, now)? {
            let root = db::root_run_id(tx, &run.id)?;
            db::enqueue_wakeup(tx, &root, "review_due", &step_wake_ref(&step.key), now)?;
            mark_waiting(tx, &run.id, now, fx)?;
            fx.publish(&run.id);
            return Ok(true);
        }
        return Ok(false);
    }
    let patch = StepPatch {
        status: if done { "done" } else { "failed" }.into(),
        error: error.clone(),
        ended_at: Some(now),
        ..StepPatch::default()
    };
    if !db::set_step_from(tx, &step.key, "running", &patch, now)? {
        return Ok(false);
    }
    fx.publish(&run.id);
    let Some(current) = db::get_run(tx, &run.id)? else {
        return Ok(true);
    };
    if current.is_terminal() {
        return Ok(true);
    }
    let row = db::get_step(tx, &step.key)?.ok_or_else(|| internal("step row vanished"))?;
    if let Some(StepDef::Fanout(fanout)) = def.steps.get(&row.key.step_id) {
        // A branch settles through its join, never through its own edges or a failure wake.
        crate::fanout::join_tx(tx, &def, &row, fanout, now, fx)?;
        return Ok(true);
    }
    if !done {
        if crate::replan::child_failure_tx(tx, &run, &row, now, fx)? {
            return Ok(true);
        }
        // `handleStepFailure`: wake the orchestrator and wait for retry or skip. The row is
        // marked advanced in the same transaction (TypeScript's tick did it on its next pass).
        let cause = if error.as_deref() == Some("no step result") {
            "step_invalid"
        } else {
            "step_failed"
        };
        let root = db::root_run_id(tx, &run.id)?;
        db::enqueue_wakeup(tx, &root, cause, &step_wake_ref(&row.key), now)?;
        db::mark_advanced(tx, &row.key, now)?;
        mark_waiting(tx, &run.id, now, fx)?;
        return Ok(true);
    }
    advance_tx(tx, &def, &row, row.result.as_ref(), now, fx)?;
    Ok(true)
}

// ---- step results ------------------------------------------------------------------------

const RESULT_LIMIT: usize = 64 * 1024;

fn result_errors(result: &Value, schema: Option<&StepResultSchema>) -> Vec<String> {
    let Value::Object(map) = result else {
        return vec!["result must be a JSON object".into()];
    };
    match schema {
        Some(StepResultSchema::Keys {
            required: Some(keys),
        }) => keys
            .iter()
            .filter(|k| !map.contains_key(k.as_str()))
            .map(|k| format!("missing required key '{k}'"))
            .collect(),
        _ => vec![],
    }
}

/// `recordStepResult`: once, while the step is running, validated against its schema before
/// it settles. Returns the step row.
pub fn record_step_result(
    db: &mut Connection,
    task_id: &str,
    result: &Value,
) -> Result<StepRow, CoreError> {
    db::immediate(db, |tx| {
        let mut step = db::step_by_task(tx, task_id)?.ok_or_else(|| {
            CoreError::new(
                Code::NotFound,
                format!("task {task_id} is not a workflow step"),
            )
        })?;
        if step.status == "waiting" {
            let run = db::require_run(tx, &step.key.run_id)?;
            let def = load_def(tx, &run)?;
            let task = db::read_task(tx, task_id)?;
            let resumed = task
                .as_ref()
                .and_then(|t| t["state"].as_str())
                .is_some_and(|s| {
                    !matches!(
                        s,
                        "done" | "partial" | "failed" | "stopped" | "limit" | "needs_input"
                    )
                });
            if def
                .as_ref()
                .is_some_and(|d| crate::review::awaits_review(d, &step))
                && resumed
            {
                tx.execute("UPDATE workflow_steps SET status = 'running', result = NULL, ended_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?", params![step.key.run_id, step.key.step_id, step.key.attempt, step.key.branch]).map_err(internal)?;
                step.status = "running".into();
                step.result = None;
            }
        }
        if pacer_workflow_orchestration::questions::blocking(tx, &step.key.clone().into())? {
            return Err(conflict("step has an open blocking question"));
        }
        if step.status != "running" {
            return Err(conflict(format!(
                "conflict: step {} is not running",
                step.key.step_id
            )));
        }
        if step.result.is_some() {
            return Err(conflict(format!(
                "conflict: step {} already has a result",
                step.key.step_id
            )));
        }
        let run = db::require_run(tx, &step.key.run_id)?;
        let def = load_def(tx, &run)?;
        let schema = match def.as_ref().and_then(|d| d.steps.get(&step.key.step_id)) {
            Some(StepDef::Agent(a)) => a.result.as_ref(),
            Some(StepDef::Fanout(f)) => f.each.result.as_ref(),
            _ => None,
        };
        let bytes = result.to_string().len();
        if bytes > RESULT_LIMIT {
            return Err(CoreError::new(
                Code::InvalidInput,
                format!("result is {bytes} bytes; the limit is {RESULT_LIMIT}"),
            ));
        }
        let errors = if matches!(schema, Some(StepResultSchema::Evidence(_))) {
            crate::evidence::validate(tx, &run.id, result)?
        } else {
            result_errors(result, schema)
        };
        if !errors.is_empty() {
            return Err(CoreError::new(Code::InvalidInput, errors.join("; ")));
        }
        if !db::set_step_result(tx, &step.key, result)? {
            return Err(conflict(format!(
                "conflict: step {} is not running",
                step.key.step_id
            )));
        }
        db::get_step(tx, &step.key)?.ok_or_else(|| internal("step row vanished"))
    })
}

// ---- delegation --------------------------------------------------------------------------

/// `stepTitle`: `<run title> · <step>[ · <branch>]`, at most 60 characters.
fn step_title(run: &RunRow, step_id: &str, branch: Option<&str>) -> String {
    let text = match branch {
        Some(b) => format!("{} · {step_id} · {b}", run.title),
        None => format!("{} · {step_id}", run.title),
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= 60 {
        return text;
    }
    String::from_utf16_lossy(&units[..60])
}

/// `stepResults`: the result that speaks for each step (a fan-out's join over its branches),
/// for prompt rendering.
fn step_results(
    db: &Connection,
    run_id: &str,
) -> Result<HashMap<String, Option<Value>>, CoreError> {
    let mut latest: HashMap<String, StepRow> = HashMap::new();
    for row in db::steps_of_run(db, run_id)? {
        if row.result.is_none() {
            continue;
        }
        let newer = latest
            .get(&row.key.step_id)
            .is_none_or(|prior| crate::model::speaks_for(&row, prior));
        if newer {
            latest.insert(row.key.step_id.clone(), row);
        }
    }
    Ok(latest
        .into_iter()
        .map(|(id, row)| (id, row.result))
        .collect())
}

/// `resolveWorkflowPrompt`: a stored prompt file's text, else the inline prompt.
pub(crate) fn prompt_source(
    db: &Connection,
    run: &RunRow,
    prompt: &str,
) -> Result<String, CoreError> {
    let text: Option<String> = db
        .query_row(
            "SELECT text FROM workflow_prompts WHERE def_id = ? AND version = ? AND path = ?",
            params![run.workflow, run.version, prompt],
            |r| r.get(0),
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(internal)?;
    Ok(text.unwrap_or_else(|| prompt.to_owned()))
}

const TASK_PRIORITY: [(&str, i64); 3] = [("urgent", 100), ("normal", 0), ("background", -100)];

/// The `task.delegate` input of an agent step (`delegateAgentRow` / `startStepTask`).
fn step_input(
    db: &Connection,
    run: &RunRow,
    key: &StepKey,
    step: &AgentStep,
) -> Result<Value, CoreError> {
    let branch = Some(key.branch.as_str()).filter(|b| !b.is_empty());
    let scope = RenderScope {
        brief: run.brief.clone(),
        steps: step_results(db, &run.id)?,
        branch: branch.map(str::to_owned),
        run_id: run.id.clone(),
        step_id: key.step_id.clone(),
    };
    let prompt = render_prompt(&prompt_source(db, run, &step.prompt)?, &scope, None);
    let mut input = json!({
        "goal": prompt,
        "repo": run.repo,
        "title": step_title(run, &key.step_id, branch),
        "request_id": step_request_id(key),
        "interactive": false,
    });
    if let Some(kind) = &step.kind {
        input["kind"] = json!(kind);
    }
    if let Some(d) = step.difficulty {
        input["difficulty"] = serde_json::to_value(d).unwrap_or(Value::Null);
    }
    if run.step_mode.as_deref() == Some("work_node") {
        let priority = TASK_PRIORITY
            .iter()
            .find(|(p, _)| *p == run.priority())
            .map_or(0, |(_, n)| *n);
        input["dispatch"] = json!({"priority": priority});
    }
    if pacer_workflow::schema::is_code_step(step.kind.as_deref(), step.role, step.code) {
        input["worktree"] = json!("new");
        input["worktree_reason"] = json!("workflow code step");
    }
    Ok(input)
}

/// Delegates one agent row written before its task (`delegateAgentRow`). Idempotent: a task
/// already reserved under the row's request id is attached instead, and the admission's own
/// request-id dedupe answers a concurrent delegation of the same row with the same task.
pub fn delegate_row(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn StepTasks,
    key: &StepKey,
) -> Result<Effects, CoreError> {
    let mut fx = Effects::default();
    let Some(run) = db::get_run(db, &key.run_id)? else {
        return Ok(fx);
    };
    let Some(row) = db::get_step(db, key)? else {
        return Ok(fx);
    };
    if run.is_terminal()
        || run.paused().is_some()
        || row.status != "running"
        || row.task_id.is_some()
    {
        return Ok(fx);
    }
    let request_id = step_request_id(key);
    let task_id = match db::task_by_request_id(db, &request_id)? {
        Some(prior) => prior["id"].as_str().unwrap_or_default().to_owned(),
        None => {
            let Some(def) = load_def(db, &run)? else {
                return Err(missing_definition(&run.id));
            };
            let step = match def.steps.get(&key.step_id) {
                Some(StepDef::Agent(step)) if step.role != Some(AgentRole::Orchestrator) => {
                    step.clone()
                }
                Some(StepDef::Fanout(fanout)) if !key.branch.is_empty() => {
                    // A branch whose attempt already joined (a join `any` that resolved while an
                    // earlier branch settled inside its own delegation) is not delegated.
                    let rows = db::steps_of_run(db, &run.id)?;
                    if crate::fanout::joined(&rows, &row) {
                        let patch = StepPatch {
                            status: "stopped".into(),
                            error: Some("join resolved while delegating".into()),
                            ended_at: Some(ctx.now),
                            ..StepPatch::default()
                        };
                        db::set_step_from(db, key, "running", &patch, ctx.now)?;
                        fx.publish(&run.id);
                        return Ok(fx);
                    }
                    crate::fanout::each_step(&fanout.each)
                }
                _ => return Ok(fx),
            };
            if step.role == Some(AgentRole::Orchestrator) {
                return Ok(fx);
            }
            let code =
                pacer_workflow::schema::is_code_step(step.kind.as_deref(), step.role, step.code);
            let owner = if code {
                crate::branch::ensure_run_branch(ctx, db, &run)?
            } else {
                crate::branch::owner(db, &run)?
            };
            let mut input = step_input(db, &run, key, &step)?;
            let evidence = crate::artifacts::evidence_dir(ctx, &run.id, &request_id)?;
            input["evidenceDir"] = json!(evidence);
            input["context"] = json!(format!(
                "Save any file you will attach with `pacer step artifact` in `{}` (this step's own run evidence directory: you may write there although it is in pacer's data home). It accepts files only from the run evidence directory or the task worktree, so one saved elsewhere, such as a temp directory, is refused.",
                evidence.display()
            ));
            if let Some(branch) = &owner.branch {
                input["base"] = json!(branch);
                input["worktree"] = json!("new");
                if !code {
                    input["worktree_reason"] = json!("workflow step starts from the run branch");
                }
            }
            let work_parent = if run.step_mode.as_deref() == Some("work_node") {
                Some(crate::root::ensure_root(ctx, db, tasks, &run)?)
            } else {
                None
            };
            let mut extra = Map::new();
            extra.insert("workflowStep".into(), json!(true));

            let delegated = tasks.delegate(
                ctx,
                StepDelegation {
                    input,
                    work_parent,
                    extra,
                },
            );
            match delegated {
                Ok(task) => task["id"].as_str().unwrap_or_default().to_owned(),
                // A concurrent delegation of the same row won the request id (its prompt
                // carries another data nonce, so the admission calls it a different brief).
                Err(error) => match db::task_by_request_id(db, &request_id)? {
                    Some(prior) => prior["id"].as_str().unwrap_or_default().to_owned(),
                    None => return Err(error),
                },
            }
        }
    };
    if task_id.is_empty() {
        return Err(internal("delegation returned no task id"));
    }
    attach(ctx, db, key, &task_id, &mut fx)?;
    Ok(fx)
}

/// `attachAndSettle`: attach the task to its row, or stop it when the run ended meanwhile;
/// a task that already settled is settled at once, in the same transaction.
pub fn attach(
    ctx: &Ctx,
    db: &mut Connection,
    key: &StepKey,
    task_id: &str,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let now = ctx.now;
    let decided = db::immediate(db, |tx| {
        let mut local = Effects::default();
        let run = db::require_run(tx, &key.run_id)?;
        if run.is_terminal() {
            let patch = StepPatch {
                status: "stopped".into(),
                error: Some("run stopped while delegating".into()),
                ended_at: Some(now),
                ..StepPatch::default()
            };
            db::set_step_from(tx, key, "running", &patch, now)?;
            if db::step_by_task(tx, task_id)?.is_none() {
                local.stop.push(task_id.to_owned());
            }
            return Ok(local);
        }
        if db::attach_task(tx, key, task_id)? {
            local.publish(&key.run_id);
            settle_task_tx(tx, task_id, now, &mut local)?;
        }
        Ok(local)
    })?;
    fx.absorb(decided);
    Ok(())
}

/// Applies effects until none are left: stops, root settlements, delegations (whose own
/// settle-at-once may start more), then one entity event per changed run. A delegation that
/// fails ends its run with `start failed: <step>: <reason>`.
pub fn apply(ctx: &Ctx, db: &mut Connection, tasks: &dyn StepTasks, mut fx: Effects) {
    let mut published: Vec<String> = vec![];
    for _ in 0..64 {
        for id in std::mem::take(&mut fx.stop) {
            if let Err(e) = tasks.stop(ctx, &id) {
                eprintln!("workflow: could not stop task {id}: {}", e.message);
            }
        }
        for (root, status) in std::mem::take(&mut fx.roots) {
            crate::root::settle_root(ctx, &root, &status);
        }
        let choices = std::mem::take(&mut fx.choices);
        if !choices.is_empty() {
            let host = crate::deps::plugin_host(ctx);
            for key in choices {
                fx.absorb(crate::choose::check_choices(ctx, db, &host, &key));
            }
        }
        let pending = std::mem::take(&mut fx.delegate);
        if pending.is_empty() {
            if fx.stop.is_empty() && fx.roots.is_empty() && fx.choices.is_empty() {
                break;
            }
            published.append(&mut fx.runs);
            continue;
        }
        for key in pending {
            match delegate_row(ctx, db, tasks, &key) {
                Ok(more) => fx.absorb(more),
                // The row stays without a task; the loop's orphan pass delegates it again.
                Err(error) if transient(&error) => eprintln!(
                    "workflow: step {} of {} left for the next pass: {}",
                    key.step_id, key.run_id, error.message
                ),
                Err(error) => {
                    let reason = format!("start failed: {}: {}", key.step_id, error.message);
                    let failed = db::immediate(db, |tx| {
                        let mut local = Effects::default();
                        fail_run_tx(tx, &key.run_id, &reason, None, ctx.now, &mut local)?;
                        db::mark_advanced(tx, &key, ctx.now)?;
                        Ok(local)
                    });
                    match failed {
                        Ok(more) => fx.absorb(more),
                        Err(e) => {
                            eprintln!("workflow: could not fail run {}: {}", key.run_id, e.message)
                        }
                    }
                }
            }
        }
        published.append(&mut fx.runs);
    }
    published.append(&mut fx.runs);
    let mut seen = HashSet::new();
    let mut events: Vec<Value> = published
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .filter_map(|id| db::get_run(db, &id).ok().flatten())
        .inspect(|run| pacer_workflow_branch::cleanup::schedule::<crate::branch_ports::Owner>(ctx, run.into()))
        .map(|run| json!({"type": "entity", "data": {"kind": "run", "id": run.id, "value": run.entity_value()}}))
        .collect();
    let mut seen_questions = HashSet::new();
    events.extend(
        fx.questions
            .into_iter()
            .filter(|id| seen_questions.insert(id.clone()))
            .filter_map(|id| pacer_workflow_orchestration::questions::get(db, &id).ok())
            .map(|q| pacer_workflow_orchestration::questions::entity(&q)),
    );
    if !events.is_empty() {
        let _ = pacer_store::publish(ctx, &events);
    }
}

// ---- person and planner actions ----------------------------------------------------------

fn yes_no(answer: &str) -> String {
    let word = pacer_foundation::js_semantics::js_trim(answer).to_lowercase();
    if word == "yes" || word == "no" {
        word
    } else {
        answer.to_owned()
    }
}

/// `sanitizeAnswerNote`: control characters other than tab, newline and carriage return go.
pub fn sanitize_note(note: &str) -> String {
    note.chars()
        .filter(|c| {
            let n = *c as u32;
            !(n <= 0x08
                || n == 0x0b
                || n == 0x0c
                || (0x0e..=0x1f).contains(&n)
                || (0x7f..=0x9f).contains(&n))
        })
        .collect()
}

/// `answerHumanStep` by the person: the answer becomes the step's result and the run
/// advances, all in one transaction.
#[allow(clippy::too_many_arguments)]
pub fn answer_tx(
    ctx: &Ctx,
    tx: &Transaction<'_>,
    run_id: &str,
    step_id: &str,
    given: &str,
    note: Option<&str>,
    expect_rev: i64,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let run = db::require_run(tx, run_id)?;
    if run.is_terminal() {
        return Err(conflict(format!(
            "conflict: run {run_id} is {}",
            run.status
        )));
    }
    if run.rev != expect_rev {
        return Err(db::conflict_rev(run_id, expect_rev));
    }
    let row = db::steps_of_run(tx, run_id)?
        .into_iter()
        .rfind(|s| s.key.step_id == step_id && s.status == "waiting")
        .ok_or_else(|| {
            conflict(format!(
                "conflict: step {step_id} of {run_id} is not waiting for an answer"
            ))
        })?;
    let def = load_def(tx, &run)?;
    let Some(StepDef::Human(human)) = def.as_ref().and_then(|d| d.steps.get(step_id)) else {
        return Err(conflict(format!(
            "conflict: step {step_id} is not a human step"
        )));
    };
    let def = def
        .as_ref()
        .ok_or_else(|| internal("definition vanished"))?;
    let answer = if human.question.kind == pacer_workflow::schema::QuestionKind::YesNo {
        yes_no(given)
    } else {
        given.to_owned()
    };
    if human.approves.as_deref() == Some("publish") && (answer == "approve" || answer == "yes") {
        pacer_workflow_branch::publish::approve::<crate::branch_ports::Owner>(
            ctx,
            tx,
            &run.clone().into(),
            &row.key.clone().into(),
            &answer,
        )?;
    }
    let note = note.map(sanitize_note).filter(|n| !n.trim().is_empty());
    let result = match &note {
        Some(n) => json!({"answer": answer, "note": n}),
        None => json!({"answer": answer}),
    };
    let patch = StepPatch {
        status: "done".into(),
        result: Some(result.clone()),
        ended_at: Some(now),
        ..StepPatch::default()
    };
    if !db::set_step_from(tx, &row.key, "waiting", &patch, now)? {
        return Err(conflict(format!(
            "conflict: step {step_id} of {run_id} is not waiting for an answer"
        )));
    }
    fx.questions.extend(db::answer_human_question(
        tx,
        &row.key,
        &answer,
        note.as_deref(),
        "person",
        now,
    )?);
    mark_running(tx, run_id, now, fx)?;
    let claimed = db::get_step(tx, &row.key)?.ok_or_else(|| internal("step row vanished"))?;
    advance_tx(tx, def, &claimed, Some(&result), now, fx)?;
    Ok(())
}

pub use crate::fanout::MAX_STEP_RETRIES;
use crate::fanout::{actions, retries_spent};

/// `openFailedSteps`: failed rows of the step with no later attempt of the same branch,
/// earliest first (start time, then branch name).
fn open_failed(rows: &[StepRow], step_id: &str) -> Vec<StepRow> {
    let mut open: Vec<StepRow> = rows
        .iter()
        .filter(|f| f.key.step_id == step_id && f.status == "failed")
        .filter(|f| {
            !rows.iter().any(|s| {
                s.key.step_id == step_id
                    && s.key.branch == f.key.branch
                    && s.key.attempt > f.key.attempt
            })
        })
        .cloned()
        .collect();
    open.sort_by(|a, b| {
        a.started_at
            .total_cmp(&b.started_at)
            .then_with(|| a.key.branch.cmp(&b.key.branch))
    });
    open
}

/// What a skip or retry did, for the reply and the decision log: `dismiss` (an ordinary failed
/// fan-out branch), `skip` or `retry`.
pub struct Acted {
    pub mode: &'static str,
    pub row: StepRow,
}

fn escape_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{061C}' => out.push_str(&format!("\\u{:04X}", ch as u32)),
            other => out.push(other),
        }
    }
    out
}

/// `failedStepName`.
fn failed_name(row: &StepRow) -> String {
    row.branch().map_or_else(
        || row.key.step_id.clone(),
        |b| format!("{}/{}", row.key.step_id, escape_name(b)),
    )
}

/// `refuseUnlessAction`: the reason `retry` or `skip` is not open for this row.
fn refuse_unless(rows: &[StepRow], row: &StepRow, retry: bool) -> Result<(), CoreError> {
    let (can_retry, can_skip) = actions(rows, row);
    if (retry && can_retry) || (!retry && can_skip) {
        return Ok(());
    }
    if !row.key.branch.is_empty() && crate::fanout::joined(rows, row) {
        return Err(conflict(format!(
            "conflict: step {} already joined",
            row.key.step_id
        )));
    }
    if retry && retries_spent(rows, row) {
        return Err(not_allowed(format!(
            "step {} has reached the retry limit ({MAX_STEP_RETRIES})",
            failed_name(row)
        )));
    }
    Err(conflict(format!(
        "conflict: step {} is not actionable",
        failed_name(row)
    )))
}

/// `failedStepForAction`: the named branch, or the only open failure the action may take.
/// Several open actionable branches without a name are refused with how to choose.
fn failed_for_action(
    rows: &[StepRow],
    run_id: &str,
    step_id: &str,
    branch: Option<&str>,
    retry: bool,
) -> Result<StepRow, CoreError> {
    let open = open_failed(rows, step_id);
    if open.is_empty() {
        return Err(conflict(format!(
            "conflict: step {step_id} of {run_id} is not failed"
        )));
    }
    if let Some(b) = branch {
        let row = open.iter().find(|s| s.key.branch == b).ok_or_else(|| {
            conflict(format!(
                "conflict: step {step_id}/{} of {run_id} is not failed",
                escape_name(b)
            ))
        })?;
        refuse_unless(rows, row, retry)?;
        return Ok(row.clone());
    }
    let actionable: Vec<&StepRow> = open
        .iter()
        .filter(|r| {
            let (a, b) = actions(rows, r);
            a || b
        })
        .collect();
    if actionable.len() > 1 {
        let names: Vec<String> = actionable
            .iter()
            .map(|s| escape_name(s.branch().unwrap_or("(main)")))
            .collect();
        return Err(CoreError::new(
            Code::InvalidInput,
            format!(
                "step {step_id} has several open failures ({}); pass --branch to choose one",
                names.join(", ")
            ),
        ));
    }
    let eligible = open.iter().find(|r| {
        let (a, b) = actions(rows, r);
        if retry { a } else { b }
    });
    match eligible {
        Some(row) => Ok(row.clone()),
        None => {
            let named = actionable.first().copied().unwrap_or(&open[0]);
            refuse_unless(rows, named, retry)?;
            Err(conflict(format!(
                "conflict: step {step_id} of {run_id} is not actionable"
            )))
        }
    }
}

/// `claimFailedStep`: the person's rev check, the row still open, the step's wake-ups and
/// questions cleared and the run back to running.
fn claim_failed(
    tx: &Transaction<'_>,
    row: &StepRow,
    expect_rev: Option<i64>,
    now: f64,
    fx: &mut Effects,
) -> Result<(), CoreError> {
    let run = db::require_run(tx, &row.key.run_id)?;
    if run.is_terminal() {
        return Err(conflict(format!(
            "conflict: run {} is {}",
            run.id, run.status
        )));
    }
    if let Some(rev) = expect_rev {
        db::patch_run(tx, &run.id, Some(rev), &RunPatch::default(), now)?;
    }
    let root = db::root_run_id(tx, &run.id)?;
    let reference = step_wake_ref(&row.key);
    db::complete_wakeup(tx, &root, "step_failed", &reference, now)?;
    db::complete_wakeup(tx, &root, "step_invalid", &reference, now)?;
    fx.questions
        .extend(db::withdraw_questions(tx, &run.id, Some(&row.key))?);
    mark_running(tx, &run.id, now, fx)?;
    fx.publish(&run.id);
    Ok(())
}

/// `skipFailedStep` and `retryFailedStep`. A retried fan-out branch starts a new attempt of that
/// branch only; an ordinary failed branch is only dismissed by a skip (it stays failed, its join
/// is unchanged and nothing starts), while a held (review-rejected) branch is skipped as done and
/// goes through its join. Any other failure is skipped as done and advances.
#[allow(clippy::too_many_arguments)]
pub fn skip_or_retry_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    step_id: &str,
    branch: Option<&str>,
    expect_rev: Option<i64>,
    retry: bool,
    now: f64,
    fx: &mut Effects,
) -> Result<Acted, CoreError> {
    let run = db::require_run(tx, run_id)?;
    if run.is_terminal() {
        return Err(conflict(format!(
            "conflict: run {run_id} is {}",
            run.status
        )));
    }
    let def = load_def(tx, &run)?;
    if let Some(step) = def.as_ref().and_then(|d| d.steps.get(step_id))
        && let Some(kind) = unsupported_step(step)
    {
        return Err(CoreError::new(
            Code::Unavailable,
            format!("step type '{kind}' is not handled by this release yet"),
        ));
    }
    let rows = db::steps_of_run(tx, run_id)?;
    let row = failed_for_action(&rows, run_id, step_id, branch, retry)?;
    if !retry {
        pacer_workflow_branch::publish_hold::guard_skip::<crate::branch_ports::Owner>(
            tx,
            row.result.as_ref(),
        )?;
    }
    let Some(def) = def else {
        return Err(CoreError::new(
            Code::NotFound,
            if retry {
                format!("unknown step {step_id}")
            } else {
                format!("missing definition for run {run_id}")
            },
        ));
    };
    let fanout = match def.steps.get(step_id) {
        Some(StepDef::Fanout(f)) if !row.key.branch.is_empty() => Some(f),
        _ => None,
    };
    if retry {
        if !def.steps.contains_key(step_id) {
            return Err(CoreError::new(
                Code::NotFound,
                format!("unknown step {step_id}"),
            ));
        }
        if let Some(paused) = run.paused() {
            return Err(not_allowed(format!("run {run_id} is paused ({paused})")));
        }
        claim_failed(tx, &row, expect_rev, now, fx)?;
        db::mark_advanced(tx, &row.key, now)?;
        let attempt = db::next_attempt(tx, run_id, step_id)?;
        if fanout.is_some() {
            // Only this branch starts again; the rest of the fan-out stays as it is.
            let key = crate::fanout::insert_retry(tx, &row, attempt, now)?;
            db::touch_meaningful(tx, run_id, now)?;
            fx.delegate.push(key);
        } else {
            let fresh = db::require_run(tx, run_id)?;
            start_step_tx(tx, &fresh, &def, step_id, attempt, None, now, fx)?;
        }
        return Ok(Acted { mode: "retry", row });
    }
    if fanout.is_some() && !crate::fanout::is_held(&row) {
        claim_failed(tx, &row, expect_rev, now, fx)?;
        db::mark_advanced(tx, &row.key, now)?;
        let dismissed = db::get_step(tx, &row.key)?.ok_or_else(|| internal("step row vanished"))?;
        return Ok(Acted {
            mode: "dismiss",
            row: dismissed,
        });
    }
    let mut result = match &row.result {
        Some(Value::Object(prior)) => prior.clone(),
        _ => Map::new(),
    };
    result.insert("skipped".into(), json!(true));
    let result = Value::Object(result);
    claim_failed(tx, &row, expect_rev, now, fx)?;
    let patch = StepPatch {
        status: "done".into(),
        result: Some(result.clone()),
        ended_at: Some(now),
        ..StepPatch::default()
    };
    if !db::set_step_from(tx, &row.key, "failed", &patch, now)? {
        return Err(conflict(format!(
            "conflict: step {step_id} of {run_id} is not failed"
        )));
    }
    let done = db::get_step(tx, &row.key)?.ok_or_else(|| internal("step row vanished"))?;
    if let Some(fanout) = fanout {
        // A held branch goes through its join; never through one branch row's edges.
        crate::fanout::join_tx(tx, &def, &done, fanout, now, fx)?;
        return Ok(Acted {
            mode: "skip",
            row: done,
        });
    }
    // The skipped row was marked advanced when it failed; its edges fire now.
    tx.execute(
        "UPDATE workflow_steps SET advanced_at = NULL WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?",
        params![done.key.run_id, done.key.step_id, done.key.attempt, done.key.branch],
    )
    .map_err(internal)?;
    advance_tx(tx, &def, &done, Some(&result), now, fx)?;
    Ok(Acted {
        mode: "skip",
        row: done,
    })
}

#[cfg(test)]
#[path = "tests/engine.rs"]
pub(crate) mod tests;
