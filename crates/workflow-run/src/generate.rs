//! Transactional graph submission, version storage and approval (`generate.ts`).
use crate::{
    db, engine,
    model::{RunRow, StepKey, StepRow, step_wake_ref},
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::{
    WorkflowError,
    defs::internal,
    generate as limits,
    schema::{GenerateStep, StepDef, WorkflowDef},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

pub(crate) fn result(row: &StepRow) -> Map<String, Value> {
    row.result
        .as_ref()
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}
pub(crate) fn write_result(
    db: &Connection,
    key: &StepKey,
    value: &Map<String, Value>,
) -> Result<(), CoreError> {
    db.execute("UPDATE workflow_steps SET result = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND branch = ?", params![Value::Object(value.clone()).to_string(), key.run_id, key.step_id, key.attempt, key.branch]).map_err(internal)?;
    Ok(())
}
pub(crate) fn waiting(db: &Connection, run: &str, step: &str) -> Result<StepRow, CoreError> {
    db::steps_of_run(db, run)?
        .into_iter()
        .rfind(|r| r.key.step_id == step && r.status == "waiting")
        .ok_or_else(|| {
            engine::conflict(format!("conflict: step {step} is not waiting for a graph"))
        })
}
fn step_def(db: &Connection, run: &RunRow, step: &str) -> Result<GenerateStep, CoreError> {
    match engine::load_def(db, run)?.and_then(|d| d.steps.get(step).cloned()) {
        Some(StepDef::Generate(g)) => Ok(g),
        _ => Err(engine::conflict(format!(
            "conflict: step {step} is not a generate step"
        ))),
    }
}
fn available(
    db: &Connection,
    run: &str,
    step: &str,
) -> Result<(RunRow, GenerateStep, StepRow), CoreError> {
    let run = db::require_run(db, run)?;
    if run.is_terminal() {
        return Err(engine::conflict(format!(
            "conflict: run {} is {}",
            run.id, run.status
        )));
    }
    let def = step_def(db, &run, step)?;
    let row = waiting(db, &run.id, step)?;
    let prior = result(&row);
    for (field, reason) in [
        ("childRunId", "already has a child run"),
        ("choosing", "is already starting a child"),
        ("pendingApproval", "is waiting for approval"),
    ] {
        if prior
            .get(field)
            .is_some_and(|v| v.is_string() || v == &json!(true))
        {
            return Err(engine::conflict(format!("conflict: step {step} {reason}")));
        }
    }
    let blocked: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id = ? AND step_id = ? AND attempt = ? AND asker_kind != 'human_step' AND status = 'open' AND blocks IN ('step', 'run'))", params![run.id, step, row.key.attempt], |r| r.get(0)).map_err(internal)?;
    if blocked {
        return Err(engine::conflict("step has an open blocking question"));
    }
    Ok((run, def, row))
}
fn errors_value(errors: &[WorkflowError]) -> Value {
    json!(
        errors
            .iter()
            .map(|e| json!({"path": e.path, "message": e.message}))
            .collect::<Vec<_>>()
    )
}
fn bump(db: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_runs SET rev = rev + 1, updated_at = ? WHERE id = ?",
        params![now, run],
    )
    .map_err(internal)?;
    Ok(())
}
fn note_errors(
    tx: &Transaction<'_>,
    row: &StepRow,
    def: &GenerateStep,
    errors: &[WorkflowError],
    now: f64,
) -> Result<Value, CoreError> {
    let mut prior = result(row);
    let count = prior
        .get("submitFails")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    prior.insert("submitFails".into(), json!(count));
    prior.insert("errors".into(), errors_value(errors));
    if count > def.retries.unwrap_or(2) {
        prior.remove("pendingApproval");
        prior.remove("reviseNote");
        db::set_step_from(
            tx,
            &row.key,
            "waiting",
            &db::StepPatch {
                status: "failed".into(),
                error: Some(format!(
                    "generate validation failed after {} retries",
                    def.retries.unwrap_or(2)
                )),
                ended_at: Some(now),
                result: Some(Value::Object(prior.clone())),
                ..Default::default()
            },
            now,
        )?;
        let root = db::root_run_id(tx, &row.key.run_id)?;
        db::enqueue_wakeup(tx, &root, "step_failed", &step_wake_ref(&row.key), now)?;
    } else {
        write_result(tx, &row.key, &prior)?;
    }
    bump(tx, &row.key.run_id, now)?;
    Ok(json!({"ok":false, "errors": errors_value(errors)}))
}

