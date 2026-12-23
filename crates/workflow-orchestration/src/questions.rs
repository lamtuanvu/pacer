//! Structured run questions; the run owner supplies identity, engine and delivery ports.
use crate::{
    model::{RunRow, StepKey},
    ports::Store,
    question_schema::{self as schema, text},
    wakeups,
};
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError},
};
use pacer_workflow::{
    defs::internal,
    schema::{Decision, StepDef},
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub const MAX_OPEN_PER_ASKER: i64 = 5;
pub const MAX_OPEN_PER_RUN: i64 = 20;
/// Proven by the run owner, never taken from operation parameters.
#[derive(Debug, Clone)]
pub enum Actor {
    Person,
    Executor(String),
    Orchestrator { root: String, task: Option<String> },
}
pub trait Questions: Store {
    type Effects: Default;
    fn actor(ctx: &Ctx, db: &Connection, op: &str, p: &Value) -> Result<Actor, CoreError>;
    fn update_task(db: &Connection, task: &Value, now: f64) -> Result<(), CoreError>;
    fn human_answer(
        ctx: &Ctx,
        tx: &Transaction<'_>,
        q: &Value,
        answer: &str,
        note: Option<&str>,
        orchestrator: bool,
    ) -> Result<Self::Effects, CoreError>;
    fn apply(ctx: &Ctx, db: &mut Connection, tasks: &dyn crate::StepTasks, fx: Self::Effects);
}
fn error(code: Code, message: impl Into<String>) -> CoreError {
    CoreError::new(code, message)
}
fn conflict(message: impl Into<String>) -> CoreError {
    error(Code::Conflict, message)
}
fn denied(message: &str) -> CoreError {
    error(Code::NotAllowed, message)
}
fn unknown(id: &str) -> CoreError {
    error(Code::NotFound, format!("unknown question {id}"))
}
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut q = json!({});
    for (col, key) in [
        ("id", "id"),
        ("run_id", "runId"),
        ("step_id", "stepId"),
        ("asker_kind", "askerKind"),
        ("text", "text"),
        ("answer_type", "answerType"),
        ("blocks", "blocks"),
        ("answerer", "answerer"),
        ("status", "status"),
    ] {
        q[key] = json!(r.get::<_, String>(col)?);
    }
    for (col, key) in [("attempt", "attempt"), ("rev", "rev")] {
        q[key] = json!(r.get::<_, i64>(col)?);
    }
    q["createdAt"] = json!(r.get::<_, f64>("created_at")?);
    for (col, key) in [
        ("branch", "branch"),
        ("asker_task_id", "askerTaskId"),
        ("recommended", "recommended"),
        ("artifact", "artifact"),
        ("link_canvas", "link"),
        ("suggested", "suggested"),
        ("answered_by", "answeredBy"),
    ] {
        // `link_canvas` is additive: a home from an older release has no such column.
        let found = match r.get::<_, Option<String>>(col) {
            Err(rusqlite::Error::InvalidColumnName(_)) if col == "link_canvas" => None,
            other => other?,
        };
        if let Some(s) = found.filter(|s| !s.is_empty()) {
            q[key] = if key == "link" {
                json!({"canvas": s})
            } else {
                json!(s)
            };
        }
    }
    if let Some(s) = r.get::<_, Option<String>>("answer")? {
        q["answer"] = json!(s);
    }
    if let Some(n) = r.get::<_, Option<f64>>("answered_at")? {
        q["answeredAt"] = json!(n);
    }
    for (col, key) in [("options", "options"), ("chain", "chain")] {
        if let Some(v) = r
            .get::<_, Option<String>>(col)?
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_array)
        {
            q[key] = v;
        }
    }
    if q.get("chain").is_none() {
        q["chain"] = json!([]);
    }
    Ok(q)
}
pub fn get(db: &Connection, id: &str) -> Result<Value, CoreError> {
    db.query_row("SELECT * FROM workflow_questions WHERE id=?", [id], row)
        .optional()
        .map_err(internal)?
        .ok_or_else(|| unknown(id))
}
pub fn list(
    db: &Connection,
    run: Option<&str>,
    status: Option<&str>,
) -> Result<Vec<Value>, CoreError> {
    let mut stmt=db.prepare("SELECT q.* FROM workflow_questions q JOIN workflow_runs r ON r.id=q.run_id WHERE (?1 IS NULL OR q.run_id=?1) AND (?2 IS NULL OR q.status=?2) AND (?1 IS NOT NULL OR (q.status='open' AND q.answerer='person' AND r.status IN ('running','waiting'))) ORDER BY q.created_at,q.id").map_err(internal)?;
    stmt.query_map(params![run, status], row)
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)
}
pub fn entity(q: &Value) -> Value {
    json!({"type":"entity","data":{"kind":"question","id":q["id"],"value":{"id":q["id"],"runId":q["runId"],"status":q["status"],"blocks":q["blocks"]}}})
}
pub fn publish(ctx: &Ctx, q: &Value) {
    let _ = pacer_store::publish(ctx, &[entity(q)]);
}
fn touch(db: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    db.execute(
        "UPDATE workflow_runs SET meaningful_at=? WHERE id=?",
        params![now, run],
    )
    .map_err(internal)?;
    Ok(())
}
fn live<S: Store>(db: &Connection, run: &str) -> Result<RunRow, CoreError> {
    let run = S::require_run(db, run)?;
    if run.is_terminal() {
        return Err(conflict(format!(
            "conflict: run {} is {}",
            run.id, run.status
        )));
    }
    Ok(run)
}
fn own<S: Store>(db: &Connection, actor: &Actor, run: &str) -> Result<(), CoreError> {
    if let Actor::Orchestrator { root, .. } = actor
        && S::root_run_id(db, run)? != *root
    {
        return Err(denied("Operation is outside this run grant"));
    }
    Ok(())
}
fn open(q: &Value, rev: Option<i64>) -> Result<(), CoreError> {
    if rev.is_some_and(|r| q["rev"].as_i64() != Some(r)) {
        return Err(conflict(format!(
            "conflict: question {} changed since rev {}",
            text(q, "id"),
            rev.unwrap_or(0)
        )));
    }
    if q["status"] != "open" {
        return Err(conflict(format!(
            "conflict: question {} is {}",
            text(q, "id"),
            text(q, "status")
        )));
    }
    Ok(())
}
pub fn blocking(db: &Connection, key: &StepKey) -> Result<bool, CoreError> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions WHERE run_id=? AND step_id=? AND attempt=? AND COALESCE(branch,'')=? AND asker_kind='orchestrator' AND blocks IN ('step','branch') AND status='open')",params![key.run_id,key.step_id,key.attempt,key.branch],|r|r.get(0)).map_err(internal)
}
/// An answer arriving during a turn belongs to the next turn until its wake is claimed.
pub fn held<S: Store>(db: &Connection, key: &StepKey) -> Result<bool, CoreError> {
    if blocking(db, key)? {
        return Ok(true);
    }
    let root = S::root_run_id(db, &key.run_id)?;
    db.query_row("SELECT EXISTS(SELECT 1 FROM workflow_questions q JOIN workflow_wakeups w ON w.run_id=? AND w.cause='question' AND w.ref=q.id WHERE q.run_id=? AND q.step_id=? AND q.attempt=? AND COALESCE(q.branch,'')=? AND q.asker_kind='orchestrator' AND q.blocks IN ('step','branch') AND q.status='answered' AND w.done_at IS NULL AND w.turn_id IS NULL)",params![root,key.run_id,key.step_id,key.attempt,key.branch],|r|r.get(0)).map_err(internal)
}
fn key(q: &Value) -> StepKey {
    StepKey {
        run_id: text(q, "runId").into(),
        step_id: text(q, "stepId").into(),
        attempt: q["attempt"].as_i64().unwrap_or(1),
        branch: text(q, "branch").into(),
    }
}
fn complete<S: Store>(db: &Connection, q: &Value, now: f64) -> Result<(), CoreError> {
    let root = S::root_run_id(db, text(q, "runId"))?;
    S::complete_wakeup(db, &root, "question", text(q, "id"), now)?;
    if q["askerKind"] == "human_step" {
        S::complete_wakeup(db, &root, "question", &S::step_wake_ref(&key(q)), now)?;
    }
    Ok(())
}
pub fn auto<S: Store>(db: &Connection, q: &Value) -> Result<bool, CoreError> {
    let run = S::require_run(db, text(q, "runId"))?;
    let root = S::require_run(db, &S::root_run_id(db, &run.id)?)?;
    let def = S::load_def(db, &run)?;
    let step = text(q, "stepId");
    Ok(match def.as_ref().and_then(|d| d.steps.get(step)) {
        Some(StepDef::Human(h)) => S::can_auto_decide(&root, step, h),
        Some(StepDef::Generate(g)) => {
            let strict: Vec<String> = root
                .strict_steps
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let rows = S::steps_of_run(db, &run.id)?;
            let result = rows
                .iter()
                .find(|r| r.key == key(q))
                .and_then(|r| r.result.as_ref());
            root.auto == Some(1)
                && g.approval == Some(Decision::Auto)
                && !strict.iter().any(|s| s == step)
                && !result.is_some_and(|r| r["replanMode"] == "ask")
        }
        _ => false,
    })
}
pub fn sync_answerers<S: Store>(db: &Connection, run: &str, now: f64) -> Result<(), CoreError> {
    let root = S::root_run_id(db, run)?;
    for owner in S::list_runs(db, None)?
        .into_iter()
        .filter(|r| r.id == root || r.parent_run_id.as_deref() == Some(&root))
    {
        for q in list(db, Some(&owner.id), Some("open"))?
            .into_iter()
            .filter(|q| q["askerKind"] == "human_step")
        {
            if q["answerer"] == "person"
                && q["chain"]
                    .as_array()
                    .is_some_and(|a| a.contains(&json!("orchestrator")))
            {
                continue;
            }
            let next = if auto::<S>(db, &q)? {
                "orchestrator"
            } else {
                "person"
            };
            if q["answerer"] != next {
                db.execute("UPDATE workflow_questions SET answerer=?,rev=rev+1 WHERE id=? AND status='open'",params![next,text(&q,"id")]).map_err(internal)?;
                if next == "person" {
                    complete::<S>(db, &q, now)?;
                }
            }
        }
    }
    Ok(())
}
fn caps(db: &Connection, run: &str, task: Option<&str>) -> Result<(), CoreError> {
    for (field, id, cap, label) in [
        ("run_id", Some(run), MAX_OPEN_PER_RUN, "run"),
        ("asker_task_id", task, MAX_OPEN_PER_ASKER, "asker"),
    ] {
        if let Some(id) = id {
            let n: i64 = db
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM workflow_questions WHERE {field}=? AND status='open'"
                    ),
                    [id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if n >= cap {
                return Err(conflict(format!(
                    "conflict: {label} {id} already has {cap} open questions"
                )));
            }
        }
    }
    Ok(())
}
fn insert<S: Store>(
    db: &Connection,
    p: &Value,
    k: &StepKey,
    task: Option<&str>,
    kind: &str,
    answerer: &str,
    now: f64,
) -> Result<Value, CoreError> {
    let id = S::new_id("q_");
    db.execute("INSERT INTO workflow_questions(id,run_id,step_id,attempt,branch,asker_task_id,asker_kind,text,answer_type,options,recommended,blocks,artifact,answerer,chain,status,rev,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,'[]','open',1,?)",params![id,k.run_id,k.step_id,k.attempt,(!k.branch.is_empty()).then_some(&k.branch),task,kind,text(p,"text"),text(p,"answerType"),p.get("options").map(Value::to_string),p["recommended"].as_str(),text(p,"blocks"),p["artifact"].as_str(),answerer,now]).map_err(internal)?;
    touch(db, &k.run_id, now)?;
    get(db, &id)
}
fn ask<S: Questions>(ctx: &Ctx, db: &mut Connection, p: &Value) -> Result<Value, CoreError> {
    S::immediate(db, |tx| {
        let actor = S::actor(ctx, tx, "question.ask", p)?;
        let (k, task, kind, answerer) = match actor {
            Actor::Orchestrator { root, task } => {
                if text(p, "stepId").is_empty() {
                    return Err(schema::invalid(
                        "stepId is required when the orchestrator asks",
                    ));
                }
                let all = S::list_runs(tx, None)?
                    .into_iter()
                    .filter(|r| r.id == root || r.parent_run_id.as_deref() == Some(&root))
                    .map(|r| S::steps_of_run(tx, &r.id))
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .flatten()
                    .filter(|r| r.key.step_id == text(p, "stepId"))
                    .collect::<Vec<_>>();
                let inferred = all
                    .iter()
                    .find(|s| {
                        matches!(s.status.as_str(), "running" | "waiting")
                            && s.task_id.is_some()
                            && s.task_id == task
                    })
                    .map(|s| s.key.run_id.clone())
                    .or_else(|| {
                        for states in [vec!["running", "waiting"], vec!["failed"], vec![]] {
                            let ids: std::collections::BTreeSet<_> = all
                                .iter()
                                .filter(|s| {
                                    states.is_empty() || states.contains(&s.status.as_str())
                                })
                                .map(|s| s.key.run_id.clone())
                                .collect();
                            if !ids.is_empty() {
                                return if ids.len() == 1 {
                                    ids.into_iter().next()
                                } else {
                                    Some(root.clone())
                                };
                            }
                        }
                        None
                    })
                    .unwrap_or(root.clone());
                let run = p["runId"].as_str().unwrap_or(&inferred);
                own::<S>(
                    tx,
                    &Actor::Orchestrator {
                        root,
                        task: task.clone(),
                    },
                    run,
                )?;
                live::<S>(tx, run)?;
                let rows = S::steps_of_run(tx, run)?
                    .into_iter()
                    .filter(|s| {
                        s.key.step_id == text(p, "stepId")
                            && (p.get("branch").is_none() || s.key.branch == text(p, "branch"))
                    })
                    .collect::<Vec<_>>();
                let attempt = schema::integer(&p["attempt"])
                    .unwrap_or_else(|| rows.iter().map(|s| s.key.attempt).max().unwrap_or(1));
                if !rows.iter().any(|s| s.key.attempt == attempt) {
                    return Err(error(
                        Code::NotFound,
                        format!(
                            "run {run} has no step {} attempt {attempt}",
                            text(p, "stepId")
                        ),
                    ));
                }
                (
                    StepKey {
                        run_id: run.into(),
                        step_id: text(p, "stepId").into(),
                        attempt,
                        branch: text(p, "branch").into(),
                    },
                    task,
                    "orchestrator",
                    "person",
                )
            }
            Actor::Executor(task) => {
                let k=tx.query_row("SELECT run_id,step_id,attempt,branch FROM workflow_steps WHERE task_id=? ORDER BY attempt DESC LIMIT 1",[&task],|r|Ok(StepKey{run_id:r.get(0)?,step_id:r.get(1)?,attempt:r.get(2)?,branch:r.get::<_,Option<String>>(3)?.unwrap_or_default()})).optional().map_err(internal)?.ok_or_else(||denied("Structured questions require a run step task"))?;
                if p["runId"].as_str().is_some_and(|r| r != k.run_id)
                    || p["stepId"].as_str().is_some_and(|r| r != k.step_id)
                    || schema::integer(&p["attempt"]).is_some_and(|n| n != k.attempt)
                    || p["branch"].as_str().is_some_and(|r| r != k.branch)
                {
                    return Err(denied(
                        "Structured questions may only target the calling step",
                    ));
                }
                live::<S>(tx, &k.run_id)?;
                let t = S::read_task(tx, &task)?
                    .ok_or_else(|| error(Code::NotFound, format!("unknown task {task}")))?;
                if !matches!(text(&t, "state"), "running" | "needs_input") {
                    return Err(conflict("task is not running"));
                }
                if p["blocks"] != "nothing"
                    && t["question"].is_object()
                    && t["question"].get("answer").is_none()
                {
                    return Err(conflict("already asked; stop and wait for the answer"));
                }
                (k, Some(task), "executor", "orchestrator")
            }
            Actor::Person => return Err(denied("pacer ask works only inside a delegated task")),
        };
        caps(tx, &k.run_id, task.as_deref())?;
        let q = insert::<S>(tx, p, &k, task.as_deref(), kind, answerer, ctx.now)?;
        if kind == "executor" {
            wakeups::enqueue::<S>(tx, &k.run_id, "question", text(&q, "id"), false, ctx.now)?;
            if p["blocks"] != "nothing"
                && let Some(task) = task
                && let Some(mut t) = S::read_task(tx, &task)?
            {
                t["question"] = json!({"text":p["text"],"at":ctx.now});
                S::update_task(tx, &t, ctx.now)?;
            }
        }
        Ok(q)
    })
}
fn authorize_answer<S: Questions>(
    ctx: &Ctx,
    db: &Connection,
    p: &Value,
    q: &Value,
) -> Result<(Actor, String), CoreError> {
    let actor = S::actor(ctx, db, "question.answer", p)?;
    own::<S>(db, &actor, text(q, "runId"))?;
    let by = match &actor {
        Actor::Person => "person".into(),
        Actor::Executor(_) => {
            return Err(
                if q["askerKind"] != "human_step" && q["answerer"] == "person" {
                    unknown(text(q, "id"))
                } else {
                    denied("Only the person can answer this question")
                },
            );
        }
        Actor::Orchestrator { task, .. } => {
            if q["answerer"] != "orchestrator" {
                return Err(denied("Only the person can answer this question"));
            }
            if q["askerKind"] == "human_step" {
                if !auto::<S>(db, q)? {
                    return Err(denied(
                        "Orchestrator cannot answer this step (must, strict, or auto off)",
                    ));
                }
                if blocking(db, &key(q))? {
                    return Err(conflict("step has an open blocking question"));
                }
            }
            task.clone().unwrap_or("orchestrator".into())
        }
    };
    Ok((actor, by))
}
fn answer<S: Questions>(
    ctx: &Ctx,
    db: &mut Connection,
    tasks: &dyn crate::StepTasks,
    p: &Value,
) -> Result<Value, CoreError> {
    let id = text(p, "id");
    let given = text(p, "answer");
    let note = schema::note(p);
    let rev = schema::integer(&p["expect_rev"]);
    let q = get(db, id)?;
    open(&q, rev)?;
    schema::validate_answer(&q, given)?;
    live::<S>(db, text(&q, "runId"))?;
    authorize_answer::<S>(ctx, db, p, &q)?;
    if q["askerKind"] == "human_step" {
        let (q, fx) = S::immediate(db, |tx| {
            let q = get(tx, id)?;
            open(&q, rev)?;
            let (actor, by) = authorize_answer::<S>(ctx, tx, p, &q)?;
            live::<S>(tx, text(&q, "runId"))?;
            let fx = S::human_answer(
                ctx,
                tx,
                &q,
                given,
                note.as_deref(),
                matches!(actor, Actor::Orchestrator { .. }),
            )?;
            tx.execute(
                "UPDATE workflow_questions SET answered_by=? WHERE id=? AND status='answered'",
                params![by, id],
            )
            .map_err(internal)?;
            let q = get(tx, id)?;
            if q["status"] != "answered" {
                return Err(conflict("question was not resolved"));
            }
            Ok((q, fx))
        })?;
        S::apply(ctx, db, tasks, fx);
        return Ok(q);
    }
    let body = note
        .as_ref()
        .map(|n| format!("{given}\n\n{n}"))
        .unwrap_or(given.into());
    if body.encode_utf16().count() > 2000 {
        return Err(schema::invalid(
            "answer and note together must be at most 2000 characters (task.answer delivery limit)",
        ));
    }
    let mut delivered = None;
    if q["askerKind"] == "executor"
        && let Some(task) = q["askerTaskId"].as_str()
    {
        // Always revisit the same durable delivery, even after the tracker clears the
        // task marker. The marker is transient and may already describe a later request.
        // A queued resume durably records its answer before this row's CAS.
        // Adopt only the marker belonging to this exact structured question.
        if q["blocks"] != "nothing"
            && let Some(t) = S::read_task(db, task)?
            && t["question"]["text"] == q["text"]
            && t["question"]["at"] == q["createdAt"]
            && let Some(answer) = t["question"]["answer"].as_str()
        {
            delivered = Some(answer.to_owned());
        }
        if delivered.is_none() {
            tasks.answer_question(
                ctx,
                task,
                &body,
                q["blocks"] == "nothing",
                &format!(
                    "question.answer:{id}:{}",
                    q["rev"].as_i64().unwrap_or(1) + 1
                ),
            )?;
        }
    }
    S::immediate(db, |tx| {
        let fresh = get(tx, id)?;
        open(&fresh, rev)?;
        let (_, by) = authorize_answer::<S>(ctx, tx, p, &fresh)?;
        live::<S>(tx, text(&fresh, "runId"))?;
        let stored = if let Some(delivered) = &delivered {
            delivered.clone()
        } else {
            note.as_ref()
                .map(|n| json!({"answer":given,"note":n}).to_string())
                .unwrap_or(given.into())
        };
        tx.execute("UPDATE workflow_questions SET answer=?,answered_by=?,status='answered',rev=rev+1,answered_at=? WHERE id=? AND rev=? AND status='open'",params![stored,by,ctx.now,id,rev]).map_err(internal)?;
        if fresh["askerKind"] == "orchestrator" {
            wakeups::enqueue::<S>(
                tx,
                text(&fresh, "runId"),
                "question",
                id,
                by == "person",
                ctx.now,
            )?;
        } else {
            complete::<S>(tx, &fresh, ctx.now)?;
        }
        touch(tx, text(&fresh, "runId"), ctx.now)?;
        get(tx, id)
    })
}
pub fn handle<S: Questions>(
    ctx: &Ctx,
    tasks: &dyn crate::StepTasks,
    op: &str,
    p: &Value,
) -> Result<Value, CoreError> {
    schema::check(op, p)?;
    let mut db = S::open(ctx)?;
    if op == "question.get" {
        let q = get(&db, text(p, "id"))?;
        let actor = S::actor(ctx, &db, op, p)?;
        if own::<S>(&db, &actor, text(&q, "runId")).is_err() {
            return Err(unknown(text(p, "id")));
        }
        if let Actor::Executor(task) = actor {
            let run:Option<String>=db.query_row("SELECT run_id FROM workflow_steps WHERE task_id=? ORDER BY attempt DESC LIMIT 1",[task],|r|r.get(0)).optional().map_err(internal)?;
            if run
                .as_deref()
                .map(|r| S::root_run_id(&db, r))
                .transpose()?
                .as_deref()
                != Some(&S::root_run_id(&db, text(&q, "runId"))?)
            {
                return Err(unknown(text(p, "id")));
            }
        }
        return Ok(q);
    }
    if op == "question.list" {
        let actor = S::actor(ctx, &db, op, p)?;
        if let Some(run) = p["run"].as_str() {
            if let Actor::Executor(task) = &actor {
                let owner:Option<String>=db.query_row("SELECT run_id FROM workflow_steps WHERE task_id=? ORDER BY attempt DESC LIMIT 1",[task],|r|r.get(0)).optional().map_err(internal)?;
                if owner
                    .as_deref()
                    .map(|r| S::root_run_id(&db, r))
                    .transpose()?
                    .as_deref()
                    != Some(&S::root_run_id(&db, run)?)
                {
                    return Err(error(Code::NotFound, format!("unknown run {run}")));
                }
            }
            own::<S>(&db, &actor, run)?;
            return Ok(json!(list(&db, Some(run), p["status"].as_str())?));
        }
        if let Actor::Orchestrator { root, .. } = actor {
            let mut rows = vec![];
            for run in S::list_runs(&db, None)? {
                if S::root_run_id(&db, &run.id)? == root {
                    rows.extend(list(&db, Some(&run.id), p["status"].as_str())?);
                }
            }
            rows.sort_by(|a, b| {
                a["createdAt"]
                    .as_f64()
                    .partial_cmp(&b["createdAt"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| text(a, "id").cmp(text(b, "id")))
            });
            return Ok(json!(rows));
        }
        if !matches!(actor, Actor::Person) {
            return Err(denied("Only the person can list person questions"));
        }
        if p.get("status").is_some() && p["status"] != "open" {
            return Err(schema::invalid(
                "run is required when listing non-open questions",
            ));
        }
        return Ok(json!(list(&db, None, Some("open"))?));
    }
    let q = match op {
        "question.ask" => ask::<S>(ctx, &mut db, p)?,
        "question.answer" => answer::<S>(ctx, &mut db, tasks, p)?,
        "question.escalate" => S::immediate(&mut db, |tx| {
            let actor = S::actor(ctx, tx, op, p)?;
            if !matches!(actor, Actor::Orchestrator { .. }) {
                return Err(denied("A run grant is required"));
            }
            let q = get(tx, text(p, "id"))?;
            own::<S>(tx, &actor, text(&q, "runId"))?;
            open(&q, schema::integer(&p["expect_rev"]))?;
            live::<S>(tx, text(&q, "runId"))?;
            if q["askerKind"] == "human_step" && !auto::<S>(tx, &q)? {
                return Err(denied("Cannot escalate a must human step question"));
            }
            if q["answerer"] != "orchestrator" {
                return Err(denied(
                    "Only the current orchestrator answerer can escalate",
                ));
            }
            let mut chain = q["chain"].as_array().cloned().unwrap_or_default();
            if !chain.contains(&json!("orchestrator")) {
                chain.push(json!("orchestrator"));
            }
            tx.execute("UPDATE workflow_questions SET answerer='person',chain=?,suggested=?,rev=rev+1 WHERE id=? AND status='open' AND rev=?",params![json!(chain).to_string(),text(p,"suggested"),text(p,"id"),schema::integer(&p["expect_rev"])]).map_err(internal)?;
            complete::<S>(tx, &q, ctx.now)?;
            touch(tx, text(&q, "runId"), ctx.now)?;
            get(tx, text(p, "id"))
        })?,
        _ => return Err(schema::invalid("unknown question operation")),
    };
    if op != "question.answer" || q["askerKind"] != "human_step" {
        publish(ctx, &q);
    }
    resume_held::<S>(ctx, &mut db)?;
    Ok(q)
}

/// Durable recovery after answers or withdrawals; no turn is consumed while held.
pub fn resume_held<S: Questions>(ctx: &Ctx, db: &mut Connection) -> Result<(), CoreError> {
    S::immediate(db, |tx| {
        for run in S::live_runs(tx)? {
            let def = S::load_def(tx, &run)?;
            let root = S::root_run_id(tx, &run.id)?;
            if crate::turns::live(tx, &root)?.is_some() {
                continue;
            }
            let root_run = S::require_run(tx, &root)?;
            for step in S::steps_of_run(tx, &run.id)? {
                if step.status != "waiting"
                    || !matches!(def.as_ref().and_then(|d|d.steps.get(&step.key.step_id)),Some(StepDef::Agent(a)) if a.role==Some(pacer_workflow::schema::AgentRole::Orchestrator))
                    || blocking(tx, &step.key)?
                {
                    continue;
                }
                let task = root_run.orchestrator_task_id.as_deref();
                if let Some(task) = task {
                    let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM workflow_steps s JOIN workflow_runs r ON r.id=s.run_id WHERE (r.id=? OR r.parent_run_id=?) AND s.task_id=? AND s.status='running')",params![root,root,task],|r|r.get(0)).map_err(internal)?;
                    if busy {
                        continue;
                    }
                    if let Some(mut t) = S::read_task(tx, task)? {
                        if matches!(
                            text(&t, "state"),
                            "done" | "partial" | "failed" | "limit" | "stopped" | "needs_input"
                        ) {
                            t["state"] = json!("queued");
                            if let Some(o) = t.as_object_mut() {
                                for k in [
                                    "result",
                                    "settledAt",
                                    "queue",
                                    "reviewRequest",
                                    "progress",
                                    "runnerPid",
                                ] {
                                    o.remove(k);
                                }
                            }
                            S::update_task(tx, &t, ctx.now)?;
                        }
                        tx.execute(
                            "UPDATE workflow_steps SET task_id=NULL WHERE task_id=?",
                            [task],
                        )
                        .map_err(internal)?;
                        tx.execute("UPDATE workflow_steps SET task_id=? WHERE run_id=? AND step_id=? AND attempt=? AND branch=?",params![task,step.key.run_id,step.key.step_id,step.key.attempt,step.key.branch]).map_err(internal)?;
                    }
                }
                tx.execute("UPDATE workflow_steps SET status='running' WHERE run_id=? AND step_id=? AND attempt=? AND branch=? AND status='waiting'",params![step.key.run_id,step.key.step_id,step.key.attempt,step.key.branch]).map_err(internal)?;
                wakeups::enqueue::<S>(
                    tx,
                    &run.id,
                    "orchestrator_step",
                    &S::step_wake_ref(&step.key),
                    true,
                    ctx.now,
                )?;
            }
        }
        Ok(())
    })
}

