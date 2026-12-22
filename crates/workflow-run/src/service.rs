//! The run operations' bodies, synchronous (the ops run them on a blocking thread): each
//! opens the store, makes its transition in one transaction and applies the effects.
use crate::db;
use crate::deps::StepTasks;
use crate::engine::{self, Effects, apply, load_def, unsupported_step};
use crate::model::{RunRow, StepRow, new_id};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_plugin_registry::Host;
use pacer_workflow::defs::internal;
use pacer_workflow::plugins::assert_definition_startable;
use pacer_workflow::schema::{StepDef, WorkflowDef};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashSet;

/// `run.start` input after its parameter checks.
#[derive(Debug, Clone, Default)]
pub struct StartInput {
    pub workflow: String,
    pub repo: String,
    pub brief: String,
    pub title: Option<String>,
    pub priority: Option<String>,
    pub publish: Option<String>,
    pub origin: Option<String>,
    /// Files the run branch starts with (`canvas.kind.build`): the branch is made before the row.
    pub seed: Option<pacer_workflow_branch::seed::RunSeed>,
    /// The id a seeded run is written with (set by [`start`], never by a caller).
    pub preset_id: Option<String>,
}

/// A `choose_workflow` child (`startRun`'s `child` options): it runs under the root's planner
/// and orchestrator, inherits the parent's step mode, priority and origin, and has no budget of
/// its own.
#[derive(Debug, Clone)]
pub struct ChildStart {
    pub parent: RunRow,
    pub parent_step: String,
    pub planner: Option<String>,
    pub orchestrator_task_id: Option<String>,
    pub session_id: Option<String>,
    pub publish_draft: bool,
}

const UNRESOLVED_PROJECT_KEY: &str = "unresolved";

/// `resolveRunProjectKey`: a project key as given, an absolute path's verified repository
/// key, else `unresolved`.
pub fn resolve_project_key(ctx: &Ctx, value: &str) -> String {
    if pacer_config::project_messaging::project_key(value) {
        return value.to_owned();
    }
    if !std::path::Path::new(value).is_absolute() {
        return UNRESOLVED_PROJECT_KEY.into();
    }
    match pacer_repos::resolve_repo_read_only(ctx, value, false) {
        Ok(repo) if repo["identityUnverified"] != json!(true) => repo["key"]
            .as_str()
            .filter(|k| pacer_config::project_messaging::project_key(k))
            .map_or_else(|| UNRESOLVED_PROJECT_KEY.into(), str::to_owned),
        _ => UNRESOLVED_PROJECT_KEY.into(),
    }
}

fn letter_at(index: u32) -> String {
    let mut i = i64::from(index);
    let mut out = String::new();
    loop {
        out.insert(0, char::from(b'A' + (i % 26) as u8));
        i = i / 26 - 1;
        if i < 0 {
            return out;
        }
    }
}

fn next_letter(used: &HashSet<String>) -> String {
    let taken: HashSet<String> = used.iter().map(|l| l.to_uppercase()).collect();
    (0..)
        .map(letter_at)
        .find(|l| !taken.contains(l))
        .unwrap_or_else(|| "A".into())
}