/// The exact stored graph version; versions are scoped to a generate attempt.
pub fn graph(
    db: &Connection,
    key: &StepKey,
    version: i64,
) -> Result<Option<(WorkflowDef, String)>, CoreError> {
    let raw: Option<(String, String)> = db.query_row("SELECT def, status FROM workflow_graphs WHERE run_id = ? AND step_id = ? AND attempt = ? AND version = ?", params![key.run_id, key.step_id, key.attempt, version], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(internal)?;
    raw.map(|(text, status)| {
        WorkflowDef::from_json(&text)
            .map(|g| (g, status))
            .map_err(internal)
    })
    .transpose()
}
pub fn summaries(db: &Connection, run: &str) -> Result<Vec<Value>, CoreError> {
    let mut stmt = db.prepare("SELECT step_id, attempt, version, status, def FROM workflow_graphs WHERE run_id = ? ORDER BY step_id, attempt, version").map_err(internal)?;
    stmt.query_map([run], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))).map_err(internal)?
        .map(|r| { let (step,attempt,version,status,text) = r.map_err(internal)?; let graph = WorkflowDef::from_json(&text).map_err(internal)?; Ok(json!({"stepId":step,"attempt":attempt,"version":version,"status":status,"stepCount":limits::runnable_count(&graph)})) }).collect()
}