/// One approval question per pending graph, including crash recovery.
pub fn raise_approval<S: Store>(
    db: &Connection,
    k: &StepKey,
    result: &Value,
    answerer: &str,
    now: f64,
) -> Result<Option<Value>, CoreError> {
    let Some(version) = result["graphVersion"].as_i64() else {
        return Ok(None);
    };
    if list(db, Some(&k.run_id), Some("open"))?
        .into_iter()
        .any(|q| {
            q["askerKind"] == "human_step"
                && text(&q, "stepId") == k.step_id
                && q["attempt"].as_i64() == Some(k.attempt)
        })
    {
        return Ok(None);
    }
    let raw:Option<String>=db.query_row("SELECT def FROM workflow_graphs WHERE run_id=? AND step_id=? AND attempt=? AND version=?",params![k.run_id,k.step_id,k.attempt,version],|r|r.get(0)).optional().map_err(internal)?;
    let graph = raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or_default();
    let lines: Vec<_> = graph["steps"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, d)| d["type"] != "end")
        .map(|(id, d)| {
            format!(
                "{id} ({})",
                if d["type"] == "agent" {
                    d["role"].as_str().or(d["kind"].as_str()).unwrap_or("agent")
                } else {
                    text(d, "type")
                }
            )
        })
        .collect();
    let mut parts = vec![format!(
        "Approve the plan for step \"{}\" (version {version}, {} {})?",
        k.step_id,
        lines.len(),
        if lines.len() == 1 { "step" } else { "steps" }
    )];
    if let Some(summary) = result["replanSummary"].as_str() {
        parts.push(summary.into());
    }
    parts.push(format!("{}.", lines.join(", ")));
    parts.push("Revise with a note to have it rewritten".into());
    let full = parts.join(" ");
    let text = if full.chars().count() > 1000 {
        format!("{}…", full.chars().take(1000).collect::<String>())
    } else {
        full
    };
    insert::<S>(db,&json!({"text":text,"answerType":"approve_revise","options":[{"value":"approve"},{"value":"revise"}],"blocks":"step"}),k,None,"human_step",answerer,now).map(Some)
}