/// `insertRun`: a running run at rev 1 with the next free letter; a root run gets the turn
/// budget, a child the parent's links and the root's planner.
pub(crate) fn insert_run(
    tx: &Connection,
    def: &WorkflowDef,
    input: &StartInput,
    child: Option<&ChildStart>,
    project_key: &str,
    now: f64,
) -> Result<String, CoreError> {
    let id = input.preset_id.clone().unwrap_or_else(|| new_id("run_"));
    let (budget, spent) = if child.is_some() {
        (None, None)
    } else {
        let budget = def.policy.as_ref().and_then(|p| p.budget.as_ref());
        let budget = json!({
            "orchestrator_turns": budget.and_then(|b| b.orchestrator_turns).unwrap_or(60),
            "message_turns": budget.and_then(|b| b.message_turns).unwrap_or(20),
        });
        let spent = json!({"orchestrator_turns": 0, "message_turns": 0});
        (Some(budget.to_string()), Some(spent.to_string()))
    };
    let parent = child.map(|c| &c.parent);
    let step_mode = parent
        .and_then(|p| p.step_mode.clone())
        .unwrap_or_else(|| "work_node".into());
    let priority = match parent {
        Some(p) => p.priority().to_owned(),
        None => input.priority.clone().unwrap_or_else(|| "normal".into()),
    };
    let origin = match parent {
        Some(p) => p.origin.clone(),
        None => input.origin.clone(),
    };
    let publish = match child {
        Some(c) => c.publish_draft.then(|| "draft".to_owned()),
        None => input.publish.clone(),
    };
    let letter = next_letter(&db::used_letters(tx)?);
    tx.execute(
        "INSERT INTO workflow_runs(id, workflow, version, repo, brief, title, status, reason, loops, rev, created_at, updated_at, parent_run_id, parent_step, planner, orchestrator_task_id, session_id, budget, spent, step_mode, root_task_id, priority, paused_reason, letter, meaningful_at, entry_lease_until, entry_owner, entry_seed, entry_start_attempts, origin, project_key, publish_opt_in) VALUES (?, ?, ?, ?, ?, ?, 'running', NULL, '{}', 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, NULL, ?, ?, NULL, NULL, NULL, 0, ?, ?, ?)",
        params![
            id,
            def.id,
            def.version as i64,
            input.repo,
            input.brief,
            input.title.clone().unwrap_or_else(|| def.id.clone()),
            now,
            now,
            parent.map(|p| p.id.clone()),
            child.map(|c| c.parent_step.clone()),
            child.and_then(|c| c.planner.clone()),
            child.and_then(|c| c.orchestrator_task_id.clone()),
            child.and_then(|c| c.session_id.clone()),
            budget,
            spent,
            step_mode,
            priority,
            letter,
            now,
            origin,
            project_key,
            publish,
        ],
    )
    .map_err(internal)?;
    Ok(id)
}

/// `startRun` for a root run (`run.start`); `auto` runs the `workflows.router` definition.
pub fn start_run(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    host: &Host,
    input: &StartInput,
) -> Result<Value, CoreError> {
    if input.workflow == "auto" {
        let router = crate::choose::router_id(ctx)?;
        let installed = pacer_workflow::defs::with_store(ctx, |db| {
            pacer_workflow::plugin_store::row_by_ref(db, &router)
        })?;
        if installed.is_none() {
            return Err(CoreError::new(
                Code::NotFound,
                format!("workflows.router '{router}' is not installed (run.start auto)"),
            ));
        }
        let routed = StartInput {
            workflow: router,
            ..input.clone()
        };
        return start(ctx, tasks, host, &routed, None).map(|run| run.to_value());
    }
    start(ctx, tasks, host, input, None).map(|run| run.to_value())
}