/// Parse/shape failures consume the same retry budget as limits failures.
pub fn submit(ctx: &Ctx, run: &str, step: &str, source: &Value) -> Result<Value, CoreError> {
    let source = source
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| source.to_string());
    let parsed = pacer_workflow::parse::parse_workflow(&source);
    let mut db = db::open(ctx)?;
    db::immediate(&mut db, |tx| {
        // TS routes shape errors through noteGenerateSubmitErrors before the
        // valid-submission guards (including pending approval and child ownership).
        let run_row = db::require_run(tx, run)?;
        let step_def = step_def(tx, &run_row, step)?;
        let row = waiting(tx, run, step)?;
        if result(&row).get("choosing") == Some(&json!(true)) {
            return Err(engine::conflict(format!(
                "conflict: step {step} is already starting a child"
            )));
        }
        let mut graph = match &parsed {
            Ok(p) if p.clean && p.errors.is_empty() => {
                WorkflowDef::from_json(&pacer_workflow::definition_json(&p.def))
                    .map_err(internal)?
            }
            Ok(p) => return note_errors(tx, &row, &step_def, &p.errors, ctx.now),
            Err(errors) => return note_errors(tx, &row, &step_def, errors, ctx.now),
        };
        let (run, def, row) = available(tx, run, step)?;
        limits::force_human_must(&mut graph);
        let mut depth = 1;
        let mut parent = run.parent_run_id.clone();
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = parent {
            if !seen.insert(id.clone()) {
                return Err(internal("cycle in run parents"));
            }
            depth += 1;
            parent = db::require_run(tx, &id)?.parent_run_id;
        }
        let mut errors = limits::validate_generated(&graph, &def.limits, depth);
        let prior = result(&row);
        let baseline: Option<String> = tx.query_row("SELECT def FROM workflow_graphs WHERE run_id = ? AND step_id = ? ORDER BY attempt DESC, version DESC LIMIT 1", params![run.id,step], |r|r.get(0)).optional().map_err(internal)?;
        let baseline = baseline
            .map(|s| WorkflowDef::from_json(&s).map_err(internal))
            .transpose()?;
        let finished: Vec<String> = prior
            .get("replanFinished")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if let Some(previous) = &baseline {
            errors.extend(pacer_workflow::replan::keep_finished(
                previous, &graph, &finished,
            ));
        }
        errors.truncate(limits::MAX_ERRORS);
        if !errors.is_empty() {
            return note_errors(tx, &row, &def, &errors, ctx.now);
        }
        let version: i64 = tx.query_row("SELECT COALESCE(MAX(version), 0) + 1 FROM workflow_graphs WHERE run_id = ? AND step_id = ? AND attempt = ?", params![run.id, step, row.key.attempt], |r| r.get(0)).map_err(internal)?;
        tx.execute("INSERT INTO workflow_graphs(run_id, step_id, attempt, version, def, status, created_at) VALUES (?, ?, ?, ?, ?, 'proposed', ?)", params![run.id, step, row.key.attempt, version, graph.to_json(), ctx.now]).map_err(internal)?;
        let mut prior = result(&row);
        prior.insert("graphVersion".into(), json!(version));
        prior.insert("submitFails".into(), json!(0));
        prior.remove("reviseNote");
        if prior.contains_key("replanMode") {
            let diff = baseline
                .as_ref()
                .map(|b| pacer_workflow::replan::graph_diff(b, &graph))
                .unwrap_or(json!({"added":[],"removed":[],"changed":[]}));
            let failed = prior
                .get("replanFailedStep")
                .and_then(Value::as_str)
                .unwrap_or("(unknown)");
            prior.insert(
                "replanSummary".into(),
                json!(pacer_workflow::replan::summary(&diff, failed)),
            );
            prior.insert("replanDiff".into(), diff);
        }
        if def.approval.is_some() || prior.get("replanMode").and_then(Value::as_str) == Some("ask")
        {
            let approval = def
                .approval
                .unwrap_or(pacer_workflow::schema::Decision::Must);
            prior.insert("pendingApproval".into(), json!(true));
            prior.insert(
                "approval".into(),
                serde_json::to_value(approval).map_err(internal)?,
            );
            let root_id = db::root_run_id(tx, &run.id)?;
            let root = db::require_run(tx, &root_id)?;
            let auto = may_approve(&root, step, &def, &prior);
            pacer_workflow_orchestration::questions::raise_approval::<
                crate::orchestration_ports::Owner,
            >(
                tx,
                &row.key.clone().into(),
                &Value::Object(prior.clone()),
                if auto { "orchestrator" } else { "person" },
                ctx.now,
            )?;
            if auto {
                db::enqueue_wakeup(tx, &root_id, "question", &step_wake_ref(&row.key), ctx.now)?;
            }
        }
        write_result(tx, &row.key, &prior)?;
        bump(tx, &run.id, ctx.now)?;
        db::record_decision(
            tx,
            &row.key,
            "orchestrator",
            "submit_graph",
            &format!("v{version}"),
            "submit generated graph",
            ctx.now,
        )?;
        Ok(json!({"ok":true, "errors":[], "version": version}))
    })
}

pub fn may_approve(
    root: &RunRow,
    step: &str,
    def: &GenerateStep,
    prior: &Map<String, Value>,
) -> bool {
    root.auto == Some(1)
        && def.approval == Some(pacer_workflow::schema::Decision::Auto)
        && prior.get("replanMode").and_then(Value::as_str) != Some("ask")
        && !root
            .strict_steps
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .unwrap_or_default()
            .iter()
            .any(|s| s == step)
}

/// Entry point used by the operation: publish after commit, then start an unguarded graph.
pub fn submit_and_start(
    ctx: &Ctx,
    tasks: &dyn crate::deps::StepTasks,
    run: &str,
    step: &str,
    source: &Value,
) -> Result<Value, CoreError> {
    let reply = submit(ctx, run, step, source)?;
    let mut db = db::open(ctx)?;
    if reply["ok"] == true {
        let fx = db::immediate(&mut db, |tx| {
            finish_submission_tx(
                tx,
                run,
                step,
                reply["version"].as_i64().unwrap_or(0),
                ctx.now,
            )
        })?;
        engine::apply(ctx, &mut db, tasks, fx);
    }
    let mut fx = engine::Effects::default();
    fx.questions.extend(
        pacer_workflow_orchestration::questions::list(&db, Some(run), Some("open"))?
            .into_iter()
            .filter(|q| q["askerKind"] == "human_step" && q["stepId"] == step)
            .filter_map(|q| q["id"].as_str().map(str::to_owned)),
    );
    fx.publish(run);
    engine::apply(ctx, &mut db, tasks, fx);
    Ok(reply)
}