/// task.answer's linked-record bridge. Probe read-only so ordinary tasks never create workflow tables.
pub fn answer_linked<S: Questions>(
    ctx: &Ctx,
    tasks: &dyn crate::StepTasks,
    p: &Value,
) -> Result<bool, CoreError> {
    let Some(id) = p["id"].as_str() else {
        return Ok(false);
    };
    let Some(given) = p["text"].as_str() else {
        return Ok(false);
    };
    let Some(read) = pacer_store::read_only::open_read_only(&ctx.pacer_home.join("state/tasks.db"))
        .map_err(internal)?
    else {
        return Ok(false);
    };
    if !read.tables.contains("workflow_questions") {
        return Ok(false);
    }
    let q=read.db.query_row("SELECT * FROM workflow_questions WHERE asker_task_id=? AND status='open' AND answerer='person' AND blocks IN ('step','branch') ORDER BY created_at DESC,id DESC LIMIT 1",[id],row).optional().map_err(internal)?;
    let Some(q) = q else {
        return Ok(false);
    };
    if schema::validate_answer(&q, given).is_err() {
        return Ok(false);
    }
    let t = S::read_task(&read.db, id)?
        .ok_or_else(|| error(Code::NotFound, format!("unknown task {id}")))?;
    if p.get("expect_rev").is_some()
        && schema::integer(&p["expect_rev"]) != schema::integer(&t["rev"])
    {
        return Err(conflict("task state changed"));
    }
    if !matches!(
        S::actor(ctx, &read.db, "question.answer", &q)?,
        Actor::Person
    ) {
        return Err(denied("executors cannot delegate onward"));
    }
    drop(read);
    handle::<S>(
        ctx,
        tasks,
        "question.answer",
        &json!({"id":q["id"],"answer":given,"expect_rev":q["rev"]}),
    )?;
    Ok(true)
}