/// `startRun`: the start gate, the run row and its entry step in one transaction, then the
/// entry's task. A delegation that fails ends the run with `start failed: <reason>` and is the
/// reply. A child run passes the same gate (only generated children, S6.W4, skip it).
pub fn start(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    host: &Host,
    input: &StartInput,
    child: Option<&ChildStart>,
) -> Result<RunRow, CoreError> {
    assert_definition_startable(ctx, host, &input.workflow)?;
    let mut db = db::open(ctx)?;
    let def = pacer_workflow::plugin_store::row_by_ref(&db, &input.workflow)?
        .and_then(|row| WorkflowDef::from_json(&row.def).ok())
        .ok_or_else(|| {
            CoreError::new(
                Code::NotFound,
                format!("unknown workflow '{}'", input.workflow),
            )
        })?;
    if input.brief.trim().is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "brief is required"));
    }
    if input.repo.is_empty() {
        return Err(CoreError::new(Code::InvalidInput, "repo is required"));
    }
    if let Some(kind) = def.steps.values().find_map(unsupported_step) {
        return Err(CoreError::new(
            Code::Unavailable,
            format!(
                "workflow '{}' has {kind} steps, which this release does not run yet",
                def.id
            ),
        ));
    }
    let project_key = resolve_project_key(ctx, &input.repo);
    let now = ctx.now;
    let mode = crate::pacing::mode(ctx);
    // A seeded run's branch (its base plus one commit of the seed) exists before its row, and
    // the row is written with it: no tick can find the run runnable without its seed. A row
    // that cannot be written takes the branch back.
    let seeded = match (&input.seed, child) {
        (Some(seed), None) => Some(seed_branch(ctx, &db, input, seed)?),
        _ => None,
    };
    let input = &StartInput {
        preset_id: seeded.as_ref().map(|s| s.0.clone()),
        ..input.clone()
    };
    let started = db::immediate(&mut db, |tx| {
        let mut fx = Effects::default();
        let run_id = insert_run(tx, &def, input, child, &project_key, now)?;
        if let Some((_, branch, base)) = &seeded {
            tx.execute(
                "UPDATE workflow_runs SET branch = ?, base_ref = ?, base_sha = ? WHERE id = ?",
                params![branch, base.0, base.1, run_id],
            )
            .map_err(internal)?;
        }
        fx.publish(&run_id);
        let run = crate::pacing::sync(tx, &db::require_run(tx, &run_id)?, &mode, now)?;
        if run.paused().is_some() {
            return Ok((run_id, fx));
        }
        if matches!(def.steps.get(&def.entry), Some(StepDef::End {})) {
            engine::set_status(tx, &run_id, "done", None, None, now, &mut fx)?;
        } else {
            engine::start_step_tx(tx, &run, &def, &def.entry, 1, None, now, &mut fx)?;
        }
        Ok((run_id, fx))
    });
    if let Some((id, branch, _)) = &seeded {
        if started.is_err() {
            pacer_workflow_branch::seed::drop_seeded_branch(ctx, &input.repo, branch);
        }
        pacer_workflow_branch::seed::seeding_done(ctx, id);
    }
    let (run_id, fx) = started?;
    let entry = crate::model::StepKey {
        run_id: run_id.clone(),
        step_id: def.entry.clone(),
        attempt: 1,
        branch: String::new(),
    };
    let delegated = if fx.delegate.contains(&entry) {
        let mut rest = fx;
        rest.delegate.retain(|k| *k != entry);
        apply(ctx, &mut db, tasks, rest);
        engine::delegate_row(ctx, &mut db, tasks, &entry)
    } else {
        apply(ctx, &mut db, tasks, fx);
        Ok(Effects::default())
    };
    match delegated {
        Ok(more) => apply(ctx, &mut db, tasks, more),
        // A busy store or a lock another writer holds: the entry row stays without a task and
        // the loop's orphan pass delegates it, as `apply` does for later steps.
        Err(error) if engine::transient(&error) => eprintln!(
            "workflow: entry of {run_id} left for the next pass: {}",
            error.message
        ),
        Err(error) => {
            let reason = format!("start failed: {}", error.message);
            let failed = db::immediate(&mut db, |tx| {
                let mut fx = Effects::default();
                engine::fail_run_tx(tx, &run_id, &reason, None, now, &mut fx)?;
                Ok(fx)
            });
            if let Ok(fx) = failed {
                apply(ctx, &mut db, tasks, fx);
            }
            return Err(error);
        }
    }
    db::require_run(&db, &run_id)
}

/// Makes the seeded run branch before the run's row: `(run id, branch, (base ref, base sha))`.
fn seed_branch(
    ctx: &Ctx,
    db: &Connection,
    input: &StartInput,
    seed: &pacer_workflow_branch::seed::RunSeed,
) -> Result<(String, String, (String, String)), CoreError> {
    use pacer_workflow_branch::seed;
    let id = new_id("run_");
    let branch = pacer_workflow_branch::branch::run_branch_name(&id);
    seed::drop_orphan_seeded_branches(ctx, |run| matches!(db::get_run(db, run), Ok(Some(_))));
    seed::note_seeding(ctx, &id, &input.repo)?;
    if let Err(error) = seed::create_seeded_branch(ctx, &input.repo, &branch, seed) {
        seed::seeding_done(ctx, &id);
        return Err(error);
    }
    Ok((id, branch, (seed.base_ref.clone(), seed.base_sha.clone())))
}