/// A recovery tick can finish this submission before its originating door resumes.
/// Only the same graph version is idempotent; a superseding submission still conflicts.
pub(crate) fn finish_submission_tx(
    tx: &Transaction<'_>,
    run: &str,
    step: &str,
    version: i64,
    now: f64,
) -> Result<engine::Effects, CoreError> {
    let row = db::steps_of_run(tx, run)?
        .into_iter()
        .rfind(|r| r.key.step_id == step)
        .ok_or_else(|| engine::conflict("generate step vanished"))?;
    let prior = result(&row);
    if prior.get("graphVersion").and_then(Value::as_i64) != Some(version) {
        return Err(engine::conflict("graph version changed"));
    }
    if prior.get("childRunId").is_some_and(Value::is_string)
        || prior.get("pendingApproval") == Some(&json!(true))
    {
        return Ok(engine::Effects::default());
    }
    start_child_tx(tx, run, step, version, now)
}

/// Graph approval and child insertion share one transaction, eliminating a partial claim.
fn start_child_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    step: &str,
    version: i64,
    now: f64,
) -> Result<engine::Effects, CoreError> {
    let run = db::require_run(tx, run_id)?;
    if run.is_terminal() {
        return Err(engine::conflict("run ended"));
    }
    let row = waiting(tx, run_id, step)?;
    let mut prior = result(&row);
    if prior.contains_key("childRunId") || prior.get("choosing") == Some(&json!(true)) {
        return Err(engine::conflict("step already has a child"));
    }
    if prior.get("graphVersion").and_then(Value::as_i64) != Some(version) {
        return Err(engine::conflict("graph version changed"));
    }
    let (mut graph, status) = graph(tx, &row.key, version)?.ok_or_else(|| {
        CoreError::new(Code::NotFound, format!("unknown graph version {version}"))
    })?;
    if !matches!(status.as_str(), "proposed" | "approved") {
        return Err(engine::conflict(format!(
            "graph version {version} is {status}"
        )));
    }
    let mut ancestor = Some(run.id.clone());
    while let Some(id) = ancestor {
        let r = db::require_run(tx, &id)?;
        if r.paused().is_some() {
            return Err(engine::conflict(format!("run tree is paused at {id}")));
        }
        ancestor = r.parent_run_id;
    }
    graph.id = format!("gen/{run_id}/{step}/a{}/v{version}", row.key.attempt);
    graph.version = 1;
    let text = graph.to_json();
    if let Some(existing) = pacer_workflow::defs::find(tx, &graph.id, 1)?
        && existing.source != text
    {
        return Err(engine::conflict(format!(
            "conflict: definition {}@1 already exists with a different source",
            graph.id
        )));
    }
    tx.execute("INSERT OR IGNORE INTO workflow_defs(id, version, source, def, added_at, origin, disabled, invalid) VALUES (?, 1, ?, ?, ?, 'manual', 0, 0)", params![graph.id, text, text, now]).map_err(internal)?;
    let root = db::require_run(tx, &db::root_run_id(tx, run_id)?)?;
    let input = crate::service::StartInput {
        workflow: graph.id.clone(),
        repo: run.repo.clone(),
        brief: run.brief.clone(),
        title: Some(format!("{} · {}", run.title, graph.id)),
        ..Default::default()
    };
    let child_opts = crate::service::ChildStart {
        parent: run.clone(),
        parent_step: step.into(),
        planner: root.planner,
        orchestrator_task_id: root.orchestrator_task_id,
        session_id: root.session_id,
        publish_draft: root.publish_opt_in.as_deref() == Some("draft")
            || run.publish_opt_in.as_deref() == Some("draft"),
    };
    let child_id = crate::service::insert_run(
        tx,
        &graph,
        &input,
        Some(&child_opts),
        run.project_key.as_deref().unwrap_or("unresolved"),
        now,
    )?;
    prior.insert("childRunId".into(), json!(child_id));
    for k in ["pendingApproval", "choosing", "choosingAt", "replanMode"] {
        prior.remove(k);
    }
    write_result(tx, &row.key, &prior)?;
    tx.execute("UPDATE workflow_graphs SET status = 'approved' WHERE run_id = ? AND step_id = ? AND attempt = ? AND version = ?", params![run_id,step,row.key.attempt,version]).map_err(internal)?;
    let mut fx = engine::Effects::default();
    let child = db::require_run(tx, &child_id)?;
    if !crate::replan::seed_tx(tx, &child, &graph, &prior, now, &mut fx)? {
        engine::start_step_tx(tx, &child, &graph, &graph.entry, 1, None, now, &mut fx)?;
    }
    for cause in ["orchestrator_step", "question", "replan"] {
        db::complete_wakeup(
            tx,
            &db::root_run_id(tx, run_id)?,
            cause,
            &step_wake_ref(&row.key),
            now,
        )?;
    }
    bump(tx, run_id, now)?;
    fx.publish(run_id);
    fx.publish(&child_id);
    Ok(fx)
}

#[allow(clippy::too_many_arguments)]
pub fn answer(
    ctx: &Ctx,
    tasks: &dyn crate::deps::StepTasks,
    run_id: &str,
    step: &str,
    answer: &str,
    note: Option<&str>,
    rev: i64,
    orchestrator: bool,
) -> Result<Value, CoreError> {
    let mut db = db::open(ctx)?;
    let fx = db::immediate(&mut db, |tx| {
        answer_tx(ctx, tx, run_id, step, answer, note, rev, orchestrator)
    })?;
    engine::apply(ctx, &mut db, tasks, fx);
    Ok(db::require_run(&db, run_id)?.to_value())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn answer_tx(
    ctx: &Ctx,
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    step: &str,
    answer: &str,
    note: Option<&str>,
    rev: i64,
    orchestrator: bool,
) -> Result<engine::Effects, CoreError> {
    let run = db::require_run(tx, run_id)?;
    if run.is_terminal() || run.rev != rev {
        return Err(db::conflict_rev(run_id, rev));
    }
    let def = step_def(tx, &run, step)?;
    let row = waiting(tx, run_id, step)?;
    let mut prior = result(&row);
    if prior.get("pendingApproval") != Some(&json!(true)) {
        return Err(engine::conflict("step is not waiting for approval"));
    }
    if orchestrator {
        let blocked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id = ? AND step_id = ? AND attempt = ? AND COALESCE(branch,'') = ? AND asker_kind = 'orchestrator' AND status = 'open' AND blocks IN ('step', 'branch'))", params![run_id,step,row.key.attempt,row.key.branch], |r|r.get(0)).map_err(internal)?;
        if blocked {
            return Err(engine::conflict("step has an open blocking question"));
        }
    }
    let version = prior
        .get("graphVersion")
        .and_then(Value::as_i64)
        .ok_or_else(|| engine::conflict("missing graph version"))?;
    let root = db::require_run(tx, &db::root_run_id(tx, run_id)?)?;
    let escalated: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions q, json_each(q.chain) c WHERE q.run_id = ? AND q.step_id = ? AND q.attempt = ? AND q.asker_kind = 'human_step' AND q.status = 'open' AND q.answerer = 'person' AND c.value = 'orchestrator')", params![run_id,step,row.key.attempt], |r| r.get(0)).map_err(internal)?;
    if orchestrator && escalated {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Only the person can answer this question",
        ));
    }
    if orchestrator && !may_approve(&root, step, &def, &prior) {
        return Err(CoreError::new(
            Code::NotAllowed,
            "Orchestrator cannot answer this step (must, strict, or auto off)",
        ));
    }
    let answer = answer.trim().to_lowercase();
    if answer != "approve"
        && answer != "revise"
        && !answer.starts_with("revise:")
        && !answer.starts_with("revise ")
    {
        return Err(CoreError::new(
            Code::InvalidInput,
            "answer must be approve or revise",
        ));
    }
    let actor = if orchestrator {
        "orchestrator"
    } else {
        "person"
    };
    let inline = answer
        .strip_prefix("revise")
        .unwrap_or("")
        .trim_start_matches([':', ' '])
        .trim();
    let note = note
        .or((!inline.is_empty()).then_some(inline))
        .filter(|n| !n.trim().is_empty());
    let answered_question = db::answer_human_question(
        tx,
        &row.key,
        if answer == "approve" {
            "approve"
        } else {
            "revise"
        },
        note,
        actor,
        ctx.now,
    )?;
    let mut fx = if answer == "approve" {
        start_child_tx(tx, run_id, step, version, ctx.now)?
    } else {
        tx.execute("UPDATE workflow_graphs SET status = 'rejected', reason = ? WHERE run_id = ? AND step_id = ? AND attempt = ? AND version = ?", params![note,run_id,step,row.key.attempt,version]).map_err(internal)?;
        let count = prior
            .get("reviseCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            + 1;
        prior.insert("reviseCount".into(), json!(count));
        prior.remove("pendingApproval");
        if count <= def.retries.unwrap_or(2) {
            prior.remove("graphVersion");
        }
        if let Some(note) = note {
            prior.insert("reviseNote".into(), json!(note));
        }
        write_result(tx, &row.key, &prior)?;
        let cause = if count > def.retries.unwrap_or(2) {
            db::set_step_from(
                tx,
                &row.key,
                "waiting",
                &db::StepPatch {
                    status: "failed".into(),
                    error: Some(format!(
                        "generate revise failed after {} retries",
                        def.retries.unwrap_or(2)
                    )),
                    ended_at: Some(ctx.now),
                    ..Default::default()
                },
                ctx.now,
            )?;
            "step_failed"
        } else {
            "orchestrator_step"
        };
        db::enqueue_wakeup(
            tx,
            &db::root_run_id(tx, run_id)?,
            cause,
            &step_wake_ref(&row.key),
            ctx.now,
        )?;
        bump(tx, run_id, ctx.now)?;
        engine::Effects::default()
    };
    fx.questions.extend(answered_question);
    db::record_decision(
        tx,
        &row.key,
        actor,
        if orchestrator { "decide" } else { "answer" },
        &answer,
        note.unwrap_or(""),
        ctx.now,
    )?;
    fx.publish(run_id);
    Ok(fx)
}