/// `run.choose`: the child run the step chose.
#[allow(clippy::too_many_arguments)]
pub fn choose(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    host: &Host,
    run_id: &str,
    step_id: &str,
    workflow: &str,
    reason: &str,
) -> Result<Value, CoreError> {
    crate::choose::choose(ctx, tasks, host, run_id, step_id, workflow, reason).map(|r| r.to_value())
}

/// `run.answer`.
pub fn answer(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    run_id: &str,
    step_id: &str,
    given: &str,
    note: Option<&str>,
    expect_rev: i64,
) -> Result<Value, CoreError> {
    let db = db::open(ctx)?;
    let run = db::require_run(&db, run_id)?;
    if engine::load_def(&db, &run)?
        .is_some_and(|d| matches!(d.steps.get(step_id), Some(StepDef::Generate(_))))
    {
        drop(db);
        return crate::generate::answer(
            ctx, tasks, run_id, step_id, given, note, expect_rev, false,
        );
    }
    drop(db);
    let mut db = db::open(ctx)?;
    pacer_workflow_branch::publish::adopt_for_answer::<crate::branch_ports::Owner>(
        ctx,
        &mut db,
        &run.into(),
        step_id,
        given,
        expect_rev,
    )?;
    let fx = db::immediate(&mut db, |tx| {
        let mut fx = Effects::default();
        engine::answer_tx(
            ctx, tx, run_id, step_id, given, note, expect_rev, ctx.now, &mut fx,
        )?;
        Ok(fx)
    })?;
    apply(ctx, &mut db, tasks, fx);
    Ok(db::require_run(&db, run_id)?.to_value())
}

/// `run.stop`: the run row as `stopRun` returns it.
pub fn stop(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    run_id: &str,
    expect_rev: i64,
) -> Result<Value, CoreError> {
    let mut db = db::open(ctx)?;
    let fx = db::immediate(&mut db, |tx| {
        let run = db::require_run(tx, run_id)?;
        if run.is_terminal() {
            return Err(engine::conflict(format!(
                "conflict: run {run_id} is {}",
                run.status
            )));
        }
        if run.rev != expect_rev {
            return Err(db::conflict_rev(run_id, expect_rev));
        }
        let mut fx = Effects::default();
        engine::stop_run_tx(tx, run_id, ctx.now, &mut fx)?;
        Ok(fx)
    })?;
    apply(ctx, &mut db, tasks, fx);
    Ok(db::require_run(&db, run_id)?.to_value())
}

/// `step.skip` / `step.retry` by the person: the action, its decision, and the reply.
pub fn skip_or_retry(
    ctx: &Ctx,
    tasks: &dyn StepTasks,
    run_id: &str,
    step_id: &str,
    branch: Option<&str>,
    expect_rev: i64,
    retry: bool,
) -> Result<Value, CoreError> {
    let mut db = db::open(ctx)?;
    let kind = if retry { "retry" } else { "skip" };
    let (acted, fx) = db::immediate(&mut db, |tx| {
        let mut fx = Effects::default();
        let acted = engine::skip_or_retry_tx(
            tx,
            run_id,
            step_id,
            branch,
            Some(expect_rev),
            retry,
            ctx.now,
            &mut fx,
        )?;
        let named = acted.row.branch().map_or_else(
            || acted.row.key.step_id.clone(),
            |b| format!("{}/{b}", acted.row.key.step_id),
        );
        db::record_decision(
            tx,
            &acted.row.key,
            "person",
            kind,
            &named,
            &format!("the person chose to {kind} the failed step"),
            ctx.now,
        )?;
        Ok((acted, fx))
    })?;
    apply(ctx, &mut db, tasks, fx);
    let run = db::require_run(&db, run_id)?;
    let mut out = run.entity_value();
    let mut action = json!({"mode": acted.mode, "step": acted.row.key.step_id});
    if let Some(b) = acted.row.branch() {
        action["branch"] = json!(b);
    }
    action["attempt"] = json!(acted.row.key.attempt);
    out["action"] = action;
    Ok(out)
}