/// Resume a graph committed immediately before the submitting door stopped. Approval-backed
/// graphs remain parked. The start transaction rechecks its version and child ownership.
pub fn reconcile(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn crate::deps::StepTasks,
) -> Result<(), CoreError> {
    for run in db::live_runs(db)? {
        for row in db::steps_of_run(db, &run.id)? {
            if row.status != "waiting" {
                continue;
            }
            let prior = result(&row);
            if prior.get("pendingApproval") == Some(&json!(true)) {
                let root = db::require_run(db, &db::root_run_id(db, &run.id)?)?;
                let def = step_def(db, &run, &row.key.step_id)?;
                let auto = may_approve(&root, &row.key.step_id, &def, &prior);
                let raised = db::immediate(db, |tx| {
                    pacer_workflow_orchestration::questions::raise_approval::<
                        crate::orchestration_ports::Owner,
                    >(
                        tx,
                        &row.key.clone().into(),
                        &Value::Object(prior.clone()),
                        if auto { "orchestrator" } else { "person" },
                        ctx.now,
                    )
                })?;
                if let Some(q) = raised {
                    pacer_workflow_orchestration::questions::publish(ctx, &q);
                }
                continue;
            }
            if prior.contains_key("childRunId")
                || prior.get("pendingApproval") == Some(&json!(true))
                || prior.get("choosing") == Some(&json!(true))
            {
                continue;
            }
            let Some(version) = prior.get("graphVersion").and_then(Value::as_i64) else {
                continue;
            };
            if !matches!(
                engine::load_def(db, &run)?.and_then(|d| d.steps.get(&row.key.step_id).cloned()),
                Some(StepDef::Generate(_))
            ) {
                continue;
            }
            let fx = db::immediate(db, |tx| {
                start_child_tx(tx, &run.id, &row.key.step_id, version, ctx.now)
            });
            match fx {
                Ok(fx) => engine::apply(ctx, db, tasks, fx),
                Err(error) if error.code == Code::Conflict => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}