/// `step.result`: the step row after the result is recorded.
pub fn step_result(ctx: &Ctx, task_id: &str, result: &Value) -> Result<Value, CoreError> {
    let mut db = db::open(ctx)?;
    crate::branch::assert_step_committed(ctx, &db, task_id)?;
    let row = engine::record_step_result(&mut db, task_id, result)?;
    Ok(row.to_value())
}

/// `run.list`: store rows, oldest first, optionally by status.
pub fn list(ctx: &Ctx, status: Option<&str>) -> Result<Value, CoreError> {
    let db = db::open(ctx)?;
    let person = crate::participant::include_decisions(ctx, &db)?;
    let rows = db::list_runs(&db, status)?;
    let mut visible = Vec::new();
    for run in rows {
        if person || crate::participant::assert_read(ctx, &db, &run.id).is_ok() {
            visible.push(run.to_value());
        }
    }
    Ok(Value::Array(visible))
}

fn definition_projection(def: &WorkflowDef) -> Value {
    let edges: Vec<Value> = def
        .edges
        .iter()
        .map(|e| {
            let mut edge = json!({"from": e.from, "to": e.to});
            if let Some(when) = &e.when {
                edge["when"] = json!(when);
            }
            if let Some(max) = e.max_loops {
                edge["maxLoops"] = json!(max);
            }
            edge
        })
        .collect();
    let mut steps = serde_json::Map::new();
    for (id, step) in &def.steps {
        let value = match step {
            StepDef::Fanout(f) => json!({"type": "fanout", "branches": f.branches}),
            other => {
                let kind = serde_json::to_value(other)
                    .ok()
                    .and_then(|v| v["type"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                json!({"type": kind})
            }
        };
        steps.insert(id.clone(), value);
    }
    json!({"entry": def.entry, "edges": edges, "steps": steps})
}

fn decisions(db: &Connection, run_id: &str) -> Result<Value, CoreError> {
    let mut stmt = db
        .prepare(
            "SELECT id, run_id, step_id, attempt, actor, kind, choice, reason, at FROM workflow_decisions WHERE run_id = ? ORDER BY at, rowid",
        )
        .map_err(internal)?;
    let rows = stmt
        .query_map([run_id], |r| {
            let mut d = json!({
                "id": r.get::<_, String>(0)?,
                "runId": r.get::<_, String>(1)?,
                "stepId": r.get::<_, String>(2)?,
                "attempt": r.get::<_, i64>(3)?,
                "actor": r.get::<_, String>(4)?,
                "kind": r.get::<_, String>(5)?,
                "choice": r.get::<_, String>(6)?,
                "reason": r.get::<_, String>(7)?,
            });
            d["at"] = crate::model::num(r.get::<_, f64>(8)?);
            Ok(d)
        })
        .map_err(internal)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
        .map_err(internal)
}

/// `run.get` for the person: the run entity, its steps (with the task's routing when it was
/// routed by tool needs), the decision log and the exact definition's graph.
pub fn get(ctx: &Ctx, run_id: &str, with_decisions: bool) -> Result<Value, CoreError> {
    let db = db::open(ctx)?;
    let person = crate::participant::include_decisions(ctx, &db)?;
    if !person {
        crate::participant::assert_read(ctx, &db, run_id)?;
    }
    let run = db::require_run(&db, run_id)?;
    let steps: Vec<Value> = db::steps_of_run(&db, run_id)?
        .iter()
        .map(|step: &StepRow| {
            let mut value = step.to_value();
            value["skipBlockedByPublish"] =
                json!(!pacer_workflow_branch::publish_hold::skip_allowed::<
                    crate::branch_ports::Owner,
                >(&db, step.result.as_ref(),)?);
            let route = step
                .task_id
                .as_deref()
                .and_then(|t| db::read_task(&db, t).ok().flatten())
                .and_then(|t| t.get("toolRoute").cloned())
                .filter(|r| r.is_object());
            if let Some(route) = route {
                value["routing"] = json!({
                    "chosen": route["chosen"], "why": route["why"],
                    "missing": route["missing"], "qualified": route["qualified"],
                });
            }
            Ok(value)
        })
        .collect::<Result<_, CoreError>>()?;
    let mut out = json!({
        "run": run.entity_value(),
        "steps": steps,
        "graphs": crate::generate::summaries(&db, run_id)?,
        "artifacts": crate::artifacts::list(&db, run_id)?,
    });
    if person && let Some(hold) = publication_hold(&db, run_id)? {
        out["publicationHold"] = hold;
    }
    for step in db::steps_of_run(&db, run_id)? {
        let prior = crate::generate::result(&step);
        if step.status == "waiting"
            && prior.get("pendingApproval") == Some(&json!(true))
            && let Some(version) = prior.get("graphVersion").and_then(Value::as_i64)
        {
            let mut pending =
                json!({"stepId":step.key.step_id,"attempt":step.key.attempt,"version":version});
            if let Some((graph, _)) = crate::generate::graph(&db, &step.key, version)? {
                pending["graph"] = serde_json::to_value(graph).map_err(internal)?;
            }
            for k in ["replanSummary", "replanDiff"] {
                if let Some(v) = prior.get(k) {
                    pending[k] = v.clone();
                }
            }
            out["pendingApproval"] = pending;
            break;
        }
    }
    if with_decisions && person {
        out["decisions"] = decisions(&db, run_id)?;
    }
    if let Some(row) = pacer_workflow::defs::find(&db, &run.workflow, run.version)?
        && let Ok(def) = WorkflowDef::from_json(&row.def)
    {
        out["definition"] = definition_projection(&def);
    }
    Ok(out)
}

/// Starts the entry of a live run with no step rows (a run the TypeScript service inserted
/// and never started). Returns whether it did.
pub fn start_missing_entry(
    ctx: &Ctx,
    db: &mut Connection,
    run: &RunRow,
) -> Result<Effects, CoreError> {
    let Some(def) = load_def(db, run)? else {
        return Err(crate::engine::missing_definition(&run.id));
    };
    db::immediate(db, |tx| {
        let mut fx = Effects::default();
        let fresh = db::require_run(tx, &run.id)?;
        if fresh.is_terminal()
            || fresh.paused().is_some()
            || !db::steps_of_run(tx, &run.id)?.is_empty()
        {
            return Ok(fx);
        }
        if matches!(def.steps.get(&def.entry), Some(StepDef::End {})) {
            engine::set_status(tx, &run.id, "done", None, None, ctx.now, &mut fx)?;
            return Ok(fx);
        }
        if def
            .steps
            .get(&def.entry)
            .is_some_and(|s| unsupported_step(s).is_some())
        {
            return Ok(fx);
        }
        engine::start_step_tx(tx, &fresh, &def, &def.entry, 1, None, ctx.now, &mut fx)?;
        Ok(fx)
    })
}

/// Service-owned hold and stop action, shared with the publication backstop.
fn publication_hold(db: &Connection, id: &str) -> Result<Option<Value>, CoreError> {
    let live = db::live_runs(db)?
        .iter()
        .map(Into::into)
        .collect::<Vec<_>>();
    for hold in pacer_workflow_branch::publish_hold::holds::<crate::branch_ports::Owner>(db, &live)?
    {
        let root = db::root_run_id(db, &hold.run.id)?;
        if hold.run.id != id && root != id {
            continue;
        }
        let stop = db::require_run(db, &root)?;
        let name = |title: &str, workflow: &str| {
            let title = pacer_foundation::js_semantics::js_trim(title);
            if title.is_empty() {
                workflow.to_owned()
            } else {
                title.to_owned()
            }
        };
        return Ok(Some(json!({
            "run": {"id":hold.run.id,"name":name(&hold.run.title, &hold.run.workflow)},
            "action": {"op":"run.stop","params":{"id":stop.id,"expect_rev":stop.rev}},
            "stopName":name(&stop.title, &stop.workflow),
        })));
    }
    Ok(None)
}
